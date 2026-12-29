// Re-ingestion of an existing document (bulk_edit "reprocess", `document_archiver`).
//
// upstream: src/documents/tasks.py@v3.4.2 (update_document_content_maybe_archive_file,
//           _read_barcodes_for_reprocess), src/documents/barcodes.py@v3.4.2 (read_barcode_values,
//           scannable_mime_types), src/documents/caching.py@v3.4.2 (clear_document_caches),
//           django-auditlog 3.4.1 (LogEntry.objects.log_create).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::audit::{AuditLog, document_repr};
use crate::consumer::{Consumer, MediaLock, TempDir, compute_checksum, load_barcode_app_config, move_file};
use crate::data::StoredBarcode;
use crate::db::{self, DocRow, now_micros};
use crate::files;
use crate::stages::{IndexOutcome, ParseRequest, ParsedOutput, StageError};

/// Result of [`Consumer::update_document_content_maybe_archive_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReprocessOutcome {
    /// Content (and, if applicable, archive/thumbnail) updated.
    Updated,
    /// No parser for the MIME type (upstream: error logged, task successful).
    NoParser,
    /// Error while parsing/saving – logged like upstream (`logger.exception`), the
    /// task is still successful; database rolled back.
    Failed(String),
}

impl ReprocessOutcome {
    /// PR-330: the outcome as the result of a job. `Updated` is the only success; `NoParser` and
    /// `Failed` come back as an error text (the two stay distinguishable through [`Self::kind`]).
    /// The task/command that runs the reprocessing uses this to report failure, where upstream
    /// only logs and reports success.
    pub fn into_result(self) -> Result<(), String> {
        match self {
            ReprocessOutcome::Updated => Ok(()),
            ReprocessOutcome::NoParser => Err("No parser found for the type of this document; it was not reprocessed.".into()),
            ReprocessOutcome::Failed(e) => Err(e),
        }
    }

    /// Short machine-readable name of the outcome: `updated`, `no_parser`, `failed`.
    pub fn kind(&self) -> &'static str {
        match self {
            ReprocessOutcome::Updated => "updated",
            ReprocessOutcome::NoParser => "no_parser",
            ReprocessOutcome::Failed(_) => "failed",
        }
    }
}

/// Errors that make the task fail upstream (`Document.objects.get` outside the try).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReprocessError {
    /// `Document.DoesNotExist`
    #[error("Document matching query does not exist.")]
    DoesNotExist,
    #[error("{0}")]
    Db(String),
}

impl ReprocessError {
    /// Python class name for `PaperlessTask.result`.
    pub fn error_type(&self) -> &'static str {
        match self {
            ReprocessError::DoesNotExist => "DoesNotExist",
            ReprocessError::Db(_) => "OperationalError",
        }
    }
}

impl From<sqlx::Error> for ReprocessError {
    fn from(e: sqlx::Error) -> Self {
        ReprocessError::Db(e.to_string())
    }
}

/// Values of a `documents_documentbarcode` row (`StoredBarcode`), read from the original.
type Barcodes = Option<Vec<StoredBarcode>>;

/// `str(e)` of an exception in the try block.
struct Fail(String);

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        Fail(e.to_string())
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail(e.to_string())
    }
}

impl Consumer {
    /// `update_document_content_maybe_archive_file(document_id, *, remote_ocr=False)`:
    /// parser again on `source_path`, content (+ archive file with checksum and new
    /// `archive_filename`) via `UPDATE` without `save()` (no file renaming), audit entry
    /// "Update document content", barcodes anew (with `CONSUMER_STORE_BARCODE_VALUES`), move files under
    /// `MEDIA_LOCK`, search index, caches. `page_count` and `checksum` stay unchanged.
    pub async fn update_document_content_maybe_archive_file(
        &self,
        document_id: i64,
        remote_ocr: bool,
    ) -> Result<ReprocessOutcome, ReprocessError> {
        self.update_document_content_maybe_archive_file_with(document_id, remote_ocr, false).await
    }

    /// Like [`Self::update_document_content_maybe_archive_file`]; PaperRust `ai_ocr` = AI text recognition
    /// chosen for this document (pl-core `vision`; otherwise the AI rules "always"/"little text" apply).
    pub async fn update_document_content_maybe_archive_file_with(
        &self,
        document_id: i64,
        remote_ocr: bool,
        ai_ocr: bool,
    ) -> Result<ReprocessOutcome, ReprocessError> {
        let document = {
            let mut conn = self.pool.acquire().await?;
            // Document.objects.get(id=document_id) (without trash)
            match db::load_document(&mut conn, document_id).await? {
                Some(d) if d.deleted_at.is_none() => d,
                _ => return Err(ReprocessError::DoesNotExist),
            }
        };
        // audit PR-123: never parse a file that a link below ORIGINALS_DIR leads to from outside
        let source = files::source_path_for_read(&self.settings, &document);
        let mime_type = document.mime_type.clone();
        let original_filename = document.original_filename.clone().unwrap_or_default();
        let allow_remote = remote_ocr || self.remote_ocr_by_default;
        let Some(parser) = self.parsing.parser_for(&mime_type, &original_filename, &source, allow_remote) else {
            let repr = self.document_str(&document).await;
            tracing::error!(
                target: "paperless.tasks",
                "No parser found for mime type {mime_type}, cannot archive document {repr} (ID: {document_id})"
            );
            return Ok(ReprocessOutcome::NoParser);
        };
        match self.reprocess_inner(&document, &source, &parser, &original_filename, ai_ocr).await {
            Ok(()) => Ok(ReprocessOutcome::Updated),
            Err(Fail(e)) => {
                let repr = self.document_str(&document).await;
                tracing::error!(target: "paperless.tasks", "Error while parsing document {repr} (ID: {document_id}): {e}");
                Ok(ReprocessOutcome::Failed(e))
            }
        }
    }

    /// PR-329: after a failed `COMMIT` of the reprocessing - did it take effect anyway?
    /// `Some(true)`: the row carries this run's text and archive (name, checksum); `Some(false)`:
    /// it does not (if old and new state are the same in these columns the answer does not matter,
    /// both sets of files fit); `None`: the database cannot be asked right now.
    async fn reprocess_committed(&self, document_id: i64, text: &str, archive: Option<&(String, String)>) -> Option<bool> {
        type Row = (String, Option<String>, Option<String>);
        let row: Result<Option<Row>, sqlx::Error> = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sqlx::query_as("SELECT content, archive_filename, archive_checksum FROM documents_document WHERE id = $1")
                .bind(document_id as i32)
                .fetch_optional(&self.pool),
        )
        .await
        .ok()?;
        match row {
            Ok(Some(stored)) => Some(row_is_new_state(&stored, text, archive)),
            Ok(None) => Some(false),
            Err(_) => None,
        }
    }

    async fn document_str(&self, d: &DocRow) -> String {
        let corr = match (self.pool.acquire().await, d.correspondent_id) {
            (Ok(mut c), Some(id)) => db::object_name(&mut c, "documents_correspondent", id).await.ok().flatten(),
            _ => None,
        };
        document_repr(&crate::audit::CreatedAttr::Date(d.created), corr.as_deref(), &d.title)
    }

    async fn reprocess_inner(
        &self,
        document: &DocRow,
        source: &Path,
        parser: &crate::stages::ParserInfo,
        filename: &str,
        ai_ocr: bool,
    ) -> Result<(), Fail> {
        let work = TempDir::new(&self.settings.scratch_dir, "paperless-reprocess-")?;
        let mime_type = document.mime_type.clone();
        let barcode_settings = match load_barcode_app_config(&self.pool).await {
            Ok(c) => self.settings.barcodes.with_app_config(&c),
            Err(e) => {
                tracing::warn!(target: "paperless.barcodes", "Could not read application configuration, using environment: {e}");
                self.settings.barcodes.clone()
            }
        };
        // parse + barcodes + thumbnail (blockierend)
        let (parsed, barcodes, thumbnail) = {
            let parsing = self.parsing.clone();
            let barcodes_scanner = self.barcodes.clone();
            let pages = self.pages.clone();
            let parser = parser.clone();
            let src = source.to_path_buf();
            let mt = mime_type.clone();
            let fname = filename.to_string();
            let tmp = work.path.clone();
            let bs = barcode_settings.clone();
            let repr = self.document_str(document).await;
            tokio::task::spawn_blocking(move || -> Result<(ParsedOutput, Barcodes, PathBuf), StageError> {
                let ptmp = tmp.join("parser");
                std::fs::create_dir_all(&ptmp).map_err(|e| StageError::Other(e.to_string()))?;
                let req = ParseRequest { path: &src, mime_type: &mt, filename: &fname, mailrule_id: None, tempdir: &ptmp };
                let produce_archive = parsing.should_produce_archive(&parser, &mt, &src);
                let out = parsing.parse(&parser, &req, produce_archive)?;
                let barcodes = read_barcodes_for_reprocess(barcodes_scanner.as_ref(), pages.as_ref(), &bs, &src, &mt, &tmp, &repr);
                let thumb = parsing.thumbnail_with_text(&parser, &req, out.archive_path.as_deref(), out.text.as_deref())?;
                Ok((out, barcodes, thumb))
            })
            .await
            .map_err(|e| Fail(e.to_string()))?
            .map_err(|e| Fail(e.to_string()))?
        };
        let mut text_opt = parsed.text.clone();
        // PaperRust: AI text recognition (chosen, "always" or little text); page count as stored
        let ptmp = work.path.join("parser");
        let transcript = self
            .apply_vision(ai_ocr, source, &mime_type, parsed.archive_path.as_deref(), Some(&ptmp), &mut text_opt, document.page_count)
            .await;
        let text = text_opt.unwrap_or_default();
        let archive = parsed.archive_path.clone().filter(|p| p.is_file());
        let audit = AuditLog { enabled: self.settings.audit_log_enabled, actor_id: None };

        // with transaction.atomic():
        let mut tx = self.pool.begin().await?;
        let old = db::load_document(&mut tx, document.id).await?.ok_or_else(|| Fail("Document matching query does not exist.".into()))?;
        let old_repr = {
            let corr = match old.correspondent_id {
                Some(id) => db::object_name(&mut tx, "documents_correspondent", id).await?,
                None => None,
            };
            document_repr(&crate::audit::CreatedAttr::Date(old.created), corr.as_deref(), &old.title)
        };
        let mut new_archive_filename: Option<String> = None;
        // (name, checksum) of the new archive, for the check after an unclear commit (PR-329)
        let mut new_archive: Option<(String, String)> = None;
        // PR-331: a changed text or archive version gets a new `modified` in the same transaction
        // (upstream leaves it; time-based clients then miss the change).
        let modified = now_micros();
        if let Some(a) = &archive {
            let checksum = compute_checksum(a)?;
            // generate_unique_filename(document, archive_filename=True) with the instance from the start
            let ctx = crate::templating::document_context(&mut tx, document).await?;
            let archive_dir = self.settings.archive_dir.clone();
            let name = pl_templating::generate_unique_filename(&ctx, true, &self.settings.templating, |rel| {
                files::join(&archive_dir, rel).exists()
            })
            .map_err(|e| Fail(format!("{e:?}")))?;
            let changed = version_changed(&old.content, &text, old.archive_checksum.as_deref(), Some(&checksum));
            sqlx::query(
                "UPDATE documents_document SET archive_checksum = $2, content = $3, archive_filename = $4, \
                 modified = CASE WHEN $5 THEN $6 ELSE modified END WHERE id = $1",
            )
            .bind(document.id as i32)
            .bind(&checksum)
            .bind(&text)
            .bind(&name)
            .bind(changed)
            .bind(modified)
            .execute(&mut *tx)
            .await?;
            let mut changes = Map::new();
            changes.insert("content".into(), json!([old.content, text]));
            changes.insert("archive_checksum".into(), json!([old.archive_checksum, checksum]));
            changes.insert("archive_filename".into(), json!([old.archive_filename, name]));
            log_update_content(&mut tx, &audit, document.id, &old_repr, changes).await?;
            new_archive = Some((name.clone(), checksum.clone()));
            new_archive_filename = Some(name);
        } else {
            let changed = version_changed(&old.content, &text, None, None);
            sqlx::query("UPDATE documents_document SET content = $2, modified = CASE WHEN $3 THEN $4 ELSE modified END WHERE id = $1")
                .bind(document.id as i32)
                .bind(&text)
                .bind(changed)
                .bind(modified)
                .execute(&mut *tx)
                .await?;
            let mut changes = Map::new();
            changes.insert("content".into(), json!([old.content, text]));
            log_update_content(&mut tx, &audit, document.id, &old_repr, changes).await?;
        }
        if let Some(codes) = &barcodes {
            sqlx::query("DELETE FROM documents_documentbarcode WHERE document_id = $1").bind(document.id as i32).execute(&mut *tx).await?;
            for c in codes {
                sqlx::query("INSERT INTO documents_documentbarcode (document_id, page, value, format) VALUES ($1, $2, $3, $4)")
                    .bind(document.id as i32)
                    .bind(c.page as i32)
                    .bind(&c.value)
                    .bind(&c.format)
                    .execute(&mut *tx)
                    .await?;
            }
            // metadata_etag includes modified
            sqlx::query("UPDATE documents_document SET modified = $2 WHERE id = $1")
                .bind(document.id as i32)
                .bind(now_micros())
                .execute(&mut *tx)
                .await?;
        }
        // PaperRust (audit PR-325/PR-326/PR-327): transcript and "KI-Abschrift" label of this run in
        // the transaction of its text - also without AI text (`None` retires the label of an
        // earlier AI run). Before MEDIA_LOCK (never wait for a database lock under it); the row of
        // the document is already locked by the UPDATE above, so two runs of one document queue
        // there and not on the per-document transcript lock. An error leaves the transaction
        // unusable: it is dropped (rolled back), no file was touched yet.
        self.record_vision_tx(&mut tx, document.id, transcript.as_ref()).await.map_err(Fail)?;
        // PR-329: the new archive/thumbnail replace the old ones only together with the commit.
        // The previous files are set aside first; if anything after the move fails and the
        // database kept the old state, they are put back. The media lock is held until then.
        {
            let _lock = MediaLock::acquire(&self.settings.media_lock()).await?;
            let mut swaps = MediaSwaps::default();
            let moved: Result<(), Fail> = async {
                if let (Some(a), Some(name)) = (&archive, &new_archive_filename) {
                    // document.archive_path (archive_filename of the instance was set)
                    let target = files::join(&self.settings.archive_dir, name);
                    pl_templating::create_source_path_directory(&target)?;
                    swaps.replace(a, &target)?;
                }
                let thumb_target = self.settings.thumbnail_path(document.id);
                if let Some(p) = thumb_target.parent() {
                    std::fs::create_dir_all(p)?;
                }
                swaps.replace(&thumbnail, &thumb_target)?;
                // PaperRust: incomplete-text note follows the new text (set, or removed when now complete)
                match parsed.truncation.as_deref() {
                    Some(m) => crate::system_note::set_truncation(&mut tx, document.id, m).await?,
                    None => crate::system_note::clear_truncation(&mut tx, document.id).await?,
                }
                Ok(())
            }
            .await;
            if let Err(e) = moved {
                // nothing committed: the database still describes the previous files
                let _ = tx.rollback().await;
                swaps.rollback();
                return Err(e);
            }
            if let Err(e) = tx.commit().await {
                // The commit may or may not have reached the database (lost connection): ask it.
                match self.reprocess_committed(document.id, &text, new_archive.as_ref()).await {
                    Some(true) => swaps.commit(),
                    Some(false) => swaps.rollback(),
                    None => {
                        let kept = swaps.keep_for_later();
                        tracing::error!(
                            target: "paperless.tasks",
                            "Document {}: outcome of the reprocessing commit is unknown ({e}); new files are in place, the previous ones are kept as {:?} for a manual check",
                            document.id,
                            kept
                        );
                    }
                }
                return Err(Fail(e.to_string()));
            }
            swaps.commit();
        }
        // PaperRust: AI transcript and "KI-Abschrift" note before the index update (notes are indexed)
        // - only for a vision service that could not record it inside the transaction above.
        self.record_vision(document.id, transcript).await;

        // document.refresh_from_db()
        let mut conn = self.pool.acquire().await?;
        let fresh = db::load_document(&mut conn, document.id).await?;
        // FINDINGS B2: index and caches fetch their own connections – return this one beforehand
        drop(conn);
        let checksum = fresh.as_ref().and_then(|d| d.archive_checksum.clone());
        tracing::info!(
            target: "paperless.tasks",
            "Updating index for document {} ({})",
            document.id,
            checksum.as_deref().unwrap_or("None")
        );
        match self.index.add_or_update(&self.pool, document.id).await {
            Ok(IndexOutcome::Deferred) => {
                tracing::warn!(target: "paperless.tasks", "Search index locked, document {} not re-indexed", document.id)
            }
            Ok(_) => {}
            Err(e) => return Err(Fail(e)),
        }
        // llm_index_add_or_update_document: worker (pl-ai) after success
        self.caches.clear_document_caches(document.id).await;
        if let Some(root) = fresh.and_then(|d| d.root_document_id) {
            self.caches.clear_document_caches(root).await;
        }
        drop(work);
        Ok(())
    }
}

/// PR-331: whether the reprocessing produced another text or archive version than stored.
fn version_changed(old_text: &str, new_text: &str, old_archive_checksum: Option<&str>, new_archive_checksum: Option<&str>) -> bool {
    old_text != new_text || (new_archive_checksum.is_some() && old_archive_checksum != new_archive_checksum)
}

/// PR-329: whether a stored row (content, archive_filename, archive_checksum) is the state this
/// reprocessing run wrote.
fn row_is_new_state(stored: &(String, Option<String>, Option<String>), text: &str, archive: Option<&(String, String)>) -> bool {
    let (content, name, checksum) = stored;
    content == text && archive.is_none_or(|(n, c)| name.as_deref() == Some(n.as_str()) && checksum.as_deref() == Some(c.as_str()))
}

/// PR-329: files put in place by a reprocessing run, each with the file it replaced (set aside
/// next to it as `.<name>.<id>.bak`). `rollback` restores the previous files, `commit` drops them.
#[derive(Default)]
pub struct MediaSwaps {
    done: Vec<(PathBuf, Option<PathBuf>)>,
}

impl MediaSwaps {
    /// Moves `src` to `target`; an existing `target` is set aside first and comes back if the
    /// move fails.
    pub fn replace(&mut self, src: &Path, target: &Path) -> std::io::Result<()> {
        let backup = if target.is_file() {
            let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let b = target.with_file_name(format!(".{name}.{}.bak", uuid::Uuid::new_v4().simple()));
            std::fs::rename(target, &b)?;
            Some(b)
        } else {
            None
        };
        if let Err(e) = move_file(src, target) {
            let _ = std::fs::remove_file(target);
            if let Some(b) = &backup {
                let _ = std::fs::rename(b, target);
            }
            return Err(e);
        }
        self.done.push((target.to_path_buf(), backup));
        Ok(())
    }

    /// The database kept the old state: remove the new files, put the previous ones back.
    pub fn rollback(self) {
        for (target, backup) in self.done.into_iter().rev() {
            let _ = std::fs::remove_file(&target);
            if let Some(b) = backup
                && let Err(e) = std::fs::rename(&b, &target)
            {
                tracing::error!(target: "paperless.tasks", "Could not restore {} from {}: {e}", target.display(), b.display());
            }
        }
    }

    /// The database has the new state: the previous files are no longer needed.
    pub fn commit(self) {
        for (_, backup) in self.done {
            if let Some(b) = backup {
                let _ = std::fs::remove_file(b);
            }
        }
    }

    /// Outcome unknown: leave new and previous files; returns the kept previous files.
    pub fn keep_for_later(self) -> Vec<PathBuf> {
        self.done.into_iter().filter_map(|(_, b)| b).collect()
    }
}

/// `LogEntry.objects.log_create(instance=oldDocument, changes=…, additional_data={"reason": …},
/// action=UPDATE)` (only with `AUDIT_LOG_ENABLED`).
async fn log_update_content(
    conn: &mut sqlx::PgConnection,
    audit: &AuditLog,
    doc_id: i64,
    repr: &str,
    changes: Map<String, Value>,
) -> Result<(), sqlx::Error> {
    audit
        .write(conn, "document", doc_id, repr, crate::audit::ACTION_UPDATE, changes, Some(json!({"reason": "Update document content"})))
        .await
}

/// `_read_barcodes_for_reprocess`: `None` without `CONSUMER_STORE_BARCODE_VALUES`, for a
/// non-scannable type (`scannable_mime_types`) and on scan errors (warning).
#[allow(clippy::too_many_arguments)]
fn read_barcodes_for_reprocess(
    scanner: &dyn crate::stages::BarcodeScanner,
    pages: &dyn crate::stages::PdfPageOps,
    settings: &crate::settings::BarcodeSettings,
    source: &Path,
    mime_type: &str,
    tmp: &Path,
    repr: &str,
) -> Barcodes {
    if !settings.barcode_store_values {
        return None;
    }
    let scannable = mime_type == "application/pdf" || (settings.barcode_enable_tiff_support && mime_type == "image/tiff");
    if !scannable {
        return None;
    }
    let work = tmp.join("barcodes");
    let r: Result<Vec<StoredBarcode>, String> = (|| {
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        if !scanner.available() {
            return Err("no barcode scanner available".into());
        }
        let pdf =
            if mime_type == "image/tiff" { pages.tiff_to_pdf(source, &work).map_err(|e| e.to_string())? } else { source.to_path_buf() };
        let codes = scanner.scan(&pdf, &work, &settings.scan_settings()).map_err(|e| e.to_string())?;
        Ok(codes.into_iter().map(|c| StoredBarcode { page: c.page + 1, value: c.value, format: c.format }).collect())
    })();
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(target: "paperless.tasks", "Could not read barcodes of document {repr}: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-329: a rollback brings back the previous archive and thumbnail byte for byte; a commit
    /// drops the set-aside copies; nothing but the targets is left in the folder.
    #[test]
    fn media_swaps_restore_previous_files() {
        let t = tempfile::tempdir().unwrap();
        let archive = t.path().join("archive").join("0000001.pdf");
        let thumb = t.path().join("thumb").join("0000001.webp");
        for (p, old) in [(&archive, b"old archive".as_slice()), (&thumb, b"old thumb".as_slice())] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, old).unwrap();
        }
        let new = |name: &str, bytes: &[u8]| {
            let p = t.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        // rolled back transaction
        let mut swaps = MediaSwaps::default();
        swaps.replace(&new("a1", b"new archive"), &archive).unwrap();
        swaps.replace(&new("t1", b"new thumb"), &thumb).unwrap();
        assert_eq!(std::fs::read(&archive).unwrap(), b"new archive");
        swaps.rollback();
        assert_eq!(std::fs::read(&archive).unwrap(), b"old archive");
        assert_eq!(std::fs::read(&thumb).unwrap(), b"old thumb");
        assert_eq!(std::fs::read_dir(archive.parent().unwrap()).unwrap().count(), 1);
        // committed transaction
        let mut swaps = MediaSwaps::default();
        swaps.replace(&new("a2", b"new archive"), &archive).unwrap();
        swaps.replace(&new("t2", b"new thumb"), &thumb).unwrap();
        swaps.commit();
        assert_eq!(std::fs::read(&archive).unwrap(), b"new archive");
        assert_eq!(std::fs::read(&thumb).unwrap(), b"new thumb");
        assert_eq!(std::fs::read_dir(archive.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(thumb.parent().unwrap()).unwrap().count(), 1);
        // no previous file: rollback removes the new one
        let fresh = t.path().join("archive").join("0000002.pdf");
        let mut swaps = MediaSwaps::default();
        swaps.replace(&new("a3", b"x"), &fresh).unwrap();
        swaps.rollback();
        assert!(!fresh.exists());
        // a failing move leaves the previous file in place
        let mut swaps = MediaSwaps::default();
        assert!(swaps.replace(&t.path().join("missing"), &archive).is_err());
        assert_eq!(std::fs::read(&archive).unwrap(), b"new archive");
        // unknown outcome: both kept, the previous one is reported
        let mut swaps = MediaSwaps::default();
        swaps.replace(&new("a4", b"newest"), &archive).unwrap();
        let kept = swaps.keep_for_later();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"new archive");
        assert_eq!(std::fs::read(&archive).unwrap(), b"newest");
    }

    /// PR-329: telling a committed from a rolled back reprocessing by the stored row.
    #[test]
    fn committed_state_is_recognized() {
        let new_archive = ("a/new.pdf".to_string(), "c2".to_string());
        let stored = |c: &str, n: Option<&str>, s: Option<&str>| (c.to_string(), n.map(str::to_string), s.map(str::to_string));
        assert!(row_is_new_state(&stored("new", Some("a/new.pdf"), Some("c2")), "new", Some(&new_archive)));
        assert!(!row_is_new_state(&stored("old", Some("a/old.pdf"), Some("c1")), "new", Some(&new_archive)));
        assert!(!row_is_new_state(&stored("new", Some("a/old.pdf"), Some("c2")), "new", Some(&new_archive)));
        assert!(row_is_new_state(&stored("new", None, None), "new", None));
        assert!(!row_is_new_state(&stored("old", None, None), "new", None));
    }

    /// PR-331: `modified` moves exactly when text or archive version changed.
    #[test]
    fn modified_follows_real_changes() {
        assert!(!version_changed("same", "same", None, None));
        assert!(version_changed("old", "new", None, None));
        assert!(!version_changed("same", "same", Some("c1"), Some("c1")));
        assert!(version_changed("same", "same", Some("c1"), Some("c2")));
        assert!(version_changed("same", "same", None, Some("c2")));
    }

    /// PR-330: only `Updated` is a success for the caller; the other two stay distinguishable.
    #[test]
    fn outcome_as_job_result() {
        assert_eq!(ReprocessOutcome::Updated.into_result(), Ok(()));
        assert_eq!(ReprocessOutcome::Failed("boom".into()).into_result(), Err("boom".into()));
        assert!(ReprocessOutcome::NoParser.into_result().is_err());
        assert_eq!(ReprocessOutcome::NoParser.kind(), "no_parser");
        assert_eq!(ReprocessOutcome::Failed(String::new()).kind(), "failed");
        assert_eq!(ReprocessOutcome::Updated.kind(), "updated");
    }
}
