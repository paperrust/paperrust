//! Bounded concurrency for expensive request work (denial-of-service protection, DoS audit
//! 2026-12).
//!
//! A [`Gate`] lets at most N callers run a piece of work at the same time. Further callers wait
//! up to a bounded time and then get [`Busy`] (HTTP 503 with `Retry-After`, [`ApiError::busy`]).
//! The normal path is one uncontended `try_acquire` (no timer, no allocation); only an
//! overloaded server makes requests wait. [`KeyedGate`] does the same per key (e.g. per user) and
//! keeps an entry only while a request of that key holds or waits for a slot.
//!
//! PaperRust extension; upstream (gunicorn/Django) bounds work only by the number of workers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use crate::ApiError;

/// `detail` of the 503 answer when a gate stays full.
pub const BUSY_DETAIL: &str = "The server is busy. Please try again in a moment.";
/// `Retry-After` (seconds) of that answer.
pub const BUSY_RETRY_AFTER: &str = "2";

/// A gate stayed full for its whole waiting time (or was closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("server busy")
    }
}

impl std::error::Error for Busy {}

impl From<Busy> for ApiError {
    fn from(_: Busy) -> Self {
        ApiError::busy()
    }
}

/// Number of CPU threads of this machine (at least 1, read once).
pub fn cores() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Half the CPU threads, at least 1.
pub fn half_cores() -> usize {
    (cores() / 2).max(1)
}

/// Process-wide limit of concurrent runs of one kind of work (use as a `static`).
pub struct Gate {
    permits: fn() -> usize,
    wait: Duration,
    sem: OnceLock<Arc<Semaphore>>,
}

impl Gate {
    /// `permits` is evaluated once, at the first use; `wait` bounds the time a caller queues.
    pub const fn new(permits: fn() -> usize, wait: Duration) -> Self {
        Self { permits, wait, sem: OnceLock::new() }
    }

    fn sem(&self) -> &Arc<Semaphore> {
        self.sem.get_or_init(|| Arc::new(Semaphore::new(self.capacity())))
    }

    /// Number of slots.
    pub fn capacity(&self) -> usize {
        (self.permits)().clamp(1, Semaphore::MAX_PERMITS)
    }

    /// Longest time a caller waits for a slot.
    pub fn wait(&self) -> Duration {
        self.wait
    }

    /// Slots free right now.
    pub fn available(&self) -> usize {
        self.sem().available_permits()
    }

    /// Take a slot (immediately if one is free, otherwise wait up to [`Gate::wait`]). The slot is
    /// held until the permit is dropped; move it into `spawn_blocking` so that a cancelled request
    /// still counts while its blocking work runs.
    pub async fn enter(&self) -> Result<OwnedSemaphorePermit, Busy> {
        acquire(self.sem().clone(), self.wait).await
    }
}

async fn acquire(sem: Arc<Semaphore>, wait: Duration) -> Result<OwnedSemaphorePermit, Busy> {
    match sem.clone().try_acquire_owned() {
        Ok(p) => return Ok(p),
        Err(TryAcquireError::Closed) => return Err(Busy),
        Err(TryAcquireError::NoPermits) => {}
    }
    match tokio::time::timeout(wait, sem.acquire_owned()).await {
        Ok(Ok(p)) => Ok(p),
        _ => Err(Busy),
    }
}

/// Like [`Gate`], but `per_key` slots for each key (e.g. a user id). Entries exist only while
/// in use, so memory is bounded by the number of running requests.
pub struct KeyedGate {
    per_key: usize,
    wait: Duration,
    map: OnceLock<Mutex<HashMap<i64, Arc<Semaphore>>>>,
}

/// A slot of a [`KeyedGate`]; dropping it frees the slot (and the entry when unused).
pub struct KeyedPermit {
    gate: &'static KeyedGate,
    key: i64,
    permit: Option<OwnedSemaphorePermit>,
}

impl KeyedGate {
    pub const fn new(per_key: usize, wait: Duration) -> Self {
        Self { per_key, wait, map: OnceLock::new() }
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Arc<Semaphore>>> {
        self.map.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take one of the `per_key` slots of `key` (wait up to the gate's waiting time).
    pub async fn enter(&'static self, key: i64) -> Result<KeyedPermit, Busy> {
        let sem = {
            let mut m = self.map();
            m.entry(key).or_insert_with(|| Arc::new(Semaphore::new(self.per_key.clamp(1, Semaphore::MAX_PERMITS)))).clone()
        };
        // On Busy the clone is already dropped inside `acquire`, so the cleanup sees whether
        // anybody else still uses the entry.
        let r = acquire(sem, self.wait).await;
        if r.is_err() {
            self.cleanup(key);
        }
        Ok(KeyedPermit { gate: self, key, permit: Some(r?) })
    }

    /// Remove the entry of `key` when nobody holds or waits for one of its slots.
    fn cleanup(&self, key: i64) {
        let mut m = self.map();
        if m.get(&key).is_some_and(|s| Arc::strong_count(s) == 1) {
            m.remove(&key);
        }
    }

    /// Number of keys with an entry (tests, diagnostics).
    pub fn keys_in_use(&self) -> usize {
        self.map().len()
    }
}

impl Drop for KeyedPermit {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.gate.cleanup(self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> usize {
        2
    }

    /// Free slots are taken without waiting; a full gate answers Busy after the waiting time and
    /// a freed slot is handed to the next caller.
    #[tokio::test]
    async fn gate_bounds_and_times_out() {
        static G: Gate = Gate::new(two, Duration::from_millis(50));
        assert_eq!(G.capacity(), 2);
        let a = G.enter().await.expect("free");
        let b = G.enter().await.expect("free");
        assert_eq!(G.available(), 0);
        assert_eq!(G.enter().await.err(), Some(Busy));
        drop(a);
        let c = G.enter().await.expect("freed slot");
        drop((b, c));
        assert_eq!(G.available(), 2);
    }

    /// A waiting caller gets a slot that is freed within the waiting time.
    #[tokio::test]
    async fn gate_waiter_gets_freed_slot() {
        static G: Gate = Gate::new(two, Duration::from_secs(5));
        let a = G.enter().await.expect("free");
        let _b = G.enter().await.expect("free");
        let waiter = tokio::spawn(async { G.enter().await.is_ok() });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(a);
        assert!(waiter.await.unwrap_or(false));
    }

    /// Keys are independent, entries disappear when unused.
    #[tokio::test]
    async fn keyed_gate_per_key_and_cleanup() {
        static K: KeyedGate = KeyedGate::new(1, Duration::from_millis(30));
        let a = K.enter(1).await.expect("free");
        let b = K.enter(2).await.expect("other key");
        assert!(K.enter(1).await.is_err(), "key 1 full");
        assert_eq!(K.keys_in_use(), 2);
        drop(a);
        drop(b);
        assert_eq!(K.keys_in_use(), 0, "no entry left behind");
        let _c = K.enter(1).await.expect("free again");
    }

    #[test]
    fn half_cores_at_least_one() {
        assert!(half_cores() >= 1 && half_cores() <= cores());
    }
}
