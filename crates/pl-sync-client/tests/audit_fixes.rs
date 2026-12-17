//! Regression tests for the audit findings of the sync client (PR-166, PR-181 … PR-186, PR-281,
//! PR-336 … PR-339, PR-423) against the mock remote (only 127.0.0.1, synthetic data).

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use pl_sync_client::files::{Fetched, Source};
use pl_sync_client::secret::MemoryStore;
use pl_sync_client::store::SelectionItem;
use pl_sync_client::tls::TlsOptions;
use pl_sync_client::{Error, Gateway, GwRequest, ProfileConfig, SyncClient};
use serde_json::{Value, json};
use zeroize::Zeroizing;

struct Env {
    mock: M,
    srv: Running,
    client: SyncClient,
    secrets: Arc<MemoryStore>,
    dir: tempfile::TempDir,
}

async fn open_client(url: &str, dir: &std::path::Path, secrets: Arc<MemoryStore>) -> SyncClient {
    let cfg = ProfileConfig {
        profile_id: "p1".into(),
        url: url.into(),
        tls: TlsOptions::default(),
        dir: dir.join("profiles").join("p1"),
        device_name: "Test-Laptop".into(),
        flavor: "paperrust".into(),
    };
    let c = SyncClient::open(cfg, secrets).await.unwrap();
    c.set_resolve_throttle(Duration::ZERO);
    c
}

async fn env(feed: bool, n: u64) -> Env {
    let mock = Mock::new(feed);
    seed(&mock, n);
    let srv = serve(router(mock.clone()), None).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let client = open_client(&srv.url(false), dir.path(), secrets.clone()).await;
    Env { mock, srv, client, secrets, dir }
}

async fn login(c: &SyncClient) {
    c.login(USER, Zeroizing::new(PASS.to_string()), None).await.unwrap();
}

fn tag_sel(n: u64, files: &str) -> SelectionItem {
    SelectionItem { kind: "tag".into(), key: uid(2, n), files: files.into() }
}

fn get(path: &str, query: Option<&str>) -> GwRequest {
    GwRequest {
        method: "GET".into(),
        path: path.into(),
        query: query.map(str::to_string),
        headers: vec![("Origin".into(), "http://tauri.localhost".into())],
        body: vec![],
    }
}

fn body(r: &pl_sync_client::GwResponse) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

/// PR-166: the server announces the feed but its change capture is switched off (503
/// not_installed) → the client does not trust the frozen feed and reconciles completely.
#[tokio::test]
async fn disabled_feed_falls_back_to_full_reconciliation() {
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "none")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let r = e.client.replica();
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    // capture off: a deletion is not in the feed any more
    e.mock.with(|s| {
        s.deny.insert("feed".into());
        s.objs.remove(&("document".to_string(), uid(1, 2)));
        s.objs.remove(&("tag".to_string(), uid(2, 2)));
    });
    let rep = e.client.sync_once().await.unwrap();
    assert!(rep.full, "full reconciliation instead of the feed");
    assert_eq!(e.client.status().mode, "polling");
    assert_eq!(r.count_documents(false).await.unwrap(), 1, "deleted document removed without the feed");
    assert_eq!(r.count_objects("tag").await.unwrap(), 1);
    // feed back → used again
    e.mock.with(|s| s.deny.clear());
    e.client.sync_once().await.unwrap();
    assert_eq!(e.client.status().mode, "feed");
}

/// PR-181: without a session the local functions give out no document data.
/// PR-182: a revocation confirmed by the server keeps the profile locked after a restart, even
/// though the token is still in the keychain; only a new login unlocks.
#[tokio::test]
async fn revoked_session_stays_locked_across_restart() {
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "none")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let gw = Gateway::new(e.client.clone());
    assert_eq!(body(&gw.handle(get("/local/search", Some("q=rechnung"))).await)["items"].as_array().unwrap().len(), 2);
    // server revokes the token
    e.mock.with(|s| s.tokens.clear());
    assert!(matches!(e.client.sync_once().await, Err(Error::Unauthenticated)));
    assert!(!e.client.status().logged_in);
    // locked: nothing document related through /local/…
    for (p, q) in [("/local/search", Some("q=rechnung")), ("/local/selection", None)] {
        let r = gw.handle(get(p, q)).await;
        assert_eq!(r.status, 401, "{p}");
        assert!(!String::from_utf8_lossy(&r.body).contains("Rechnung"));
    }
    let st = body(&gw.handle(get("/local/status", None)).await);
    assert_eq!(st["status"]["logged_in"], false);
    assert_eq!(st["profile"]["user_name"], Value::Null);
    assert_eq!(st["selection"], json!([]));
    assert_eq!(st["documents"], 0);
    assert_eq!(gw.handle(get("/local/nope", None)).await.status, 404);
    drop(gw);

    // restart without network: the token is still in the keychain, the lock holds
    e.srv.stop();
    e.client.replica().close().await;
    let again = open_client(&e.srv.url(false), e.dir.path(), e.secrets.clone()).await;
    assert!(!again.status().logged_in, "known revocation survives the restart");
    let gw = Gateway::new(again.clone());
    assert_eq!(gw.handle(get("/local/search", Some("q=rechnung"))).await.status, 401);
    assert_eq!(gw.handle(get("/rs/api/v2/documents", Some("source=local"))).await.status, 401);
    again.replica().close().await;

    // a confirmed new login unlocks (server back on a new port)
    let srv2 = serve(router(e.mock.clone()), None).await;
    let c3 = open_client(&srv2.url(false), e.dir.path(), e.secrets.clone()).await;
    assert!(!c3.status().logged_in);
    login(&c3).await;
    assert!(c3.status().logged_in);
    c3.replica().close().await;
    let c4 = open_client(&srv2.url(false), e.dir.path(), e.secrets.clone()).await;
    assert!(c4.status().logged_in, "normal restart after a successful login stays unlocked");
}

/// PR-183: the server confirms (403) that the account may not read documents any more → the
/// mirrored documents and files go; a network error deletes nothing.
#[tokio::test]
async fn revoked_document_permission_purges_documents() {
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "original")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let r = e.client.replica();
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    let file = e.client.files().path_for(&uid(1, 2), "original");
    assert!(file.is_file());
    e.mock.with(|s| {
        s.deny.insert("ids:document".into());
        s.deny.insert("resolve".into());
        s.perm_epoch += 1;
    });
    let rep = e.client.sync_once().await.unwrap();
    assert_eq!(rep.documents_removed, 2);
    assert_eq!(r.count_documents(false).await.unwrap(), 0);
    assert!(!file.exists());
    let gw = Gateway::new(e.client.clone());
    assert_eq!(body(&gw.handle(get("/local/search", Some("q=rechnung"))).await)["items"], json!([]));
    // repeated runs do not fail at the same place
    e.client.sync_once().await.unwrap();

    // network error: nothing is deleted
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "none")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    e.srv.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(e.client.sync_once().await.unwrap_err().is_offline());
    assert_eq!(e.client.replica().count_documents(true).await.unwrap(), 2);
}

/// PR-184: a cacheable answer requested by the first account arrives after the profile switched
/// to another account → it is not stored for the new account.
#[tokio::test]
async fn late_answer_is_not_cached_for_the_next_account() {
    let e = env(true, 2).await;
    login(&e.client).await;
    e.client.sync_once().await.unwrap();
    let gw = Arc::new(Gateway::new(e.client.clone()));
    e.mock.with(|s| s.v1_delay_ms = 600);
    let slow = {
        let gw = gw.clone();
        tokio::spawn(async move { gw.handle(get("/api/workflows/", None)).await })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    // account switch while the request is on its way
    e.client.logout(false).await.unwrap();
    e.client.login(USER2, Zeroizing::new(PASS2.to_string()), None).await.unwrap();
    let late = slow.await.unwrap();
    assert_eq!(late.status, 200);
    assert_eq!(body(&late)["results"][0]["from_server_for"], USER);
    let r = e.client.replica();
    assert!(r.cache_get("/api/workflows/").await.unwrap().is_none(), "answer of alice must not land in bob's cache");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM http_cache").fetch_one(r.pool()).await.unwrap();
    assert_eq!(n, 0);
    // bob's own answer is cached for bob
    e.mock.with(|s| s.v1_delay_ms = 0);
    let own = gw.handle(get("/api/workflows/", None)).await;
    assert_eq!(body(&own)["results"][0]["from_server_for"], USER2);
    let (_, _, cached) = r.cache_get("/api/workflows/").await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&cached).contains(USER2));
}

/// PR-185: after the server refuses an endpoint, its earlier answers are not served offline; a
/// changed permission epoch drops all stored answers.
#[tokio::test]
async fn refused_endpoint_is_not_served_from_the_cache() {
    let e = env(true, 2).await;
    login(&e.client).await;
    e.client.sync_once().await.unwrap();
    let gw = Gateway::new(e.client.clone());
    let r = e.client.replica();
    for p in ["/api/workflows/", "/api/users/", "/api/mail_accounts/"] {
        assert_eq!(gw.handle(get(p, None)).await.status, 200);
        assert!(r.cache_get(p).await.unwrap().is_some());
    }
    assert_eq!(gw.handle(get("/api/workflows/", Some("page=2"))).await.status, 200);
    // permission revoked
    e.mock.with(|s| {
        s.deny.insert("v1:workflows".into());
    });
    assert_eq!(gw.handle(get("/api/workflows/", None)).await.status, 403);
    assert!(r.cache_get("/api/workflows/").await.unwrap().is_none());
    assert!(r.cache_get("/api/workflows/?page=2").await.unwrap().is_none(), "all answers of the endpoint");
    assert!(r.cache_get("/api/users/").await.unwrap().is_some());
    // offline: no stale answer
    gw.handle(GwRequest {
        method: "POST".into(),
        path: "/local/mode".into(),
        query: None,
        headers: vec![],
        body: br#"{"force_offline":true}"#.to_vec(),
    })
    .await;
    let off = gw.handle(get("/api/workflows/", None)).await;
    assert_eq!(off.status, 503);
    assert!(!String::from_utf8_lossy(&off.body).contains("from_server_for"));
    // permission epoch changed → everything stored may show too much
    e.mock.with(|s| s.perm_epoch += 1);
    e.client.sync_once().await.unwrap();
    assert!(r.cache_get("/api/users/").await.unwrap().is_none());
    assert!(r.cache_get("/api/mail_accounts/").await.unwrap().is_none());
    // a kind the server refuses in the full reconciliation loses objects and answers
    r.cache_put("/api/users/", 200, None, b"{\"results\":[{\"id\":1}]}").await.unwrap();
    assert_eq!(r.count_objects("user").await.unwrap(), 1);
    e.mock.with(|s| {
        s.deny.insert("ids:user".into());
        s.perm_epoch += 1;
    });
    e.client.sync_once().await.unwrap();
    assert_eq!(r.count_objects("user").await.unwrap(), 0);
    assert!(r.cache_get("/api/users/").await.unwrap().is_none());
}

/// PR-423: the account was deleted and its user name given to someone else → the login of the new
/// account does not unlock the replica of the previous one.
#[tokio::test]
async fn reused_user_name_does_not_inherit_the_replica() {
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "original")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let r = e.client.replica();
    r.cache_put("/api/statistics/", 200, None, b"{\"documents_total\":2}").await.unwrap();
    let file = e.client.files().path_for(&uid(1, 2), "original");
    assert!(file.is_file());
    e.client.logout(false).await.unwrap();
    // same account → kept
    login(&e.client).await;
    assert_eq!(r.count_documents(true).await.unwrap(), 2);
    e.client.logout(false).await.unwrap();
    // same name, other account on the server
    e.mock.with(|s| {
        s.user_uuid.insert(USER.into(), uid(8, 77));
    });
    login(&e.client).await;
    assert!(e.client.status().logged_in);
    assert_eq!(r.count_documents(false).await.unwrap(), 0);
    assert!(r.selection().await.unwrap().is_empty());
    assert!(r.cache_get("/api/statistics/").await.unwrap().is_none());
    assert!(!file.exists());

    // replica of an older client version: user name but no recorded identity → not inherited
    r.upsert_documents(&[json!({"uuid": uid(1, 9), "title": "alt", "tags": []})], false, true).await.unwrap();
    e.client.logout(false).await.unwrap();
    r.clear_setting("owner_identity").await.unwrap();
    login(&e.client).await;
    assert_eq!(r.count_documents(false).await.unwrap(), 0);
}

/// PR-186: HEAD, 304 and ranges of a local file; PR-281: an original with an active content type
/// is sandboxed and offered as download, PDFs stay inline.
#[tokio::test]
async fn local_files_ranges_and_active_originals() {
    let e = env(true, 4).await;
    login(&e.client).await;
    e.client.apply_selection(&[tag_sel(1, "original")]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let r = e.client.replica();
    let gw = Gateway::new(e.client.clone());
    let path = format!("/rs/api/v2/documents/{}/files/original", uid(1, 2));
    let full = std::fs::read(e.client.files().path_for(&uid(1, 2), "original")).unwrap();
    let local = Some("source=local");

    let ok = gw.handle(get(&path, local)).await;
    assert_eq!((ok.status, ok.body.len()), (200, full.len()));
    assert_eq!(ok.header("content-type"), Some("application/pdf"));
    assert_eq!(ok.header("x-content-type-options"), Some("nosniff"));
    assert!(ok.header("content-security-policy").is_none(), "PDF stays inline");
    assert!(ok.header("content-disposition").is_none());
    let mut head = get(&path, local);
    head.method = "HEAD".into();
    let h = gw.handle(head).await;
    assert_eq!((h.status, h.body.len()), (200, 0));
    assert_eq!(h.header("content-length"), Some(full.len().to_string().as_str()));
    let mut rg = get(&path, local);
    rg.headers.push(("Range".into(), "bytes=5-12".into()));
    let p = gw.handle(rg).await;
    assert_eq!(p.status, 206);
    assert_eq!(p.body, &full[5..=12]);
    assert_eq!(p.header("content-range"), Some(format!("bytes 5-12/{}", full.len()).as_str()));
    let mut tail = get(&path, local);
    tail.headers.push(("Range".into(), "bytes=-4".into()));
    assert_eq!(gw.handle(tail).await.body, &full[full.len() - 4..]);
    let mut bad = get(&path, local);
    bad.headers.push(("Range".into(), format!("bytes={}-", full.len())));
    assert_eq!(gw.handle(bad).await.status, 416);

    // the same original stored as HTML / SVG
    for mime in ["text/html", "image/svg+xml"] {
        let mut doc = r.document_json(&uid(1, 2)).await.unwrap().unwrap();
        doc["mime_type"] = json!(mime);
        r.upsert_documents(&[doc], false, true).await.unwrap();
        for variant in ["original", "preview"] {
            let res = gw.handle(get(&format!("/rs/api/v2/documents/{}/files/{variant}", uid(1, 2)), local)).await;
            assert_eq!(res.status, 200);
            assert_eq!(res.header("content-type"), Some(mime));
            assert_eq!(res.header("content-security-policy"), Some("sandbox; default-src 'none'"), "{mime} {variant}");
            assert!(res.header("content-disposition").unwrap().starts_with("attachment"));
            assert_eq!(res.header("x-content-type-options"), Some("nosniff"));
        }
    }
}

/// PR-339: while a newer version cannot be published (here: wrong checksum) the last complete copy
/// stays available. PR-336: an MD5 checksum (paperless-ngx) is verified over the received bytes.
/// PR-337: a 206 answer that does not continue the partial file is not appended.
#[tokio::test]
async fn failed_replacement_keeps_the_old_copy_and_checksums_are_verified() {
    let e = env(true, 3).await;
    login(&e.client).await;
    e.client.apply_selection(&[SelectionItem { kind: "document".into(), key: uid(1, 3), files: "original".into() }]).await.unwrap();
    e.client.sync_once().await.unwrap();
    let r = e.client.replica();
    let files = e.client.files();
    let src = || Source::PaperRust(e.client.remote());
    let target = files.path_for(&uid(1, 3), "original");
    let old = std::fs::read(&target).unwrap();
    let mut doc = r.document_json(&uid(1, 3)).await.unwrap().unwrap();

    // new version announced (checksum of content X), the transfer delivers something else
    let x = b"%PDF-1.4 new version X".to_vec();
    doc["files"]["original"]["checksum"] = json!(sha(&x));
    e.mock.with(|s| s.files.insert((uid(1, 3), "original".into()), b"%PDF-damaged".to_vec()));
    assert!(matches!(files.fetch(r, src(), &doc, "original", true).await, Err(Error::Checksum(_))));
    assert_eq!(std::fs::read(&target).unwrap(), old, "previous copy untouched");
    let row = files.local(r, &uid(1, 3), "original").await.unwrap().expect("previous copy still available offline");
    assert_eq!(row.state, "complete");
    // the correct transfer replaces it
    e.mock.with(|s| s.files.insert((uid(1, 3), "original".into()), x.clone()));
    assert_eq!(files.fetch(r, src(), &doc, "original", true).await.unwrap(), Fetched::Downloaded(x.len() as u64));
    assert_eq!(std::fs::read(&target).unwrap(), x);
    assert_eq!(files.local(r, &uid(1, 3), "original").await.unwrap().unwrap().checksum.as_deref(), Some(sha(&x).as_str()));

    // MD5 as reported by paperless-ngx: "abc" → 900150983cd24fb0d6963f7d28e17f72
    doc["files"]["original"]["checksum"] = json!("900150983cd24fb0d6963f7d28e17f72");
    e.mock.with(|s| s.files.insert((uid(1, 3), "original".into()), b"abd".to_vec()));
    assert!(matches!(files.fetch(r, src(), &doc, "original", true).await, Err(Error::Checksum(_))), "MD5 mismatch detected");
    assert_eq!(std::fs::read(&target).unwrap(), x);
    e.mock.with(|s| s.files.insert((uid(1, 3), "original".into()), b"abc".to_vec()));
    assert_eq!(files.fetch(r, src(), &doc, "original", true).await.unwrap(), Fetched::Downloaded(3));
    assert_eq!(files.fetch(r, src(), &doc, "original", true).await.unwrap(), Fetched::Unchanged);
    // unknown checksum form: never stored as verified
    doc["files"]["original"]["checksum"] = json!("crc32:12345678");
    e.mock.with(|s| s.files.insert((uid(1, 3), "original".into()), b"abcd".to_vec()));
    files.fetch(r, src(), &doc, "original", true).await.unwrap();
    assert_ne!(r.file(&uid(1, 3), "original").await.unwrap().unwrap().checksum.as_deref(), Some("crc32:12345678"));

    // resume: the server answers with another slice than requested → whole file again, intact
    let big: Vec<u8> = (0..4000u32).map(|i| (i % 251) as u8).collect();
    doc["files"]["original"]["checksum"] = json!(sha(&big));
    e.mock.with(|s| {
        s.files.insert((uid(1, 3), "original".into()), big.clone());
        s.deny.insert("range:shifted".into());
    });
    let mut part = target.clone().into_os_string();
    part.push(".part");
    std::fs::write(&part, &big[..100]).unwrap();
    std::fs::remove_file(&target).unwrap();
    let mut row = r.file(&uid(1, 3), "original").await.unwrap().unwrap();
    row.state = "partial".into();
    row.etag = Some(format!("\"{}\"", sha(&big)));
    r.put_file(&row).await.unwrap();
    assert_eq!(files.fetch(r, src(), &doc, "original", true).await.unwrap(), Fetched::Downloaded(big.len() as u64));
    assert_eq!(std::fs::read(&target).unwrap(), big);
}
