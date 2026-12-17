//! Worker task `documents.tasks.build_share_link_bundle(bundle_id)` (W14) – runs in the
//! Rust worker (registered by pl-server).
//!
//! upstream: src/documents/tasks.py@v3.4.2 (`build_share_link_bundle`),
//! src/documents/bulk_download.py@v3.4.2 (`OriginalsOnlyStrategy`, `ArchiveOnlyStrategy`,
//! `_filename_only`), src/documents/models.py@v3.4.2 (`ShareLinkBundle.remove_file`).
//!
//! Flow as upstream, except that the old file is kept until the new one replaces it: status
//! `processing` + clear fields (not `file_path`), re-check the owner's current rights on the
//! documents (audit PR-140), write the documents (`bundle.documents.all()` = without deleted,
//! ordered by pk) into a ZIP_DEFLATED file in a private work directory below `SCRATCH_DIR`, move
//! it atomically over `SHARE_LINK_BUNDLE_DIR/<slug>.zip`, status `ready`.
//!
//! Errors (PaperRust, contract "Known differences" 13-17): every error after the status change
//! ends in a final status (never a bundle stuck in `processing`). A failed rebuild keeps the last
//! working ZIP and returns to `ready` with `last_error` set; without such a file the bundle is
//! `failed`. If the owner may no longer share all documents, the old ZIP is removed as well.
//! `last_error` = `{bundle_id, exception_type, message, reference, timestamp}` with a generic
//! message; paths and database texts only go to the server log (under the same reference).

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

use chrono::Utc;
use pl_core::AppState;
use pl_files::db::{self, DocRow};
use pl_files::docfile::{self, Ctx};
use pl_files::resolve;
use pl_files::zipw::{self, Method, ZipWriter};
use serde_json::{Map, Value, json};

pub const TASK_NAME: &str = crate::celery::BUILD_SHARE_LINK_BUNDLE;

/// Error like a Python exception (`exc.__class__.__name__`, `str(exc)`). What
/// [`build_share_link_bundle`] returns carries a generic `message` (audit PR-149); the technical
/// text stays in the server log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFailure {
    pub exception_type: String,
    pub message: String,
}

/// `exception_type` when the owner may no longer share the bundle's documents.
pub const PERMISSION_DENIED: &str = "PermissionDenied";

impl TaskFailure {
    fn new(t: &str, m: impl Into<String>) -> Self {
        TaskFailure { exception_type: t.into(), message: m.into() }
    }
}

impl From<sqlx::Error> for TaskFailure {
    fn from(e: sqlx::Error) -> Self {
        pl_core::dbconn::note_error(&e);
        TaskFailure::new("OperationalError", e.to_string())
    }
}

/// Argument `bundle_id` (kwarg or `args[0]`).
pub fn bundle_id_arg(args: &[Value], kwargs: &Map<String, Value>) -> Result<i64, TaskFailure> {
    let v = kwargs.get("bundle_id").or_else(|| args.first());
    match v {
        None => Err(TaskFailure::new("TypeError", "build_share_link_bundle() missing 1 required positional argument: 'bundle_id'")),
        Some(Value::Number(n)) => {
            n.as_i64().ok_or_else(|| TaskFailure::new("ValueError", format!("Field 'id' expected a number but got {n}.")))
        }
        Some(Value::String(s)) => {
            s.trim().parse::<i64>().map_err(|_| TaskFailure::new("ValueError", format!("Field 'id' expected a number but got '{s}'.")))
        }
        Some(other) => Err(TaskFailure::new("TypeError", format!("Field 'id' expected a number but got {other}."))),
    }
}

/// Python text of an `OSError` from `zipf.write`/`shutil.move`.
fn io_failure(e: &std::io::Error, path: &Path) -> TaskFailure {
    let p = path.display();
    match e.kind() {
        std::io::ErrorKind::NotFound => TaskFailure::new("FileNotFoundError", format!("[Errno 2] No such file or directory: '{p}'")),
        std::io::ErrorKind::PermissionDenied => TaskFailure::new("PermissionError", format!("[Errno 13] Permission denied: '{p}'")),
        _ => TaskFailure::new("OSError", e.to_string()),
    }
}

struct Planned {
    src: PathBuf,
    name: String,
    /// media directory `src` was built from (checked again with links resolved, audit PR-123)
    root: PathBuf,
    doc_id: i64,
}

/// `strategy.add_document(document)` for all documents (originals or archive version).
async fn plan(cx: Ctx<'_>, docs: &[DocRow], archive_strategy: bool) -> Result<Vec<Planned>, TaskFailure> {
    let mut names: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(docs.len());
    for doc in docs {
        let archive = archive_strategy && doc.has_archive_version();
        let src = if archive { docfile::archive_path(cx, doc) } else { docfile::source_path(cx, doc).await? };
        let Some(src) = src else {
            return Err(TaskFailure::new("ValueError", format!("path of document {} rejected", doc.id)));
        };
        let context = resolve::root_of(cx.db, doc).await?;
        let mut counter = 0u32;
        let name = loop {
            let candidate = docfile::public_filename(cx, doc, &context, archive, counter).await?;
            if names.contains(&zipw::normalize_arcname(&candidate)) {
                counter += 1;
            } else {
                break candidate;
            }
        };
        names.insert(zipw::normalize_arcname(&name));
        let root = if archive { cx.cfg.archive_dir.clone() } else { cx.cfg.originals_dir.clone() };
        out.push(Planned { src, name, root, doc_id: doc.id });
    }
    Ok(out)
}

/// `exception_type` when the bundle's source files exceed the byte limit (audit 2026-12 C).
pub const BUNDLE_TOO_LARGE: &str = "BundleTooLarge";

/// Source byte limit of one bundle: `PAPERRUST_BULK_DOWNLOAD_MAX_BYTES` (same setting and
/// default as the bulk download, read live), `0` = unlimited.
pub fn max_source_bytes(value: Option<&str>) -> u64 {
    value.map(str::trim).filter(|s| !s.is_empty()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(pl_files::bulk::DEFAULT_MAX_BYTES)
}

/// Sum of the source file sizes (metadata only) checked against `limit` before anything is
/// written; `0` = no limit. A file that cannot be inspected is left to the writer's error.
fn check_source_bytes(planned: &[Planned], limit: u64) -> Result<(), TaskFailure> {
    if limit == 0 {
        return Ok(());
    }
    let mut total = 0u64;
    for p in planned {
        total = total.saturating_add(std::fs::metadata(&p.src).map(|m| m.len()).unwrap_or(0));
        if total > limit {
            return Err(TaskFailure::new(
                BUNDLE_TOO_LARGE,
                format!("source files exceed {limit} bytes (PAPERRUST_BULK_DOWNLOAD_MAX_BYTES)"),
            ));
        }
    }
    Ok(())
}

/// Write the ZIP (ZIP_DEFLATED) through the handle the temp file was created with (audit
/// PR-148: the name is never opened a second time).
fn write_zip(planned: &[Planned], file: File, tmp_path: &Path, tz: chrono_tz::Tz) -> Result<(), TaskFailure> {
    let mut z = ZipWriter::new(file, Method::Deflated, tz);
    for p in planned {
        // audit PR-123: a stored name that leaves its media directory through a link is not handed out
        if !pl_core::safepath::readable_within(&p.root, &p.src) {
            return Err(TaskFailure::new("ValueError", format!("path of document {} rejected", p.doc_id)));
        }
        z.write_file(&p.src, &p.name).map_err(|e| io_failure(&e, &p.src))?;
    }
    let file = z.finish().map_err(|e| io_failure(&e, tmp_path))?;
    file.sync_all().map_err(|e| io_failure(&e, tmp_path))?;
    Ok(())
}

/// Private work directory below `SCRATCH_DIR` with the (still empty) ZIP in it; removed on drop.
/// Audit PR-148: `SCRATCH_DIR` may be shared with other local accounts. The directory is created
/// exclusively (an existing name, also a link, is an error) with mode 0700 and the file
/// exclusively with mode 0600 on Unix, so nobody else can read the archive or swap the path.
struct WorkDir {
    dir: PathBuf,
    zip: PathBuf,
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn create_private_dir(p: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(p)
}

fn create_private_file(p: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

/// Replacement for upstream's `mkstemp(suffix=".zip", dir=SCRATCH_DIR)`.
fn mkstemp(scratch: &Path) -> Result<(WorkDir, File), TaskFailure> {
    std::fs::create_dir_all(scratch).map_err(|e| io_failure(&e, scratch))?;
    for _ in 0..16 {
        let dir = scratch.join(format!("paperrust-bundle-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]));
        match create_private_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_failure(&e, &dir)),
        }
        let work = WorkDir { zip: dir.join("bundle.zip"), dir };
        let file = create_private_file(&work.zip).map_err(|e| io_failure(&e, &work.zip))?;
        return Ok((work, file));
    }
    Err(TaskFailure::new("FileExistsError", "No usable temporary directory name found"))
}

/// A slug the worker turns into a file name: what `get_random_string(50)` produces (ASCII
/// letters/digits; `_` as in the share URL pattern `\w+`), at most 50 characters, no Windows
/// device name. Audit PR-141: rows that came in through an import or an old system are not
/// trusted; anything else (separators, dots, drive letters, …) is refused before a path is built.
pub fn is_safe_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 50
        && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !pl_core::safepath::is_windows_device_name(slug)
}

/// `SHARE_LINK_BUNDLE_DIR/<slug>.zip` as (file name, absolute path). The directory is created
/// and resolved (links followed) first; the file is a single checked component directly in it,
/// so the target cannot leave the configured root (audit PR-141).
fn bundle_target(out_dir: &Path, slug: &str) -> Result<(String, PathBuf), TaskFailure> {
    if !is_safe_slug(slug) {
        return Err(TaskFailure::new("ValueError", "share link bundle slug is not a safe file name"));
    }
    std::fs::create_dir_all(out_dir).map_err(|e| io_failure(&e, out_dir))?;
    let root = out_dir.canonicalize().map_err(|e| io_failure(&e, out_dir))?;
    let file_name = format!("{slug}.zip");
    let Some(final_path) = pl_core::safepath::safe_join(&root, &file_name) else {
        return Err(TaskFailure::new("ValueError", "share link bundle slug is not a safe file name"));
    };
    if final_path.parent() != Some(root.as_path()) {
        return Err(TaskFailure::new("ValueError", "share link bundle target leaves the bundle directory"));
    }
    // A directory (or a link to one) at the target would make `rename` move the ZIP into it.
    if std::fs::metadata(&final_path).is_ok_and(|m| m.is_dir()) {
        return Err(TaskFailure::new("ValueError", "share link bundle target is a directory"));
    }
    Ok((file_name, final_path))
}

/// Build and move the file; returns (`file_path`, `size_bytes`).
async fn build(state: &AppState, slug: &str, docs: &[DocRow], archive_strategy: bool) -> Result<(String, i64), TaskFailure> {
    let cfg = state.config();
    // Checked before anything is written.
    if !is_safe_slug(slug) {
        return Err(TaskFailure::new("ValueError", "share link bundle slug is not a safe file name"));
    }
    let planned = plan(Ctx::new(state), docs, archive_strategy).await?;
    // Audit 2026-12 C: bounded size per bundle, checked before the scratch file exists.
    let limit = max_source_bytes(pl_core::config::var("PAPERRUST_BULK_DOWNLOAD_MAX_BYTES").as_deref());
    let planned = tokio::task::spawn_blocking(move || check_source_bytes(&planned, limit).map(|()| planned))
        .await
        .map_err(|e| TaskFailure::new("RuntimeError", e.to_string()))??;
    let (work, file) = mkstemp(&cfg.scratch_dir)?;
    let (tmp_owned, tz) = (work.zip.clone(), cfg.tz);
    tokio::task::spawn_blocking(move || write_zip(&planned, file, &tmp_owned, tz))
        .await
        .map_err(|e| TaskFailure::new("RuntimeError", e.to_string()))??;
    let (file_name, final_path) = bundle_target(&cfg.share_link_bundle_dir, slug)?;
    install_zip(&work.zip, &final_path)?;
    let size = std::fs::metadata(&final_path).map_err(|e| io_failure(&e, &final_path))?.len();
    Ok((file_name, size as i64))
}

/// Puts the finished ZIP at `final_path`, replacing an existing file atomically (rename over
/// it), so the previous ZIP stays intact until the new one is complete. Upstream unlinks the old
/// file first and then `shutil.move`s (a window without a file; on a failed copy the share is
/// gone). Across file systems the ZIP is first copied next to the target (into a newly created
/// file, never through an existing name), then renamed.
fn install_zip(tmp: &Path, final_path: &Path) -> Result<(), TaskFailure> {
    if std::fs::rename(tmp, final_path).is_ok() {
        return Ok(());
    }
    let dir = final_path.parent().unwrap_or_else(|| Path::new("."));
    let name = final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = dir.join(format!(".{name}.part-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let copied = (|| -> std::io::Result<()> {
        let mut src = File::open(tmp)?;
        let mut dst = create_private_file(&part)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.sync_all()
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&part);
        return Err(io_failure(&e, tmp));
    }
    if let Err(e) = std::fs::rename(&part, final_path) {
        let _ = std::fs::remove_file(&part);
        return Err(io_failure(&e, final_path));
    }
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

/// SQL of the linked, non-deleted documents of a bundle that are **not** in `permitted_sql`.
fn denied_documents_sql(permitted_sql: &str) -> String {
    format!(
        "SELECT COUNT(*)::int8 FROM documents_sharelinkbundle_documents t JOIN documents_document d ON d.id = t.document_id \
         WHERE t.sharelinkbundle_id = $1::int8 AND d.deleted_at IS NULL AND d.id NOT IN ({permitted_sql})"
    )
}

fn denied(detail: impl Into<String>) -> TaskFailure {
    TaskFailure::new(PERMISSION_DENIED, detail)
}

/// Audit PR-140: the bundle is handed to people without an account, so every build re-checks
/// what the creator may share **now** (same rule as on create: model permission
/// `documents.view_document` plus `permitted_document_ids`, versions via their root document).
/// A bundle without an owner, with an inactive owner or with at least one document the owner may
/// no longer see is not built at all.
async fn authorize_owner(db: &sqlx::PgPool, bundle_id: i64, owner_id: Option<i64>) -> Result<(), TaskFailure> {
    let Some(owner_id) = owner_id else {
        return Err(denied("bundle has no owner; nobody to authorize the documents"));
    };
    let Some(owner) = pl_authz::user::load_user_by_id(db, owner_id).await? else {
        return Err(denied(format!("owner {owner_id} no longer exists")));
    };
    if !owner.is_active || !owner.has_perm("documents.view_document") {
        return Err(denied(format!("owner {owner_id} is inactive or lacks documents.view_document")));
    }
    let permitted =
        pl_authz::objects::permitted_document_ids(Some(&owner), "view_document", false).to_string(sea_query::PostgresQueryBuilder);
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(&*denied_documents_sql(&permitted))).bind(bundle_id).fetch_one(db).await?;
    if n > 0 {
        return Err(denied(format!("owner {owner_id} may no longer view {n} document(s) of the bundle")));
    }
    Ok(())
}

/// Everything between "status = processing" and the final status update.
async fn authorize_and_build(
    state: &AppState,
    bundle_id: i64,
    slug: &str,
    file_version: &str,
    owner_id: Option<i64>,
) -> Result<(String, i64), TaskFailure> {
    let db = state.db();
    if !is_safe_slug(slug) {
        return Err(TaskFailure::new("ValueError", "share link bundle slug is not a safe file name"));
    }
    authorize_owner(db, bundle_id, owner_id).await?;
    // bundle.documents.all().order_by("pk") – default manager (without soft-deleted documents)
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT d.id::int8 FROM documents_sharelinkbundle_documents t JOIN documents_document d ON d.id = t.document_id \
         WHERE t.sharelinkbundle_id = $1::int8 AND d.deleted_at IS NULL ORDER BY d.id",
    )
    .bind(bundle_id)
    .fetch_all(db)
    .await?;
    let mut docs = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(d) = db::load_doc(db, id, false).await? {
            docs.push(d);
        }
    }
    build(state, slug, &docs, file_version == "archive").await
}

/// Text for API readers (`last_error.message`, task result): the kind of problem only.
fn public_message(exception_type: &str) -> &'static str {
    match exception_type {
        PERMISSION_DENIED => "The owner of this bundle may no longer share all of its documents.",
        "FileNotFoundError" => "A file needed for the bundle is missing.",
        "PermissionError" => "A file needed for the bundle could not be accessed.",
        "OperationalError" => "A database error occurred while building the bundle.",
        BUNDLE_TOO_LARGE => "The documents of this bundle are larger than the bundle size limit. Create a bundle with fewer documents.",
        _ => "The bundle could not be built.",
    }
}

/// Audit PR-149: logs the technical failure under a fresh reference and returns the failure that
/// may leave the server (generic message + that reference) together with the reference.
fn publish(bundle_id: i64, f: &TaskFailure) -> (TaskFailure, String) {
    let reference = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    tracing::error!(target: "paperless.tasks",
        "Failed to build share link bundle {bundle_id} (reference {reference}): {}: {}", f.exception_type, f.message);
    let message = format!("{} (reference {reference})", public_message(&f.exception_type));
    (TaskFailure::new(&f.exception_type, message), reference)
}

/// The previous ZIP of the bundle, if it is still a regular file inside the bundle directory:
/// (size, modification time).
fn previous_zip(bundle_dir: &Path, file_path: &str) -> Option<(i64, chrono::DateTime<Utc>)> {
    let abs = crate::bundles::confined_file(bundle_dir, file_path)?;
    let meta = std::fs::metadata(abs).ok()?;
    let built = meta.modified().ok().map(chrono::DateTime::<Utc>::from).unwrap_or_else(Utc::now);
    Some((i64::try_from(meta.len()).ok()?, built))
}

/// Final status after a failed build (audit PR-146/PR-147).
async fn record_failure(state: &AppState, bundle_id: i64, old_file_path: &str, public: &TaskFailure, reference: &str) {
    let db = state.db();
    let dir = &state.config().share_link_bundle_dir;
    let last_error = json!({
        "bundle_id": bundle_id,
        "exception_type": public.exception_type,
        "message": public.message,
        "reference": reference,
        "timestamp": pl_core::datetime::python_isoformat(&Utc::now()),
    });
    let revoked = public.exception_type == PERMISSION_DENIED;
    let keep = if revoked { None } else { previous_zip(dir, old_file_path) };
    let res = match keep {
        // The last working ZIP stays the download; the failed rebuild is visible in `last_error`.
        Some((size, built_at)) => {
            sqlx::query(
                "UPDATE documents_sharelinkbundle SET status = 'ready', last_error = $2, size_bytes = $3, built_at = $4 \
                 WHERE id = $1::int8",
            )
            .bind(bundle_id)
            .bind(&last_error)
            .bind(size)
            .bind(built_at)
            .execute(db)
            .await
        }
        None => {
            sqlx::query("UPDATE documents_sharelinkbundle SET status = 'failed', last_error = $2, file_path = '' WHERE id = $1::int8")
                .bind(bundle_id)
                .bind(&last_error)
                .execute(db)
                .await
        }
    };
    if let Err(e) = &res {
        pl_core::dbconn::note_error(e);
        tracing::error!(target: "paperless.tasks",
            "Share link bundle {bundle_id}: final status after the failed build not saved (reference {reference}): {e}");
    }
    // The file goes only after the row no longer points to it; a revoked share loses its file in
    // any case (the row then still says `processing`, which is never served).
    if keep.is_none() && (res.is_ok() || revoked) {
        crate::bundles::remove_file(dir, old_file_path);
    }
}

/// `exception_type` of a build whose bundle row disappeared before the result could be saved.
pub const BUNDLE_GONE: &str = "DoesNotExist";

/// Audit PR-412: remove a ZIP that was installed for a bundle whose row no longer exists.
fn discard_orphan_zip(bundle_dir: &Path, file_name: &str) {
    crate::bundles::remove_file(bundle_dir, file_name);
}

/// `build_share_link_bundle(bundle_id)`. `Ok(())` also if the bundle no longer exists
/// (upstream: warning, `return`).
pub async fn build_share_link_bundle(state: &AppState, bundle_id: i64) -> Result<(), TaskFailure> {
    let db = state.db();
    let early = |e: sqlx::Error| publish(bundle_id, &TaskFailure::from(e)).0;
    let row: Option<(String, String, String, Option<i64>)> =
        sqlx::query_as("SELECT slug, file_version, file_path, owner_id::int8 FROM documents_sharelinkbundle WHERE id = $1::int8")
            .bind(bundle_id)
            .fetch_optional(db)
            .await
            .map_err(early)?;
    let Some((slug, file_version, file_path, owner_id)) = row else {
        tracing::warn!(target: "paperless.tasks", "Share link bundle {bundle_id} no longer exists.");
        return Ok(());
    };
    // PaperRust: the old ZIP (and `file_path`) stay until the new one replaces it (upstream
    // removes it here); the share answers 202 while `processing` anyway. If this update fails the
    // bundle keeps its previous status (`pending`), which a rebuild accepts.
    let claimed = sqlx::query(
        "UPDATE documents_sharelinkbundle SET status = 'processing', last_error = NULL, size_bytes = NULL, \
         built_at = NULL WHERE id = $1::int8",
    )
    .bind(bundle_id)
    .execute(db)
    .await
    .map_err(early)?;
    // Audit PR-412: the expiry cleanup may have removed the bundle since the SELECT above; then
    // there is nothing to build (same outcome as "no longer exists").
    if claimed.rows_affected() == 0 {
        tracing::warn!(target: "paperless.tasks", "Share link bundle {bundle_id} no longer exists.");
        return Ok(());
    }

    // From here on every error ends in `record_failure` (audit PR-146).
    let mut result = authorize_and_build(state, bundle_id, &slug, &file_version, owner_id).await;
    if let Ok((file_name, size)) = &result {
        let saved = sqlx::query(
            "UPDATE documents_sharelinkbundle SET file_path = $2, size_bytes = $3, status = 'ready', \
             built_at = $4, last_error = NULL WHERE id = $1::int8",
        )
        .bind(bundle_id)
        .bind(file_name)
        .bind(size)
        .bind(Utc::now())
        .execute(db)
        .await;
        match saved {
            Err(e) => result = Err(TaskFailure::from(e)),
            // Audit PR-412: the row vanished while the ZIP was built (expiry cleanup, deletion).
            // The cleanup removes file and row under its row lock, so the ZIP installed a moment
            // ago belongs to no bundle any more: take it away again and do not report success.
            Ok(r) if r.rows_affected() == 0 => {
                discard_orphan_zip(&state.config().share_link_bundle_dir, file_name);
                let gone =
                    TaskFailure::new(BUNDLE_GONE, "The share link bundle was removed while it was being built; no file was left behind.");
                tracing::warn!(target: "paperless.tasks", "Share link bundle {bundle_id} was removed during the build; discarded the new ZIP");
                return Err(gone);
            }
            Ok(_) => {}
        }
    }
    match result {
        Ok((file_name, _)) => {
            if !file_path.is_empty() && file_path != file_name {
                crate::bundles::remove_file(&state.config().share_link_bundle_dir, &file_path);
            }
            tracing::info!(target: "paperless.tasks", "Built share link bundle {bundle_id}");
            Ok(())
        }
        Err(f) => {
            let (public, reference) = publish(bundle_id, &f);
            record_failure(state, bundle_id, &file_path, &public, &reference).await;
            Err(public)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit 2026-12 C: a bundle above the source byte limit is refused before the ZIP is
    /// written; `0` means no limit; the setting falls back to the bulk-download default.
    #[test]
    fn source_byte_limit() {
        let dir = std::env::temp_dir().join(format!("plfv-limit-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.pdf");
        std::fs::write(&f, vec![0u8; 600]).unwrap();
        let p = |n: i64| Planned { src: f.clone(), name: format!("{n}.pdf"), root: dir.clone(), doc_id: n };
        let planned = vec![p(1), p(2)];
        assert!(check_source_bytes(&planned, 1200).is_ok());
        assert_eq!(check_source_bytes(&planned, 1199).unwrap_err().exception_type, BUNDLE_TOO_LARGE);
        assert!(check_source_bytes(&planned, 0).is_ok());
        assert_eq!(max_source_bytes(None), pl_files::bulk::DEFAULT_MAX_BYTES);
        assert_eq!(max_source_bytes(Some(" 5 ")), 5);
        assert_eq!(max_source_bytes(Some("x")), pl_files::bulk::DEFAULT_MAX_BYTES);
        assert!(public_message(BUNDLE_TOO_LARGE).contains("size limit"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bundle_id_argument() {
        let kw: Map<String, Value> = json!({"bundle_id": 5}).as_object().unwrap().clone();
        assert_eq!(bundle_id_arg(&[], &kw), Ok(5));
        assert_eq!(bundle_id_arg(&[json!(7)], &Map::new()), Ok(7));
        assert_eq!(bundle_id_arg(&[json!("8")], &Map::new()), Ok(8));
        assert_eq!(bundle_id_arg(&[], &Map::new()).unwrap_err().exception_type, "TypeError");
        assert_eq!(bundle_id_arg(&[json!("x")], &Map::new()).unwrap_err().exception_type, "ValueError");
    }

    /// Audit PR-412: a ZIP installed for a bundle that vanished meanwhile is removed again; other
    /// files of the bundle directory stay.
    #[test]
    fn orphan_zip_is_discarded() {
        let dir = std::env::temp_dir().join(format!("plfv-orphan-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("abc.zip"), b"zip").unwrap();
        std::fs::write(dir.join("other.zip"), b"keep").unwrap();
        discard_orphan_zip(&dir, "abc.zip");
        assert!(!dir.join("abc.zip").exists());
        assert!(dir.join("other.zip").exists());
        // a name that would leave the directory is not followed
        discard_orphan_zip(&dir, "../other.zip");
        assert!(dir.join("other.zip").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn io_errors_like_python() {
        let e = std::io::Error::from(std::io::ErrorKind::NotFound);
        let f = io_failure(&e, Path::new("/m/o/1.pdf"));
        assert_eq!(f.exception_type, "FileNotFoundError");
        assert_eq!(f.message, "[Errno 2] No such file or directory: '/m/o/1.pdf'");
    }

    /// Review: the old ZIP was deleted before the new one was in place; a failed move left no
    /// file at all. Now a failed install keeps the old ZIP, a successful one replaces it.
    #[test]
    fn install_zip_keeps_old_file_on_failure_and_replaces_on_success() {
        let dir = std::env::temp_dir().join(format!("pl-fv-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let final_path = dir.join("slug.zip");
        std::fs::write(&final_path, b"old").unwrap();
        let missing = dir.join("does-not-exist.zip");
        assert!(install_zip(&missing, &final_path).is_err());
        assert_eq!(std::fs::read(&final_path).unwrap(), b"old");
        let tmp = dir.join("tmp1.zip");
        std::fs::write(&tmp, b"new").unwrap();
        install_zip(&tmp, &final_path).unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), b"new");
        assert!(!tmp.exists());
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("slug.zip")], "no leftover part files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audit PR-148: the ZIP is written through the handle of an exclusively created file in a
    /// private directory that disappears afterwards.
    #[test]
    fn mkstemp_creates_private_work_dir() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("pl-fv-mkstemp-{}", std::process::id()));
        let (a, mut fa) = mkstemp(&dir).unwrap();
        let (b, fb) = mkstemp(&dir).unwrap();
        drop(fb);
        assert_ne!(a.dir, b.dir);
        assert!(a.zip.extension().is_some_and(|e| e == "zip"));
        assert_eq!(a.zip.parent(), Some(a.dir.as_path()));
        fa.write_all(b"zip").unwrap();
        drop(fa);
        assert_eq!(std::fs::read(&a.zip).unwrap(), b"zip");
        // the name cannot be taken a second time
        assert!(create_private_file(&a.zip).is_err());
        assert!(create_private_dir(&a.dir).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a.dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&a.zip).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let gone = a.dir.clone();
        drop(a);
        assert!(!gone.exists(), "work directory removed on drop");
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audit PR-141: only slugs as the API generates them become a file name.
    #[test]
    fn slug_must_be_a_plain_name() {
        assert!(is_safe_slug("aB3_x"));
        assert!(is_safe_slug(&"a".repeat(50)));
        for bad in [
            "",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "C:x",
            "a.b",
            "a b",
            "a-b",
            "x\0",
            "/abs",
            "..\\..\\evil",
            "nul",
            "COM1",
            "ä",
            &"a".repeat(51),
        ] {
            assert!(!is_safe_slug(bad), "{bad:?}");
        }
    }

    #[test]
    fn bundle_target_stays_in_the_bundle_dir() {
        let dir = std::env::temp_dir().join(format!("pl-fv-target-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("bundles");
        let (name, path) = bundle_target(&out, "abc123").unwrap();
        assert_eq!(name, "abc123.zip");
        assert_eq!(path.parent(), Some(out.canonicalize().unwrap().as_path()));
        for bad in ["../evil", "..", "a/b", "a\\b", "C:evil", "sub/../../evil", ""] {
            let e = bundle_target(&out, bad).unwrap_err();
            assert_eq!(e.exception_type, "ValueError", "{bad:?}");
        }
        assert!(!dir.join("evil.zip").exists());
        // a directory at the target is refused instead of moving the ZIP into it
        std::fs::create_dir_all(out.join("isdir.zip")).unwrap();
        assert!(bundle_target(&out, "isdir").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audit PR-149: what leaves the server names the kind of error and a reference, never the
    /// path or the database text.
    #[test]
    fn published_failure_has_no_internals() {
        let e = std::io::Error::from(std::io::ErrorKind::NotFound);
        let internal = io_failure(&e, Path::new("/srv/media/documents/originals/secret.pdf"));
        let (public, reference) = publish(7, &internal);
        assert_eq!(public.exception_type, "FileNotFoundError");
        assert!(!public.message.contains("/srv") && !public.message.contains("secret"));
        assert!(public.message.contains(&reference) && reference.len() == 12);
        let db = TaskFailure::new("OperationalError", "error returned from database: relation \"x\" does not exist");
        let (public, _) = publish(7, &db);
        assert!(!public.message.contains("relation"));
        let (public, _) = publish(7, &denied("owner 5 may no longer view 2 document(s) of the bundle"));
        assert_eq!(public.exception_type, PERMISSION_DENIED);
        assert!(!public.message.contains("owner 5"));
    }

    /// Audit PR-140: the build counts linked documents outside the owner's current permission set.
    #[test]
    fn denied_documents_query_uses_current_permissions() {
        let sql = denied_documents_sql("SELECT 1");
        assert!(sql.contains("d.id NOT IN (SELECT 1)") && sql.contains("d.deleted_at IS NULL"));
        assert!(sql.contains("t.sharelinkbundle_id = $1::int8"));
    }

    /// Audit PR-147: the previous ZIP is only taken from inside the bundle directory.
    #[test]
    fn previous_zip_is_confined() {
        let dir = std::env::temp_dir().join(format!("pl-fv-prev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("bundles");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.zip"), b"12345").unwrap();
        std::fs::write(dir.join("outside.zip"), b"1").unwrap();
        assert_eq!(previous_zip(&out, "a.zip").map(|p| p.0), Some(5));
        assert!(previous_zip(&out, "../outside.zip").is_none());
        assert!(previous_zip(&out, "").is_none());
        assert!(previous_zip(&out, "missing.zip").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
