//! pl-docfilter – filtering and ordering of the document list (`/api/documents/`).
//!
//! upstream: src/documents/filters.py@v3.4.2 (DocumentFilterSet, CustomFieldQueryParser,
//! DocumentsOrderingFilter), src/documents/views.py@v3.4.2 (DocumentViewSet.filter_backends,
//! search_fields, ordering_fields, get_queryset)
//!
//! Contract: docs/contract/pl-docfilter.md. This crate provides **no routes**, but the
//! building blocks with which pl-documents filters and sorts the list:
//!
//! ```ignore
//! let mut q = Query::select().column((DOC, "id")).from(Alias::new("documents_document"))
//!     .and_where(root_document_id IS NULL AND deleted_at IS NULL).to_owned();
//! pl_docfilter::apply(&mut q, &params, &user, &ctx, &pool).await?;          // DjangoFilterBackend + SearchFilter
//! pl_docfilter::apply_ordering(&mut q, params.get("ordering"), &pool).await?; // DocumentsOrderingFilter
//! // afterwards: visibility (PermittedObjectsFilter, pl-authz), pagination
//! ```
//!
//! The outer query must read `FROM "documents_document"` without an alias (see [`sql::DOC`]).

pub mod ast;
pub mod cfquery;
pub mod dates;
pub mod db;
pub mod error;
pub mod filterset;
pub mod ordering;
pub mod params;
pub mod perms;
pub mod pyval;
mod relative_dp;
mod relative_dp_data;
pub mod search;
pub mod sql;
pub mod textfold;
pub mod trigger;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use pl_core::ApiRoute;
use sea_query::SelectStatement;

pub use db::{ConnFilterDb, CustomFieldDef, FilterDb};
pub use error::FilterError;
pub use params::QueryParams;
pub use pl_domain::filter::FolderCond;
pub use sql::DOC;
pub use trigger::{CustomFieldQueryMatch, custom_field_query_matching_ids};

/// The requesting (authenticated) user.
pub use pl_authz::User;

/// The caller, for the filters whose result depends on what the caller may see beyond the
/// visibility of the listed documents themselves: document link back references (audit PR-106)
/// and folders (audit PR-342).
#[derive(Debug, Clone)]
pub struct Viewer {
    pub user_id: i64,
    /// `[user_id, -group_id, …]` (subjects as in `paperrust_folder_grant`)
    pub subjects: Vec<i64>,
    /// `permitted_document_ids(user, "view_document")` (root documents outside the trash)
    pub visible_documents: SelectStatement,
}

impl Viewer {
    /// `None` for an active superuser (sees everything).
    pub fn of(user: &User) -> Option<Viewer> {
        if pl_authz::objects::user_is_active_superuser(Some(user)) {
            return None;
        }
        let mut subjects = vec![user.id];
        subjects.extend(user.groups.iter().map(|g| -g));
        Some(Viewer {
            user_id: user.id,
            subjects,
            visible_documents: pl_authz::objects::permitted_document_ids(Some(user), "view_document", false),
        })
    }
}

/// Runtime context (configuration and reference time).
#[derive(Debug, Clone)]
pub struct FilterContext {
    /// `PAPERLESS_TIME_ZONE` (Django `TIME_ZONE`, active time zone)
    pub tz: Tz,
    /// Reference time for relative date expressions (`timezone.localtime()` in upstream)
    pub now: DateTime<Utc>,
    /// `PAPERLESS_DATE_PARSER_LANGUAGES` (None = all languages)
    pub date_parser_languages: Option<Vec<String>>,
    /// The caller whose rights limit document link and folder filters; `None` = unrestricted
    /// (superuser, or a system context such as workflow triggers). Set by [`FilterContext::for_user`].
    pub viewer: Option<Viewer>,
}

impl FilterContext {
    /// Context without a caller (`viewer = None`): document link and folder filters are **not**
    /// limited to what a user may see. Requests of a user use [`FilterContext::for_user`].
    ///
    /// `date_parser_languages` comes from the configuration (`PAPERLESS_DATE_PARSER_LANGUAGES`,
    /// read through `pl_core::config::var`, so a value saved in the UI applies too), like
    /// `settings.DATE_PARSER_LANGUAGES` upstream (audit PR-108).
    pub fn new(tz: Tz) -> Self {
        let langs = parse_date_parser_languages(pl_core::config::var("PAPERLESS_DATE_PARSER_LANGUAGES").as_deref());
        FilterContext { tz, now: Utc::now(), date_parser_languages: langs, viewer: None }
    }

    /// Context for a request of `user`: like [`FilterContext::new`], plus the caller for the
    /// filters that must not confirm relations or folders the caller cannot see.
    pub fn for_user(tz: Tz, user: &User) -> Self {
        let mut c = FilterContext::new(tz);
        c.viewer = Viewer::of(user);
        c
    }
}

/// `settings.DATE_PARSER_LANGUAGES` from the raw `PAPERLESS_DATE_PARSER_LANGUAGES` value
/// (`parse_dateparser_languages`: codes joined by `+`; a `zh-*` locale adds `zh`). Unset or empty →
/// `None` (all languages). Unknown codes are kept and simply match no language data (upstream
/// refuses to start with an unknown locale).
pub fn parse_date_parser_languages(raw: Option<&str>) -> Option<Vec<String>> {
    let raw = raw.map(str::trim).filter(|r| !r.is_empty())?;
    let mut list: Vec<String> = raw.split('+').map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
    if list.iter().any(|l| l.starts_with("zh-")) && !list.iter().any(|l| l == "zh") {
        list.push("zh".into());
    }
    if list.is_empty() { None } else { Some(list) }
}

/// DjangoFilterBackend (`DocumentFilterSet`) and SearchFilter (`?search=`) in upstream
/// order. Only adds `WHERE` conditions (AND-combined); never widens
/// visibility.
pub async fn apply<D: FilterDb>(
    q: &mut SelectStatement,
    params: &QueryParams,
    user: &User,
    ctx: &FilterContext,
    db: &D,
) -> Result<(), FilterError> {
    filterset::apply_filterset(q, params, user, ctx, db).await?;
    let search = params.get("search");
    let fold = if search.is_some_and(|s| !s.trim().is_empty()) { db.upper_fold().await } else { None };
    search::search_cond_folded(search, fold.as_deref())?.apply_to(q);
    Ok(())
}

/// `true` if the request contains a full-text substring filter over the content
/// (`title_content`, `content__i*`, `?search=`). Such conditions cannot be evaluated via an
/// index (full scan with `UPPER` per row, see docs/contract/pgvalidate.md section 9);
/// pl-documents then fetches page and count in **one** scan.
pub fn has_content_text_filter(params: &QueryParams) -> bool {
    const NAMES: [&str; 6] =
        ["title_content", "content__icontains", "content__istartswith", "content__iendswith", "content__iexact", "search"];
    NAMES.iter().any(|n| params.get(n).is_some_and(|v| !pyval::py_strip(v).is_empty()))
}

/// `DocumentsOrderingFilter` + default ordering `-created, -id`. Expects a query
/// without ORDER BY and sets the complete ordering.
pub async fn apply_ordering<D: FilterDb>(q: &mut SelectStatement, ordering: Option<&str>, db: &D) -> Result<(), FilterError> {
    ordering::apply_ordering(q, ordering, db).await
}

/// This crate provides no routes.
pub fn routes() -> Vec<ApiRoute> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-108: the configured value reaches the filter context.
    #[test]
    fn date_parser_languages_from_setting() {
        assert_eq!(parse_date_parser_languages(None), None);
        assert_eq!(parse_date_parser_languages(Some("")), None);
        assert_eq!(parse_date_parser_languages(Some(" ")), None);
        assert_eq!(parse_date_parser_languages(Some("de+fr")), Some(vec!["de".to_string(), "fr".to_string()]));
        assert_eq!(parse_date_parser_languages(Some("zh-Hans+de")), Some(vec!["zh-Hans".to_string(), "de".to_string(), "zh".to_string()]));
        assert_eq!(parse_date_parser_languages(Some("en")), Some(vec!["en".to_string()]));
    }

    fn user(id: i64, superuser: bool) -> User {
        User {
            id,
            username: format!("u{id}"),
            password: String::new(),
            first_name: String::new(),
            last_name: String::new(),
            email: String::new(),
            is_active: true,
            is_staff: false,
            is_superuser: superuser,
            last_login: None,
            date_joined: Utc::now(),
            groups: vec![3, 9],
            permissions: Default::default(),
        }
    }

    #[test]
    fn viewer_of_user() {
        assert!(Viewer::of(&user(1, true)).is_none());
        let v = Viewer::of(&user(7, false)).unwrap();
        assert_eq!((v.user_id, v.subjects), (7, vec![7, -3, -9]));
        let tz: Tz = "Europe/Zurich".parse().unwrap();
        assert!(FilterContext::new(tz).viewer.is_none());
        assert!(FilterContext::for_user(tz, &user(7, false)).viewer.is_some());
        assert!(FilterContext::for_user(tz, &user(1, true)).viewer.is_none());
    }
}
