// PaperRust-specific (no upstream counterpart): PDF tools redact and shrink based
// on PdfCraft (pl-pdftools, child process). Contract: docs/contract/pl-pdftools.md §4.
// Pattern: src/documents/views.py@v3.4.2 DocumentViewSet.update_version (permissions, new version via
// consume_file with root_document_id), bulk_edit.py edit_pdf (source = latest version).
//
//! * `POST /api/documents/{id}/redact/search/` – find search terms (hits with rectangles).
//! * `POST /api/documents/{id}/redact/` – redact areas/terms → new version.
//! * `POST /api/documents/{id}/shrink/` – shrink → new version (only if smaller).
//!
//! Permissions: `documents.change_document` (model) + `change_document` on the root document
//! (object/owner-based, `has_perms_owner_aware`) – like `update_version`. The PDF work
//! runs in `paperrust-pdftool` (time/memory limit, separate process); this process only reads
//! paths within ORIGINALS_DIR/ARCHIVE_DIR (`checked_*`).

use std::path::{Path as FsPath, PathBuf};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

use pl_authz::AuthUser;
use pl_authz::models::DOCUMENT;
use pl_authz::perms::{ObjRef, has_perms_owner_aware};
use pl_consumer::db::DocRow;
use pl_core::{AppState, RequestContext};
use pl_pdftools::job::{Area, Hit, Op, Reply, ShrinkPreset};
use pl_pdftools::runner::RunError;

use crate::actions::char_field;
use crate::docs;
use crate::drf::{self, Errors};
use crate::error::{ApiError, ApiResult};
use crate::files::MediaCfg;
use crate::update::parse_pk;

const LOG: &str = "paperrust.pdftools";
/// Maximum number of areas / terms per request.
const MAX_AREAS: usize = 2000;
const MAX_TERMS: usize = 50;
const MAX_TERM_LEN: usize = 200;

pub(crate) fn not_found() -> ApiError {
    ApiError::Core(pl_core::ApiError::not_found())
}

pub(crate) fn detail(status: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError::Core(pl_core::ApiError::with_detail(status, msg))
}

pub(crate) fn run_error(e: RunError) -> ApiError {
    tracing::warn!(target: LOG, "{e}");
    let status = match e {
        RunError::Failed(_) => StatusCode::BAD_REQUEST,
        RunError::NotInstalled => StatusCode::SERVICE_UNAVAILABLE,
        RunError::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    detail(status, e.user_message())
}

pub(crate) fn ok(ctx: &RequestContext, v: Value) -> Response {
    pl_core::Drf::ok(v).indent(ctx.negotiation.indent).into_response()
}

// ------------------------------------------------------------------ Inputs

/// Areas `[{"page": 1, "rect": [x0, y0, x1, y1]}]` (pages 1-based in the API).
pub fn parse_areas(v: Option<&Value>) -> Result<Vec<Area>, Value> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let Value::Array(items) = v else { return Err(drf::msg("Expected a list of areas.")) };
    if items.len() > MAX_AREAS {
        return Err(drf::msg(format!("At most {MAX_AREAS} areas are allowed.")));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let bad = || drf::msg(format!("Area {}: expected {{\"page\": n, \"rect\": [x0, y0, x1, y1]}}.", i + 1));
        let Value::Object(m) = it else { return Err(bad()) };
        let page = m.get("page").and_then(Value::as_i64).filter(|p| *p >= 1).ok_or_else(bad)?;
        let rect = m.get("rect").and_then(Value::as_array).filter(|a| a.len() == 4).ok_or_else(bad)?;
        let mut r = [0.0f64; 4];
        for (k, n) in rect.iter().enumerate() {
            r[k] = n.as_f64().filter(|f| f.is_finite()).ok_or_else(bad)?;
        }
        if !pl_pdftools::matching::valid_rect(&r) {
            return Err(drf::msg(format!("Area {}: the rectangle has no area.", i + 1)));
        }
        out.push(Area { page: (page - 1) as usize, rect: r });
    }
    Ok(out)
}

/// Search terms (list of texts, empty ones are discarded).
pub fn parse_terms(v: Option<&Value>) -> Result<Vec<String>, Value> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let Value::Array(items) = v else { return Err(drf::msg("Expected a list of search terms.")) };
    if items.len() > MAX_TERMS {
        return Err(drf::msg(format!("At most {MAX_TERMS} search terms are allowed.")));
    }
    let mut out = Vec::new();
    for it in items {
        let s = char_field(it, true, Some(MAX_TERM_LEN))?;
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

pub(crate) fn bool_of(m: &Map<String, Value>, key: &str, errors: &mut Errors) -> bool {
    match m.get(key) {
        None => false,
        Some(v) => drf::boolean(v).unwrap_or_else(|e| {
            errors.add(key, e);
            false
        }),
    }
}

pub(crate) fn label_of(m: &Map<String, Value>, errors: &mut Errors) -> Option<String> {
    match m.get("version_label") {
        None | Some(Value::Null) => None,
        Some(v) => match char_field(v, true, Some(64)) {
            Ok(s) => Some(s).filter(|s| !s.is_empty()),
            Err(e) => {
                errors.add("version_label", e);
                None
            }
        },
    }
}

pub(crate) fn body_map(ctx: &RequestContext, body: &axum::body::Bytes) -> ApiResult<Map<String, Value>> {
    if body.is_empty() {
        return Ok(Map::new());
    }
    match crate::views::parse_json_body(&ctx.headers, body)? {
        Value::Object(m) => Ok(m),
        other => Err(ApiError::Validation(drf::non_field(crate::views::not_a_dict_message(&other)))),
    }
}

// ------------------------------------------------------------------ Document and permissions

pub(crate) struct Target {
    pub(crate) root: DocRow,
    pub(crate) source: DocRow,
}

/// Root + latest version (like `_resolve_root_and_source_doc` with `latest_version`), with
/// permission check `change_document`; the latest version must be a PDF.
async fn target(state: &AppState, auth: &AuthUser, pk: &str) -> ApiResult<Target> {
    let t = target_any(state, auth, pk).await?;
    if t.source.mime_type != "application/pdf" {
        return Err(detail(StatusCode::BAD_REQUEST, "This document is not a PDF."));
    }
    Ok(t)
}

/// Like [`target`], without format check (for "Convert to PDF").
pub(crate) async fn target_any(state: &AppState, auth: &AuthUser, pk: &str) -> ApiResult<Target> {
    auth.context().require_model_perms(&DOCUMENT).map_err(|e| ApiError::Core(e.into()))?;
    let Some(id) = parse_pk(pk) else { return Err(not_found()) };
    let mut conn = state.db().acquire().await?;
    let Some(doc) = docs::load_live(&mut conn, id).await? else { return Err(not_found()) };
    let root = match doc.root_document_id {
        None => doc,
        Some(r) => docs::load_global(&mut conn, r).await?.unwrap_or(doc),
    };
    // FINDINGS B2: read the latest version still with the held connection, then return the connection
    // – the permission check fetches its own from the pool (never hold two at the same time).
    let source = latest_version(&mut conn, &root).await?;
    drop(conn);
    let user = auth.user();
    let allowed = user.has_perm("documents.change_document")
        && has_perms_owner_aware(state.db(), Some(user), "change_document", &DOCUMENT, ObjRef { id: root.id, owner_id: root.owner_id })
            .await
            .map_err(|e| ApiError::Core(e.into()))?;
    if !allowed {
        return Err(ApiError::ForbiddenText("Insufficient permissions"));
    }
    Ok(Target { root, source })
}

async fn latest_version(conn: &mut PgConnection, root: &DocRow) -> ApiResult<DocRow> {
    let latest: Option<i32> = sqlx::query_scalar(
        "SELECT id FROM documents_document WHERE root_document_id = $1 AND deleted_at IS NULL \
         ORDER BY version_index DESC NULLS LAST, id DESC LIMIT 1",
    )
    .bind(root.id as i32)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match latest {
        Some(id) => docs::load_global(conn, i64::from(id)).await?.unwrap_or_else(|| root.clone()),
        None => root.clone(),
    })
}

pub(crate) fn paths(state: &AppState, d: &DocRow) -> ApiResult<(PathBuf, Option<PathBuf>)> {
    let media = MediaCfg::from_config(&state.live_config());
    let src = media.checked_source_path(d).map_err(ApiError::Uncaught)?;
    let archive = media.checked_archive_path(d).map_err(ApiError::Uncaught)?.filter(|p| p.is_file());
    Ok((src, archive))
}

pub(crate) fn s(p: &FsPath) -> String {
    p.to_string_lossy().into_owned()
}

fn hit_json(h: &Hit) -> Value {
    json!({"page": h.page + 1, "term": h.term, "context": h.context, "rects": h.rects, "from_ocr": h.from_ocr})
}

/// `source` of the search answer: `archive` as soon as a hit comes only from the OCR text layer
/// (the UI then says the hits come from text recognition), otherwise `original`.
pub fn search_source(hits: &[Hit]) -> &'static str {
    if hits.iter().any(|h| h.from_ocr) { "archive" } else { "original" }
}

/// Search per page in the original **and** in the archive PDF (OCR text layer of scanned pages),
/// merged in the child process (archive hits mapped onto the original's pages, duplicates once).
async fn search_both(src: &FsPath, archive: Option<&FsPath>, terms: &[String], max_hits: usize) -> Result<(Vec<Hit>, bool), RunError> {
    let op = Op::Search { input: s(src), terms: terms.to_vec(), max_hits, ocr_input: archive.map(s) };
    match pl_pdftools::runner::run(op).await? {
        Reply::Hits { hits, truncated } => Ok((hits, truncated)),
        _ => Err(RunError::Protocol("unexpected reply".into())),
    }
}

/// Audit PR-388: the version the client looked at when it drew the marks (`source_version` of the
/// search answer / the version shown in the viewer). `Ok(None)` = not sent.
pub fn parse_source_version(v: Option<&Value>) -> Result<Option<i64>, Value> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) if n.as_i64().is_some_and(|i| i >= 1) => Ok(n.as_i64()),
        Some(_) => Err(drf::msg("A valid integer is required.")),
    }
}

/// Audit PR-388: do marks made on version `shown` still belong to the version that would be
/// redacted now (`current`, the latest)? A newer version may have other pages and text positions.
pub fn same_source_version(shown: Option<i64>, current: i64) -> bool {
    shown.is_none_or(|s| s == current)
}

/// Share of `hit` (area) covered by `area`; both as `[x0, y0, x1, y1]` in either corner order.
fn covered_share(hit: &pl_pdftools::job::Rect, area: &pl_pdftools::job::Rect) -> f64 {
    let norm = |r: &pl_pdftools::job::Rect| (r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3]));
    let (hx0, hy0, hx1, hy1) = norm(hit);
    let (ax0, ay0, ax1, ay1) = norm(area);
    let size = (hx1 - hx0) * (hy1 - hy0);
    if size <= 0.0 {
        return 0.0;
    }
    let w = (hx1.min(ax1) - hx0.max(ax0)).max(0.0);
    let h = (hy1.min(ay1) - hy0.max(ay0)).max(0.0);
    w * h / size
}

/// Audit PR-389: hits of the confirmed terms that are still found in the RESULT under a redacted
/// area (at least half of one of the hit's rectangles lies inside an area of the same page).
/// Hits elsewhere are the ones the user deliberately left unmarked and do not count.
pub fn surviving_hits<'a>(areas: &[Area], hits_in_result: &'a [Hit]) -> Vec<&'a Hit> {
    hits_in_result
        .iter()
        .filter(|h| h.rects.iter().any(|r| areas.iter().any(|a| a.page == h.page && covered_share(r, &a.rect) >= 0.5)))
        .collect()
}

/// Audit PR-390: only a run that removed content under at least one mark makes a version
/// "redacted". A pure metadata clean-up does not: the page content is unchanged.
pub fn content_redacted(report: &pl_pdftools::job::RedactReport) -> bool {
    report.marks > 0
}

/// Audit PR-276: answer (503) when the mark of a finished redaction could not be stored.
pub const MSG_REDACTION_NOT_RECORDED: &str =
    "The redaction could not be recorded, so no version was created. Nothing was changed; please try again.";

/// `consume_file` with `root_document_id` (new version), returns the task id.
pub(crate) async fn queue_version(state: &AppState, user_id: i64, root_id: i64, file: &FsPath, label: Option<String>) -> ApiResult<String> {
    let Some(queue) = crate::pdf_edit::pg_queue(state) else {
        return Err(detail(StatusCode::SERVICE_UNAVAILABLE, "New versions need the PaperRust task queue."));
    };
    let r: Result<uuid::Uuid, String> = async {
        let mut input = pl_consumer::ConsumableDocument::new(pl_consumer::DocumentSource::ApiUpload, file).map_err(|e| e.to_string())?;
        input.root_document_id = Some(root_id);
        let overrides = pl_consumer::DocumentMetadataOverrides {
            version_label: label,
            owner_id: Some(user_id),
            actor_id: Some(user_id),
            ..Default::default()
        };
        let kwargs = pl_consumer::task::consume_kwargs(&input, &overrides)?;
        let opts =
            pl_queue::EnqueueOptions { trigger_source: Some(pl_core::tasks::trigger_source::WEB_UI.to_string()), ..Default::default() };
        queue.enqueue(crate::pdf_edit::CONSUME_FILE, kwargs, opts).await.map_err(|e| e.to_string())
    }
    .await;
    r.map(|u| u.to_string()).map_err(|e| {
        tracing::warn!(target: LOG, "queueing new version failed: {e}");
        ApiError::Uncaught(e)
    })
}

/// File name of the new version: `<stem>-<suffix>.pdf` (stem from the original name).
pub fn output_name(original: Option<&str>, id: i64, suffix: &str) -> String {
    let stem = original
        .and_then(|o| FsPath::new(o).file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .map(|s| pl_templating::sanitize_filename(&s, ""))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{id:07}"));
    format!("{stem}-{suffix}.pdf")
}

pub(crate) fn scratch_file(state: &AppState, name: &str) -> ApiResult<PathBuf> {
    pl_pdfops::bulk::scratch_path(&state.config().scratch_dir, name).map_err(|e| ApiError::Uncaught(e.to_string()))
}

pub(crate) fn cleanup(p: &FsPath) {
    let _ = std::fs::remove_file(p);
    if let Some(d) = p.parent() {
        let _ = std::fs::remove_dir(d);
    }
}

// ------------------------------------------------------------------ redact/search/

/// POST /api/documents/{id}/redact/search/ `{"terms": [...]}`
pub async fn redact_search_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Path(pk): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    match redact_search(&state, &ctx, &auth, &pk, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn redact_search(state: &AppState, ctx: &RequestContext, auth: &AuthUser, pk: &str, body: &axum::body::Bytes) -> ApiResult<Response> {
    let m = body_map(ctx, body)?;
    let terms = parse_terms(m.get("terms")).map_err(|e| ApiError::Validation(json!({ "terms": e })))?;
    if terms.is_empty() {
        return Err(ApiError::Validation(json!({"terms": [drf::REQUIRED]})));
    }
    let t = target(state, auth, pk).await?;
    let (src, archive) = paths(state, &t.source)?;
    let (hits, truncated) = search_both(&src, archive.as_deref(), &terms, 500).await.map_err(run_error)?;
    Ok(ok(
        ctx,
        json!({"document": t.root.id, "version": t.source.id, "source": search_source(&hits), "truncated": truncated, "hits": hits.iter().map(hit_json).collect::<Vec<_>>()}),
    ))
}

// ------------------------------------------------------------------ redact/

/// POST /api/documents/{id}/redact/ `{"areas": [...], "terms": [...], "remove_metadata": bool, "version_label": str}`
pub async fn redact_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Path(pk): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    match redact(&state, &ctx, &auth, &pk, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn redact(state: &AppState, ctx: &RequestContext, auth: &AuthUser, pk: &str, body: &axum::body::Bytes) -> ApiResult<Response> {
    let m = body_map(ctx, body)?;
    let mut errors = Errors::default();
    let areas = parse_areas(m.get("areas")).unwrap_or_else(|e| {
        errors.add("areas", e);
        Vec::new()
    });
    let terms = parse_terms(m.get("terms")).unwrap_or_else(|e| {
        errors.add("terms", e);
        Vec::new()
    });
    let remove_metadata = bool_of(&m, "remove_metadata", &mut errors);
    // PR-389: terms whose hits the user confirmed in the dialog and sent as `areas`
    let verify_terms = parse_terms(m.get("verify_terms")).unwrap_or_else(|e| {
        errors.add("verify_terms", e);
        Vec::new()
    });
    // PR-388: the version the marks were drawn on
    let shown_version = parse_source_version(m.get("source_version")).unwrap_or_else(|e| {
        errors.add("source_version", e);
        None
    });
    let given_label = label_of(&m, &mut errors);
    if !errors.is_empty() {
        return Err(ApiError::Validation(Value::Object(errors.0)));
    }
    if areas.is_empty() && terms.is_empty() && !remove_metadata {
        return Err(ApiError::Validation(drf::non_field("Nothing to redact: give areas, search terms or remove_metadata.")));
    }
    // PR-390: a version without content marks is not called "Redacted"
    let label =
        given_label.or_else(|| Some(if areas.is_empty() && terms.is_empty() { "Metadata removed" } else { "Redacted" }.to_string()));
    let t = target(state, auth, pk).await?;
    // Audit PR-388: marks and search hits belong to the version the client saw. If a newer
    // version exists by now, they may point at other content there – refuse instead of redacting
    // the wrong places and calling the result redacted.
    if !same_source_version(shown_version, t.source.id) {
        return Err(detail(
            StatusCode::CONFLICT,
            "The document has a newer version than the one the marks were made on. Reload the document and check the marks again.",
        ));
    }
    let verify_areas = if verify_terms.is_empty() { Vec::new() } else { areas.clone() };
    let (src, archive) = paths(state, &t.source)?;
    let out = scratch_file(state, &output_name(t.source.original_filename.as_deref(), t.root.id, "redacted"))?;
    // The child searches the terms per page in the original and in the archive PDF (OCR text of
    // scanned pages), redacts every hit and verifies both text layers (fail-closed).
    let ocr_input = if terms.is_empty() { None } else { archive.as_deref().map(s) };
    let op = Op::Redact { input: s(&src), output: s(&out), areas, terms, remove_metadata, ocr_input };
    let report = match pl_pdftools::runner::run(op).await {
        Ok(Reply::Redacted(r)) => r,
        Ok(_) => {
            cleanup(&out);
            return Err(run_error(RunError::Protocol("unexpected reply".into())));
        }
        Err(e) => {
            cleanup(&out);
            return Err(run_error(e));
        }
    };
    // Audit PR-389: the dialog sends confirmed search hits as plain areas, so the child's own
    // term verification (only for `terms`) does not run for them. Search the RESULT for the
    // confirmed terms: none of them may be found under a redacted area any more (fail-closed; hits
    // the user left unmarked lie outside the areas and are not touched).
    if !verify_terms.is_empty() {
        let check = Op::Search { input: s(&out), terms: verify_terms, max_hits: 2000, ocr_input: None };
        let left = match pl_pdftools::runner::run(check).await {
            Ok(Reply::Hits { hits, .. }) => surviving_hits(&verify_areas, &hits).len(),
            Ok(_) => {
                cleanup(&out);
                return Err(run_error(RunError::Protocol("unexpected reply".into())));
            }
            Err(e) => {
                cleanup(&out);
                return Err(run_error(e));
            }
        };
        if left > 0 {
            cleanup(&out);
            tracing::warn!(target: LOG, "Redaction of document {} refused: {left} confirmed hit(s) still readable in the result", t.root.id);
            return Err(detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The redaction could not be verified: confirmed text is still readable under the marks. No version was created.",
            ));
        }
    }
    // Watch list (§4.1): checksum of the redacted file before it is ingested as a new version.
    // Audit PR-276: without the entry the new version would count as an ordinary one and the
    // sharing dialog would preselect the readable original without a hint. A redaction whose mark
    // cannot be stored is therefore not reported as done: nothing is queued, the result is removed.
    // Audit PR-390: only if content was really removed (`report.marks`); a pure metadata clean-up
    // leaves all text and images in place and must not be offered as the redacted version.
    let redacted = content_redacted(&report);
    if redacted {
        let sum_path = out.clone();
        let sum = tokio::task::spawn_blocking(move || pl_consumer::compute_checksum(&sum_path))
            .await
            .map_err(std::io::Error::other)
            .and_then(|r| r)
            .map_err(|e| format!("checksum of the redacted file: {e}"));
        let recorded = match sum {
            Ok(sum) => crate::redaction_marks::record(state.db(), t.root.id, t.source.id, &sum, auth.user().id)
                .await
                .map_err(|e| format!("recording the redaction mark: {e}")),
            Err(e) => Err(e),
        };
        if let Err(e) = recorded {
            cleanup(&out);
            tracing::error!(target: LOG, "Redaction of document {} not completed, no version was created: {e}", t.root.id);
            return Err(detail(StatusCode::SERVICE_UNAVAILABLE, MSG_REDACTION_NOT_RECORDED));
        }
    }
    let task_id = match queue_version(state, auth.user().id, t.root.id, &out, label).await {
        Ok(id) => id,
        Err(e) => {
            cleanup(&out);
            return Err(e);
        }
    };
    tracing::info!(target: LOG, "Redacted document {} (version {}): {} marks, {} glyphs; new version queued", t.root.id, t.source.id, report.marks, report.glyphs);
    Ok(ok(
        ctx,
        json!({"task_id": task_id, "document": t.root.id, "source_version": t.source.id, "content_redacted": redacted, "report": report}),
    ))
}

// ------------------------------------------------------------------ shrink/

/// POST /api/documents/{id}/shrink/ `{"preset": "lossless"|"standard"|"strong", "version_label": str}`
pub async fn shrink_handler(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Path(pk): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    match shrink(&state, &ctx, &auth, &pk, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn shrink(state: &AppState, ctx: &RequestContext, auth: &AuthUser, pk: &str, body: &axum::body::Bytes) -> ApiResult<Response> {
    let m = body_map(ctx, body)?;
    let mut errors = Errors::default();
    let preset = match m.get("preset") {
        None | Some(Value::Null) => ShrinkPreset::Standard,
        Some(Value::String(p)) => ShrinkPreset::parse(p).unwrap_or_else(|| {
            errors.add("preset", drf::msg(format!("\"{p}\" is not a valid choice.")));
            ShrinkPreset::Standard
        }),
        Some(_) => {
            errors.add("preset", drf::msg("Not a valid string."));
            ShrinkPreset::Standard
        }
    };
    let label = label_of(&m, &mut errors).or_else(|| Some("Shrunk".to_string()));
    if !errors.is_empty() {
        return Err(ApiError::Validation(Value::Object(errors.0)));
    }
    let t = target(state, auth, pk).await?;
    let (src, _) = paths(state, &t.source)?;
    let out = scratch_file(state, &output_name(t.source.original_filename.as_deref(), t.root.id, "small"))?;
    let report = match pl_pdftools::runner::run(Op::Shrink { input: s(&src), output: s(&out), preset }).await {
        Ok(Reply::Shrunk(r)) => r,
        Ok(_) => {
            cleanup(&out);
            return Err(run_error(RunError::Protocol("unexpected reply".into())));
        }
        Err(e) => {
            cleanup(&out);
            return Err(run_error(e));
        }
    };
    if report.size_after >= report.size_before {
        cleanup(&out);
        return Ok(ok(ctx, json!({"task_id": null, "document": t.root.id, "new_version": false, "report": report})));
    }
    let task_id = match queue_version(state, auth.user().id, t.root.id, &out, label).await {
        Ok(id) => id,
        Err(e) => {
            cleanup(&out);
            return Err(e);
        }
    };
    tracing::info!(target: LOG, "Shrunk document {} from {} to {} bytes; new version queued", t.root.id, report.size_before, report.size_after);
    Ok(ok(ctx, json!({"task_id": task_id, "document": t.root.id, "new_version": true, "report": report})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_validated_and_one_based() {
        let a = parse_areas(Some(&json!([{"page": 2, "rect": [1, 2, 30.5, 40]}]))).unwrap();
        assert_eq!(a, vec![Area { page: 1, rect: [1.0, 2.0, 30.5, 40.0] }]);
        assert!(parse_areas(Some(&json!([{"page": 0, "rect": [1, 2, 3, 4]}]))).is_err());
        assert!(parse_areas(Some(&json!([{"page": 1, "rect": [1, 2, 3]}]))).is_err());
        assert!(parse_areas(Some(&json!([{"page": 1, "rect": [1, 2, 1, 4]}]))).is_err());
        assert!(parse_areas(Some(&json!({"page": 1}))).is_err());
        assert_eq!(parse_areas(None).unwrap(), vec![]);
    }

    #[test]
    fn terms_trimmed_deduplicated_limited() {
        assert_eq!(parse_terms(Some(&json!([" a ", "a", "", "b"]))).unwrap(), vec!["a", "b"]);
        assert!(parse_terms(Some(&json!("a"))).is_err());
        assert!(parse_terms(Some(&json!(["x".repeat(201)]))).is_err());
        let many: Vec<String> = (0..51).map(|i| i.to_string()).collect();
        assert!(parse_terms(Some(&json!(many))).is_err());
    }

    #[test]
    fn missing_tool_is_503_with_clear_message() {
        let ApiError::Core(e) = run_error(RunError::NotInstalled) else { panic!("expected core error") };
        assert_eq!(e.status(), StatusCode::SERVICE_UNAVAILABLE);
        let detail = e.body_json().and_then(|b| b.get("detail")).and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(detail.contains("not installed") && detail.contains("paperrust-pdftool"), "{detail}");
        let ApiError::Core(e) = run_error(RunError::Timeout(5)) else { panic!("expected core error") };
        assert_eq!(e.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    /// Review finding 2026-11-27: hits of the original and of the OCR archive are reported together;
    /// `source` says `archive` as soon as one comes from text recognition, each hit says it itself.
    #[test]
    fn search_answer_marks_ocr_hits() {
        let h = |page, from_ocr| Hit { page, term: "x".into(), context: String::new(), rects: vec![], from_ocr };
        assert_eq!(search_source(&[h(0, false)]), "original");
        assert_eq!(search_source(&[]), "original");
        let both = [h(0, false), h(1, true)];
        assert_eq!(search_source(&both), "archive");
        assert_eq!(hit_json(&both[1])["from_ocr"], json!(true));
        assert_eq!(hit_json(&both[1])["page"], json!(2));
    }

    /// Audit PR-388: a confirmation made on an older version is refused; without the field
    /// (older clients) the behaviour is unchanged.
    #[test]
    fn stale_source_version_is_refused() {
        assert_eq!(parse_source_version(None), Ok(None));
        assert_eq!(parse_source_version(Some(&Value::Null)), Ok(None));
        assert_eq!(parse_source_version(Some(&json!(12))), Ok(Some(12)));
        assert!(parse_source_version(Some(&json!("12"))).is_err());
        assert!(parse_source_version(Some(&json!(0))).is_err());
        assert!(same_source_version(None, 12));
        assert!(same_source_version(Some(12), 12));
        assert!(!same_source_version(Some(11), 12), "a newer version exists");
    }

    /// Audit PR-389: a confirmed hit that is still found under its mark fails the run; a hit the
    /// user deliberately left unmarked (elsewhere, or on another page) does not.
    #[test]
    fn confirmed_hits_are_checked_in_the_result() {
        let hit = |page, rect: [f64; 4]| Hit { page, term: "secret".into(), context: String::new(), rects: vec![rect], from_ocr: false };
        let areas = [Area { page: 0, rect: [100.0, 700.0, 160.0, 712.0] }];
        // still there, under the mark (the dialog sends the hit rectangle itself as the area)
        let still = [hit(0, [100.0, 700.0, 160.0, 712.0])];
        assert_eq!(surviving_hits(&areas, &still).len(), 1);
        // same place, corners in the other order
        assert_eq!(surviving_hits(&areas, &[hit(0, [160.0, 712.0, 100.0, 700.0])]).len(), 1);
        // deselected hit further down the page, the same spot on another page, a neighbour that
        // only touches the mark
        let other = [hit(0, [100.0, 300.0, 160.0, 312.0]), hit(1, [100.0, 700.0, 160.0, 712.0]), hit(0, [158.0, 700.0, 220.0, 712.0])];
        assert!(surviving_hits(&areas, &other).is_empty());
        assert!(surviving_hits(&[], &still).is_empty());
    }

    /// Audit PR-390: metadata-only runs are not "redacted".
    #[test]
    fn metadata_only_is_not_content_redaction() {
        let meta_only = pl_pdftools::job::RedactReport { metadata_removed: 3, ..Default::default() };
        assert!(!content_redacted(&meta_only));
        assert!(!content_redacted(&pl_pdftools::job::RedactReport::default()));
        assert!(content_redacted(&pl_pdftools::job::RedactReport { marks: 1, glyphs: 6, ..Default::default() }));
    }

    #[test]
    fn output_names() {
        assert_eq!(output_name(Some("Rechnung März.pdf"), 7, "redacted"), "Rechnung März-redacted.pdf");
        assert_eq!(output_name(None, 7, "small"), "0000007-small.pdf");
        assert_eq!(output_name(Some("../../x.pdf"), 7, "small"), "x-small.pdf");
    }
}
