//! Throttling of failed HTTP Basic logins (PaperRust extension, security review
//! 2026-11-18, results/release/security/BERICHT.md finding S-2).
//!
//! upstream (`PaperlessBasicAuthentication`) does not limit Basic auth: the login page locks after
//! 5 failed attempts per account (allauth `login_failed` 10/m/ip, 5/300s/key), but via `Authorization: Basic`
//! the password could be guessed any number of times. Here the same limits apply to Basic auth:
//! at most 10 failed attempts per client IP in 60 s and 5 per username (lower-cased) in 300 s.
//! Once the per-IP limit is reached, the password is not checked at all any more (which also
//! saves the expensive hash computation) and the request is rejected with 401
//! `Too many failed login attempts.`.
//!
//! DoS audit 2026-12 (targeted lockout): only failed attempts count, and reaching the per-username
//! limit no longer locks the account for everybody. While it is reached, a client address that
//! has fewer than [`LOCKED_PAIR_MAX`] failures of its own for this name in [`USER_WINDOW`] may
//! still have its password checked (through the bounded hashing slots): a correct password logs
//! in and clears the username counter, a wrong one is rejected as before. An address that
//! produced the failures itself gets no further check, so no address gets more checks for a name
//! than before ([`USER_MAX`] per window); many addresses together get up to
//! [`LOCKED_PAIR_MAX`] each while the name is locked (Known differences in the contract).
//! The per-address pair counter is process-local.
//!
//! Counters are per process (in memory, bounded size). With a shared store ([`SharedStore`],
//! installed through `Authz::with_cache`, PR-239) every counted failure is also written to the
//! shared cache (guarded keys `throttle_basic_…`, PostgreSQL table `paperrust_cache`), and a
//! request is rejected when the shared history has reached a limit: the limits then hold across
//! server processes and restarts. Without a shared store several processes count separately.
//! The login page itself uses the shared allauth counter in PostgreSQL.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Failed attempts per client IP within the window [`IP_WINDOW`].
pub const IP_MAX: usize = 10;
pub const IP_WINDOW: Duration = Duration::from_secs(60);
/// Failed attempts per username within the window [`USER_WINDOW`].
pub const USER_MAX: usize = 5;
pub const USER_WINDOW: Duration = Duration::from_secs(300);
/// While the per-username limit is reached: failures one client address may have for that name
/// (its own, within [`USER_WINDOW`]) and still get a password check (DoS audit 2026-12).
pub const LOCKED_PAIR_MAX: usize = 2;
/// Upper limit of remembered keys (protection against memory growth through many names/IPs).
const MAX_KEYS: usize = 50_000;

/// When memory is full, `MAX_KEYS / EVICT_SHARE` (10 %) of the oldest keys are evicted.
const EVICT_SHARE: usize = 10;

/// Window of a key (`ip:`, `user:` or `pair:`).
fn window_of(key: &str) -> Duration {
    if key.starts_with("ip:") { IP_WINDOW } else { USER_WINDOW }
}

/// Detail text of the rejection.
pub const DETAIL: &str = "Too many failed login attempts.";

#[derive(Default)]
struct Counters {
    hits: HashMap<String, VecDeque<Instant>>,
    /// Password checks currently running per key (reserved by [`begin`], PR-021). Bounded by the
    /// number of concurrent requests; an entry is removed when its count drops to zero.
    in_flight: HashMap<String, usize>,
}

/// Outcome of trying to reserve a slot for one password check.
enum Reserve {
    /// Slot reserved (counted as in flight).
    Reserved,
    /// Slot reserved while the per-username limit is reached (DoS audit 2026-12): the password is
    /// checked, a correct one clears the username counter.
    ReservedLocked,
    /// The limit is reached by counted failures alone: reject.
    Blocked,
    /// Failures plus running checks reach the limit: wait until one of them is decided.
    Busy,
}

impl Counters {
    fn running(&self, key: &str) -> usize {
        self.in_flight.get(key).copied().unwrap_or(0)
    }

    /// Check the limits and reserve a slot in one step (caller holds the lock). `pair` is the
    /// key of this address and name (`None` without a client address); `user_locked_elsewhere`:
    /// the shared store says the username limit is reached.
    fn reserve(&mut self, ip: Option<&str>, user: &str, pair: Option<&str>, now: Instant, user_locked_elsewhere: bool) -> Reserve {
        let ip_failed = ip.map_or(0, |k| self.count(k, IP_WINDOW, now));
        if ip_failed >= IP_MAX {
            return Reserve::Blocked;
        }
        let ip_busy = ip.is_some_and(|k| ip_failed + self.running(k) >= IP_MAX);
        let user_failed = self.count(user, USER_WINDOW, now);
        let outcome = if user_locked_elsewhere || user_failed >= USER_MAX {
            // the name is locked: only an address without (enough) failures of its own for it
            let Some(pk) = pair else { return Reserve::Blocked };
            let pair_failed = self.count(pk, USER_WINDOW, now);
            if pair_failed >= LOCKED_PAIR_MAX {
                return Reserve::Blocked;
            }
            if ip_busy || pair_failed + self.running(pk) >= LOCKED_PAIR_MAX {
                return Reserve::Busy;
            }
            Reserve::ReservedLocked
        } else {
            if ip_busy || user_failed + self.running(user) >= USER_MAX {
                return Reserve::Busy;
            }
            Reserve::Reserved
        };
        for k in ip.into_iter().chain([user]).chain(pair) {
            *self.in_flight.entry(k.to_string()).or_default() += 1;
        }
        outcome
    }

    /// Give a reserved slot back.
    fn release(&mut self, ip: Option<&str>, user: &str, pair: Option<&str>) {
        for k in ip.into_iter().chain([user]).chain(pair) {
            if let Some(n) = self.in_flight.get_mut(k) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.in_flight.remove(k);
                }
            }
        }
    }

    fn count(&mut self, key: &str, window: Duration, now: Instant) -> usize {
        let Some(q) = self.hits.get_mut(key) else { return 0 };
        while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
            q.pop_front();
        }
        let n = q.len();
        if n == 0 {
            self.hits.remove(key);
        }
        n
    }

    /// Make room for new keys. Security review 2026-11-19 F7: never delete all counters
    /// (otherwise a flood of new names/IPs resets the lock of an attacked account).
    /// First discard expired entries (each key with its own window); if that is not
    /// enough, evict the oldest [`EVICT_SHARE`] (by last failed attempt).
    fn make_room(&mut self, now: Instant) {
        self.hits.retain(|k, q| q.back().is_some_and(|t| now.duration_since(*t) < window_of(k)));
        if self.hits.len() < MAX_KEYS {
            return;
        }
        let evict = (MAX_KEYS / EVICT_SHARE).max(1);
        let mut last: Vec<Instant> = self.hits.values().filter_map(|q| q.back().copied()).collect();
        if last.len() <= evict {
            return;
        }
        // point in time up to which (inclusive) entries are evicted
        let (_, cutoff, _) = last.select_nth_unstable(evict - 1);
        let cutoff = *cutoff;
        let mut removed = 0usize;
        self.hits.retain(|_, q| {
            if removed < evict && q.back().is_none_or(|t| *t <= cutoff) {
                removed += 1;
                false
            } else {
                true
            }
        });
    }

    fn add(&mut self, key: String, window: Duration, max: usize, now: Instant) {
        if self.hits.len() >= MAX_KEYS && !self.hits.contains_key(&key) {
            self.make_room(now);
        }
        let q = self.hits.entry(key).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
            q.pop_front();
        }
        q.push_back(now);
        while q.len() > max {
            q.pop_front();
        }
    }
}

fn counters() -> &'static Mutex<Counters> {
    static C: OnceLock<Mutex<Counters>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Counters::default()))
}

fn ip_key(ip: Option<IpAddr>) -> Option<String> {
    ip.map(|i| format!("ip:{i}"))
}

fn user_key(username: &str) -> String {
    format!("user:{}", username.to_lowercase())
}

/// Key of one client address and one (lower-cased) username.
fn pair_key(ip: Option<IpAddr>, username: &str) -> Option<String> {
    ip.map(|i| format!("pair:{i}|{}", username.to_lowercase()))
}

/// Has the limit been reached for this IP or this username?
pub fn is_blocked(ip: Option<IpAddr>, username: &str) -> bool {
    is_blocked_at(ip, username, Instant::now())
}

fn is_blocked_at(ip: Option<IpAddr>, username: &str, now: Instant) -> bool {
    let mut c = counters().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = ip_key(ip)
        && c.count(&k, IP_WINDOW, now) >= IP_MAX
    {
        return true;
    }
    c.count(&user_key(username), USER_WINDOW, now) >= USER_MAX
}

/// Count a failed attempt.
pub fn record_failure(ip: Option<IpAddr>, username: &str) {
    record_failure_at(ip, username, Instant::now());
}

fn record_failure_at(ip: Option<IpAddr>, username: &str, now: Instant) {
    let mut c = counters().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = ip_key(ip) {
        c.add(k, IP_WINDOW, IP_MAX, now);
    }
    if let Some(k) = pair_key(ip, username) {
        c.add(k, USER_WINDOW, USER_MAX, now);
    }
    c.add(user_key(username), USER_WINDOW, USER_MAX, now);
}

/// Woken whenever a running password check is decided (slot released or failure counted).
fn decided() -> &'static tokio::sync::Notify {
    static N: OnceLock<tokio::sync::Notify> = OnceLock::new();
    N.get_or_init(tokio::sync::Notify::new)
}

/// One running password check, reserved by [`begin`]. Call [`Attempt::failed`] for a wrong
/// password; dropping it otherwise (correct password, error, cancelled request) releases the slot
/// without counting.
#[must_use = "dropping the attempt releases the slot without counting a failure"]
pub struct Attempt {
    ip: Option<String>,
    user: String,
    /// Key of this address and name (`None` without a client address).
    pair: Option<String>,
    /// Reserved while the per-username limit was reached ([`Reserve::ReservedLocked`]).
    locked: bool,
    /// Shared store and its two keys (PR-239); `None` = process-local counting only.
    shared: Option<(std::sync::Arc<dyn SharedStore>, Option<String>, String)>,
}

impl Attempt {
    /// The password was wrong: count the failed attempt (same lock as the release of the slot).
    pub fn failed(self) {
        self.failed_at(Instant::now());
    }

    fn failed_at(self, now: Instant) {
        let mut c = counters().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = &self.ip {
            c.add(k.clone(), IP_WINDOW, IP_MAX, now);
        }
        if let Some(k) = &self.pair {
            c.add(k.clone(), USER_WINDOW, USER_MAX, now);
        }
        c.add(self.user.clone(), USER_WINDOW, USER_MAX, now);
        // `Drop` releases the slot and wakes the waiters after this lock is gone.
    }

    /// Was this check admitted while the per-username limit was reached?
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// The password was correct (DoS audit 2026-12). If the name was locked, its counter is
    /// cleared (here and in the shared store), so the owner is not locked out by others' guesses.
    /// Per-address counters stay. Without a lock this only releases the slot, like dropping it.
    pub async fn succeeded(mut self) {
        if !self.locked {
            return;
        }
        counters().lock().unwrap_or_else(|e| e.into_inner()).hits.remove(&self.user);
        if let Some((store, _, user_key)) = self.shared.take() {
            shared_clear(store.as_ref(), &user_key).await;
        }
    }
}

impl Attempt {
    /// [`Attempt::failed`] that also writes the failure to the shared store, if the attempt was
    /// started with one ([`begin_with`]). A store error is logged; the failure is then counted in
    /// this process only.
    pub async fn failed_recorded(mut self) {
        if let Some((store, ip_key, user_key)) = self.shared.take() {
            let now = unix_millis();
            if let Some(k) = &ip_key {
                shared_record(store.as_ref(), k, IP_WINDOW, IP_MAX, now).await;
            }
            shared_record(store.as_ref(), &user_key, USER_WINDOW, USER_MAX, now).await;
        }
        self.failed();
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        counters().lock().unwrap_or_else(|e| e.into_inner()).release(self.ip.as_deref(), &self.user, self.pair.as_deref());
        decided().notify_waiters();
    }
}

fn try_begin_at(ip: Option<IpAddr>, username: &str, now: Instant, user_locked_elsewhere: bool) -> Result<Option<Attempt>, ()> {
    let (pair, ip, user) = (pair_key(ip, username), ip_key(ip), user_key(username));
    let mut c = counters().lock().unwrap_or_else(|e| e.into_inner());
    let locked = match c.reserve(ip.as_deref(), &user, pair.as_deref(), now, user_locked_elsewhere) {
        Reserve::Reserved => false,
        Reserve::ReservedLocked => true,
        Reserve::Blocked => return Ok(None),
        Reserve::Busy => return Err(()),
    };
    Ok(Some(Attempt { ip, user, pair, locked, shared: None }))
}

/// Reserve a slot for one password check of `username` from `ip` (PR-021). `None` = the limit is
/// reached, reject without checking the password. Reading the counters and reserving happen under
/// one lock, and running checks count against the limit: with `n` failures counted, at most
/// `MAX - n` checks run at the same time for a key, so overlapping requests can never get more
/// than `MAX` wrong passwords checked within the window. A request that finds all remaining slots
/// in use waits until one of the running checks is decided (a correct password frees its slot, so
/// parallel requests of a legitimate client are not rejected, only queued).
///
/// DoS audit 2026-12: while the per-username limit is reached, an address with fewer than
/// [`LOCKED_PAIR_MAX`] failures of its own for the name still gets a slot
/// ([`Attempt::locked`]); `None` only for the per-IP limit or such an address.
pub async fn begin(ip: Option<IpAddr>, username: &str) -> Option<Attempt> {
    begin_inner(ip, username, false).await
}

async fn begin_inner(ip: Option<IpAddr>, username: &str, user_locked_elsewhere: bool) -> Option<Attempt> {
    loop {
        // Register for the wake-up before looking at the counters (no lost wake-up).
        let woken = decided().notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        match try_begin_at(ip, username, Instant::now(), user_locked_elsewhere) {
            Ok(outcome) => return outcome,
            Err(()) => woken.await,
        }
    }
}

// ------------------------------------------------------------------ shared counters (PR-239)

/// Future returned by a [`SharedStore`]; the error is a log text without secrets.
pub type StoreFuture<'a, T> = futures::future::BoxFuture<'a, Result<T, String>>;

/// A cache all server processes share, for the failure histories of the Basic throttle.
/// Implemented for [`pl_core::AppState`] (Django's `default` cache; the keys used here start with
/// `throttle_` and therefore live in the shared, eviction-free area even with the local backend).
pub trait SharedStore: Send + Sync + 'static {
    /// Values of `keys`, in the same order (`None` = no live entry).
    fn get_many<'a>(&'a self, keys: &'a [String]) -> StoreFuture<'a, Vec<Option<Vec<u8>>>>;
    /// Store `new` under `key` only if the current value is `expected` (`None` = no entry).
    fn compare_and_set<'a>(&'a self, key: &'a str, expected: Option<&'a [u8]>, new: &'a [u8], ttl_secs: u64) -> StoreFuture<'a, bool>;
}

impl SharedStore for pl_core::AppState {
    fn get_many<'a>(&'a self, keys: &'a [String]) -> StoreFuture<'a, Vec<Option<Vec<u8>>>> {
        Box::pin(async move {
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            let mut found: HashMap<String, Vec<u8>> =
                self.cache().get_many(&refs).await.map_err(|e| format!("{e:?}"))?.into_iter().collect();
            Ok(keys.iter().map(|k| found.remove(k)).collect())
        })
    }

    fn compare_and_set<'a>(&'a self, key: &'a str, expected: Option<&'a [u8]>, new: &'a [u8], ttl_secs: u64) -> StoreFuture<'a, bool> {
        Box::pin(async move { self.cache().compare_and_set(key, expected, new, Some(ttl_secs)).await.map_err(|e| format!("{e:?}")) })
    }
}

/// Shared key of a client address.
fn shared_ip_key(ip: Option<IpAddr>) -> Option<String> {
    ip.map(|i| format!("throttle_basic_ip_{i}"))
}

/// Shared key of a username (lower-cased like [`user_key`]; hashed, so any name gives a short key
/// and no account name is stored in the cache table).
fn shared_user_key(username: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(username.to_lowercase().as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("throttle_basic_user_{hex}")
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Stored history: failure times in unix milliseconds, comma separated. Unreadable parts are
/// ignored (an entry written by something else never blocks or unblocks an account by accident).
fn decode_history(raw: &[u8]) -> Vec<u64> {
    std::str::from_utf8(raw).map(|s| s.split(',').filter_map(|p| p.trim().parse::<u64>().ok()).collect()).unwrap_or_default()
}

fn encode_history(history: &[u64]) -> Vec<u8> {
    history.iter().map(u64::to_string).collect::<Vec<_>>().join(",").into_bytes()
}

/// Failures of `history` that are still inside `window` at `now_ms` (wall clock; entries from the
/// future, e.g. after a clock step, count until the window after them has passed).
fn live_failures(history: &[u64], now_ms: u64, window: Duration) -> Vec<u64> {
    let window_ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
    history.iter().copied().filter(|t| now_ms.saturating_sub(*t) < window_ms).collect()
}

/// Has the shared history reached the limit for this IP, and for this username? `(ip, user)`.
/// A store error is logged and answered with `(false, false)`: the process-local counters still
/// apply.
async fn shared_limits(store: &dyn SharedStore, ip_key: Option<&str>, user_key: &str, now_ms: u64) -> (bool, bool) {
    let keys: Vec<String> = ip_key.into_iter().chain([user_key]).map(str::to_string).collect();
    let values = match store.get_many(&keys).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(target: "paperless.auth", error = %e, "basic throttle: shared counters not readable, counting in this process only");
            return (false, false);
        }
    };
    let (mut ip_hit, mut user_hit) = (false, false);
    for (k, v) in keys.iter().zip(values) {
        let is_ip = ip_key == Some(k.as_str());
        let (window, max) = if is_ip { (IP_WINDOW, IP_MAX) } else { (USER_WINDOW, USER_MAX) };
        if v.is_some_and(|raw| live_failures(&decode_history(&raw), now_ms, window).len() >= max) {
            if is_ip {
                ip_hit = true;
            } else {
                user_hit = true;
            }
        }
    }
    (ip_hit, user_hit)
}

/// Either shared limit reached (tests).
#[cfg(test)]
async fn shared_blocked(store: &dyn SharedStore, ip_key: Option<&str>, user_key: &str, now_ms: u64) -> bool {
    let (a, b) = shared_limits(store, ip_key, user_key, now_ms).await;
    a || b
}

/// Empty the shared history of `key` (correct password on a locked name). Best effort: a store
/// error or lost race is logged; the entry then expires with its window.
async fn shared_clear(store: &dyn SharedStore, key: &str) {
    let keys = [key.to_string()];
    for _ in 0..SHARED_WRITE_TRIES {
        let raw = match store.get_many(&keys).await {
            Ok(mut v) => v.pop().flatten(),
            Err(e) => {
                tracing::warn!(target: "paperless.auth", error = %e, "basic throttle: shared counter not readable, not cleared");
                return;
            }
        };
        let Some(raw) = raw else { return };
        match store.compare_and_set(key, Some(&raw), b"", 1).await {
            Ok(true) => return,
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!(target: "paperless.auth", error = %e, "basic throttle: shared counter not writable, not cleared");
                return;
            }
        }
    }
}

/// How often a contended history write is repeated before giving up (then only this process counts it).
const SHARED_WRITE_TRIES: usize = 8;

/// Append one failure to the shared history under `key` (atomic compare-and-set against the value
/// read, so parallel writers of several processes never lose each other's entries).
async fn shared_record(store: &dyn SharedStore, key: &str, window: Duration, max: usize, now_ms: u64) {
    let keys = [key.to_string()];
    for _ in 0..SHARED_WRITE_TRIES {
        let raw = match store.get_many(&keys).await {
            Ok(mut v) => v.pop().flatten(),
            Err(e) => {
                tracing::warn!(target: "paperless.auth", error = %e, "basic throttle: shared counters not readable, failure counted in this process only");
                return;
            }
        };
        let mut history = raw.as_deref().map(|r| live_failures(&decode_history(r), now_ms, window)).unwrap_or_default();
        history.push(now_ms);
        if history.len() > max {
            history.drain(..history.len() - max);
        }
        match store.compare_and_set(key, raw.as_deref(), &encode_history(&history), window.as_secs().max(1)).await {
            Ok(true) => return,
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!(target: "paperless.auth", error = %e, "basic throttle: shared counters not writable, failure counted in this process only");
                return;
            }
        }
    }
    tracing::warn!(target: "paperless.auth", "basic throttle: shared counter stayed contended, failure counted in this process only");
}

/// [`begin`] with an optional shared store (PR-239). With a store, the request is rejected when
/// the shared per-IP failure history has reached its limit, whichever process counted the
/// failures; a reached shared username limit puts the request into the locked mode of [`begin`]
/// (DoS audit 2026-12). The returned attempt writes its own failure there through
/// [`Attempt::failed_recorded`], and a correct password on a locked name clears the shared
/// username history ([`Attempt::succeeded`]).
///
/// Only failures are shared, not running checks: password checks already running in *other*
/// processes at the moment a limit is reached are not seen, so across `p` processes one burst can
/// check up to `p × MAX` wrong passwords once; from then on every process rejects for the window.
/// The correct-password path costs one read of the shared cache and no write.
pub async fn begin_with(store: Option<&std::sync::Arc<dyn SharedStore>>, ip: Option<IpAddr>, username: &str) -> Option<Attempt> {
    let Some(store) = store else {
        return begin(ip, username).await;
    };
    let (ip_key, user_key) = (shared_ip_key(ip), shared_user_key(username));
    let (ip_hit, user_hit) = shared_limits(store.as_ref(), ip_key.as_deref(), &user_key, unix_millis()).await;
    if ip_hit {
        return None;
    }
    let mut attempt = begin_inner(ip, username, user_hit).await?;
    attempt.shared = Some((store.clone(), ip_key, user_key));
    Some(attempt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        s.parse().ok()
    }

    /// PR-021: running checks count against the limit; a correct password frees the slot, a wrong
    /// one turns it into a counted failure. Never more than `USER_MAX` wrong passwords are checked.
    #[test]
    fn overlapping_attempts_respect_the_limit() {
        let now = Instant::now();
        let u = "throttle-overlap-user";
        let mut running: Vec<Attempt> = Vec::new();
        for i in 0..USER_MAX {
            running.push(try_begin_at(ip(&format!("198.51.100.{i}")), u, now, false).expect("free slot").expect("not blocked"));
        }
        assert!(try_begin_at(ip("198.51.100.99"), u, now, false).is_err(), "all slots in use: wait, do not check");
        assert!(!is_blocked_at(ip("198.51.100.99"), u, now), "nothing counted yet");
        // one succeeds -> its slot is free again
        drop(running.pop());
        let again = try_begin_at(ip("198.51.100.99"), u, now, false).expect("slot freed").expect("not blocked");
        running.push(again);
        // all of them fail -> exactly USER_MAX failures, account blocked
        for a in running.drain(..) {
            a.failed_at(now);
        }
        assert!(is_blocked_at(ip("198.51.100.99"), u, now));
        // DoS audit 2026-12: the name is locked, but .99 has only one failure of its own: one more
        // (locked) check; after its second failure it is rejected without waiting
        let locked = try_begin_at(ip("198.51.100.99"), u, now, false).expect("no wait").expect("locked check admitted");
        assert!(locked.locked());
        locked.failed_at(now);
        assert!(matches!(try_begin_at(ip("198.51.100.99"), u, now, false), Ok(None)), "own failures: reject without waiting");
        assert!(matches!(try_begin_at(None, u, now, false), Ok(None)), "no client address: locked as before");
        let c = counters().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(c.running(&user_key(u)), 0, "no slot leaked");
    }

    /// PR-021: the same for the per-IP limit, and a waiting request is woken by a decision.
    #[tokio::test]
    async fn waiting_request_is_woken() {
        let addr = ip("203.0.113.77");
        let mut running = Vec::new();
        for i in 0..IP_MAX {
            running.push(begin(addr, &format!("throttle-wait-{i}")).await.expect("slot"));
        }
        let waiter = tokio::spawn(async move { begin(addr, "throttle-wait-late").await.is_some() });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "no free slot for this IP");
        drop(running.pop()); // correct password
        assert!(tokio::time::timeout(Duration::from_secs(5), waiter).await.expect("woken").expect("join"), "got the freed slot");
        for a in running {
            a.failed();
        }
    }

    /// In-memory [`SharedStore`]; `conflicts` makes the next writes lose the compare-and-set.
    #[derive(Default)]
    struct MemStore {
        map: Mutex<HashMap<String, Vec<u8>>>,
        conflicts: std::sync::atomic::AtomicUsize,
        fail: std::sync::atomic::AtomicBool,
    }

    impl SharedStore for MemStore {
        fn get_many<'a>(&'a self, keys: &'a [String]) -> StoreFuture<'a, Vec<Option<Vec<u8>>>> {
            Box::pin(async move {
                if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err("store down".to_string());
                }
                let m = self.map.lock().unwrap_or_else(|e| e.into_inner());
                Ok(keys.iter().map(|k| m.get(k).cloned()).collect())
            })
        }

        fn compare_and_set<'a>(&'a self, key: &'a str, expected: Option<&'a [u8]>, new: &'a [u8], _ttl: u64) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                use std::sync::atomic::Ordering::Relaxed;
                let left = self.conflicts.load(Relaxed);
                if left > 0 {
                    self.conflicts.store(left - 1, Relaxed);
                    return Ok(false);
                }
                let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
                if m.get(key).map(Vec::as_slice) != expected {
                    return Ok(false);
                }
                m.insert(key.to_string(), new.to_vec());
                Ok(true)
            })
        }
    }

    /// PR-239: failures counted by another process (or before a restart) block here as well.
    /// The other process is simulated by writing to the store without touching the local counters.
    #[tokio::test]
    async fn shared_failures_block_across_processes() {
        let mem = std::sync::Arc::new(MemStore::default());
        let store: std::sync::Arc<dyn SharedStore> = mem.clone();
        let (addr, name) = (ip("198.51.100.201"), "Shared-Throttle-User");
        let key = shared_user_key(name);
        assert_eq!(key, shared_user_key("shared-throttle-user"), "name is case-insensitive");
        assert!(!key.contains("shared"), "no account name in the cache key");

        for _ in 0..USER_MAX - 1 {
            shared_record(mem.as_ref(), &key, USER_WINDOW, USER_MAX, unix_millis()).await;
        }
        // one failure left: this process may check one password and counts its failure in the store
        let attempt = begin_with(Some(&store), addr, name).await.expect("below the limit");
        assert!(!attempt.locked());
        attempt.failed_recorded().await;
        assert!(!is_blocked(addr, name), "the local counter alone saw only one failure");
        // limit reached by both processes together. DoS audit 2026-12: the name is not locked for
        // everybody: this address (one failure of its own) gets one more, locked, check
        let attempt = begin_with(Some(&store), addr, name).await.expect("locked check admitted");
        assert!(attempt.locked());
        attempt.failed_recorded().await;
        assert!(begin_with(Some(&store), addr, name).await.is_none(), "two failures of its own: rejected");
        // another address (any case of the name) still gets a check; a correct password clears the name
        let owner = begin_with(Some(&store), ip("198.51.100.202"), "shared-throttle-USER").await.expect("owner may try");
        assert!(owner.locked());
        owner.succeeded().await;
        let after = begin_with(Some(&store), ip("198.51.100.204"), name).await.expect("name cleared");
        assert!(!after.locked(), "shared and local username counters cleared");
        drop(after);
        assert!(begin_with(Some(&store), addr, name).await.is_some(), "own pair failures alone do not lock an unlocked name");
        // a correct password on an unlocked name writes nothing
        let before = mem.map.lock().unwrap_or_else(|e| e.into_inner()).clone();
        drop(begin_with(Some(&store), ip("198.51.100.203"), "shared-throttle-other").await.expect("free"));
        assert_eq!(*mem.map.lock().unwrap_or_else(|e| e.into_inner()), before);
    }

    /// PR-239: the per-IP limit is shared too, and the window ends by wall clock.
    #[tokio::test]
    async fn shared_ip_limit_and_window() {
        let mem = MemStore::default();
        let addr = ip("198.51.100.210");
        let ip_key = shared_ip_key(addr).expect("ip");
        let user = shared_user_key("shared-ip-user");
        let t0 = 1_800_000_000_000u64;
        for _ in 0..IP_MAX {
            shared_record(&mem, &ip_key, IP_WINDOW, IP_MAX, t0).await;
        }
        assert!(shared_blocked(&mem, Some(&ip_key), &user, t0 + 59_999).await);
        assert!(!shared_blocked(&mem, Some(&ip_key), &user, t0 + 60_000).await, "window over");
        assert!(!shared_blocked(&mem, None, &user, t0).await, "other client, same name");
        // the history never grows beyond the limit
        for _ in 0..5 {
            shared_record(&mem, &ip_key, IP_WINDOW, IP_MAX, t0 + 1).await;
        }
        let raw = mem.map.lock().unwrap_or_else(|e| e.into_inner()).get(&ip_key).cloned().expect("stored");
        assert_eq!(decode_history(&raw).len(), IP_MAX);
    }

    /// PR-239: a lost compare-and-set is repeated; a broken store never blocks or panics.
    #[tokio::test]
    async fn shared_store_conflicts_and_errors() {
        use std::sync::atomic::Ordering::Relaxed;
        let mem = MemStore::default();
        let key = shared_user_key("shared-conflict-user");
        mem.conflicts.store(3, Relaxed);
        shared_record(&mem, &key, USER_WINDOW, USER_MAX, 1_000).await;
        let raw = mem.map.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned().expect("written after retries");
        assert_eq!(decode_history(&raw), vec![1_000]);
        mem.fail.store(true, Relaxed);
        shared_record(&mem, &key, USER_WINDOW, USER_MAX, 2_000).await;
        assert!(!shared_blocked(&mem, None, &key, 2_000).await, "unreadable store: local counters decide");
        assert_eq!(decode_history(b"12, x,,34"), vec![12, 34]);
        assert!(decode_history(&[0xff, 0xfe]).is_empty());
        assert_eq!(live_failures(&[10, 20, 400_000], 300_015, USER_WINDOW), vec![20, 400_000]);
    }

    #[test]
    fn user_limit_after_five_failures() {
        let now = Instant::now();
        let u = "Throttle-User-A";
        for _ in 0..USER_MAX {
            assert!(!is_blocked_at(ip("192.0.2.10"), u, now));
            record_failure_at(ip("192.0.2.10"), u, now);
        }
        assert!(is_blocked_at(ip("198.51.100.7"), "throttle-user-a", now), "name is case-insensitive, any IP");
        assert!(!is_blocked_at(ip("198.51.100.7"), "throttle-user-other", now));
        assert!(!is_blocked_at(ip("198.51.100.7"), u, now + USER_WINDOW), "window expires");
    }

    #[test]
    fn ip_limit_after_ten_failures() {
        let now = Instant::now();
        for i in 0..IP_MAX {
            record_failure_at(ip("203.0.113.5"), &format!("throttle-ip-{i}"), now);
        }
        assert!(is_blocked_at(ip("203.0.113.5"), "throttle-ip-fresh", now));
        assert!(!is_blocked_at(ip("203.0.113.6"), "throttle-ip-fresh", now));
        assert!(!is_blocked_at(ip("203.0.113.5"), "throttle-ip-fresh", now + IP_WINDOW));
    }

    /// Security review 2026-11-19 F7: a flood of new keys must not reset the lock of an account
    /// currently under attack (previously: everything deleted at 50,000 keys).
    #[test]
    fn key_flood_keeps_recent_lock() {
        let mut c = Counters::default();
        let t0 = Instant::now();
        for i in 0..(MAX_KEYS - 1) {
            c.add(format!("user:old{i}"), USER_WINDOW, USER_MAX, t0);
        }
        let t1 = t0 + Duration::from_secs(1);
        for _ in 0..USER_MAX {
            c.add("user:victim".into(), USER_WINDOW, USER_MAX, t1);
        }
        let t2 = t0 + Duration::from_secs(2);
        for i in 0..1000 {
            c.add(format!("user:flood{i}"), USER_WINDOW, USER_MAX, t2);
        }
        assert!(c.hits.len() <= MAX_KEYS);
        assert_eq!(c.count("user:victim", USER_WINDOW, t2), USER_MAX, "lock of the attacked account survives");
        assert!(c.count("user:flood999", USER_WINDOW, t2) == 1);
    }

    /// Expired IP entries (60 s) are removed before fresh entries are evicted.
    #[test]
    fn expired_ip_keys_go_first() {
        let mut c = Counters::default();
        let t0 = Instant::now();
        for i in 0..(MAX_KEYS - 1) {
            c.add(format!("ip:10.0.{}.{}", i / 256, i % 256), IP_WINDOW, IP_MAX, t0);
        }
        let t1 = t0 + Duration::from_secs(5);
        c.add("user:recent".into(), USER_WINDOW, USER_MAX, t1);
        let t2 = t0 + IP_WINDOW + Duration::from_secs(1);
        c.add("user:new".into(), USER_WINDOW, USER_MAX, t2);
        assert_eq!(c.hits.len(), 2, "only the expired ip keys were dropped");
        assert_eq!(c.count("user:recent", USER_WINDOW, t2), 1);
    }

    #[test]
    fn bounded_memory() {
        let mut c = Counters::default();
        let now = Instant::now();
        for i in 0..(MAX_KEYS + 10) {
            c.add(format!("user:k{i}"), USER_WINDOW, USER_MAX, now);
        }
        assert!(c.hits.len() <= MAX_KEYS);
        c.add("user:x".into(), USER_WINDOW, USER_MAX, now);
        for _ in 0..20 {
            c.add("user:x".into(), USER_WINDOW, USER_MAX, now);
        }
        assert!(c.hits.get("user:x").is_some_and(|q| q.len() <= USER_MAX));
    }
}
