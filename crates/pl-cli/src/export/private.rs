//! Intermediate data of export and import that only the running account may read (PR-425).
//!
//! `SCRATCH_DIR` defaults to a folder below the system's temporary directory, which other local
//! accounts can list and – with the usual umask 022 – read. The unpacked ZIP of an import and the
//! spool files of a ZIP export hold originals, document text and (without a passphrase) access
//! data, so they are created with owner-only permissions from the start: Unix `0700`/`0600`,
//! independent of the umask. Windows: no own ACL, the entry inherits the permissions of
//! `SCRATCH_DIR` (like `tempfile.mkdtemp`; same rule as `pl-server` `upload::create_private_dir`).

use std::fs::File;
use std::path::Path;

/// New directory for the own account only. Fails if it already exists.
pub fn create_dir(p: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(p)
    }
    #[cfg(not(unix))]
    {
        std::fs::DirBuilder::new().create(p)
    }
}

/// New file for the own account only, opened for writing. Fails if the name already exists
/// (also if it is a link – nothing is written through a prepared path).
pub fn create_file(p: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    o.open(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_entries_are_new_and_owner_only() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("import-x");
        create_dir(&dir).unwrap();
        assert!(create_dir(&dir).is_err(), "an existing directory is never reused");
        let f = dir.join("spool.json");
        drop(create_file(&f).unwrap());
        assert!(create_file(&f).is_err(), "an existing file is never reused");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
