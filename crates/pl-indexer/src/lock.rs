// upstream: src/documents/search/_backend.py@v3.4.2 (WriteBatch.__enter__: filelock.FileLock
//           on INDEX_DIR/.tantivy.lock, _LOCK_* constants, retry with jittered backoff),
//           filelock 4.2.6 (UnixFileLock: fcntl.flock(LOCK_EX|LOCK_NB), lock file kept;
//           WindowsFileLock: LockFileEx(EXCLUSIVE|FAIL_IMMEDIATELY) on byte 0, poll 0.05 s)
//
// Cross-process "single writer" lock shared with the Python worker. Rust uses
// `std::fs::File::try_lock` which maps to the same OS primitive: `flock(LOCK_EX|LOCK_NB)`
// on Unix and `LockFileEx(EXCLUSIVE|FAIL_IMMEDIATELY)` over the whole file on Windows
// (overlaps filelock's byte 0 -> mutual exclusion both ways). On top of this, tantivy's own
// `.tantivy-writer.lock` (taken by `Index::writer`) is held for the batch, as in tantivy-py.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{IndexerError, Result};

pub const LOCK_FILE: &str = ".tantivy.lock";
/// `_LOCK_TIMEOUT_SECONDS` (single add_or_update/remove).
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// `batch_update(lock_timeout=30.0)` default.
pub const BATCH_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// `_LOCK_RETRY_ATTEMPTS`.
pub const LOCK_RETRY_ATTEMPTS: u32 = 4;
const LOCK_BACKOFF_BASE: f64 = 1.0;
const LOCK_BACKOFF_CAP: f64 = 10.0;
/// filelock default `poll_interval`.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Held `.tantivy.lock`; released on drop.
#[derive(Debug)]
pub struct IndexFileLock {
    file: Option<File>,
    path: PathBuf,
}

/// Result of one lock attempt.
enum Attempt {
    Locked(IndexFileLock),
    /// another writer holds the lock
    Busy,
    /// the lock file could not be opened: permission denied
    Denied(std::io::Error),
}

/// Is "permission denied" on opening the lock file an access error (PR-431) rather than contention?
/// Unix: always (a held `flock` never denies the open). Windows: a name pending deletion after
/// another writer released the lock, or a scanner holding the file, also answers "access denied"
/// for a moment; there it is an access error only if every attempt of a whole timeout was denied
/// and the lock was never seen as merely held.
fn denied_is_access_error(windows: bool, saw_busy: bool, timed_out: bool) -> bool {
    if windows { timed_out && !saw_busy } else { true }
}

impl IndexFileLock {
    fn attempt(index_dir: &Path) -> Result<Attempt> {
        let path = index_dir.join(LOCK_FILE);
        let file = match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(Attempt::Denied(e)),
            Err(e) => return Err(e.into()),
        };
        match file.try_lock() {
            Ok(()) => Ok(Attempt::Locked(Self { file: Some(file), path })),
            Err(TryLockError::WouldBlock) => Ok(Attempt::Busy),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    fn access_error(index_dir: &Path, source: std::io::Error) -> IndexerError {
        IndexerError::LockAccess { path: index_dir.join(LOCK_FILE).display().to_string(), source }
    }

    /// One non-blocking attempt. `Ok(None)` = held elsewhere (or, on Windows, transient open
    /// contention, e.g. a name pending deletion after a Python release). Missing Unix file
    /// permissions are an error ([`IndexerError::LockAccess`]), not a held lock (PR-431).
    pub fn try_acquire(index_dir: &Path) -> Result<Option<Self>> {
        match Self::attempt(index_dir)? {
            Attempt::Locked(lock) => Ok(Some(lock)),
            Attempt::Busy => Ok(None),
            Attempt::Denied(e) if denied_is_access_error(cfg!(windows), false, false) => Err(Self::access_error(index_dir, e)),
            Attempt::Denied(_) => Ok(None),
        }
    }

    /// `FileLock.acquire(timeout)`: poll until acquired or the timeout passes. A lock file that
    /// cannot be opened for lack of permissions ends in [`IndexerError::LockAccess`] instead of
    /// looking like a writer that never lets go (PR-431; see [`denied_is_access_error`]).
    pub async fn acquire(index_dir: &Path, timeout: Duration) -> Result<Option<Self>> {
        let start = Instant::now();
        let mut saw_busy = false;
        loop {
            let denied = match Self::attempt(index_dir)? {
                Attempt::Locked(lock) => return Ok(Some(lock)),
                Attempt::Busy => {
                    saw_busy = true;
                    None
                }
                Attempt::Denied(e) => Some(e),
            };
            let timed_out = start.elapsed() >= timeout;
            if let Some(e) = denied
                && denied_is_access_error(cfg!(windows), saw_busy, timed_out)
            {
                return Err(Self::access_error(index_dir, e));
            }
            if timed_out {
                return Ok(None);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// `WriteBatch.__enter__` lock loop: 4 attempts of `timeout` each with
    /// `uniform(0, min(10, 1 * 2**attempt))` seconds of sleep in between, then
    /// `SearchIndexLockError`.
    pub async fn acquire_with_retries(index_dir: &Path, timeout: Duration) -> Result<Self> {
        for attempt in 0..LOCK_RETRY_ATTEMPTS {
            if let Some(lock) = Self::acquire(index_dir, timeout).await? {
                return Ok(lock);
            }
            if attempt == LOCK_RETRY_ATTEMPTS - 1 {
                break;
            }
            let upper = LOCK_BACKOFF_CAP.min(LOCK_BACKOFF_BASE * 2f64.powi(attempt as i32));
            let sleep_s = rand::random::<f64>() * upper;
            tracing::debug!("Index lock contention; retrying in {sleep_s:.2}s (attempt {}/{})", attempt + 1, LOCK_RETRY_ATTEMPTS);
            tokio::time::sleep(Duration::from_secs_f64(sleep_s)).await;
        }
        Err(IndexerError::LockExhausted { attempts: LOCK_RETRY_ATTEMPTS, timeout_secs: timeout.as_secs_f64() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IndexFileLock {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            // Closing the handle releases the lock as well; unlock explicitly first.
            let _ = f.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-431: missing file permissions must surface as an access error; real contention and the
    /// short Windows "access denied" after a release keep being retried.
    #[test]
    fn permission_denied_is_contention_only_briefly_on_windows() {
        // Unix: at once, whatever else was seen
        assert!(denied_is_access_error(false, false, false));
        assert!(denied_is_access_error(false, true, false));
        // Windows: retried while the timeout runs ...
        assert!(!denied_is_access_error(true, false, false));
        // ... and still contention if the lock was seen held in between
        assert!(!denied_is_access_error(true, true, true));
        // ... but an error once a whole timeout brought nothing but "access denied"
        assert!(denied_is_access_error(true, false, true));
    }

    /// PR-431 (Unix): a lock file the service account may not open.
    #[cfg(unix)]
    #[tokio::test]
    async fn unreadable_lock_file_is_an_access_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE), b"").unwrap();
        std::fs::set_permissions(dir.path().join(LOCK_FILE), std::fs::Permissions::from_mode(0o000)).unwrap();
        // root ignores file modes: nothing to test then
        if OpenOptions::new().read(true).write(true).open(dir.path().join(LOCK_FILE)).is_ok() {
            return;
        }
        assert!(matches!(IndexFileLock::try_acquire(dir.path()), Err(IndexerError::LockAccess { .. })));
        let r = IndexFileLock::acquire_with_retries(dir.path(), Duration::from_millis(50)).await;
        assert!(matches!(r, Err(IndexerError::LockAccess { .. })), "not LockExhausted: {r:?}");
    }

    #[tokio::test]
    async fn exclusive_within_process() {
        let dir = tempfile::tempdir().unwrap();
        let a = IndexFileLock::try_acquire(dir.path()).unwrap();
        assert!(a.is_some());
        // a second handle on the same file must not get the lock
        assert!(IndexFileLock::try_acquire(dir.path()).unwrap().is_none());
        assert!(IndexFileLock::acquire(dir.path(), Duration::from_millis(120)).await.unwrap().is_none());
        drop(a);
        assert!(IndexFileLock::try_acquire(dir.path()).unwrap().is_some());
        assert!(dir.path().join(LOCK_FILE).exists());
    }
}
