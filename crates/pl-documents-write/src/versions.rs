// upstream: src/documents/views.py@v3.4.2 (DocumentViewSet.update_version, _get_root_doc_for_version_action,
//           _get_version_doc_for_root, delete_version, update_version_label),
//           src/documents/serialisers.py@v3.4.2 (DocumentVersionSerializer, DocumentVersionLabelSerializer,
//           PostDocumentSerializer.validate_document), src/documents/versioning.py@v3.4.2
//           (get_root_document, versions_newest_first), src/documents/permissions.py@v3.4.2
//           (PaperlessObjectPermissions, has_perms_owner_aware), rest_framework/fields.py (FileField,
//           CharField, Field.get_value), rest_framework/utils/encoders.py (JSONEncoder: datetime)
//
//! Document versions:
//!
//! * `POST /api/documents/{id}/update_version/` – upload a new version (multipart, `consume_file`
//!   with `root_document_id` via the PaperRust queue; without it → Django).
//! * `DELETE /api/documents/{id}/versions/{version_id}/` – delete a version.
//! * `PATCH /api/documents/{id}/versions/{version_id}/` – change the version label.

use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

use pl_authz::AuthUser;
use pl_authz::models::DOCUMENT;
use pl_authz::perms::{ObjRef, has_perms_owner_aware};
use pl_consumer::db::DocRow;
use pl_core::{AppState, RequestContext};

use crate::actions::{char_field, explicit_actor};
use crate::audit::RequestMeta;
use crate::auditlog;
use crate::docs;
use crate::drf::{self, Errors};
use crate::error::{ApiError, ApiResult};
use crate::files::MediaCfg;
use crate::update::{log_ctx, parse_pk};
use crate::views::Peer;

/// `settings.CONSUMER_PDF_RECOVERABLE_MIME_TYPES`.
const PDF_RECOVERABLE_MIME_TYPES: &[&str] = &["application/octet-stream"];
/// Django `DATA_UPLOAD_MAX_NUMBER_FILES`.
const MAX_NUMBER_FILES: usize = 100;
/// Django `DATA_UPLOAD_MAX_NUMBER_FIELDS` (default, not overridden by paperless): most non-file
/// parts of one multipart request (audit PR-240, same value as `pl-server/src/upload.rs`).
const MAX_NUMBER_FIELDS: usize = 1000;

fn not_found() -> ApiError {
    ApiError::Core(pl_core::ApiError::not_found())
}

fn auth_err(e: pl_authz::AuthError) -> ApiError {
    ApiError::Core(e.into())
}

fn drf_ok(ctx: &RequestContext, v: Value) -> Response {
    pl_core::Drf::ok(v).indent(ctx.negotiation.indent).into_response()
}

/// DRF `JSONEncoder` for an aware `datetime` in UTC: `isoformat()` with `+00:00` → `Z`.
pub fn drf_encode_datetime(t: &DateTime<Utc>) -> String {
    let n = t.naive_utc();
    if n.and_utc().timestamp_subsec_micros() == 0 {
        n.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        n.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
    }
}

/// `Document.objects.select_related(...).get(pk=pk)` + `get_root_document(...)`.
async fn root_for_action(conn: &mut PgConnection, pk: &str) -> ApiResult<DocRow> {
    // Django: get(pk="abc") → ValueError (500); missing → Http404
    let Some(id) = parse_pk(pk) else {
        return Err(ApiError::Uncaught(format!("Field 'id' expected a number but got '{pk}'.")));
    };
    let Some(doc) = docs::load_live(conn, id).await? else { return Err(not_found()) };
    get_root_document(conn, doc).await
}

/// `get_root_document(doc)`: via `doc.root_document` (base manager, also in the trash).
async fn get_root_document(conn: &mut PgConnection, doc: DocRow) -> ApiResult<DocRow> {
    match doc.root_document_id {
        None => Ok(doc),
        Some(r) => Ok(docs::load_global(conn, r).await?.unwrap_or(doc)),
    }
}

/// `_get_version_doc_for_root`.
async fn version_for_root(conn: &mut PgConnection, root: &DocRow, version_id: &str) -> ApiResult<DocRow> {
    let Some(vid) = version_id.parse::<i64>().ok().filter(|v| i32::try_from(*v).is_ok()) else { return Err(not_found()) };
    let Some(v) = docs::load_live(conn, vid).await? else { return Err(not_found()) };
    if v.id != root.id && v.root_document_id != Some(root.id) {
        return Err(not_found());
    }
    Ok(v)
}

async fn owner_aware(state: &AppState, auth: &AuthUser, perm: &str, root: &DocRow) -> ApiResult<bool> {
    has_perms_owner_aware(state.db(), Some(auth.user()), perm, &DOCUMENT, ObjRef { id: root.id, owner_id: root.owner_id })
        .await
        .map_err(auth_err)
}

/// `Document.objects.filter(pk=root.pk).update(modified=now)`.
async fn touch_root(conn: &mut PgConnection, root_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE documents_document SET modified = $2 WHERE id = $1 AND deleted_at IS NULL")
        .bind(root_id as i32)
        .bind(docs::now_micros())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `document_updated.send(document=root)`, part 1 with the held connection: "document
/// updated" workflows and WebSocket. Part 2 ([`document_updated_finish`]) fetches connections itself and
/// runs only after the held one has been returned (FINDINGS B2: no second pool connection while
/// one is held).
async fn document_updated(
    state: &AppState,
    conn: &mut PgConnection,
    lctx: &auditlog::LogCtx,
    root_id: i64,
) -> ApiResult<crate::workflows::RunOutcome> {
    let media = MediaCfg::from_config(&state.live_config());
    let outcome = crate::workflows::run_updated(conn, lctx, &media, *state.tz(), root_id).await?;
    crate::hooks::send_websocket_document_updated(state, conn, root_id).await;
    Ok(outcome)
}

/// Part 2 of `document_updated`: enqueue AI tasks, further receivers (pl-ai).
async fn document_updated_finish(state: &AppState, outcome: &crate::workflows::RunOutcome, root_id: i64) {
    crate::workflows::enqueue_outcome(state, outcome).await;
    crate::hooks::document_updated(state, root_id).await;
}

// ------------------------------------------------------------------ DELETE versions/{id}/

/// DELETE /api/documents/{id}/versions/{version_id}/
pub async fn delete_version_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Peer(peer): Peer,
    Path((pk, version_id)): Path<(String, String)>,
) -> Response {
    match delete_version(&state, &ctx, &auth, peer, &pk, &version_id).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn delete_version(
    state: &AppState,
    ctx: &RequestContext,
    auth: &AuthUser,
    peer: Option<std::net::SocketAddr>,
    pk: &str,
    version_id: &str,
) -> ApiResult<Response> {
    // url_path=r"versions/(?P<version_id>\d+)": otherwise no match in Django's URL configuration
    // (upstream falls through to the catch-all index view); PaperRust answers like any other
    // `/api/` path without a route (JSON 404, docs/contract/pl-documents-write.md).
    if !is_version_id(version_id) {
        return Err(no_route());
    }
    auth.context().require_model_perms(&DOCUMENT).map_err(auth_err)?;
    // FINDINGS B2: hold the connection only in sections; permission check, search index and queue
    // fetch their own connections.
    let root = {
        let mut conn = state.db().acquire().await?;
        root_for_action(&mut conn, pk).await?
    };
    if !owner_aware(state, auth, "delete_document", &root).await? {
        return Err(ApiError::ForbiddenText("Insufficient permissions"));
    }
    let version = {
        let mut conn = state.db().acquire().await?;
        version_for_root(&mut conn, &root, version_id).await?
    };
    if version.id == root.id {
        return Err(ApiError::BadRequestText("Cannot delete the root/original version. Delete the document instead.".into()));
    }
    let lctx = log_ctx(state, ctx, auth, peer);
    let media = MediaCfg::from_config(&state.live_config());
    let meta = RequestMeta::for_state(state, &ctx.headers, peer);
    let actor = explicit_actor(state, auth.user().id, &meta);
    let (current, outcome) = {
        let mut conn = state.db().acquire().await?;
        // Lock order as when ingesting a version: root document, then version (s3 follow-up
        // to FINDINGS B1); complete transaction, retried on 40P01/40001.
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            match delete_version_tx(&mut conn, &lctx, &media, &actor, &root, version.id).await {
                Err(e) if e.is_retryable() && attempt < pl_consumer::db::MAX_ATTEMPTS => {
                    tokio::time::sleep(pl_consumer::db::retry_backoff(attempt)).await;
                }
                r => break r?,
            }
        }
        // versions_newest_first(Document.objects.filter(Q(id=root) | Q(root_document=root))).first()
        // (the search index entry of the version is removed further down, after this block
        // returned the connection – audit PR-219)
        let current: Option<i32> = sqlx::query_scalar(
            "SELECT id FROM documents_document WHERE deleted_at IS NULL AND (id = $1 OR root_document_id = $1) \
             ORDER BY version_index DESC NULLS LAST, id DESC LIMIT 1",
        )
        .bind(root.id as i32)
        .fetch_optional(&mut *conn)
        .await?;
        let outcome = document_updated(state, &mut conn, &lctx, root.id).await;
        (current, outcome)
    };
    // Audit PR-219 (contract "Known differences"): upstream removes the version from the search
    // index BEFORE deleting it. If the delete transaction then rolled back (audit write failed,
    // commit failed), the version was still there and readable, but no longer findable – in the
    // direct writer mode as well as via the already published queue task. Here the removal runs
    // only once the delete is committed: a rollback above returns early and leaves the index
    // untouched; this point is reached for both writer modes (`index::remove`).
    crate::index::remove(state, &[version.id]).await;
    let outcome = outcome?;
    crate::index::add_or_update(state, &[root.id]).await;
    document_updated_finish(state, &outcome, root.id).await;
    Ok(drf_ok(ctx, json!({"result": "OK", "current_version_id": current.map(i64::from).unwrap_or(root.id)})))
}

/// One attempt of the version delete: lock root then version, soft-delete the version, touch the
/// root and write the "Version Deleted" audit entry, all in ONE transaction. Upstream writes the
/// entry after the delete (no `ATOMIC_REQUESTS`), so a failing audit write answered 500 although
/// the version was gone; here the delete is rolled back with it (contract "Known differences").
async fn delete_version_tx(
    conn: &mut PgConnection,
    lctx: &auditlog::LogCtx,
    media: &MediaCfg,
    actor: &auditlog::LogCtx,
    root: &DocRow,
    version_id: i64,
) -> ApiResult<()> {
    // `txscope::run`: begin … commit of this attempt; renames follow the transaction (PR-215)
    crate::txscope::run(&media.media_lock, delete_version_attempt(conn, lctx, media, actor, root, version_id)).await
}

async fn delete_version_attempt(
    conn: &mut PgConnection,
    lctx: &auditlog::LogCtx,
    media: &MediaCfg,
    actor: &auditlog::LogCtx,
    root: &DocRow,
    version_id: i64,
) -> ApiResult<()> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    crate::update::lock_root_then_version(&mut tx, root.id, version_id).await?;
    crate::softdelete::soft_delete_document(&mut tx, lctx, media, version_id, None).await?;
    touch_root(&mut tx, root.id).await?;
    if actor.enabled {
        let r = docs::repr(&mut tx, root).await?;
        let mut ch = Map::new();
        ch.insert("Version Deleted".into(), json!(["None", version_id]));
        auditlog::write(
            &mut tx,
            actor,
            "document",
            root.id,
            &r,
            auditlog::UPDATE,
            ch,
            Some(json!({"reason": "Version deleted", "version_id": version_id})),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// One attempt of the label change: lock root then version, read the version (and so the OLD
/// label) under the row lock, save the new label, touch the root and write the "Version Label"
/// audit entry, all in ONE transaction. Reading the old label before the lock (as before) could
/// log a wrong old name when two renames ran concurrently. Returns the saved version and the old
/// label. A version trashed meanwhile → 404.
async fn rename_version_tx(
    conn: &mut PgConnection,
    lctx: &auditlog::LogCtx,
    media: &MediaCfg,
    actor: &auditlog::LogCtx,
    root: &DocRow,
    version_id: i64,
    new_label: &Option<String>,
) -> ApiResult<(DocRow, Option<String>)> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    crate::update::lock_root_then_version(&mut tx, root.id, version_id).await?;
    let Some(mut v) = docs::load_live(&mut tx, version_id).await? else { return Err(not_found()) };
    let old_label = v.version_label.clone();
    v.version_label = new_label.clone();
    docs::save(&mut tx, lctx, Some(media), &mut v, Some(&["version_label"])).await?;
    touch_root(&mut tx, root.id).await?;
    if actor.enabled && old_label != *new_label {
        let r = docs::repr(&mut tx, root).await?;
        let mut ch = Map::new();
        ch.insert("Version Label".into(), json!([old_label, new_label]));
        auditlog::write(
            &mut tx,
            actor,
            "document",
            root.id,
            &r,
            auditlog::UPDATE,
            ch,
            Some(json!({"reason": "Version label updated", "version_id": v.id})),
        )
        .await?;
    }
    tx.commit().await?;
    Ok((v, old_label))
}

// ------------------------------------------------------------------ PATCH versions/{id}/

/// PATCH /api/documents/{id}/versions/{version_id}/
pub async fn update_version_label_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Peer(peer): Peer,
    Path((pk, version_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    match update_version_label(&state, &ctx, &auth, peer, &pk, &version_id, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

/// `\d+` of `url_path=r"versions/(?P<version_id>\d+)"`.
fn is_version_id(v: &str) -> bool {
    !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
}

/// Answer for a path Django's URL configuration does not match: like an `/api/` path without a
/// route in PaperRust (`{"detail": "Not found."}`).
fn no_route() -> ApiError {
    ApiError::Core(pl_core::ApiError::not_found())
}

/// `DocumentVersionLabelSerializer` input from a form body (`CharField.get_value` for HTML input:
/// last value; missing → `empty` → "required"; `""` stays `""` because of `allow_blank`).
fn label_form_data(form: &crate::form::FormData) -> Value {
    let mut m = Map::new();
    if let Some(v) = form.get("version_label") {
        m.insert("version_label".into(), Value::String(v.to_owned()));
    }
    Value::Object(m)
}

/// `DocumentVersionLabelSerializer` (required, allow_blank, allow_null, max_length=64,
/// `validate_version_label`: strip, empty → None).
pub fn validate_label_body(data: &Value) -> Result<Option<String>, Value> {
    let Value::Object(m) = data else {
        return Err(drf::non_field(crate::views::not_a_dict_message(data)));
    };
    let mut errors = Errors::default();
    let label = match m.get("version_label") {
        None => {
            errors.add("version_label", drf::msg(drf::REQUIRED));
            None
        }
        Some(Value::Null) => None,
        Some(v) => match char_field(v, true, Some(64)) {
            Ok(s) => Some(s).filter(|s| !s.is_empty()),
            Err(e) => {
                errors.add("version_label", e);
                None
            }
        },
    };
    if errors.is_empty() { Ok(label) } else { Err(Value::Object(errors.0)) }
}

async fn update_version_label(
    state: &AppState,
    ctx: &RequestContext,
    auth: &AuthUser,
    peer: Option<std::net::SocketAddr>,
    pk: &str,
    version_id: &str,
    body: &axum::body::Bytes,
) -> ApiResult<Response> {
    if !is_version_id(version_id) {
        return Err(no_route());
    }
    auth.context().require_model_perms(&DOCUMENT).map_err(auth_err)?;
    let data = match crate::form::parse(&ctx.headers, body).await? {
        Some(form) => label_form_data(&form),
        None => crate::views::parse_json_body(&ctx.headers, body)?,
    };
    let new_label = validate_label_body(&data).map_err(ApiError::Validation)?;

    // FINDINGS B2: no second pool connection while one is held.
    let root = {
        let mut conn = state.db().acquire().await?;
        root_for_action(&mut conn, pk).await?
    };
    if !owner_aware(state, auth, "change_document", &root).await? {
        return Err(ApiError::ForbiddenText("Insufficient permissions"));
    }
    let lctx = log_ctx(state, ctx, auth, peer);
    let media = MediaCfg::from_config(&state.live_config());
    let meta = RequestMeta::for_state(state, &ctx.headers, peer);
    let actor = explicit_actor(state, auth.user().id, &meta);
    let (version, outcome) = {
        let mut conn = state.db().acquire().await?;
        let found = version_for_root(&mut conn, &root, version_id).await?;
        // Lock order as when ingesting a version: root document, then version (s3 follow-up
        // to FINDINGS B1); complete transaction, retried on 40P01/40001.
        let mut attempt = 0u32;
        let version = loop {
            attempt += 1;
            match rename_version_tx(&mut conn, &lctx, &media, &actor, &root, found.id, &new_label).await {
                Err(e) if e.is_retryable() && attempt < pl_consumer::db::MAX_ATTEMPTS => {
                    tokio::time::sleep(pl_consumer::db::retry_backoff(attempt)).await;
                }
                r => break r?.0,
            }
        };
        let outcome = document_updated(state, &mut conn, &lctx, root.id).await?;
        (version, outcome)
    };
    document_updated_finish(state, &outcome, root.id).await;
    // PaperRust (pl-pdftools §4.1): like `versions[].redacted` in the document
    // (audit PR-277: mark of this document series only)
    let redacted = crate::redaction_marks::is_redacted_for(state.db(), root.id, &version.checksum).await;
    Ok(drf_ok(
        ctx,
        json!({
            "id": version.id,
            "added": drf_encode_datetime(&version.added),
            "version_label": new_label,
            "checksum": version.checksum,
            "is_root": version.id == root.id,
            "redacted": redacted,
        }),
    ))
}

// ------------------------------------------------------------------ POST update_version/

/// Uploaded file (already on disk).
struct Upload {
    /// `UploadedFile.name` per Django's `sanitize_file_name`.
    name: String,
    path: std::path::PathBuf,
    size: u64,
}

#[derive(Default)]
struct Form {
    fields: Vec<(String, String)>,
    document: Option<Upload>,
    /// `html.is_html_input` (QueryDict); `false` = empty body without a form content type (`{}`).
    html: bool,
}

impl Form {
    fn get(&self, key: &str) -> Option<&str> {
        self.fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Temporary folder, deleted on drop (except `keep`).
struct Spool {
    dir: std::path::PathBuf,
    keep: bool,
}

impl Drop for Spool {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Django `MultiPartParser.sanitize_file_name` incl. `html.unescape` – the same function as in
/// pl-server (final security review W-N4).
fn sanitize_upload_name(name: &str) -> Option<String> {
    pl_core::safepath::sanitize_file_name(name)
}

enum ReadError {
    Parse,
    Suspicious(&'static str),
    Io(std::io::Error),
    /// More file bytes than [`upload_max_bytes`] allows (audit PR-221).
    TooLarge(u64),
}

/// Default of [`upload_max_bytes`]: 2 GiB.
pub const DEFAULT_UPLOAD_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Default of [`upload_parallel`].
pub const DEFAULT_UPLOAD_PARALLEL: usize = 4;

/// Audit PR-221: most bytes one `update_version` request may write to the scratch directory
/// (all file parts of the request together). `PAPERRUST_UPLOAD_MAX_BYTES`, default
/// [`DEFAULT_UPLOAD_MAX_BYTES`], `0` = no limit (as before; then only a reverse proxy limits).
pub fn upload_max_bytes(lookup: impl Fn(&str) -> Option<String>) -> Option<u64> {
    match lookup("PAPERRUST_UPLOAD_MAX_BYTES").as_deref().map(str::trim) {
        None | Some("") => Some(DEFAULT_UPLOAD_MAX_BYTES),
        Some(v) => match v.parse::<u64>() {
            Ok(0) => None,
            Ok(n) => Some(n),
            Err(_) => Some(DEFAULT_UPLOAD_MAX_BYTES),
        },
    }
}

/// Audit PR-221: how many `update_version` uploads may spool at the same time
/// (`PAPERRUST_UPLOAD_PARALLEL`, default [`DEFAULT_UPLOAD_PARALLEL`], at least 1). Further
/// requests wait before their body is read; with [`upload_max_bytes`] this bounds the scratch
/// space the route can occupy.
pub fn upload_parallel(lookup: impl Fn(&str) -> Option<String>) -> usize {
    lookup("PAPERRUST_UPLOAD_PARALLEL").and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n >= 1).unwrap_or(DEFAULT_UPLOAD_PARALLEL)
}

fn spool_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| tokio::sync::Semaphore::new(upload_parallel(pl_core::config::var)))
}

fn too_large(limit: u64) -> ApiError {
    ApiError::Core(pl_core::ApiError::with_detail(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("The uploaded file is too large (limit {limit} bytes)."),
    ))
}

async fn read_form(mut mp: Multipart, spool: &Spool, max_file_bytes: Option<u64>) -> Result<Form, ReadError> {
    use tokio::io::AsyncWriteExt;
    let limit = pl_core::body::DATA_UPLOAD_MAX_MEMORY_SIZE;
    let mut form = Form { html: true, ..Default::default() };
    let mut field_bytes = 0usize;
    // file bytes written by this request so far, replaced parts included
    let mut spooled = 0u64;
    let mut files = 0usize;
    let mut num_fields = 0usize;
    let mut seq = 0usize;
    while let Some(mut field) = mp.next_field().await.map_err(|_| ReadError::Parse)? {
        let Some(name) = field.name().map(str::to_string) else {
            while field.chunk().await.map_err(|_| ReadError::Parse)?.is_some() {}
            continue;
        };
        match field.file_name().map(str::to_string) {
            None => {
                // Audit PR-240: every non-file part counts (also an empty one), and the bytes of
                // its name are checked before waiting for its content.
                num_fields += 1;
                if num_fields > MAX_NUMBER_FIELDS {
                    return Err(ReadError::Suspicious("TooManyFieldsSent"));
                }
                field_bytes += name.len() + 2;
                if field_bytes > limit {
                    return Err(ReadError::Suspicious("RequestDataTooBig"));
                }
                let mut buf = Vec::new();
                while let Some(c) = field.chunk().await.map_err(|_| ReadError::Parse)? {
                    field_bytes += c.len();
                    if field_bytes > limit {
                        return Err(ReadError::Suspicious("RequestDataTooBig"));
                    }
                    buf.extend_from_slice(&c);
                }
                form.fields.push((name, String::from_utf8_lossy(&buf).into_owned()));
            }
            Some(raw) => {
                let Some(file_name) = sanitize_upload_name(&raw) else {
                    while field.chunk().await.map_err(|_| ReadError::Parse)?.is_some() {}
                    continue;
                };
                files += 1;
                if files > MAX_NUMBER_FILES {
                    return Err(ReadError::Suspicious("TooManyFilesSent"));
                }
                if name != "document" {
                    while field.chunk().await.map_err(|_| ReadError::Parse)?.is_some() {}
                    continue;
                }
                seq += 1;
                let path = spool.dir.join(format!(".paperrust-upload-{seq}.part"));
                let mut f = tokio::fs::File::create(&path).await.map_err(ReadError::Io)?;
                let mut size = 0u64;
                while let Some(c) = field.chunk().await.map_err(|_| ReadError::Parse)? {
                    size += c.len() as u64;
                    spooled += c.len() as u64;
                    if let Some(max) = max_file_bytes.filter(|max| spooled > *max) {
                        // stop reading; the caller drops the spool folder with the partial file
                        drop(f);
                        let _ = std::fs::remove_file(&path);
                        return Err(ReadError::TooLarge(max));
                    }
                    f.write_all(&c).await.map_err(ReadError::Io)?;
                }
                f.flush().await.map_err(ReadError::Io)?;
                drop(f);
                if let Some(prev) = form.document.replace(Upload { name: file_name, path, size }) {
                    let _ = std::fs::remove_file(prev.path);
                }
            }
        }
    }
    Ok(form)
}

/// `DocumentVersionSerializer.is_valid()` → `(document, version_label)`.
fn validate_version_form(form: &Form, registry: &pl_parsers::ParserRegistry) -> ApiResult<Result<Option<String>, Value>> {
    let mut errors = Errors::default();
    match &form.document {
        Some(f) if f.size == 0 => errors.add("document", drf::msg("The submitted file is empty.")),
        Some(f) => {
            let detected = pl_parsers::mime::detect_file(&f.path).map_err(|e| ApiError::Uncaught(e.to_string()))?;
            if !registry.is_mime_type_supported(&detected)
                && !(PDF_RECOVERABLE_MIME_TYPES.contains(&detected.as_str()) && f.name.ends_with(".pdf"))
            {
                errors.add("document", drf::msg(format!("File type {detected} not supported")));
            }
        }
        None if form.get("document").is_some() => {
            errors.add("document", drf::msg("The submitted data was not a file. Check the encoding type on the form."))
        }
        None => errors.add("document", drf::msg("No file was submitted.")),
    }
    // version_label: CharField(required=False, allow_blank, allow_null, max_length=64);
    // HTML input: missing → skipped, '' → '' (allow_blank)
    let label = match form.get("version_label") {
        None => None,
        Some(v) => match char_field(&Value::String(v.to_string()), true, Some(64)) {
            Ok(s) => Some(s),
            Err(e) => {
                errors.add("version_label", e);
                None
            }
        },
    };
    Ok(if errors.is_empty() { Ok(label) } else { Err(Value::Object(errors.0)) })
}

/// POST /api/documents/{id}/update_version/
pub async fn update_version_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Path(pk): Path<String>,
    req: Request,
) -> Response {
    match update_version(&state, &ctx, &auth, &pk, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

fn server_error() -> ApiError {
    ApiError::Core(pl_core::ApiError::django_text(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Error updating document, check logs for more detail.",
    ))
}

async fn update_version(state: &AppState, ctx: &RequestContext, auth: &AuthUser, pk: &str, req: Request) -> ApiResult<Response> {
    auth.context().require_model_perms(&DOCUMENT).map_err(auth_err)?;
    // consume_file can only be sent via the PaperRust queue (Celery: pickle)
    // pl-server always attaches the queue; without it the server is misconfigured (500).
    let Some(queue) = crate::pdf_edit::pg_queue(state) else {
        return Err(ApiError::Uncaught("update_version: PaperRust task queue not attached".into()));
    };
    // Audit PR-221 (contract "Known differences"): find the target document and check the object
    // permission BEFORE the body is read. upstream validates the upload first; a user with the
    // general model permission could so fill the scratch directory through documents they may
    // not change (or that do not exist). A request that is both invalid and not permitted now
    // answers 404/403 instead of 400.
    let user = auth.user();
    let root = {
        let mut conn = state.db().acquire().await?;
        // Document.objects.get(pk=pk) – DoesNotExist → Http404 (ValueError for a non-numeric pk → 500)
        root_for_action(&mut conn, pk).await?
    };
    if !user.has_perm("documents.change_document") || !owner_aware(state, auth, "change_document", &root).await? {
        return Err(ApiError::ForbiddenText("Insufficient permissions"));
    }
    let content_type =
        req.headers().get(header::CONTENT_TYPE).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let empty_body = axum::body::HttpBody::size_hint(req.body()).exact() == Some(0);
    // PR-221: quotas – one request at most `max_bytes` of files, at most `upload_parallel`
    // requests spooling at once (the slot is held until the file is handed to the queue or the
    // spool folder is removed). A declared length over the limit is refused without reading.
    let max_bytes = upload_max_bytes(pl_core::config::var);
    let declared = req.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    if let (Some(max), Some(len)) = (max_bytes, declared)
        && len > max.saturating_add(pl_core::body::DATA_UPLOAD_MAX_MEMORY_SIZE as u64)
    {
        return Err(too_large(max));
    }
    let _slot = spool_slots().acquire().await.map_err(|_| ApiError::Uncaught("upload slots closed".into()))?;
    let mk_spool = || -> ApiResult<Spool> {
        let p = pl_pdfops::bulk::scratch_path(&state.config().scratch_dir, "x").map_err(|e| ApiError::Uncaught(e.to_string()))?;
        let dir = p.parent().map(std::path::Path::to_path_buf).ok_or_else(|| ApiError::Uncaught("scratch dir".into()))?;
        Ok(Spool { dir, keep: false })
    };
    let mut spool = mk_spool()?;
    let form = if empty_body {
        // Request._parse without stream: form type → empty QueryDict, otherwise {}
        Form { html: media == "multipart/form-data" || media == "application/x-www-form-urlencoded", ..Default::default() }
    } else if media != "multipart/form-data" {
        return Err(ApiError::Core(pl_core::ApiError::unsupported_media_type(&content_type)));
    } else {
        let mp = Multipart::from_request(req, &()).await.map_err(|_| {
            ApiError::Core(pl_core::ApiError::parse_error(Some("Multipart form parse error - Invalid boundary in multipart: None")))
        })?;
        match read_form(mp, &spool, max_bytes).await {
            Ok(f) => f,
            Err(ReadError::TooLarge(max)) => return Err(too_large(max)),
            Err(ReadError::Parse) => {
                return Err(ApiError::Core(pl_core::ApiError::parse_error(Some("Multipart form parse error - Invalid multipart body"))));
            }
            Err(ReadError::Suspicious(kind)) => {
                tracing::warn!(target: "django.security", kind, "upload rejected");
                return Err(ApiError::Core(pl_core::ApiError::django_bad_request()));
            }
            Err(ReadError::Io(e)) => return Err(ApiError::Uncaught(format!("upload spooling failed: {e}"))),
        }
    };
    let _ = form.html;
    let registry = pl_parsers::ParserRegistry::new(pl_parsers::RegistryConfig::default());
    let version_label = validate_version_form(&form, &registry)?.map_err(ApiError::Validation)?;
    let Some(file) = form.document else { return Err(ApiError::Uncaught("validated upload without file".into())) };

    let r: Result<uuid::Uuid, String> = async {
        let target_name = pl_templating::sanitize_filename(&file.name, "");
        if target_name.is_empty() {
            return Err("file name is empty after sanitizing".to_string());
        }
        let target = spool.dir.join(&target_name);
        std::fs::rename(&file.path, &target).map_err(|e| e.to_string())?;
        // os.utime(temp_file_path, times=(t, t)), t = int(mktime(now))
        let now = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(Utc::now().timestamp().max(0) as u64);
        std::fs::File::options()
            .write(true)
            .open(&target)
            .and_then(|f| f.set_times(std::fs::FileTimes::new().set_accessed(now).set_modified(now)))
            .map_err(|e| e.to_string())?;
        let mut input = pl_consumer::ConsumableDocument::new(pl_consumer::DocumentSource::ApiUpload, &target).map_err(|e| e.to_string())?;
        input.root_document_id = Some(root.id);
        let overrides = pl_consumer::DocumentMetadataOverrides {
            version_label: version_label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            owner_id: Some(user.id),
            actor_id: Some(user.id),
            ..Default::default()
        };
        let kwargs = pl_consumer::task::consume_kwargs(&input, &overrides)?;
        let opts =
            pl_queue::EnqueueOptions { trigger_source: Some(pl_core::tasks::trigger_source::WEB_UI.to_string()), ..Default::default() };
        queue.enqueue(crate::pdf_edit::CONSUME_FILE, kwargs, opts).await.map_err(|e| e.to_string())
    }
    .await;
    match r {
        Ok(task_id) => {
            spool.keep = true;
            tracing::debug!(target: "paperless.api", "Updated document {} with new version", root.id);
            Ok(drf_ok(ctx, Value::String(task_id.to_string())))
        }
        Err(e) => {
            tracing::warn!(target: "paperless.api", "An error occurred updating document: {e}");
            Err(server_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn multipart_request(parts: &[(&str, Option<&str>, &[u8])]) -> axum::http::Request<axum::body::Body> {
        let mut body: Vec<u8> = Vec::new();
        for (name, file, data) in parts {
            body.extend_from_slice(b"--XB\r\n");
            let cd = match file {
                Some(f) => format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\n\r\n"),
                None => format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
            };
            body.extend_from_slice(cd.as_bytes());
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--XB--\r\n");
        axum::http::Request::builder()
            .method("POST")
            .uri("/")
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XB")
            .body(axum::body::Body::from(body))
            .unwrap()
    }

    async fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> Multipart {
        use axum::extract::FromRequest;
        Multipart::from_request(multipart_request(parts), &()).await.unwrap()
    }

    /// Runs `read_form` behind the body-limit layer of the real route (lib.rs), for bodies over
    /// axum's 2 MB extractor default. Answer: "ok" or the kind of the error.
    async fn read_form_like_the_route(parts: &[(&str, Option<&str>, &[u8])], dir: std::path::PathBuf) -> String {
        use tower::ServiceExt;
        let handler = move |mp: Multipart| {
            let spool = Spool { dir: dir.clone(), keep: true };
            async move {
                match read_form(mp, &spool, None).await {
                    Ok(_) => "ok".to_string(),
                    Err(ReadError::Suspicious(kind)) => kind.to_string(),
                    Err(ReadError::Parse) => "parse".to_string(),
                    Err(ReadError::Io(_)) => "io".to_string(),
                    Err(ReadError::TooLarge(_)) => "too-large".to_string(),
                }
            }
        };
        let app = axum::Router::new().route("/", axum::routing::post(handler).layer(axum::extract::DefaultBodyLimit::disable()));
        let resp = app.oneshot(multipart_request(parts)).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Audit PR-221: file bytes over the limit stop the upload and leave nothing in the spool;
    /// under the limit the file arrives complete. Replaced parts count as well.
    #[tokio::test]
    async fn upload_over_the_limit_is_refused_and_frees_the_spool() {
        let t = tempfile::tempdir().unwrap();
        let spool = Spool { dir: t.path().join("spool"), keep: false };
        std::fs::create_dir_all(&spool.dir).unwrap();
        let big = vec![b'x'; 3000];
        let mp = multipart(&[("version_label", None, b"v2"), ("document", Some("a.pdf"), &big)]).await;
        assert!(matches!(read_form(mp, &spool, Some(1024)).await, Err(ReadError::TooLarge(1024))));
        assert_eq!(std::fs::read_dir(&spool.dir).unwrap().count(), 0, "partial file removed");

        let mp = multipart(&[("document", Some("a.pdf"), &big)]).await;
        let form = read_form(mp, &spool, Some(4096)).await.ok().unwrap();
        assert_eq!(form.document.as_ref().map(|d| d.size), Some(3000));

        // two parts of 3000 bytes: together over a 4096 limit, although each one fits
        let mp = multipart(&[("document", Some("a.pdf"), &big), ("document", Some("b.pdf"), &big)]).await;
        assert!(matches!(read_form(mp, &spool, Some(4096)).await, Err(ReadError::TooLarge(4096))));

        // no limit configured: as before
        let mp = multipart(&[("document", Some("a.pdf"), &big)]).await;
        assert!(read_form(mp, &spool, None).await.is_ok());
        let dir = spool.dir.clone();
        drop(spool);
        assert!(!dir.exists(), "spool folder released");
    }

    /// Audit PR-240: non-file parts are counted (empty ones too) and the bytes of their names
    /// count against the memory limit before any content arrives.
    #[tokio::test]
    async fn too_many_or_too_long_fields_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let spool = Spool { dir: t.path().join("spool"), keep: false };
        std::fs::create_dir_all(&spool.dir).unwrap();
        let ok: Vec<(&str, Option<&str>, &[u8])> = (0..MAX_NUMBER_FIELDS).map(|_| ("t", None, &b""[..])).collect();
        let mp = multipart(&ok).await;
        assert_eq!(read_form(mp, &spool, None).await.ok().unwrap().fields.len(), MAX_NUMBER_FIELDS);
        let many: Vec<(&str, Option<&str>, &[u8])> = (0..=MAX_NUMBER_FIELDS).map(|_| ("t", None, &b""[..])).collect();
        let mp = multipart(&many).await;
        assert!(matches!(read_form(mp, &spool, None).await, Err(ReadError::Suspicious("TooManyFieldsSent"))));
        // empty parts whose names alone exceed the memory limit
        let long = "n".repeat(pl_core::body::DATA_UPLOAD_MAX_MEMORY_SIZE / 900);
        let named: Vec<(&str, Option<&str>, &[u8])> = (0..950).map(|_| (long.as_str(), None, &b""[..])).collect();
        assert_eq!(read_form_like_the_route(&named, spool.dir.clone()).await, "RequestDataTooBig");
        // the same number of parts with short names passes
        let short: Vec<(&str, Option<&str>, &[u8])> = (0..950).map(|_| ("n", None, &b""[..])).collect();
        assert_eq!(read_form_like_the_route(&short, spool.dir.clone()).await, "ok");
    }

    #[test]
    fn upload_quota_settings() {
        assert_eq!(upload_max_bytes(|_| None), Some(DEFAULT_UPLOAD_MAX_BYTES));
        assert_eq!(upload_max_bytes(|_| Some(" 1048576 ".into())), Some(1_048_576));
        assert_eq!(upload_max_bytes(|_| Some("0".into())), None);
        assert_eq!(upload_max_bytes(|_| Some("viel".into())), Some(DEFAULT_UPLOAD_MAX_BYTES));
        assert_eq!(upload_parallel(|_| None), DEFAULT_UPLOAD_PARALLEL);
        assert_eq!(upload_parallel(|_| Some("0".into())), DEFAULT_UPLOAD_PARALLEL);
        assert_eq!(upload_parallel(|_| Some("2".into())), 2);
    }

    /// W-N4: upload name like Django incl. `html.unescape` (same as pl-server).
    #[test]
    fn upload_name_unescapes_entities() {
        assert_eq!(sanitize_upload_name("a&amp;b.pdf").as_deref(), Some("a&b.pdf"));
        assert_eq!(sanitize_upload_name("C:\\x\\R&#228;chnung.pdf").as_deref(), Some("Rächnung.pdf"));
        assert_eq!(sanitize_upload_name("x/&#46;&#46;"), None);
    }

    #[test]
    fn datetime_like_drf_encoder() {
        let t = Utc.with_ymd_and_hms(2026, 11, 8, 12, 30, 5).unwrap();
        assert_eq!(drf_encode_datetime(&t), "2026-11-08T12:30:05Z");
        let t = t + chrono::Duration::microseconds(1234);
        assert_eq!(drf_encode_datetime(&t), "2026-11-08T12:30:05.001234Z");
    }

    #[test]
    fn label_serializer() {
        assert_eq!(validate_label_body(&json!({"version_label": "  v2 "})), Ok(Some("v2".into())));
        assert_eq!(validate_label_body(&json!({"version_label": ""})), Ok(None));
        assert_eq!(validate_label_body(&json!({"version_label": null})), Ok(None));
        assert_eq!(validate_label_body(&json!({})), Err(json!({"version_label": [drf::REQUIRED]})));
        assert_eq!(
            validate_label_body(&json!({"version_label": "x".repeat(65)})),
            Err(json!({"version_label": ["Ensure this field has no more than 64 characters."]}))
        );
        assert_eq!(validate_label_body(&json!([1])), Err(drf::non_field("Invalid data. Expected a dictionary, but got list.")));
    }

    #[test]
    fn upload_names() {
        assert_eq!(sanitize_upload_name("C:\\x\\a.pdf").as_deref(), Some("a.pdf"));
        assert_eq!(sanitize_upload_name("../.."), None);
        assert_eq!(sanitize_upload_name("dir/f\u{0}.txt").as_deref(), Some("f.txt"));
    }

    /// Version delete/rename + audit entry atomicity and the old label under the row lock, against
    /// a throwaway copy of the migrated test template (same setup as `tests/concurrency_db.rs`):
    ///
    /// ```sh
    /// PAPERRUST_FIX2_SERVER=postgres://paperless:paperless@127.0.0.1:54329 \
    ///   cargo test -p pl-documents-write -j 2 --lib versions::tests::db -- --ignored --test-threads 1
    /// ```
    mod db {
        use super::super::*;
        use sqlx::{Executor, PgPool};

        const TEMPLATE: &str = "pl_fix2_tpl";

        fn server() -> Option<String> {
            let s = std::env::var("PAPERRUST_FIX2_SERVER").ok()?;
            assert!(s.contains("127.0.0.1") || s.contains("localhost"), "local servers only");
            Some(s)
        }

        async fn fresh_db(server: &str, name: &str) -> PgPool {
            assert!(name.starts_with("pl_fix2_") && name != TEMPLATE);
            pl_authz::grants::set_native(true);
            let admin = PgPool::connect(&format!("{server}/postgres")).await.expect("admin");
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&admin).await.expect("drop");
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}")))
                .execute(&admin)
                .await
                .expect("create");
            admin.close().await;
            let pool = PgPool::connect(&format!("{server}/{name}")).await.expect("connect");
            // The template may predate this crate's own migrations (e.g. documents_note.format);
            // they are idempotent, so apply them to the throwaway copy.
            for (_, sql) in crate::migrations::ALL {
                pool.execute(*sql).await.expect("crate migration");
            }
            pool
        }

        async fn drop_db(server: &str, pool: PgPool, name: &str) {
            pool.close().await;
            let admin = PgPool::connect(&format!("{server}/postgres")).await.expect("admin");
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&admin).await;
            admin.close().await;
        }

        fn media() -> MediaCfg {
            let env = pl_core::config::Env::from_pairs([("PAPERRUST_SECRET_KEY", "fix2-test-secret-key-local-only-0123456789")]);
            MediaCfg::from_config(&pl_core::Config::from_env_map(env).expect("config"))
        }

        fn quiet() -> auditlog::LogCtx {
            auditlog::LogCtx::middleware(false, None, None, None, None)
        }

        fn actor() -> auditlog::LogCtx {
            auditlog::LogCtx::middleware(true, Some((&1, None)), None, None, None)
        }

        /// A live root document plus a new version of it (label `old`, no files). The version index is
        /// the next free one: the reference data already has versions of documents 1 and 2. In the
        /// migrated template `documents_document` is a view, so the id sequence is the one of
        /// `paperrust_document`.
        async fn root_with_version(pool: &PgPool) -> (DocRow, i64) {
            let mut c = pool.acquire().await.expect("conn");
            let root_id: i32 = sqlx::query_scalar(
                "SELECT id FROM documents_document WHERE deleted_at IS NULL AND root_document_id IS NULL ORDER BY id LIMIT 1",
            )
            .fetch_one(&mut *c)
            .await
            .expect("root");
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "CREATE TEMP TABLE v AS SELECT * FROM documents_document WHERE id = {root_id}; \
                     UPDATE v SET id = nextval(coalesce(pg_get_serial_sequence('documents_document', 'id'), \
                     pg_get_serial_sequence('paperrust_document', 'id'))), root_document_id = {root_id}, \
                     checksum = md5(random()::text), archive_checksum = NULL, archive_serial_number = NULL, filename = NULL, \
                     archive_filename = NULL, version_label = 'old', version_index = (SELECT coalesce(max(version_index), 0) + 1 \
                     FROM documents_document WHERE root_document_id = {root_id}); \
                     INSERT INTO documents_document SELECT * FROM v;"
            )))
            .execute(&mut *c)
            .await
            .expect("version");
            let vid: i32 = sqlx::query_scalar("SELECT id FROM v").fetch_one(&mut *c).await.expect("vid");
            let root = docs::load_live(&mut c, i64::from(root_id)).await.expect("load").expect("root row");
            (root, i64::from(vid))
        }

        async fn is_deleted(c: &mut sqlx::PgConnection, id: i64) -> bool {
            sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM documents_document WHERE id = $1")
                .bind(id as i32)
                .fetch_one(&mut *c)
                .await
                .expect("row")
        }

        async fn break_audit(pool: &PgPool, on: bool) {
            let sql = if on {
                "CREATE OR REPLACE FUNCTION pl_fail_audit() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'audit log unavailable'; END $$; \
                 CREATE TRIGGER pl_fail_audit BEFORE INSERT ON auditlog_logentry FOR EACH ROW EXECUTE FUNCTION pl_fail_audit();"
            } else {
                "DROP TRIGGER IF EXISTS pl_fail_audit ON auditlog_logentry;"
            };
            pool.execute(sql).await.expect("trigger");
        }

        /// Review: delete committed before the audit entry; a failing audit write answered an
        /// error although the version was gone.
        #[tokio::test]
        #[ignore = "needs the local test template (PAPERRUST_FIX2_SERVER)"]
        async fn delete_rolls_back_when_audit_fails() {
            let Some(server) = server() else { return };
            let name = "pl_fix2_version_delete";
            let pool = fresh_db(&server, name).await;
            let (root, vid) = root_with_version(&pool).await;
            break_audit(&pool, true).await;
            let mut c = pool.acquire().await.expect("conn");
            assert!(delete_version_tx(&mut c, &quiet(), &media(), &actor(), &root, vid).await.is_err());
            let gone = is_deleted(&mut c, vid).await;
            assert!(!gone, "version must survive a failed audit write");
            drop(c);
            break_audit(&pool, false).await;
            let mut c = pool.acquire().await.expect("conn");
            delete_version_tx(&mut c, &quiet(), &media(), &actor(), &root, vid).await.expect("delete");
            let gone = is_deleted(&mut c, vid).await;
            assert!(gone);
            drop(c);
            drop_db(&server, pool, name).await;
        }

        /// Review: label change committed before the audit entry; old label read before the row
        /// lock, so a concurrent rename made the entry show a wrong old name.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs the local test template (PAPERRUST_FIX2_SERVER)"]
        async fn rename_is_atomic_and_logs_old_label_read_under_lock() {
            let Some(server) = server() else { return };
            let name = "pl_fix2_version_rename";
            let pool = fresh_db(&server, name).await;
            let (root, vid) = root_with_version(&pool).await;

            break_audit(&pool, true).await;
            let mut c = pool.acquire().await.expect("conn");
            let r = rename_version_tx(&mut c, &quiet(), &media(), &actor(), &root, vid, &Some("x".into())).await;
            assert!(r.is_err());
            let label: Option<String> = sqlx::query_scalar("SELECT version_label FROM documents_document WHERE id = $1")
                .bind(vid as i32)
                .fetch_one(&mut *c)
                .await
                .expect("row");
            assert_eq!(label.as_deref(), Some("old"), "label must not change when the audit write fails");
            drop(c);
            break_audit(&pool, false).await;

            // A concurrent rename holds the version row and changes the label to "mid".
            let mut a = pool.acquire().await.expect("conn a");
            (&mut *a).execute("BEGIN").await.expect("begin");
            // documents_document is a view with an outer join in the migrated template (FOR UPDATE
            // not allowed there); lock the base row in paperrust_document.
            sqlx::query("SELECT id FROM paperrust_document WHERE id = $1 FOR UPDATE")
                .bind(vid as i32)
                .execute(&mut *a)
                .await
                .expect("lock");
            sqlx::query("UPDATE documents_document SET version_label = 'mid' WHERE id = $1")
                .bind(vid as i32)
                .execute(&mut *a)
                .await
                .expect("mid");
            let (p, r2) = (pool.clone(), root.clone());
            let b = tokio::spawn(async move {
                let mut c = p.acquire().await.expect("conn b");
                rename_version_tx(&mut c, &quiet(), &media(), &actor(), &r2, vid, &Some("new".into())).await.map(|(_, old)| old).ok()
            });
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            (&mut *a).execute("COMMIT").await.expect("commit");
            drop(a);
            let old = b.await.expect("join");
            assert_eq!(old, Some(Some("mid".to_string())), "old label read under the row lock");
            let changes: String =
                sqlx::query_scalar("SELECT changes::text FROM auditlog_logentry WHERE object_id = $1 ORDER BY id DESC LIMIT 1")
                    .bind(root.id)
                    .fetch_one(&pool)
                    .await
                    .expect("entry");
            let v: Value = serde_json::from_str(&changes).expect("json");
            assert_eq!(v["Version Label"], json!(["mid", "new"]));
            drop_db(&server, pool, name).await;
        }
    }

    #[test]
    fn version_form_validation() {
        let reg = pl_parsers::ParserRegistry::new(pl_parsers::RegistryConfig::default());
        let f = Form { html: true, ..Default::default() };
        assert_eq!(validate_version_form(&f, &reg).ok().and_then(|r| r.err()), Some(json!({"document": ["No file was submitted."]})));
        let f =
            Form { html: true, fields: vec![("document".into(), "x".into()), ("version_label".into(), "y".repeat(70))], document: None };
        assert_eq!(
            validate_version_form(&f, &reg).ok().and_then(|r| r.err()),
            Some(json!({
                "document": ["The submitted data was not a file. Check the encoding type on the form."],
                "version_label": ["Ensure this field has no more than 64 characters."]
            }))
        );
    }
}
