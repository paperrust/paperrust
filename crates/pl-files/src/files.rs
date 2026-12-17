// upstream: src/documents/views.py@v3.4.2 (DocumentViewSet.download, preview, thumb,
//           file_response, _resolve_request_and_root_doc)
//           src/documents/conditionals.py@v3.4.2 (preview_etag, preview_last_modified,
//           thumbnail_etag, thumbnail_last_modified)
//
// Routes are wrapped with `pl_core::route::drf_view(.., ALLOW_READ_ONLY)` (Allow + Vary: Accept
// on every response, like DRF's finalize_response).

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use pl_authz::models::DOCUMENT;
use pl_authz::{AuthError, AuthUser, User};
use pl_core::AppState;

use crate::compat;
use crate::conditional;
use crate::db::{self, DocRow};
use crate::docfile::{self, Ctx, ServeError};
use crate::naming;
use crate::perms;
use crate::resolve::{self, Params, VersionError};
use crate::serve;

/// A response the view *raised* (DRF exception handling), as opposed to one it returned.
/// Raised responses bypass `condition()` / `cache_control()` post-processing.
pub enum Outcome {
    Returned(Response),
    Raised(Response),
}

impl Outcome {
    fn into_response(self) -> Response {
        match self {
            Outcome::Returned(r) | Outcome::Raised(r) => r,
        }
    }
}

/// DRF `initial()`: authentication + `IsAuthenticated` + `PaperlessObjectPermissions.has_permission`
/// (GET/HEAD → `documents.view_document`).
#[allow(clippy::result_large_err)]
fn drf_check(auth: Result<AuthUser, AuthError>) -> Result<AuthUser, Response> {
    let auth = auth.map_err(IntoResponse::into_response)?;
    auth.require_model_perms(&DOCUMENT).map_err(IntoResponse::into_response)?;
    Ok(auth)
}

/// DRF router pk: lookup regex `[^/.]+`; non-integers 500 upstream, 404 here (Known difference 2).
fn parse_pk(id: &str) -> Option<i64> {
    match resolve::py_int(id) {
        Ok(Some(v)) => Some(v),
        _ => None,
    }
}

enum StepError {
    Db(sqlx::Error),
    Auth(AuthError),
}

impl From<sqlx::Error> for StepError {
    fn from(e: sqlx::Error) -> Self {
        StepError::Db(e)
    }
}

impl From<AuthError> for StepError {
    fn from(e: AuthError) -> Self {
        StepError::Auth(e)
    }
}

fn step_error(context: &str, e: StepError) -> Outcome {
    match e {
        StepError::Db(e) => Outcome::Raised(compat::internal(context, e)),
        StepError::Auth(e) => Outcome::Raised(e.into_response()),
    }
}

/// `_resolve_request_and_root_doc(pk, request, include_deleted=True)` + object permission.
async fn request_and_root(cx: Ctx<'_>, user: &User, pk: Option<i64>) -> Result<Result<(DocRow, DocRow), Outcome>, StepError> {
    let Some(pk) = pk else {
        return Ok(Err(Outcome::Raised(compat::drf_not_found())));
    };
    let Some(request_doc) = db::load_doc(cx.db, pk, true).await? else {
        return Ok(Err(Outcome::Raised(compat::drf_not_found())));
    };
    let root = resolve::root_of(cx.db, &request_doc).await?;
    if !perms::has_view_on_root(cx.db, user, root.id, root.owner_id).await? {
        return Ok(Err(Outcome::Returned(compat::insufficient_permissions())));
    }
    Ok(Ok((request_doc, root)))
}

/// `request_and_root` with step errors mapped to a raised response. `Ok` means the user may
/// view the requested document (object permission checked).
#[allow(clippy::result_large_err)]
async fn authorize(cx: Ctx<'_>, user: &User, pk: Option<i64>, context: &str) -> Result<(DocRow, DocRow), Outcome> {
    match request_and_root(cx, user, pk).await {
        Ok(r) => r,
        Err(e) => Err(step_error(context, e)),
    }
}

/// `_get_effective_file_doc` with the view's error mapping.
async fn effective(cx: Ctx<'_>, request_doc: &DocRow, root: &DocRow, params: &Params) -> Result<Result<DocRow, Outcome>, StepError> {
    Ok(match resolve::effective_file_doc(cx.db, request_doc, root, params).await? {
        Ok(d) => Ok(d),
        Err(VersionError::Invalid) => Err(Outcome::Raised(compat::drf_detail(StatusCode::NOT_FOUND, "Invalid version parameter"))),
        Err(VersionError::NotFound) => Err(Outcome::Raised(compat::drf_not_found())),
    })
}

fn map_serve(e: ServeError) -> Outcome {
    match e {
        ServeError::NotFound => Outcome::Raised(compat::drf_not_found()),
        ServeError::Db(e) => Outcome::Raised(compat::internal("serve_file db", e)),
        ServeError::Io(e) => Outcome::Raised(compat::internal("serve_file io", e)),
    }
}

/// `request_and_root` + `_get_effective_file_doc`: the one document row a response is built
/// from. Preview and thumb take their validators and their bytes from this same row (audit
/// PR-351), so a version created or removed meanwhile cannot pair one version's ETag with
/// another version's file.
#[allow(clippy::result_large_err)]
async fn authorized_file_doc(cx: Ctx<'_>, user: &User, pk: Option<i64>, params: &Params, context: &str) -> Result<DocRow, Outcome> {
    let (request_doc, root) = authorize(cx, user, pk, context).await?;
    match effective(cx, &request_doc, &root, params).await {
        Ok(r) => r,
        Err(e) => Err(step_error(context, e)),
    }
}

/// The body shared by download and preview (`file_response` / `preview`) for the already
/// resolved file document.
async fn serve_doc(cx: Ctx<'_>, file_doc: DocRow, params: &Params, disposition: &str, follow_formatting: bool) -> Outcome {
    let step = async {
        let context = resolve::root_of(cx.db, &file_doc).await?;
        let use_archive = !params.original_requested() && file_doc.has_archive_version();
        Ok::<_, StepError>(match docfile::serve_file(cx, &file_doc, &context, use_archive, disposition, follow_formatting).await {
            Ok(r) => Outcome::Returned(r),
            Err(e) => map_serve(e),
        })
    };
    match step.await {
        Ok(o) => o,
        Err(e) => step_error("file view", e),
    }
}

/// GET /api/documents/{id}/download/
pub async fn download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    auth: Result<AuthUser, AuthError>,
) -> Response {
    let auth = match drf_check(auth) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let cx = Ctx::new(&state);
    let params = Params::parse(raw.as_deref());
    match authorized_file_doc(cx, auth.user(), parse_pk(&id), &params, "file view").await {
        Ok(file_doc) => serve_doc(cx, file_doc, &params, "attachment", params.follow_formatting()).await.into_response(),
        Err(o) => o.into_response(),
    }
}

/// `(etag, last_modified)` as computed by the upstream `condition()` callbacks.
type Validators = (Option<String>, Option<i64>);

/// Run `cache_control(no_cache=True)` + `condition()` around a view, but only after the
/// object permission check passed (Known difference 7: upstream evaluates the conditions
/// first and so answers 304/412 and leaks ETag/Last-Modified to users without object rights).
///
/// Order: `authorize` -> `validators` -> precondition (304/412) -> `view`. A refused request
/// gets only the `cache_control` post-processing, never validators.
///
/// `authorize` returns what the response is built from (the selected document row, an opened
/// file); `validators` derives ETag / Last-Modified from exactly that value and `view` serves
/// it. Nothing is selected a second time in between (audit PR-351).
async fn guarded_conditional_view<T, A, AFut, V, F, FFut>(
    method: &Method,
    headers: &HeaderMap,
    authorize: A,
    validators: V,
    view: F,
) -> Response
where
    A: FnOnce() -> AFut,
    AFut: std::future::Future<Output = Result<T, Outcome>>,
    V: FnOnce(&T) -> Validators,
    F: FnOnce(T) -> FFut,
    FFut: std::future::Future<Output = Outcome>,
{
    let granted = match authorize().await {
        Ok(t) => t,
        Err(Outcome::Returned(r)) => return conditional::finish(r, method, None, None),
        Err(Outcome::Raised(r)) => return r,
    };
    let (etag, last_modified) = validators(&granted);
    let etag = etag.map(|e| conditional::quote_etag(&e));
    let pre = conditional::evaluate(method, headers, etag.as_deref(), last_modified);
    let outcome = match conditional::precondition_response(&pre) {
        Some(r) => Outcome::Returned(r),
        None => view(granted).await,
    };
    match outcome {
        Outcome::Returned(r) => conditional::finish(r, method, etag.as_deref(), last_modified),
        Outcome::Raised(r) => r,
    }
}

/// `preview_etag` / `preview_last_modified` for the document that is served.
fn preview_validators(file_doc: &DocRow, original_requested: bool) -> Validators {
    let etag = if original_requested { Some(file_doc.checksum.clone()) } else { file_doc.archive_checksum.clone() };
    (etag, Some(file_doc.modified.timestamp()))
}

/// GET /api/documents/{id}/preview/
pub async fn preview(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    method: Method,
    headers: HeaderMap,
    auth: Result<AuthUser, AuthError>,
) -> Response {
    let auth = match drf_check(auth) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let cx = Ctx::new(&state);
    let params = Params::parse(raw.as_deref());
    let pk = parse_pk(&id);
    let user = auth.user();
    guarded_conditional_view(
        &method,
        &headers,
        || authorized_file_doc(cx, user, pk, &params, "preview"),
        |file_doc| preview_validators(file_doc, params.original_requested()),
        |file_doc| serve_doc(cx, file_doc, &params, "inline", false),
    )
    .await
}

/// Validators of a thumbnail, taken from the opened file (the handle whose bytes are sent).
///
/// `thumbnail_etag` upstream is the checksum of the *original*. The thumbnail can be rendered
/// anew without the original changing (`document_thumbnails`, repair, changed rendering), and
/// `If-None-Match` wins over `If-Modified-Since`, so clients kept the old image forever (audit
/// PR-352). The ETag therefore also carries the thumbnail file's modification time (ns) and
/// size: no hashing, the metadata is read once with the open. Known difference 12.
fn thumbnail_validators(checksum: &str, file: Option<&serve::OpenedFile>) -> Validators {
    let Some(f) = file else {
        return (None, None);
    };
    let since_epoch = f.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let nanos = since_epoch.map(|d| d.as_nanos()).unwrap_or(0);
    (Some(format!("{checksum}-{nanos:x}-{:x}", f.len)), since_epoch.map(|d| d.as_secs() as i64))
}

/// GET /api/documents/{id}/thumb/
pub async fn thumb(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    method: Method,
    headers: HeaderMap,
    auth: Result<AuthUser, AuthError>,
) -> Response {
    let auth = match drf_check(auth) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let cx = Ctx::new(&state);
    let params = Params::parse(raw.as_deref());
    let pk = parse_pk(&id);
    let user = auth.user();
    guarded_conditional_view(
        &method,
        &headers,
        || async {
            let file_doc = authorized_file_doc(cx, user, pk, &params, "thumb").await?;
            // Opened once: validators and body come from this handle.
            let path = docfile::thumbnail_path(cx, &file_doc);
            let opened = serve::open_within(&cx.cfg.thumbnail_dir, Some(&path)).await;
            Ok((file_doc, opened))
        },
        |(file_doc, opened)| thumbnail_validators(&file_doc.checksum, opened.as_ref().ok()),
        |(file_doc, opened)| async move {
            match opened {
                Ok(f) => {
                    let mut r = docfile::file_response(f, "image/webp");
                    // FileResponse derives Content-Disposition from the file name.
                    let name = format!("{:07}.webp", file_doc.id);
                    if let Some(cd) = naming::django_content_disposition(false, &name)
                        && let Ok(v) = HeaderValue::from_str(&cd)
                    {
                        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
                    }
                    Outcome::Returned(r)
                }
                Err(e) => map_serve(e.into()),
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use std::cell::Cell;

    fn run<F: std::future::Future>(f: F) -> F::Output {
        match tokio::runtime::Builder::new_current_thread().build() {
            Ok(rt) => rt.block_on(f),
            Err(e) => panic!("runtime: {e}"),
        }
    }

    fn if_none_match(v: &'static str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("if-none-match", HeaderValue::from_static(v));
        h
    }

    fn ok_body() -> Outcome {
        Outcome::Returned(Response::new(Body::from("file")))
    }

    /// Regression (Known difference 7): a user without object permission must get 403 even with
    /// a matching If-None-Match; the validators must not be computed and no ETag /
    /// Last-Modified may be attached.
    #[test]
    fn refused_request_never_sees_validators_or_304() {
        let validators_ran = Cell::new(false);
        let view_ran = Cell::new(false);
        let r = run(guarded_conditional_view(
            &Method::GET,
            &if_none_match("\"secret-checksum\""),
            || async { Err::<(), _>(Outcome::Returned(compat::insufficient_permissions())) },
            |_| {
                validators_ran.set(true);
                (Some("secret-checksum".to_string()), Some(1_600_000_000))
            },
            |()| async {
                view_ran.set(true);
                ok_body()
            },
        ));
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert!(!validators_ran.get());
        assert!(!view_ran.get());
        assert!(r.headers().get(header::ETAG).is_none());
        assert!(r.headers().get(header::LAST_MODIFIED).is_none());
        assert_eq!(r.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-cache"));
    }

    #[test]
    fn granted_request_keeps_conditional_semantics() {
        let r = run(guarded_conditional_view(
            &Method::GET,
            &if_none_match("\"abc\""),
            || async { Ok::<_, Outcome>(()) },
            |_| (Some("abc".to_string()), Some(1_600_000_000)),
            |()| async { ok_body() },
        ));
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(r.headers().get(header::ETAG).and_then(|v| v.to_str().ok()), Some("\"abc\""));

        let r = run(guarded_conditional_view(
            &Method::GET,
            &if_none_match("\"old\""),
            || async { Ok::<_, Outcome>(()) },
            |_| (Some("abc".to_string()), Some(1_600_000_000)),
            |()| async { ok_body() },
        ));
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::ETAG).and_then(|v| v.to_str().ok()), Some("\"abc\""));
        assert!(r.headers().get(header::LAST_MODIFIED).is_some());
    }

    #[test]
    fn raised_refusal_passes_through_untouched() {
        let r = run(guarded_conditional_view(
            &Method::GET,
            &if_none_match("\"abc\""),
            || async { Err::<(), _>(Outcome::Raised(compat::drf_not_found())) },
            |_| (Some("abc".to_string()), None),
            |()| async { ok_body() },
        ));
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert!(r.headers().get(header::ETAG).is_none());
        assert!(r.headers().get(header::CACHE_CONTROL).is_none());
    }

    fn doc(id: i64, checksum: &str, archive_checksum: Option<&str>, modified: i64) -> DocRow {
        DocRow {
            id,
            title: String::new(),
            created: chrono::NaiveDate::default(),
            modified: chrono::DateTime::from_timestamp(modified, 0).unwrap_or_default(),
            checksum: checksum.into(),
            archive_checksum: archive_checksum.map(str::to_string),
            mime_type: "application/pdf".into(),
            filename: None,
            archive_filename: archive_checksum.map(|_| "a.pdf".to_string()),
            owner_id: None,
            root_document_id: None,
            correspondent: None,
        }
    }

    /// Audit PR-351: the "current version" changes with every look (a version is added while the
    /// request runs). The response must describe one version only: the ETag is the one of the
    /// document whose bytes are sent, because the document is selected exactly once.
    #[test]
    fn validators_and_body_come_from_one_selection() {
        let selections = Cell::new(0u32);
        // each selection sees a newer version
        let select = || {
            selections.set(selections.get() + 1);
            let n = i64::from(selections.get());
            doc(n, &format!("orig-v{n}"), Some(&format!("arch-v{n}")), 1_600_000_000 + n)
        };
        let r = run(guarded_conditional_view(
            &Method::GET,
            &HeaderMap::new(),
            || async { Ok::<_, Outcome>(select()) },
            |d| preview_validators(d, false),
            |d| async move { Outcome::Returned(Response::new(Body::from(format!("bytes of {}", d.archive_checksum.unwrap_or_default())))) },
        ));
        assert_eq!(selections.get(), 1, "the effective document is selected once per response");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::ETAG).and_then(|v| v.to_str().ok()), Some("\"arch-v1\""));
        assert_eq!(
            r.headers().get(header::LAST_MODIFIED).and_then(|v| v.to_str().ok()),
            Some(conditional::http_date(1_600_000_001).as_str())
        );
        let body = run(axum::body::to_bytes(r.into_body(), 1024)).unwrap_or_default();
        assert_eq!(&body[..], b"bytes of arch-v1");
    }

    #[test]
    fn preview_validators_like_upstream() {
        let d = doc(1, "orig", Some("arch"), 1_600_000_000);
        assert_eq!(preview_validators(&d, false), (Some("arch".to_string()), Some(1_600_000_000)));
        assert_eq!(preview_validators(&d, true), (Some("orig".to_string()), Some(1_600_000_000)));
        // `preview_etag` without an archive version: no ETag
        assert_eq!(preview_validators(&doc(1, "orig", None, 5), false), (None, Some(5)));
    }

    /// Audit PR-352: rendering the thumbnail anew (same original, new WebP file) must change the
    /// ETag, so a client holding the old one gets the new image instead of 304.
    #[test]
    fn regenerated_thumbnail_gets_a_new_etag() {
        let dir = std::env::temp_dir().join(format!("plfiles-thumb-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("0000001.webp");
        let open = |p: &std::path::Path| run(serve::open_within(&dir, Some(p)));

        std::fs::write(&path, b"first rendering").unwrap();
        let first = open(&path).unwrap();
        let (etag1, lm1) = thumbnail_validators("checksum-of-original", Some(&first));
        let etag1 = etag1.unwrap();
        assert!(etag1.starts_with("checksum-of-original-"), "{etag1}");
        assert!(lm1.is_some());
        // unchanged file: stable validators
        assert_eq!(thumbnail_validators("checksum-of-original", Some(&open(&path).unwrap())).0.as_deref(), Some(etag1.as_str()));

        // regenerated with other bytes (other length); the original's checksum is the same
        std::fs::write(&path, b"second rendering, changed settings").unwrap();
        let second = open(&path).unwrap();
        let (etag2, _) = thumbnail_validators("checksum-of-original", Some(&second));
        let etag2 = etag2.unwrap();
        assert_ne!(etag1, etag2);

        // a client that kept the first ETag now gets the body, not 304
        let quoted_old: &'static str = Box::leak(conditional::quote_etag(&etag1).into_boxed_str());
        let r = run(guarded_conditional_view(
            &Method::GET,
            &if_none_match(quoted_old),
            || async { Ok::<_, Outcome>(second) },
            |f| thumbnail_validators("checksum-of-original", Some(f)),
            |_| async { ok_body() },
        ));
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::ETAG).and_then(|v| v.to_str().ok()), Some(conditional::quote_etag(&etag2).as_str()));

        // missing thumbnail: no validators at all (the view answers 404)
        assert_eq!(thumbnail_validators("x", None), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
