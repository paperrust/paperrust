//! History per workflow (`paperrust_workflow_run`): list with cursor pagination (newest first),
//! counters, cleanup.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use pl_consumer::workflow_ext;
use pl_core::AppState;
use serde_json::{Value, json};
use sqlx::Row;

use crate::common::{self, VIEW_DOCUMENT, VIEW_WORKFLOW, Who};
use crate::error::{AErr, json as json_resp};

/// What the history tells about the document of a run (PR-008). `shown`: id → (title, in trash)
/// of the documents the user may see – the model permission `view_document` **and** the object
/// permission. Any other document is only "a document": no id, no title.
fn document_ref(doc: Option<i64>, shown: &std::collections::HashMap<i64, (String, bool)>) -> Value {
    match doc {
        None => Value::Null,
        Some(d) => match shown.get(&d) {
            Some((title, trashed)) => json!({"id": d, "title": title, "in_trash": trashed}),
            None => json!({"id": null, "hidden": true}),
        },
    }
}

/// May the history be narrowed to one document? Only for a document the user may see; otherwise
/// the answer must not differ from "no runs", or dates and results could be tied to a document
/// the user cannot open (PR-008).
fn may_filter_by_document(has_model_perm: bool, object_visible: bool) -> bool {
    has_model_perm && object_visible
}

pub const DEFAULT_PAGE: i64 = 50;
pub const MAX_PAGE: i64 = 200;

#[derive(serde::Deserialize, Default)]
pub struct RunQuery {
    pub cursor: Option<String>,
    pub limit: Option<String>,
    pub result: Option<String>,
    pub document: Option<String>,
}

/// GET /workflows/{id}/runs
pub async fn list(State(st): State<AppState>, who: Who, Path(id): Path<String>, Query(q): Query<RunQuery>) -> Result<Response, AErr> {
    let user = who.require(&[VIEW_WORKFLOW])?;
    let id = common::path_id(&id)?;
    let limit = match q.limit.as_deref() {
        None | Some("") => DEFAULT_PAGE,
        Some(s) => s
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_PAGE).contains(n))
            .ok_or_else(|| AErr::field("limit", &format!("Ensure this value is between 1 and {MAX_PAGE}.")))?,
    };
    let cursor = match q.cursor.as_deref() {
        None | Some("") => None,
        Some(s) => Some(s.parse::<i64>().map_err(|_| AErr::field("cursor", "Invalid cursor."))?),
    };
    let result = match q.result.as_deref() {
        None | Some("") => None,
        Some(r @ ("ok" | "skipped" | "error")) => Some(r.to_string()),
        Some(_) => return Err(AErr::field("result", "\"result\" must be ok, skipped or error.")),
    };
    let document = match q.document.as_deref() {
        None | Some("") => None,
        Some(s) => Some(s.parse::<i32>().map_err(|_| AErr::field("document", "A valid integer is required."))?),
    };
    workflow_ext::ensure_pool(st.db()).await?;
    let mut conn = st.db().acquire().await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents_workflow WHERE id = $1)")
        .bind(i32::try_from(id).unwrap_or(-1))
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Err(AErr::NotFound);
    }
    // `view_workflow` opens the history, but not documents: without `view_document` (model
    // permission) every document stays anonymous, whatever its owner or grants say.
    let may_view_docs = user.has_perm(VIEW_DOCUMENT);
    let filter_ok = match document {
        None => true,
        Some(d) => {
            let visible = may_view_docs && !common::permitted_docs(&mut conn, user, "view_document", &[i64::from(d)]).await?.is_empty();
            may_filter_by_document(may_view_docs, visible)
        }
    };
    let rows = sqlx::query(
        "SELECT r.id, r.trigger_type, r.document_id, r.run_at, r.result, r.branch, r.code, r.message, r.changed_fields, r.source \
         FROM paperrust_workflow_run r WHERE r.workflow_id = $1 \
         AND ($2::bigint IS NULL OR r.id < $2) AND ($3::text IS NULL OR r.result = $3) AND ($4::int IS NULL OR r.document_id = $4) \
         ORDER BY r.id DESC LIMIT $5",
    )
    .bind(i32::try_from(id).unwrap_or(-1))
    .bind(cursor)
    .bind(result.as_deref())
    .bind(document)
    // a filter on a document the user may not see matches nothing
    .bind(if filter_ok { limit + 1 } else { 0 })
    .fetch_all(&mut *conn)
    .await?;
    let has_more = rows.len() as i64 > limit;
    let rows = &rows[..rows.len().min(limit as usize)];
    let doc_ids: Vec<i64> = rows.iter().filter_map(|r| r.try_get::<Option<i32>, _>(2).ok().flatten().map(i64::from)).collect();
    let visible = if may_view_docs { common::permitted_docs(&mut conn, user, "view_document", &doc_ids).await? } else { Vec::new() };
    let ids32: Vec<i32> = visible.iter().filter_map(|i| i32::try_from(*i).ok()).collect();
    let titles: std::collections::HashMap<i64, (String, bool)> =
        sqlx::query("SELECT id, title, deleted_at IS NOT NULL FROM documents_document WHERE id = ANY($1)")
            .bind(&ids32)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .filter_map(|r| {
                Some((i64::from(r.try_get::<i32, _>(0).ok()?), (r.try_get::<String, _>(1).ok()?, r.try_get::<bool, _>(2).ok()?)))
            })
            .collect();
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let at: chrono::DateTime<chrono::Utc> = r.try_get(3)?;
        let doc: Option<i64> = r.try_get::<Option<i32>, _>(2)?.map(i64::from);
        // not visible or permanently deleted: just "a document", without id/title
        let document = document_ref(doc, &titles);
        let tt = i64::from(r.try_get::<i16, _>(1)?);
        items.push(json!({
            "id": r.try_get::<i64, _>(0)?,
            "trigger_type": tt,
            "trigger_key": crate::summary::trigger_key(tt),
            "document": document,
            "run_at": at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "result": r.try_get::<String, _>(4)?,
            "branch": r.try_get::<String, _>(5)?,
            "code": r.try_get::<String, _>(6)?,
            "message": r.try_get::<String, _>(7)?,
            "changed_fields": r.try_get::<Value, _>(8)?,
            "source": r.try_get::<Option<i16>, _>(9)?,
        }));
    }
    let next = if has_more { rows.last().and_then(|r| r.try_get::<i64, _>(0).ok()).map(|i| i.to_string()) } else { None };
    let week_start = crate::workflows::week_start_utc(*st.tz(), chrono::Utc::now());
    let c = sqlx::query(
        "SELECT count(*) FILTER (WHERE run_at >= $2 AND result <> 'skipped'), count(*) FILTER (WHERE run_at >= $2 AND result = 'error'), count(*) \
         FROM paperrust_workflow_run WHERE workflow_id = $1",
    )
    .bind(i32::try_from(id).unwrap_or(-1))
    .bind(week_start)
    .fetch_one(&mut *conn)
    .await?;
    Ok(json_resp(
        StatusCode::OK,
        &json!({
            "items": items,
            "next_cursor": next,
            "counts": {"this_week": c.try_get::<i64, _>(0)?, "errors_this_week": c.try_get::<i64, _>(1)?, "total": c.try_get::<i64, _>(2)?},
            "retention_days": workflow_ext::retention_days(),
        }),
    ))
}

/// POST /runs/cleanup `{"older_than_days"?}` – superuser; without it the configured period.
pub async fn cleanup(State(st): State<AppState>, who: Who, headers: HeaderMap, body: Bytes) -> Result<Response, AErr> {
    if !who.user().is_superuser {
        return Err(AErr::forbidden());
    }
    let b = common::body_object(&headers, &body)?;
    let days = common::opt_int(&b, "older_than_days")?.unwrap_or_else(workflow_ext::retention_days);
    if days < 1 {
        return Err(AErr::field("older_than_days", "Ensure this value is greater than or equal to 1."));
    }
    workflow_ext::ensure_pool(st.db()).await?;
    let mut conn = st.db().acquire().await?;
    let n = workflow_ext::cleanup(&mut conn, days).await?;
    Ok(json_resp(StatusCode::OK, &json!({"deleted": n, "older_than_days": days})))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-008: a document the user may not see gives neither id nor title.
    #[test]
    fn hidden_documents_stay_anonymous() {
        let mut shown = std::collections::HashMap::new();
        shown.insert(4_i64, ("Invoice".to_string(), false));
        assert_eq!(document_ref(Some(4), &shown), json!({"id": 4, "title": "Invoice", "in_trash": false}));
        let hidden = document_ref(Some(5), &shown);
        assert_eq!(hidden, json!({"id": null, "hidden": true}));
        assert!(!hidden.to_string().contains('5'));
        assert_eq!(document_ref(None, &shown), Value::Null);
        // without the model permission nothing is in `shown` at all
        assert_eq!(document_ref(Some(4), &std::collections::HashMap::new()), json!({"id": null, "hidden": true}));
    }

    /// PR-008 role matrix of the `document` filter: model permission x object visibility.
    #[test]
    fn document_filter_needs_model_and_object_permission() {
        assert!(may_filter_by_document(true, true));
        assert!(!may_filter_by_document(true, false), "foreign private document");
        assert!(!may_filter_by_document(false, true), "no view_document, even for an own or public document");
        assert!(!may_filter_by_document(false, false));
    }
}
