// upstream: src/documents/views.py@v3.4.2 (SharedLinkView.get, serve_file)
//           src/documents/models.py@v3.4.2 (ShareLink, ShareLinkBundle.absolute_file_path)
//           src/paperless/urls.py@v3.4.2 (^share/(?P<slug>\w+)/?$)

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use chrono::Utc;
use pl_core::AppState;

use crate::compat;
use crate::config;
use crate::db;
use crate::docfile::{self, Ctx, ServeError};
use crate::naming;
use crate::resolve;
use crate::serve;

/// Python `\w+` (Unicode word characters).
fn is_slug(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The language Django's LocaleMiddleware would activate (for the translated texts of the
/// 202/503 bundle answers, [`crate::share_i18n`]). Review 1 N1: same negotiation as Django
/// (`pl_core::locale`, cookie name with `PAPERLESS_COOKIE_PREFIX`, `Accept-Language` q-sorted).
fn active_language(headers: &HeaderMap, language_cookie_name: &str) -> &'static str {
    pl_core::locale::language_from_headers(headers, language_cookie_name)
}

/// GET /share/{slug}[/]
pub async fn shared_link(State(state): State<AppState>, Path(slug): Path<String>, headers: HeaderMap) -> Response {
    if !is_slug(&slug) {
        // No URL pattern matches upstream -> Django 404 page.
        return compat::django_404();
    }
    match inner(&state, &slug, &headers).await {
        Ok(r) => r,
        Err(e) => compat::internal("shared link", e),
    }
}

/// What a public link hands out.
#[derive(Debug, Clone, Copy)]
enum Shared {
    /// One document (share link; the document may be in the trash, as upstream).
    Document(i64),
    /// The documents of a bundle (id of the bundle).
    Bundle(i64),
}

/// Is the document one the creator may see? (`$1` document id; trash included like the link itself.)
fn document_shared_sql(permitted_sql: &str) -> String {
    format!("SELECT EXISTS (SELECT 1 FROM ({permitted_sql}) p(id) WHERE p.id = $1::int8)")
}

/// May the creator see every linked, non-deleted document of the bundle? (`$1` bundle id; the same
/// set the build checks, `pl_fields_views::bundle_task`.)
fn bundle_shared_sql(permitted_sql: &str) -> String {
    format!(
        "SELECT NOT EXISTS (SELECT 1 FROM documents_sharelinkbundle_documents t JOIN documents_document d ON d.id = t.document_id WHERE t.sharelinkbundle_id = $1::int8 AND d.deleted_at IS NULL AND d.id NOT IN ({permitted_sql}))"
    )
}

/// PaperRust (audit PR-140, Known difference 17): a share link is handed to people without an
/// account, on the authority of the user who created it. That authority is checked again at every
/// request, not only when the link or the bundle was made: the creator must still exist, be
/// active, hold `documents.view_document` and may still see the document(s). Otherwise the link
/// answers like an unknown one. A link without a creator has nobody to answer for it and is not
/// served. Costs one query for the creator and, unless they are a superuser, one for the documents.
async fn creator_may_share(db: &sqlx::PgPool, owner_id: Option<i64>, what: Shared) -> Result<bool, sqlx::Error> {
    let Some(owner_id) = owner_id else {
        return Ok(false);
    };
    let Some(owner) = pl_authz::user::load_user_by_id(db, owner_id).await? else {
        return Ok(false);
    };
    if !owner.has_perm("documents.view_document") {
        // also covers an inactive creator
        return Ok(false);
    }
    if pl_authz::objects::user_is_unrestricted(Some(&owner)) {
        return Ok(true);
    }
    let permitted = |include_deleted: bool| {
        pl_authz::objects::permitted_document_ids(Some(&owner), "view_document", include_deleted).to_string(sea_query::PostgresQueryBuilder)
    };
    let (sql, id) = match what {
        Shared::Document(id) => (document_shared_sql(&permitted(true)), id),
        Shared::Bundle(id) => (bundle_shared_sql(&permitted(false)), id),
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql)).bind(id).fetch_one(db).await
}

async fn inner(state: &AppState, slug: &str, headers: &HeaderMap) -> Result<Response, sqlx::Error> {
    let cx = Ctx::new(state);
    let db = cx.db;
    let login = &cx.cfg.login_url;
    let now = Utc::now();

    if let Some(link) = db::share_link(db, slug).await? {
        if link.expiration.is_some_and(|e| e < now) {
            return Ok(compat::redirect(&format!("{login}?sharelink_expired=1")));
        }
        if !creator_may_share(db, link.owner_id, Shared::Document(link.document_id)).await? {
            tracing::info!(target: "paperrust.share", "share link refused: its creator may no longer share the document");
            return Ok(compat::redirect(&format!("{login}?sharelink_notfound=1")));
        }
        // share_link.document: FK access through the base manager (trash included).
        let Some(doc) = db::load_doc(db, link.document_id, true).await? else {
            return Ok(compat::redirect(&format!("{login}?sharelink_notfound=1")));
        };
        let context = resolve::root_of(db, &doc).await?;
        let use_archive = link.file_version == "archive" && doc.has_archive_version();
        return Ok(match docfile::serve_file(cx, &doc, &context, use_archive, "inline", false).await {
            Ok(r) => r,
            Err(ServeError::NotFound) => compat::redirect(&format!("{login}?sharelink_notfound=1")),
            Err(ServeError::Db(e)) => return Err(e),
            Err(ServeError::Io(e)) => compat::internal("shared link io", e),
        });
    }

    let Some(bundle) = db::share_link_bundle(db, slug).await? else {
        return Ok(compat::redirect(&format!("{login}?sharelink_notfound=1")));
    };
    if bundle.expiration.is_some_and(|e| e < now) {
        return Ok(compat::redirect(&format!("{login}?sharelink_expired=1")));
    }
    if !creator_may_share(db, bundle.owner_id, Shared::Bundle(bundle.id)).await? {
        tracing::info!(target: "paperrust.share", "share link bundle refused: its creator may no longer share its documents");
        return Ok(compat::redirect(&format!("{login}?sharelink_notfound=1")));
    }
    let lang = active_language(headers, &state.config().language_cookie_name);
    if bundle.status == "pending" || bundle.status == "processing" {
        return Ok(compat::plain(StatusCode::ACCEPTED, crate::share_i18n::preparing(lang)));
    }
    let path = bundle_absolute_path(&cx.cfg.share_link_bundle_dir, &bundle.file_path);
    let opened = match (&bundle.status[..], path) {
        ("failed", _) | (_, None) => None,
        (_, Some(p)) => serve::open(Some(&p)).await.ok(),
    };
    let Some(opened) = opened else {
        return Ok(compat::plain(StatusCode::SERVICE_UNAVAILABLE, crate::share_i18n::unavailable(lang)));
    };
    let mut r = docfile::file_response(opened, "application/zip");
    let short: String = bundle.slug.chars().take(12).collect();
    let cd = naming::bundle_disposition(&format!("paperrust-share-{short}.zip"));
    if let Ok(v) = HeaderValue::from_str(&cd) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

/// `ShareLinkBundle.absolute_file_path`: relative, resolved, inside the bundle directory.
fn bundle_absolute_path(dir: &std::path::Path, file_path: &str) -> Option<std::path::PathBuf> {
    if file_path.is_empty() {
        return None;
    }
    let rel = std::path::Path::new(file_path);
    if rel.is_absolute() || file_path.starts_with('/') {
        return None;
    }
    // `config::resolve` keeps a path it cannot canonicalize as it is, and `Path::starts_with`
    // compares components without interpreting `..`: `dir/../x` "starts with" `dir`. So a name with
    // a parent, root or drive component is refused before anything is resolved.
    if !rel.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return None;
    }
    let bundle_dir = config::resolve(dir);
    let abs = config::resolve(&bundle_dir.join(rel));
    if !abs.starts_with(&bundle_dir) {
        return None;
    }
    Some(abs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-140: the request-time check uses the creator's current permission set; a bundle is judged
    /// on the same documents its build is.
    #[test]
    fn share_checks_use_current_permissions() {
        let d = document_shared_sql("SELECT 7");
        assert_eq!(d, "SELECT EXISTS (SELECT 1 FROM (SELECT 7) p(id) WHERE p.id = $1::int8)");
        let b = bundle_shared_sql("SELECT 7");
        assert!(b.starts_with("SELECT NOT EXISTS"));
        assert!(
            b.contains("t.sharelinkbundle_id = $1::int8") && b.contains("d.deleted_at IS NULL") && b.contains("d.id NOT IN (SELECT 7)")
        );
    }

    /// Lean finding Files F-1: a stored bundle name must not leave the bundle directory, also when
    /// the target cannot be canonicalized (missing file) and the check is purely lexical.
    #[test]
    fn bundle_path_stays_in_bundle_dir() {
        let tmp = std::env::temp_dir().join(format!("plfiles-bundle-{}", uuid::Uuid::new_v4().simple()));
        let dir = tmp.join("bundles");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.zip"), b"x").unwrap();
        std::fs::write(tmp.join("outside.zip"), b"x").unwrap();
        let inside = bundle_absolute_path(&dir, "a.zip").unwrap();
        assert!(inside.starts_with(config::resolve(&dir)));
        assert!(bundle_absolute_path(&dir, "sub/later.zip").is_some());
        assert_eq!(bundle_absolute_path(&dir, ""), None);
        assert_eq!(bundle_absolute_path(&dir, "/etc/passwd"), None);
        // existing target outside
        assert_eq!(bundle_absolute_path(&dir, "../outside.zip"), None);
        // missing targets: nothing to canonicalize, previously accepted
        assert_eq!(bundle_absolute_path(&dir, "../missing.zip"), None);
        assert_eq!(bundle_absolute_path(&dir, "missing/../../outside.zip"), None);
        assert_eq!(bundle_absolute_path(&dir, "sub/../a.zip"), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn slugs() {
        assert!(is_slug("abc_123"));
        assert!(is_slug("123notaslug"));
        assert!(!is_slug("a-b"));
        assert!(!is_slug(""));
    }

    #[test]
    fn languages() {
        let c = "django_language";
        let mut h = HeaderMap::new();
        assert_eq!(active_language(&h, c), "en-us");
        h.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("de-CH,de;q=0.9"));
        assert_eq!(active_language(&h, c), "de-de");
        assert_eq!(crate::share_i18n::unavailable(active_language(&h, c)), "Das Freigabelink-Paket ist nicht verfügbar.");
        h.insert(header::COOKIE, HeaderValue::from_static("a=b; django_language=en-us"));
        assert_eq!(active_language(&h, c), "en-us");
        // Review 1 N1: q-sorted, not the first entry; prefixed cookie name
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("en;q=0.1, de;q=0.9"));
        assert_ne!(active_language(&h, c), "en-us");
        h.insert(header::COOKIE, HeaderValue::from_static("pl_django_language=en-us"));
        assert_ne!(active_language(&h, c), "en-us");
        assert_eq!(active_language(&h, "pl_django_language"), "en-us");
    }
}
