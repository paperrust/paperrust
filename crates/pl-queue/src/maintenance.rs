// upstream: src/documents/tasks.py@v3.4.2 (cleanup_expired_share_link_bundles),
//           src/documents/models.py@v3.4.2 (ShareLinkBundle.absolute_file_path, remove_file, delete)
//
//! Maintenance tasks without a dedicated domain crate (gap A1).

use std::path::{Component, Path, PathBuf};

use sqlx::PgPool;

/// Task name (beat entry `SHARE_LINK_BUNDLE_CLEANUP_CRON`, see [`crate::beat`]).
pub const CLEANUP_EXPIRED_SHARE_LINK_BUNDLES: &str = "documents.tasks.cleanup_expired_share_link_bundles";

/// `ShareLinkBundle.absolute_file_path`: only relative paths inside
/// `SHARE_LINK_BUNDLE_DIR` (after resolving symlinks), otherwise `None`.
pub fn bundle_file(bundle_dir: &Path, file_path: &str) -> Option<PathBuf> {
    if file_path.is_empty() {
        return None;
    }
    let rel = PathBuf::from(file_path);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)) {
        return None;
    }
    let dir = bundle_dir.canonicalize().ok()?;
    let abs = dir.join(&rel).canonicalize().ok()?;
    abs.starts_with(&dir).then_some(abs)
}

/// Like [`bundle_file`], but tells "certainly not there / not ours" (`Ok(None)`) apart from
/// "could not find out" (`Err`). Audit PR-411: a bundle directory that cannot be resolved
/// (network share down, volume not mounted, no permission) or a file whose existence cannot be
/// determined must not count as "file gone".
fn locate_bundle_file(bundle_dir: &Path, file_path: &str) -> std::io::Result<Option<PathBuf>> {
    use std::io::ErrorKind::NotFound;
    if file_path.is_empty() {
        return Ok(None);
    }
    let rel = PathBuf::from(file_path);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)) {
        return Ok(None);
    }
    // The directory itself must be reachable: a missing directory is what an unmounted volume
    // looks like, so it is an error here, not "nothing to delete".
    let dir = bundle_dir.canonicalize()?;
    let abs = match dir.join(&rel).canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(abs.starts_with(&dir).then_some(abs))
}

/// `remove_file()`. PaperRust (Known difference): upstream ignores deletion errors
/// (`except OSError: pass`); here `Ok(())` means the file is gone (deleted, absent in a reachable
/// bundle directory, or a path outside the bundle directory that must not be touched), `Err` that
/// it is still there or that this could not be determined.
fn remove_file(bundle_dir: &Path, file_path: &str) -> std::io::Result<()> {
    match locate_bundle_file(bundle_dir, file_path)? {
        Some(p) => match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        None => Ok(()),
    }
}

/// `cleanup_expired_share_link_bundles()`: delete every bundle with `expiration < now` (file,
/// M2M rows, bundle); errors per bundle only as a warning. The row is deleted only after the ZIP is
/// gone; a bundle whose file cannot be deleted stays for the next run (otherwise the ZIP with
/// document contents would stay on disk without any reference). Returns: number of bundles really
/// deleted (upstream counts all expired ones, also failed ones).
///
/// Audit PR-412: per bundle one transaction that first locks the bundle row (`FOR UPDATE`) and
/// reads `file_path`/expiry **under that lock**, then removes the file, then deletes the row. A
/// build task (`build_share_link_bundle`) writes its result with an `UPDATE` of the same row, so
/// it is ordered with the cleanup: it either committed before (then its ZIP is the `file_path`
/// removed here) or its `UPDATE` waits and then hits no row (the builder must then remove the ZIP
/// it just installed – that check lives in the build task).
pub async fn cleanup_expired_share_link_bundles(pool: &PgPool, bundle_dir: &Path) -> Result<usize, sqlx::Error> {
    let expired: Vec<i64> = sqlx::query_scalar(
        "SELECT id::int8 FROM documents_sharelinkbundle \
         WHERE expiration IS NOT NULL AND expiration < now() ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    let found = expired.len();
    let mut count = 0usize;
    for id in expired {
        let r: Result<bool, sqlx::Error> = async {
            let mut tx = pool.begin().await?;
            let row: Option<(Option<String>,)> = sqlx::query_as(
                "SELECT file_path FROM documents_sharelinkbundle \
                 WHERE id = $1::int8 AND expiration IS NOT NULL AND expiration < now() FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            // Gone or no longer expired (changed since the list was read): nothing to do.
            let Some((file_path,)) = row else { return Ok(false) };
            if let Err(e) = remove_file(bundle_dir, file_path.as_deref().unwrap_or("")) {
                tracing::warn!(target: "paperless.tasks", "Failed to delete the file of expired share link bundle {id}, keeping it for the next run: {e}");
                return Ok(false);
            }
            sqlx::query("DELETE FROM documents_sharelinkbundle_documents WHERE sharelinkbundle_id = $1::int8")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM documents_sharelinkbundle WHERE id = $1::int8").bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(true)
        }
        .await;
        match r {
            Ok(true) => count += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(target: "paperless.tasks", "Failed to delete expired share link bundle {id}: {e}"),
        }
    }
    if found > 0 {
        tracing::info!(target: "paperless.tasks", "Deleted {count} of {found} expired share link bundle(s)");
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_file_stays_inside_dir() {
        let dir = std::env::temp_dir().join(format!("pl-queue-bundle-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("x.zip");
        let _ = std::fs::write(&f, b"z");
        assert!(bundle_file(&dir, "x.zip").is_some());
        assert!(bundle_file(&dir, "").is_none());
        assert!(bundle_file(&dir, "../x.zip").is_none());
        assert!(bundle_file(&dir, "/etc/passwd").is_none());
        remove_file(&dir, "x.zip").unwrap();
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression: a ZIP that cannot be deleted is reported (so its row is kept); absent files
    /// and paths outside the directory count as gone.
    #[test]
    fn remove_file_reports_failure() {
        let dir = std::env::temp_dir().join(format!("pl-queue-bundle-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(remove_file(&dir, "missing.zip").is_ok());
        assert!(remove_file(&dir, "../outside.zip").is_ok());
        // a non-empty directory under the bundle name cannot be removed with remove_file
        std::fs::create_dir_all(dir.join("stuck.zip").join("x")).unwrap();
        let r = remove_file(&dir, "stuck.zip");
        let still_there = dir.join("stuck.zip").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.is_err());
        assert!(still_there);
    }

    /// Audit PR-411: an unreachable bundle directory (unmounted volume, share down) is an error,
    /// so the bundle row is kept; once the directory is back, the same call removes the ZIP.
    #[test]
    fn unreachable_bundle_dir_keeps_the_bundle_for_the_next_run() {
        let dir = std::env::temp_dir().join(format!("pl-queue-bundle-away-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(remove_file(&dir, "x.zip").is_err(), "missing directory must not count as 'file gone'");
        assert!(locate_bundle_file(&dir, "x.zip").is_err());
        // Nothing to delete at all: fine without touching the directory.
        assert!(remove_file(&dir, "").is_ok());
        // The volume is back: the later run finds and removes the ZIP.
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.zip");
        std::fs::write(&f, b"z").unwrap();
        assert_eq!(locate_bundle_file(&dir, "x.zip").unwrap(), f.canonicalize().ok());
        let r = remove_file(&dir, "x.zip");
        let gone = !f.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.is_ok());
        assert!(gone);
    }

    /// Needs a database with the paperless schema (reference DB operated only by the reference agent,
    /// must not be modified) – hence not automatic.
    #[tokio::test]
    #[ignore = "braucht eine beschreibbare paperless-Datenbank (PAPERRUST_TEST_DATABASE_URL)"]
    async fn cleanup_against_database() {
        let Ok(url) = std::env::var("PAPERRUST_TEST_DATABASE_URL") else { return };
        let Ok(pool) = PgPool::connect(&url).await else { return };
        let n = cleanup_expired_share_link_bundles(&pool, &std::env::temp_dir()).await;
        assert!(n.is_ok());
    }
}
