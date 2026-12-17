//! Regression tests for the audit findings of the paperless-ngx mode (PR-183, PR-450, PR-423)
//! against a minimal v1 mock (only 127.0.0.1, synthetic data).

mod common;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use common::{Running, serve};
use pl_sync_client::secret::MemoryStore;
use pl_sync_client::store::SelectionItem;
use pl_sync_client::tls::TlsOptions;
use pl_sync_client::{Gateway, GwRequest, ProfileConfig, SyncClient};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const TOKEN: &str = "ngx-test-token";

#[derive(Default)]
struct Ngx {
    /// endpoints answering 403 (`correspondents`, `documents` …)
    deny: HashSet<String>,
    user_id: i64,
    permissions: Vec<String>,
}

type N = Arc<Mutex<Ngx>>;

fn authed(h: &HeaderMap) -> bool {
    h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(&format!("Token {TOKEN}"))
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, axum::Json(json!({"detail": "You do not have permission to perform this action."}))).into_response()
}

async fn token(axum::Json(b): axum::Json<Value>) -> Response {
    if b["username"] == "alice" && b["password"] == "alice-pass" {
        axum::Json(json!({"token": TOKEN})).into_response()
    } else {
        (StatusCode::BAD_REQUEST, axum::Json(json!({"non_field_errors": ["Unable to log in with provided credentials."]}))).into_response()
    }
}

async fn ui_settings(State(n): State<N>, h: HeaderMap) -> Response {
    if !authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let n = n.lock().unwrap();
    axum::Json(json!({"user": {"id": n.user_id, "username": "alice", "is_superuser": false, "is_staff": false},
                      "settings": {}, "permissions": n.permissions}))
    .into_response()
}

fn docs() -> Vec<Value> {
    (1..=2)
        .map(|i| {
            json!({"id": i, "title": format!("Vertrag {i}"), "content": "geheim", "tags": [1], "correspondent": 1, "document_type": null,
                   "storage_path": null, "created": "2024-01-31", "added": "2024-02-01T10:00:00Z", "modified": "2024-02-01T10:00:00Z",
                   "archive_serial_number": null, "owner": 3, "user_can_change": true, "notes": [], "custom_fields": [], "page_count": 1,
                   "mime_type": "application/pdf", "original_file_name": "v.pdf", "archived_file_name": null})
        })
        .collect()
}

async fn list(State(n): State<N>, h: HeaderMap, Path(ep): Path<String>, Query(q): Query<Vec<(String, String)>>) -> Response {
    if !authed(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if n.lock().unwrap().deny.contains(&ep) {
        return forbidden();
    }
    let results: Vec<Value> = match ep.as_str() {
        "tags" => vec![json!({"id": 1, "name": "Verträge", "matching_algorithm": 0, "match": "", "is_insensitive": true, "owner": null})],
        "correspondents" => {
            vec![json!({"id": 1, "name": "Kanzlei Muster", "matching_algorithm": 0, "match": "", "is_insensitive": true, "owner": null})]
        }
        "users" => vec![json!({"id": 3, "username": "alice", "first_name": "", "last_name": ""}), json!({"id": 4, "username": "bob"})],
        "documents" => {
            let ids: Option<Vec<i64>> =
                q.iter().find(|(k, _)| k == "id__in").map(|(_, v)| v.split(',').filter_map(|x| x.parse().ok()).collect());
            let all = docs();
            let hit: Vec<Value> =
                all.iter().filter(|d| ids.as_ref().is_none_or(|l| l.contains(&d["id"].as_i64().unwrap()))).cloned().collect();
            return axum::Json(json!({"count": hit.len(), "next": null, "previous": null, "all": [1, 2], "results": hit})).into_response();
        }
        _ => vec![],
    };
    axum::Json(json!({"count": results.len(), "next": null, "previous": null, "results": results})).into_response()
}

async fn start() -> (N, Running) {
    let n: N = Arc::new(Mutex::new(Ngx {
        user_id: 3,
        permissions: vec!["view_document".into(), "view_correspondent".into()],
        ..Default::default()
    }));
    let app = Router::new()
        .route("/api/token/", post(token))
        .route("/api/ui_settings/", get(ui_settings))
        .route("/api/{endpoint}/", get(list))
        .with_state(n.clone());
    (n, serve(app, None).await)
}

async fn open(url: &str, dir: &std::path::Path, secrets: Arc<MemoryStore>) -> SyncClient {
    let cfg = ProfileConfig {
        profile_id: "ngx1".into(),
        url: url.into(),
        tls: TlsOptions::default(),
        dir: dir.join("profiles").join("ngx1"),
        device_name: "Test-Laptop".into(),
        flavor: "ngx".into(),
    };
    let c = SyncClient::open(cfg, secrets).await.unwrap();
    c.set_resolve_throttle(Duration::ZERO);
    c
}

fn local(path: &str) -> GwRequest {
    GwRequest { method: "GET".into(), path: path.into(), query: Some("source=local".into()), headers: vec![], body: vec![] }
}

fn body(r: &pl_sync_client::GwResponse) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

/// PR-450: paperless-ngx refuses (403) an object kind that was mirrored before → the mirrored
/// objects of this kind go (list and detail), with an empty response cache.
/// PR-183 (ngx): the document list is refused → the mirrored documents go.
#[tokio::test]
async fn ngx_revoked_permissions_remove_mirrored_data() {
    let (n, srv) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let c = open(&srv.url(false), dir.path(), Arc::new(MemoryStore::default())).await;
    c.login("alice", Zeroizing::new("alice-pass".to_string()), None).await.unwrap();
    let tag = pl_sync_client::remote::ngx::ngx_uuid(2, 1);
    c.apply_selection(&[SelectionItem { kind: "tag".into(), key: tag, files: "none".into() }]).await.unwrap();
    c.sync_once().await.unwrap();
    let r = c.replica();
    assert_eq!(r.count_objects("correspondent").await.unwrap(), 1);
    assert_eq!(r.count_objects("user").await.unwrap(), 2);
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    let gw = Gateway::new(c.clone());
    assert_eq!(body(&gw.handle(local("/api/correspondents/")).await)["count"], 1);
    let n_cache: i64 =
        sqlx::query_scalar("SELECT count(*) FROM http_cache WHERE key LIKE '%correspondents%'").fetch_one(r.pool()).await.unwrap();
    assert_eq!(n_cache, 0, "the test runs with an empty response cache for this endpoint");

    // model permission revoked on the server
    {
        let mut g = n.lock().unwrap();
        g.deny.insert("correspondents".into());
        g.deny.insert("users".into());
        g.permissions = vec!["view_document".into()];
    }
    c.sync_once().await.unwrap();
    assert_eq!(r.count_objects("correspondent").await.unwrap(), 0);
    assert_eq!(r.count_objects("user").await.unwrap(), 0);
    let l = body(&gw.handle(local("/api/correspondents/")).await);
    assert_eq!(l["count"], 0, "{l}");
    assert_eq!(gw.handle(local("/api/correspondents/1/")).await.status, 404);
    assert_eq!(r.count_objects("tag").await.unwrap(), 1, "other kinds stay");
    assert_eq!(r.count_documents(true).await.unwrap(), 2);

    // document permission revoked
    n.lock().unwrap().deny.insert("documents".into());
    let rep = c.sync_once().await.unwrap();
    assert_eq!(rep.documents_removed, 2);
    assert_eq!(r.count_documents(false).await.unwrap(), 0);
    c.sync_once().await.unwrap();

    // a network error removes nothing
    n.lock().unwrap().deny.clear();
    c.sync_once().await.unwrap();
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    srv.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(c.sync_once().await.unwrap_err().is_offline());
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    assert_eq!(r.count_objects("tag").await.unwrap(), 1);
}

/// PR-423 (ngx): the user name now belongs to another account (other user ID) → the replica of the
/// previous account is discarded at login.
#[tokio::test]
async fn ngx_reused_user_name_does_not_inherit_the_replica() {
    let (n, srv) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let c = open(&srv.url(false), dir.path(), Arc::new(MemoryStore::default())).await;
    c.login("alice", Zeroizing::new("alice-pass".to_string()), None).await.unwrap();
    let tag = pl_sync_client::remote::ngx::ngx_uuid(2, 1);
    c.apply_selection(&[SelectionItem { kind: "tag".into(), key: tag, files: "none".into() }]).await.unwrap();
    c.sync_once().await.unwrap();
    assert_eq!(c.replica().count_documents(true).await.unwrap(), 2);
    c.logout(false).await.unwrap();
    c.login("alice", Zeroizing::new("alice-pass".to_string()), None).await.unwrap();
    assert_eq!(c.replica().count_documents(true).await.unwrap(), 2, "same account keeps its replica");
    c.logout(false).await.unwrap();
    n.lock().unwrap().user_id = 44;
    c.login("alice", Zeroizing::new("alice-pass".to_string()), None).await.unwrap();
    assert_eq!(c.replica().count_documents(false).await.unwrap(), 0);
    assert!(c.replica().selection().await.unwrap().is_empty());
}
