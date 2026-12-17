//! Free-disk check before new files are accepted (PaperRust, audit 2026-12 D).
//!
//! upstream has none: a full disk shows up as a failed write in the middle of ingestion. Setting
//! `PAPERRUST_MIN_FREE_BYTES` (default 1 GiB, `0` = off): the upload refuses a request (507) and
//! the consume task stops before it starts (retried) while a watched volume has less free space.
//! One `statvfs`/`GetDiskFreeSpaceExW` per volume and request or task, never per page or row.

use std::path::{Path, PathBuf};

/// Setting name.
pub const SETTING: &str = "PAPERRUST_MIN_FREE_BYTES";
/// Default of [`SETTING`]: 1 GiB.
pub const DEFAULT_MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;

/// Value of [`SETTING`]; missing, empty or invalid → default. `0` = check off.
pub fn parse_min_free(value: Option<&str>) -> u64 {
    value.map(str::trim).filter(|s| !s.is_empty()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(DEFAULT_MIN_FREE_BYTES)
}

/// [`SETTING`] from the environment (read live).
pub fn min_free_bytes() -> u64 {
    parse_min_free(pl_core::config::var(SETTING).as_deref())
}

/// A volume below the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowSpace {
    /// The checked directory (for the log only, never for API answers).
    pub path: PathBuf,
    pub available: u64,
    pub required: u64,
}

impl LowSpace {
    /// Text without the path (for API answers and task results).
    pub fn public_message(&self) -> String {
        format!(
            "Not enough free disk space on the server: {} bytes free, at least {} bytes required (PAPERRUST_MIN_FREE_BYTES). Try again later.",
            self.available, self.required
        )
    }
}

/// Free bytes for unprivileged writers of the volume holding `path` (or its nearest existing
/// parent). `None` = unknown (the check then lets the work through).
fn available(path: &Path) -> Option<u64> {
    let mut p = path;
    loop {
        if p.exists() {
            return pl_system::sysinfo::storage(p).ok().map(|(_, free)| free);
        }
        p = p.parent()?;
    }
}

/// Pure decision for tests: the first `(path, free)` below `required`.
pub fn first_low<'a>(free: impl IntoIterator<Item = (&'a Path, Option<u64>)>, required: u64) -> Option<LowSpace> {
    if required == 0 {
        return None;
    }
    free.into_iter().find_map(|(p, f)| match f {
        Some(a) if a < required => Some(LowSpace { path: p.to_path_buf(), available: a, required }),
        _ => None,
    })
}

/// Checks every directory in `dirs` against `required` (blocking: call it from
/// `spawn_blocking` on async paths). `Ok` when the check is off or the space is unknown.
pub fn check(dirs: &[&Path], required: u64) -> Result<(), LowSpace> {
    if required == 0 {
        return Ok(());
    }
    match first_low(dirs.iter().map(|d| (*d, available(d))), required) {
        Some(low) => Err(low),
        None => Ok(()),
    }
}

/// [`check`] off the async threads.
pub async fn check_async(dirs: Vec<PathBuf>, required: u64) -> Result<(), LowSpace> {
    if required == 0 {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        check(&refs, required)
    })
    .await
    .unwrap_or(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_values() {
        assert_eq!(parse_min_free(None), DEFAULT_MIN_FREE_BYTES);
        assert_eq!(parse_min_free(Some("")), DEFAULT_MIN_FREE_BYTES);
        assert_eq!(parse_min_free(Some("x")), DEFAULT_MIN_FREE_BYTES);
        assert_eq!(parse_min_free(Some(" 0 ")), 0);
        assert_eq!(parse_min_free(Some("5000")), 5000);
    }

    #[test]
    fn decision() {
        let (a, b) = (Path::new("/scratch"), Path::new("/media"));
        assert_eq!(first_low([(a, Some(10)), (b, Some(100))], 50).map(|l| l.path), Some(PathBuf::from("/scratch")));
        assert_eq!(first_low([(a, Some(60)), (b, Some(40))], 50).map(|l| l.available), Some(40));
        assert_eq!(first_low([(a, None), (b, Some(50))], 50), None);
        assert_eq!(first_low([(a, Some(0))], 0), None);
        let low = LowSpace { path: PathBuf::from("/secret/path"), available: 1, required: 2 };
        assert!(!low.public_message().contains("/secret"));
    }

    #[test]
    fn real_volume_is_measured() {
        let d = tempfile::tempdir().unwrap();
        assert!(check(&[d.path()], 1).is_ok());
        assert!(check(&[&d.path().join("not/yet/there")], 1).is_ok());
        assert!(check(&[d.path()], u64::MAX).is_err());
        assert!(check(&[d.path()], 0).is_ok());
    }
}
