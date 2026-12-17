// PaperRust-specific (no upstream counterpart). upstream: src/documents/signals/handlers.py@v3.4.2
// (cleanup_document_deletion runs as `post_delete` receiver INSIDE the deleting transaction).
//
//! Media files of documents deleted for good are removed only AFTER the deleting transaction
//! committed (audit PR-216, PR-217).
//!
//! upstream removes original, archive and thumbnail in the `post_delete` signal, i.e. while the
//! transaction is still open. If the commit fails afterwards (or a later document of the same run
//! fails), the rows come back – without their files. Here:
//!
//! 1. [`journal`] writes one row per document into `paperrust_file_cleanup`, in the transaction
//!    that deletes the document rows.
//! 2. After the commit [`finish`] removes the files (`files::cleanup_document_deletion`) and then
//!    the journal row.
//! 3. [`replay_pending`] finishes rows left behind by a process that died between 1 and 2.
//!
//! A rolled-back transaction leaves neither journal rows nor touched files, so the documents stay
//! fully restorable from the trash. Without the table (migration not applied yet) step 1 is
//! skipped and only the restart safety is missing; the order "commit first, files second" holds
//! in both cases.

use sqlx::{PgConnection, PgPool};

use pl_consumer::db::DocRow;

use crate::files::{self, MediaCfg};

/// Migration (name, SQL) for `paperrust manage migrate`.
pub const MIGRATION: (&str, &str) =
    ("pl_documents_write.0002_paperrust_file_cleanup", include_str!("../migrations/0002_paperrust_file_cleanup.sql"));

/// Journal rows younger than this belong to a run that is probably still removing its files.
const REPLAY_GRACE_MINUTES: i32 = 10;

async fn table_exists<'e, E: sqlx::PgExecutor<'e>>(db: E) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT to_regclass('public.paperrust_file_cleanup') IS NOT NULL").fetch_one(db).await
}

/// Step 1, inside the deleting transaction. `Ok(false)` = table missing (nothing journaled).
pub(crate) async fn journal(conn: &mut PgConnection, docs: &[DocRow]) -> Result<bool, sqlx::Error> {
    if docs.is_empty() || !table_exists(&mut *conn).await? {
        return Ok(false);
    }
    for d in docs {
        sqlx::query(
            "INSERT INTO paperrust_file_cleanup (document_id, filename, archive_filename, mime_type) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (document_id) DO UPDATE SET filename = EXCLUDED.filename, \
             archive_filename = EXCLUDED.archive_filename, mime_type = EXCLUDED.mime_type, created = now()",
        )
        .bind(i32::try_from(d.id).unwrap_or(i32::MIN))
        .bind(&d.filename)
        .bind(&d.archive_filename)
        .bind(&d.mime_type)
        .execute(&mut *conn)
        .await?;
    }
    Ok(true)
}

/// Step 2, after the commit: remove the files of the deleted documents (newest id first, like the
/// collector's `post_delete` order), then their journal rows. Never fails: what cannot be removed
/// is logged, and a journal row that cannot be deleted is picked up by [`replay_pending`].
pub(crate) async fn finish(pool: &PgPool, media: &MediaCfg, docs: &[DocRow], journaled: bool) {
    for d in docs.iter().rev() {
        files::cleanup_document_deletion(media, d).await;
        if journaled && let Err(e) = drop_row(pool, i32::try_from(d.id).unwrap_or(i32::MIN)).await {
            tracing::warn!(target: "paperless.handlers", "file cleanup journal of document {}: {e}", d.id);
        }
    }
}

/// The files of `document_id` are gone: forget the journal row (one SQL text, one bind type).
async fn drop_row(pool: &PgPool, document_id: i32) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM paperrust_file_cleanup WHERE document_id = $1").bind(document_id).execute(pool).await?;
    Ok(())
}

/// Only what `files::cleanup_document_deletion` reads: id (thumbnail, default file name), stored
/// names and MIME type.
fn stub(id: i64, filename: Option<String>, archive_filename: Option<String>, mime_type: String) -> DocRow {
    let now = chrono::Utc::now();
    DocRow {
        id,
        title: String::new(),
        content: String::new(),
        mime_type,
        checksum: String::new(),
        archive_checksum: None,
        page_count: None,
        created: now.date_naive(),
        modified: now,
        added: now,
        filename,
        archive_filename,
        original_filename: None,
        archive_serial_number: None,
        correspondent_id: None,
        document_type_id: None,
        storage_path_id: None,
        owner_id: None,
        root_document_id: None,
        version_label: None,
        version_index: None,
        deleted_at: None,
        restored_at: None,
        transaction_id: None,
    }
}

/// Step 3: finish file removals whose process died after the commit. Returns the number of
/// journal rows handled. A row is only acted on if its document is really gone and no other
/// document uses the same stored file name (then only the journal row is dropped).
pub async fn replay_pending(pool: &PgPool, media: &MediaCfg) -> Result<usize, sqlx::Error> {
    if !table_exists(pool).await? {
        return Ok(0);
    }
    let rows: Vec<(i32, Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT document_id, filename, archive_filename, mime_type FROM paperrust_file_cleanup \
         WHERE created < now() - make_interval(mins => $1) ORDER BY document_id",
    )
    .bind(REPLAY_GRACE_MINUTES)
    .fetch_all(pool)
    .await?;
    let mut handled = 0usize;
    for (id, filename, archive_filename, mime_type) in rows {
        let in_use: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM documents_document WHERE id = $1 \
             OR ($2::text IS NOT NULL AND filename = $2) OR ($3::text IS NOT NULL AND archive_filename = $3))",
        )
        .bind(id)
        .bind(&filename)
        .bind(&archive_filename)
        .fetch_one(pool)
        .await?;
        if in_use {
            tracing::warn!(
                target: "paperless.handlers",
                "Pending file cleanup of deleted document {id} skipped: the document or its file name is in use again"
            );
        } else {
            tracing::info!(target: "paperless.handlers", "Finishing file cleanup of deleted document {id}");
            files::cleanup_document_deletion(media, &stub(i64::from(id), filename, archive_filename, mime_type)).await;
        }
        drop_row(pool, id).await?;
        handled += 1;
    }
    Ok(handled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_is_expand_only_and_idempotent() {
        let sql = MIGRATION.1.to_ascii_uppercase();
        assert!(sql.contains("CREATE TABLE IF NOT EXISTS PAPERRUST_FILE_CLEANUP"));
        let code: String = sql.lines().filter(|l| !l.trim_start().starts_with("--")).collect::<Vec<_>>().join("\n");
        for bad in ["DROP ", "ALTER TABLE DOCUMENTS_", "TRUNCATE", "DELETE FROM", "REFERENCES"] {
            assert!(!code.contains(bad), "{bad}");
        }
        assert!(MIGRATION.0.starts_with("pl_documents_write."));
    }

    /// The journal stub carries exactly what the file cleanup needs: the replay removes original,
    /// archive and thumbnail of a document whose row is already gone.
    #[tokio::test]
    async fn stub_is_enough_for_the_cleanup() {
        let t = tempfile::tempdir().unwrap();
        let media = MediaCfg {
            originals_dir: t.path().join("originals"),
            archive_dir: t.path().join("archive"),
            thumbnail_dir: t.path().join("thumbnails"),
            media_lock: t.path().join("media.lock"),
            empty_trash_dir: None,
            opts: Default::default(),
        };
        let d = stub(42, Some("a/b.pdf".into()), Some("a/b.pdf".into()), "application/pdf".into());
        let paths = [media.source_path(&d), media.archive_path(&d).unwrap(), media.thumbnail_path(&d)];
        for p in &paths {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        files::cleanup_document_deletion(&media, &d).await;
        for p in &paths {
            assert!(!p.exists(), "{}", p.display());
        }
    }
}
