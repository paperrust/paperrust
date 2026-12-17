//! Handlers of the object and document endpoints.

use std::collections::HashMap;

use axum::extract::{Path, Query};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use pl_domain::model::*;
use pl_domain::query::DocQuery;
use pl_domain::{DomainError, Kind};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::V2;
use crate::error::{V2Error, V2Result};
use crate::http::{Caller, OptCaller, V2Json, if_match, json, json_with_rev, truthy};

pub(crate) fn parse_uuid(s: &str) -> V2Result<Uuid> {
    Uuid::parse_str(s).map_err(|_| V2Error(DomainError::NotFound))
}

fn parse_limit(s: Option<&String>) -> V2Result<i64> {
    match s {
        None => Ok(0),
        Some(v) => match v.parse::<i64>() {
            Ok(n) if (1..=1000).contains(&n) => Ok(n),
            _ => Err(V2Error(DomainError::field("limit", "Must be between 1 and 1000."))),
        },
    }
}

// ------------------------------------------------------------------------------ server, me

pub async fn server(v2: V2, OptCaller(p): OptCaller) -> V2Result<Response> {
    let mut has_feed = v2.feed.is_some();
    let mut meta = None;
    if p.is_some()
        && let Some(f) = &v2.feed
    {
        match f.meta().await {
            Ok(m) => meta = Some(m),
            // PR-166: the feed exists but capture is switched off (or not installed): do not advertise
            // it; the client then reconciles in full instead of running into a 503 on `/sync/changes`.
            Err(DomainError::NotInstalled(_)) => has_feed = false,
            Err(e) => return Err(V2Error(e)),
        }
    }
    Ok(json(&server_body(p.is_some(), has_feed, meta.as_ref())))
}

/// Body of `GET /server`. `meta` is only read for a signed-in caller; without it (no feed attached,
/// or capture disabled) the three feed fields are `null`.
fn server_body(authenticated: bool, has_feed: bool, meta: Option<&pl_domain::repo::FeedMeta>) -> Value {
    let mut features = vec!["device_tokens", "files_range", "documents_query"];
    if has_feed {
        features.push("sync");
    }
    let mut body = json!({ "product": "paperrust", "api": 2, "features": features });
    if authenticated {
        body["version"] = json!(pl_core::brand::PAPERRUST_VERSION);
        match meta {
            Some(m) => {
                body["server_uuid"] = json!(m.server_uuid);
                // PR-007: bound to this instance like the cursors of `/sync/changes`
                body["min_cursor"] = json!(pl_domain::repo::format_feed_cursor_for(&m.server_uuid, m.min_cursor));
                body["perm_epoch"] = json!(m.perm_epoch);
            }
            None => {
                body["server_uuid"] = Value::Null;
                body["min_cursor"] = Value::Null;
                body["perm_epoch"] = Value::Null;
            }
        }
    }
    body
}

pub async fn me(v2: V2, Caller(p): Caller) -> V2Result<Response> {
    Ok(json(&v2.repo.me(&p).await?))
}

pub async fn get_ui_settings(v2: V2, Caller(p): Caller) -> V2Result<Response> {
    Ok(json(&json!({ "settings": v2.repo.ui_settings(&p).await? })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiSettingsBody {
    settings: Value,
}

pub async fn put_ui_settings(v2: V2, Caller(p): Caller, V2Json(b): V2Json<UiSettingsBody>) -> V2Result<Response> {
    Ok(json(&json!({ "settings": v2.repo.set_ui_settings(&p, &b.settings).await? })))
}

// ------------------------------------------------------------------------------ Objekte

pub async fn list_objects(v2: V2, kind: Kind, Caller(p): Caller, q: HashMap<String, String>) -> V2Result<Response> {
    let req = ListRequest {
        cursor: q.get("cursor").cloned(),
        limit: parse_limit(q.get("limit"))?,
        sort: q.get("sort").cloned(),
        name_contains: q.get("name_contains").cloned(),
        count: truthy(q.get("count").map(String::as_str)),
        document_count: truthy(q.get("document_count").map(String::as_str)),
        sharing: q.get("include").is_some_and(|i| i.split(',').any(|x| x.trim() == "sharing")),
    };
    Ok(json(&v2.repo.list(&p, kind, &req).await?))
}

pub async fn get_object(v2: V2, kind: Kind, Caller(p): Caller, uuid: String, q: HashMap<String, String>) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    let sharing = q.get("include").is_some_and(|i| i.split(',').any(|x| x.trim() == "sharing"));
    let o = v2.repo.get(&p, kind, uuid, sharing).await?;
    let rev = o.meta().rev;
    Ok(json_with_rev(StatusCode::OK, &o, Some(rev)))
}

pub async fn create_object(v2: V2, kind: Kind, Caller(p): Caller, w: ObjectWrite) -> V2Result<Response> {
    let o = v2.repo.create(&p, kind, &w).await?;
    let rev = o.meta().rev;
    Ok(json_with_rev(StatusCode::CREATED, &o, Some(rev)))
}

pub async fn update_object(v2: V2, kind: Kind, Caller(p): Caller, uuid: String, headers: HeaderMap, w: ObjectWrite) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    let o = v2.repo.update(&p, kind, uuid, if_match(&headers)?, &w).await?;
    let rev = o.meta().rev;
    Ok(json_with_rev(StatusCode::OK, &o, Some(rev)))
}

pub async fn delete_object(v2: V2, kind: Kind, Caller(p): Caller, uuid: String, headers: HeaderMap) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    v2.repo.delete(&p, kind, uuid, if_match(&headers)?).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchBody {
    kind: String,
    uuids: Vec<Uuid>,
    #[serde(default)]
    include: Vec<String>,
}

pub async fn batch(v2: V2, Caller(p): Caller, V2Json(b): V2Json<BatchBody>) -> V2Result<Response> {
    let kind = Kind::parse(&b.kind).ok_or_else(|| V2Error(DomainError::field("kind", format!("Unknown kind \"{}\".", b.kind))))?;
    if b.uuids.len() > 500 {
        return Err(V2Error(DomainError::field("uuids", "At most 500 per request.")));
    }
    let include = DocInclude::parse(b.include.iter().map(String::as_str))?;
    let (items, missing) = v2.repo.batch(&p, kind, &b.uuids, include).await?;
    Ok(json(&json!({ "items": items, "missing": missing })))
}

// ------------------------------------------------------------------------------ Dokumente

pub async fn list_documents(v2: V2, Caller(p): Caller, Query(q): Query<HashMap<String, String>>) -> V2Result<Response> {
    let dq = DocQuery {
        filter: None,
        sort: q.get("sort").cloned(),
        limit: match q.get("limit") {
            None => None,
            Some(_) => Some(parse_limit(q.get("limit"))?),
        },
        cursor: q.get("cursor").cloned(),
        include: q.get("include").map(|i| i.split(',').map(|s| s.trim().to_string()).collect()).unwrap_or_default(),
        count: truthy(q.get("count").map(String::as_str)),
    };
    Ok(json(&v2.repo.query_documents(&p, &dq).await?))
}

pub async fn query_documents(v2: V2, Caller(p): Caller, V2Json(dq): V2Json<DocQuery>) -> V2Result<Response> {
    Ok(json(&v2.repo.query_documents(&p, &dq).await?))
}

pub async fn get_document(
    v2: V2,
    Caller(p): Caller,
    Path(uuid): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    let include = DocInclude::parse(q.get("include").map(|s| s.as_str()).unwrap_or("").split(','))?;
    let d = v2.repo.get_document(&p, uuid, include).await?;
    let rev = d.meta.rev;
    Ok(json_with_rev(StatusCode::OK, &d, Some(rev)))
}

pub async fn patch_document(
    v2: V2,
    Caller(p): Caller,
    Path(uuid): Path<String>,
    headers: HeaderMap,
    V2Json(patch): V2Json<DocumentPatch>,
) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    let d = v2.repo.patch_document(&p, uuid, if_match(&headers)?, &patch).await?;
    let rev = d.meta.rev;
    Ok(json_with_rev(StatusCode::OK, &d, Some(rev)))
}

pub async fn notes(v2: V2, Caller(p): Caller, Path(uuid): Path<String>) -> V2Result<Response> {
    Ok(json(&json!({ "items": v2.repo.notes(&p, parse_uuid(&uuid)?).await? })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteBody {
    note: String,
    /// `plain` (default) or `markdown` (paperless-ngx 3.5, #14626)
    #[serde(default)]
    format: Option<String>,
}

pub async fn add_note(v2: V2, Caller(p): Caller, Path(uuid): Path<String>, V2Json(b): V2Json<NoteBody>) -> V2Result<Response> {
    let format = b.format.as_deref().unwrap_or("plain");
    let items = v2.repo.add_note(&p, parse_uuid(&uuid)?, &b.note, format).await?;
    Ok(json_with_rev(StatusCode::CREATED, &json!({ "items": items }), None))
}

pub async fn delete_note(v2: V2, Caller(p): Caller, Path((uuid, note)): Path<(String, i64)>) -> V2Result<Response> {
    Ok(json(&json!({ "items": v2.repo.delete_note(&p, parse_uuid(&uuid)?, note).await? })))
}

pub async fn file(
    v2: V2,
    Caller(p): Caller,
    Path((uuid, variant)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> V2Result<Response> {
    let uuid = parse_uuid(&uuid)?;
    let variant = FileVariant::parse(&variant).ok_or(V2Error(DomainError::NotFound))?;
    let f = v2.repo.file(&p, uuid, variant).await?;
    crate::files::serve(&method, &headers, f).await
}

pub async fn not_found() -> Response {
    V2Error(DomainError::NotFound).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-166: a feed whose capture is disabled is not advertised; PR-007: `min_cursor` carries the instance.
    #[test]
    fn server_body_reflects_the_feed_state() {
        let meta = pl_domain::repo::FeedMeta {
            server_uuid: "3f2b8c1e-9d4a-4c55-8a10-000000000001".into(),
            perm_epoch: 4,
            min_cursor: 7,
            last_seq: 9,
        };
        let on = server_body(true, true, Some(&meta));
        assert!(on["features"].as_array().unwrap().contains(&json!("sync")));
        assert_eq!(on["min_cursor"], "c2.3f2b8c1e9d4a.7");
        assert_eq!(on["perm_epoch"], 4);
        let off = server_body(true, false, None);
        assert!(!off["features"].as_array().unwrap().contains(&json!("sync")));
        assert!(off["server_uuid"].is_null() && off["min_cursor"].is_null() && off["perm_epoch"].is_null());
        // anonymous: no version, no feed data
        let anon = server_body(false, true, None);
        assert!(anon.get("version").is_none() && anon.get("server_uuid").is_none());
    }
}
