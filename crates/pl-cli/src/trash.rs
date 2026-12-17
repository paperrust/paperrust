//! `empty_trash`: empty the trash like the task `documents.tasks.empty_trash`
//! (upstream without its own manage command; beat "Empty trash" daily).
//!
//! upstream: src/documents/tasks.py (`empty_trash`: `Document.deleted_objects` older than
//! `EMPTY_TRASH_DELAY` days or `doc_ids`, hard delete with collector cascade, then
//! remove LogEntries of the deleted documents), src/documents/signals/handlers.py
//! (`cleanup_document_deletion`: move original to `EMPTY_TRASH_DIR` or delete, delete archive
//! and thumbnail, remove empty folders) – v3.4.2.

use std::path::{Path, PathBuf};

use crate::args::{self, value};
use crate::ctx::Ctx;
use crate::export::descriptor;
use crate::export::medialock::MediaLock;
use crate::{CliError, CliResult};
use pl_documents_write::auditlog;

const OPTS: &[args::Opt] = &[args::Opt { names: &["--doc-ids"], dest: "doc_ids", nargs: 1 }, value(&["--delay-days"], "delay")];

pub async fn command(argv: Vec<String>) -> CliResult {
    let a = args::parse(&argv, OPTS, 0)?;
    let ids = match a.value("doc_ids") {
        Some(s) => Some(
            s.split(',')
                .filter(|x| !x.trim().is_empty())
                .map(|x| x.trim().parse::<i64>().map_err(|_| CliError::Usage(format!("invalid id '{x}'"))))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        None => None,
    };
    let c = Ctx::connect().await?;
    let n = empty_trash(&c, ids.as_deref()).await?;
    println!("Deleted {n} documents from trash");
    // PR-006: files that could not be removed are noted and reported, not silently left behind
    let journal = journal_path(&c.cfg.data_dir);
    let pending = load_journal(&journal);
    if !pending.is_empty() {
        return Err(CliError::Command(format!(
            "The files of {} deleted document(s) could not be removed completely (see the log). They are noted in {} and removed on the next run of empty_trash.",
            pending.len(),
            journal.display()
        )));
    }
    Ok(())
}

fn stem_suffix(name: &str) -> (String, String) {
    let s = crate::export::pypath::suffix(name).to_string();
    (name[..name.len() - s.len()].to_string(), s)
}

/// What is needed to remove the files of a hard-deleted document. Noted in the cleanup journal
/// (PR-006) before the database deletion commits, so that a failed or interrupted cleanup is
/// repeated by the next run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Cleanup {
    pub id: i64,
    pub filename: Option<String>,
    pub archive_filename: Option<String>,
    /// default extension, for documents without a stored file name (`{id:07}{file_type}`)
    pub file_type: String,
}

pub(crate) fn journal_path(data_dir: &Path) -> PathBuf {
    data_dir.join("paperrust_trash_cleanup.json")
}

pub(crate) fn load_journal(path: &Path) -> Vec<Cleanup> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Atomic rewrite (temporary file + rename); an empty journal removes the file.
pub(crate) fn store_journal(path: &Path, entries: &[Cleanup]) -> std::io::Result<()> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec(entries).map_err(std::io::Error::other)?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// `cleanup_document_deletion`. Returns the problems that leave files behind (empty = done).
/// `keep_source`/`keep_archive`: the path is not touched (retry: meanwhile used by another document).
/// `retry`: a missing original counts as already moved to the trash directory.
fn cleanup_files(c: &Ctx, d: &Cleanup, retry: bool, keep_source: bool, keep_archive: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let fname = match d.filename.as_deref() {
        Some(f) if !f.is_empty() => f.to_string(),
        _ => format!("{:07}{}", d.id, d.file_type),
    };
    let source = c.source_path(&fname);
    let archive: Option<PathBuf> = if keep_archive { None } else { d.archive_filename.as_deref().map(|a| c.archive_path(a)) };
    let thumb = c.thumbnail_path(d.id);
    let already_gone = retry && !source.exists();
    if let Some(trash) = &c.cfg.empty_trash_dir
        && !keep_source
        && !already_gone
    {
        let name = source.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let (base, ext) = stem_suffix(&name);
        let mut counter = 0;
        let target = loop {
            let t = trash.join(format!("{base}{}{ext}", if counter > 0 { format!("_{counter:02}") } else { String::new() }));
            if t.exists() {
                counter += 1;
            } else {
                break t;
            }
        };
        // PR-206: the copy fallback of `move_file` never leaves a fragment at the target
        if let Err(e) = crate::filemove::move_file(&source, &target) {
            tracing::error!(target: "paperless.handlers", "Failed to move {} to trash at {}: {e}. Skipping cleanup!", source.display(), target.display());
            problems.push(format!("{}: {e}", source.display()));
            return problems;
        }
    }
    let mut files: Vec<PathBuf> = archive.iter().cloned().collect();
    files.push(thumb);
    if c.cfg.empty_trash_dir.is_none() && !keep_source {
        files.push(source.clone());
    }
    for f in files {
        if f.is_file() {
            if let Err(e) = std::fs::remove_file(&f) {
                tracing::warn!(target: "paperless.handlers", "While deleting document {}, the file {} could not be deleted: {e}", d.id, f.display());
                problems.push(format!("{}: {e}", f.display()));
            }
        } else if !retry {
            tracing::warn!(target: "paperless.handlers", "Expected {} to exist, but it did not", f.display());
        }
    }
    if let Some(p) = source.parent() {
        pl_templating::delete_empty_directories(p, &c.cfg.originals_dir);
    }
    if let Some(a) = &archive
        && let Some(p) = Path::new(a).parent()
    {
        pl_templating::delete_empty_directories(p, &c.cfg.archive_dir);
    }
    problems
}

async fn name_in_use(c: &Ctx, column: &str, name: Option<&str>) -> CliResult<bool> {
    let Some(n) = name.filter(|n| !n.is_empty()) else { return Ok(false) };
    let used: bool =
        sqlx::query_scalar(sqlx::AssertSqlSafe(&*format!("SELECT EXISTS (SELECT 1 FROM documents_document WHERE {column} = $1)")))
            .bind(n)
            .fetch_one(&c.pool)
            .await?;
    Ok(used)
}

/// Repeats the file cleanups an earlier run noted but could not finish (PR-006). An entry whose
/// document still exists was never deleted (the deletion did not commit) and is dropped untouched;
/// a path that another document uses by now is left alone. Returns the number of entries left.
pub async fn retry_pending_cleanup(c: &Ctx) -> CliResult<usize> {
    let path = journal_path(&c.cfg.data_dir);
    if load_journal(&path).is_empty() {
        return Ok(0);
    }
    let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
    let entries = load_journal(&path);
    let mut left = Vec::new();
    for e in entries {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents_document WHERE id = $1)")
            .bind(e.id as i32)
            .fetch_one(&c.pool)
            .await?;
        if exists {
            continue;
        }
        let keep_source = name_in_use(c, "filename", e.filename.as_deref()).await?;
        let keep_archive = name_in_use(c, "archive_filename", e.archive_filename.as_deref()).await?;
        let problems = cleanup_files(c, &e, true, keep_source, keep_archive);
        if problems.is_empty() {
            tracing::info!(target: "paperless.tasks", "Removed the remaining files of deleted document {}", e.id);
        } else {
            tracing::error!(target: "paperless.tasks", "Files of deleted document {} still could not be removed: {}", e.id, problems.join("; "));
            left.push(e);
        }
    }
    store_journal(&path, &left)?;
    Ok(left.len())
}

/// `empty_trash(doc_ids)`; returns the number of selected (deleted) documents.
pub async fn empty_trash(c: &Ctx, doc_ids: Option<&[i64]>) -> CliResult<usize> {
    let d = descriptor::get();
    // PR-006: first finish what an earlier run left behind
    if let Err(e) = retry_pending_cleanup(c).await {
        tracing::error!(target: "paperless.tasks", "Could not repeat the pending file cleanup: {e}");
    }
    let mut tx = c.pool.begin().await?;
    const IN_TRASH: &str = "SELECT id FROM documents_document WHERE deleted_at IS NOT NULL AND id = ANY($1) ORDER BY id";
    const EXPIRED: &str = "SELECT id FROM documents_document WHERE deleted_at IS NOT NULL \
                           AND deleted_at < now() - make_interval(days => $1) AND ($2::int4[] IS NULL OR id = ANY($2)) ORDER BY id";
    let delay = c.cfg.empty_trash_delay as i32;
    let candidates: Vec<i32> = match doc_ids {
        Some(ids) => {
            let ids32: Vec<i32> = ids.iter().map(|i| *i as i32).collect();
            sqlx::query_scalar(IN_TRASH).bind(&ids32).fetch_all(&mut *tx).await?
        }
        None => {
            tracing::info!(target: "paperless.tasks", "Emptying trash of all expired documents");
            sqlx::query_scalar(EXPIRED).bind(delay).bind(None::<Vec<i32>>).fetch_all(&mut *tx).await?
        }
    };
    // PR-003: the selection above holds no lock, a restore may commit right after it. Lock the rows
    // (id order, before MEDIA_LOCK like everywhere) and select again: what was restored meanwhile is
    // no longer in the trash and stays; a restore that comes later waits for this transaction and
    // then finds no row.
    let cand64: Vec<i64> = candidates.iter().map(|i| i64::from(*i)).collect();
    pl_consumer::medialock::lock_document_rows(&mut tx, &cand64).await?;
    let selected: Vec<i32> = match doc_ids {
        Some(_) => sqlx::query_scalar(IN_TRASH).bind(&candidates).fetch_all(&mut *tx).await?,
        None => sqlx::query_scalar(EXPIRED).bind(delay).bind(Some(&candidates)).fetch_all(&mut *tx).await?,
    };
    // cascade root_document → versions (preload for the files)
    let mut all: Vec<i32> = selected.clone();
    let mut frontier = selected.clone();
    while !frontier.is_empty() {
        let next: Vec<i32> = sqlx::query_scalar("SELECT id FROM documents_document WHERE root_document_id = ANY($1)")
            .bind(&frontier)
            .fetch_all(&mut *tx)
            .await?;
        frontier = next.into_iter().filter(|i| !all.contains(i)).collect();
        let versions: Vec<i64> = frontier.iter().map(|i| i64::from(*i)).collect();
        pl_consumer::medialock::lock_document_rows(&mut tx, &versions).await?;
        all.extend(frontier.iter().copied());
    }
    let mut rows = Vec::new();
    for id in &all {
        if let Some(r) = pl_consumer::db::load_document(&mut tx, i64::from(*id)).await? {
            rows.push(r);
        }
    }
    // PR-311: the same audit policy as the document API (`pl_documents_write::softdelete::empty_trash`,
    // auditlog post_delete): "delete" entries for the notes, custom field values and documents that
    // go with the selection, booked in this transaction.
    let log = auditlog::LogCtx { enabled: c.cfg.audit_log_enabled, ..Default::default() };
    let mut notes = Vec::new();
    let mut cfis = Vec::new();
    let mut doc_reprs = Vec::new();
    if log.enabled && !all.is_empty() {
        let note_ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM documents_note WHERE document_id = ANY($1) ORDER BY id")
            .bind(&all)
            .fetch_all(&mut *tx)
            .await?;
        for id in note_ids {
            if let Some(n) = pl_documents_write::softdelete::load_note(&mut tx, i64::from(id)).await? {
                notes.push(n);
            }
        }
        let cfi_ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM documents_customfieldinstance WHERE document_id = ANY($1) ORDER BY id")
            .bind(&all)
            .fetch_all(&mut *tx)
            .await?;
        for id in cfi_ids {
            if let Some(ci) = pl_documents_write::cfi::load(&mut tx, i64::from(id)).await? {
                let repr = match pl_documents_write::cfi::field_def(&mut tx, ci.field_id).await? {
                    Some(f) => auditlog::cfi_repr(&f.name, &f.data_type, f.extra_data.as_ref(), &ci),
                    None => String::new(),
                };
                cfis.push((ci, repr));
            }
        }
        let mut sorted: Vec<&pl_consumer::db::DocRow> = rows.iter().collect();
        sorted.sort_by_key(|r| r.id);
        for r in sorted {
            doc_reprs.push((r.clone(), pl_documents_write::docs::repr(&mut tx, r).await?));
        }
    }
    let ids64: Vec<i64> = all.iter().map(|i| i64::from(*i)).collect();
    crate::export::importer::cascade_delete(&mut tx, d, "documents.document", ids64).await?;
    if log.enabled {
        // post_delete (collector: per model descending by pk)
        for n in notes.iter().rev() {
            let ch = auditlog::diff(Some(&auditlog::note_fields(n)), None, &[], None);
            auditlog::write_diff(&mut tx, &log, "note", n.id, &n.note, auditlog::DELETE, ch).await?;
        }
        for (ci, repr) in cfis.iter().rev() {
            let ch = auditlog::diff(Some(&auditlog::cfi_fields(ci)), None, &[], None);
            auditlog::write_diff(&mut tx, &log, "customfieldinstance", ci.id, repr, auditlog::DELETE, ch).await?;
        }
        for (r, repr) in doc_reprs.iter().rev() {
            let ch = auditlog::diff(Some(&auditlog::document_fields(r)), None, auditlog::DOCUMENT_REVERSE, None);
            auditlog::write_diff(&mut tx, &log, "document", r.id, repr, auditlog::DELETE, ch).await?;
        }
    }
    if c.cfg.audit_log_enabled && !selected.is_empty() {
        sqlx::query(
            "DELETE FROM auditlog_logentry WHERE content_type_id = (SELECT id FROM django_content_type WHERE app_label='documents' AND model='document')
             AND object_id = ANY($1)",
        )
        .bind(selected.iter().map(|i| i64::from(*i)).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
    }
    let app_cfg = pl_files::db::app_config(&c.pool).await?;
    let remote_tiff = pl_files::db::remote_ocr_active(app_cfg.as_ref(), &c.cfg);
    let cleanups: Vec<Cleanup> = rows
        .iter()
        .map(|r| Cleanup {
            id: r.id,
            filename: r.filename.clone(),
            archive_filename: r.archive_filename.clone(),
            file_type: pl_files::naming::default_file_extension(&r.mime_type, remote_tiff && r.mime_type == "image/tiff").to_string(),
        })
        .collect();
    // PR-006: note the cleanups durably BEFORE the commit. A crash or a failed deletion afterwards
    // leaves them in the journal; if the commit fails, the documents still exist and the next run
    // drops the entries untouched.
    let journal = journal_path(&c.cfg.data_dir);
    if !cleanups.is_empty() {
        let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
        let mut noted = load_journal(&journal);
        noted.extend(cleanups.iter().cloned());
        store_journal(&journal, &noted)?;
    }
    tx.commit().await?;
    if !cleanups.is_empty() {
        let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
        let mut failed: Vec<i64> = Vec::new();
        for cu in &cleanups {
            let problems = cleanup_files(c, cu, false, false, false);
            if !problems.is_empty() {
                tracing::error!(
                    target: "paperless.tasks",
                    "Files of deleted document {} could not be removed, noted for the next run: {}",
                    cu.id,
                    problems.join("; ")
                );
                failed.push(cu.id);
            }
        }
        let left: Vec<Cleanup> =
            load_journal(&journal).into_iter().filter(|e| failed.contains(&e.id) || !cleanups.iter().any(|cu| cu.id == e.id)).collect();
        store_journal(&journal, &left)?;
    }
    tracing::info!(target: "paperless.tasks", "Deleted {} documents from trash", selected.len());
    Ok(selected.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-006: the cleanup journal survives a restart (file), is rewritten atomically and
    /// disappears when nothing is pending.
    #[test]
    fn cleanup_journal_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = journal_path(d.path());
        assert!(load_journal(&p).is_empty());
        let e = |id: i64| Cleanup { id, filename: Some(format!("{id:07}.pdf")), archive_filename: None, file_type: ".pdf".into() };
        store_journal(&p, &[e(1), e(2)]).unwrap();
        assert_eq!(load_journal(&p), vec![e(1), e(2)]);
        assert!(!p.with_extension("json.tmp").exists());
        store_journal(&p, &[e(2)]).unwrap();
        assert_eq!(load_journal(&p), vec![e(2)]);
        store_journal(&p, &[]).unwrap();
        assert!(!p.exists());
        store_journal(&p, &[]).unwrap();
        // a damaged journal never turns into deletions
        std::fs::write(&p, b"{not json").unwrap();
        assert!(load_journal(&p).is_empty());
    }
}
