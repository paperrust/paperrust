//! Sync endpoints (docs/SYNC.md §3): `GET /sync/changes`, `GET /sync/ids`, `POST /sync/resolve`.
//!
//! The feed itself comes via the trait [`pl_domain::ChangeFeed`] (implementation: `pl-sync`, P2).
//! If none is attached, `/sync/changes` answers `501 not_implemented`; `ids`/`resolve`
//! also work without a feed (then `as_of_seq: null`).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::BuildHasher as _;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Query, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use futures::Stream;
use pl_domain::model::{Object, Selection};
use pl_domain::repo::{FeedOp, format_feed_page_cursor, parse_feed_cursor_any};
use pl_domain::{DomainError, Kind, Principal};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::V2;
use crate::error::{V2Error, V2Result};
use crate::http::{Caller, V2Json, auth_error, json, truthy};

/// Longest wait for the long poll (docs/SYNC.md §8).
pub const MAX_WAIT_SECS: u64 = 30;

fn kinds_param(s: Option<&String>) -> V2Result<Option<Vec<Kind>>> {
    let Some(s) = s.filter(|s| !s.trim().is_empty()) else { return Ok(None) };
    s.split(',')
        .map(|k| Kind::parse(k.trim()).ok_or_else(|| V2Error(DomainError::field("kinds", format!("Unknown kind \"{}\".", k.trim())))))
        .collect::<V2Result<Vec<_>>>()
        .map(Some)
}

async fn as_of_seq(v2: &V2) -> V2Result<Value> {
    Ok(match &v2.feed {
        Some(f) => json!(f.meta().await?.last_seq),
        None => Value::Null,
    })
}

/// Authenticate the request again (PR-292): the session, token or device token and the user with
/// groups and permissions are read anew, exactly like at the start of a request. Revoked or blocked
/// meanwhile -> the same 401/403 a new request would get.
async fn reauthenticate(parts: &Parts) -> V2Result<Principal> {
    let authz = parts
        .extensions
        .get::<pl_authz::Authz>()
        .cloned()
        .ok_or_else(|| V2Error(DomainError::Internal("pl_authz::Authz missing".into())))?;
    let peer = parts.extensions.get::<ConnectInfo<std::net::SocketAddr>>().map(|c| c.0);
    let meta = pl_authz::RequestMeta { remote_addr: peer.map(|a| a.ip()), ..Default::default() };
    let ctx = authz.authenticate_with(&parts.method, parts.uri.path(), &parts.headers, &meta).await.map_err(auth_error)?;
    pl_store::principal(Arc::new(ctx), peer).ok_or(V2Error(DomainError::Unauthenticated))
}

/// Most long-poll waits one credential may hold at the same time (docs/contract/pl-sync.md §5,
/// audit PR-270). The long-poll pool is shared by all clients (default 8 connections); without this
/// limit one access with several waiting clients could occupy all of them.
pub const MAX_WAITS_PER_TOKEN: u32 = 4;

/// Seconds a refused long poll is told to wait before the next attempt (`Retry-After`).
const WAIT_RETRY_AFTER_SECS: u64 = 5;

/// Running long-poll waits per credential (key: [`wait_key`]). Process-wide: every process has its
/// own long-poll pool, so the limit belongs to the process as well.
static WAITERS: LazyLock<Mutex<HashMap<u64, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// One running wait; gives its place back when dropped (also when the client disconnects and the
/// request future is dropped).
struct WaitPermit(u64);

impl WaitPermit {
    /// `None` when the credential already holds [`MAX_WAITS_PER_TOKEN`] waits.
    fn acquire(key: u64) -> Option<WaitPermit> {
        let mut m = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(key).or_insert(0);
        if *n >= MAX_WAITS_PER_TOKEN {
            return None;
        }
        *n += 1;
        Some(WaitPermit(key))
    }
}

impl Drop for WaitPermit {
    fn drop(&mut self) {
        let mut m = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

/// Identity of the credential of a request for [`WAITERS`]: the user together with the API token
/// or device token, so two devices of one user count separately. Every other way in (browser
/// session, Basic, an `Authorization` value no authenticator uses) counts once per user. Only a
/// keyed 64-bit hash is kept, never the credential itself.
///
/// AUD-D11: the header is read the way `pl_authz` authenticates it (scheme case-insensitive, split
/// on runs of whitespace), not as raw bytes. Keyed on the raw value, `Token k`, `token k` and
/// `Token  k` were the same credential with separate counts, and a session caller could add any
/// ignored `Authorization` value: both gave more than [`MAX_WAITS_PER_TOKEN`] places.
fn wait_key(user_id: i64, headers: &HeaderMap) -> u64 {
    static KEY: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);
    KEY.hash_one((user_id, wait_credential(headers)))
}

/// The token part of the credential that authenticated the request (see [`wait_key`]): `Token <key>`
/// or `Bearer prt_…` with exactly one value (the only forms `pl_authz` accepts for these schemes),
/// tagged with the scheme; `None` for everything else.
fn wait_credential(headers: &HeaderMap) -> Option<(u8, Vec<u8>)> {
    // `pl_authz` joins repeated headers with ","; for a token scheme that leaves two parts or a
    // key no token has, so the first value decides here exactly when it decides there
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let raw = values.next()?.as_bytes();
    if values.next().is_some() {
        return None;
    }
    let parts = pl_authz::authn::py_bytes_split(raw);
    let [scheme, key] = parts.as_slice() else { return None };
    if scheme.eq_ignore_ascii_case(b"token") {
        Some((1, key.to_vec()))
    } else if scheme.eq_ignore_ascii_case(b"bearer") && key.starts_with(pl_authz::device::PREFIX.as_bytes()) {
        Some((2, key.to_vec()))
    } else {
        None
    }
}

pub async fn changes(v2: V2, Caller(p): Caller, Query(q): Query<HashMap<String, String>>, req: Request) -> V2Result<Response> {
    let mut p = p;
    let Some(feed) = v2.feed.clone() else {
        return Err(V2Error(DomainError::NotImplemented("change feed not available on this server (sync capture P2 not wired)".into())));
    };
    // PR-007: `c2.<instance>.<seq>` (and the old `c1.<seq>` without instance); Sync S-2:
    // `c3.<instance>.<seq>.<floor>` for a bootstrap continuation below `min_cursor`
    let cursor = match q.get("cursor").filter(|s| !s.is_empty()) {
        None => None,
        Some(c) => Some(parse_feed_cursor_any(c).ok_or_else(|| V2Error(DomainError::field("cursor", "Invalid cursor.")))?),
    };
    let after = cursor.as_ref().map(|c| c.seq);
    let floor = cursor.as_ref().and_then(|c| c.floor);
    let limit = match q.get("limit") {
        None => 500,
        Some(l) => match l.parse::<i64>() {
            Ok(n) if (1..=1000).contains(&n) => n,
            _ => return Err(V2Error(DomainError::field("limit", "Must be between 1 and 1000."))),
        },
    };
    let kinds = kinds_param(q.get("kinds"))?;
    let embed = q.get("embed").is_none_or(|e| truthy(Some(e)));
    let wait = match q.get("wait") {
        None => 0,
        Some(w) => w.parse::<u64>().map_err(|_| V2Error(DomainError::field("wait", "Seconds (0–30).")))?.min(MAX_WAIT_SECS),
    };
    if wait > 0
        && let Some(a) = after
    {
        let parts = req.into_parts().0;
        // PR-270: the fifth concurrent wait of one credential is refused instead of taking another
        // place of the shared long-poll pool. The place is given back before the page is read.
        let Some(_permit) = WaitPermit::acquire(wait_key(p.user_id, &parts.headers)) else {
            return Err(V2Error(DomainError::Throttled { wait: Some(WAIT_RETRY_AFTER_SECS) }));
        };
        // PR-007: a cursor of another instance must not wait up to 30 s for a sequence number that
        // means something else here. Only cursors that carry an instance cost this lookup.
        if let Some(c) = cursor.as_ref().filter(|c| c.instance.is_some())
            && !c.issued_by(&feed.meta().await?.server_uuid)
        {
            return Err(V2Error(DomainError::CursorExpired));
        }
        feed.wait(a, Duration::from_secs(wait)).await?;
        // PR-292: the caller was authenticated before the wait (up to 30 s ago). What is delivered now
        // is decided with the rights of now, so a revocation during the wait takes effect.
        p = reauthenticate(&parts).await?;
    }
    let page = feed.changes(after, floor, limit, kinds.as_deref()).await?;
    // PR-007: a cursor issued by another instance (restored backup, exchanged database, wrong server)
    // is answered like an expired one: 410, the client synchronises in full. The identity comes with
    // the page, so this costs no extra query.
    if cursor.as_ref().is_some_and(|c| !c.issued_by(&page.meta.server_uuid)) {
        return Err(V2Error(DomainError::CursorExpired));
    }
    let cursor = after.unwrap_or(0);

    // Visibility per kind in one fetch
    let mut by_kind: BTreeMap<i16, Vec<i64>> = BTreeMap::new();
    for e in page.entries.iter().filter(|e| e.op == FeedOp::Upsert) {
        by_kind.entry(e.kind.code()).or_default().push(e.local_id);
    }
    let mut visible: HashMap<(i16, i64), Option<Object>> = HashMap::new();
    for (code, ids) in by_kind {
        let Some(kind) = Kind::from_code(code) else { continue };
        for (id, o) in v2.repo.by_legacy_ids(&p, kind, &ids, embed).await? {
            visible.insert((code, id), o);
        }
    }
    let mut out = Vec::with_capacity(page.entries.len());
    for e in &page.entries {
        let del = json!({"seq": e.seq, "kind": e.kind.as_str(), "uuid": e.uuid, "op": "delete"});
        match e.op {
            // Tombstone: to everyone (row gone, permissions can no longer be checked; reveals only a UUID)
            FeedOp::Delete => out.push(del),
            FeedOp::Upsert => match visible.get(&(e.kind.code(), e.local_id)) {
                Some(Some(o)) => {
                    let mut c = json!({"seq": e.seq, "kind": e.kind.as_str(), "uuid": e.uuid, "op": "upsert", "rev": e.rev});
                    if embed {
                        c["object"] = serde_json::to_value(o).unwrap_or(Value::Null);
                    }
                    out.push(c);
                }
                // invisible: revoked after the cursor → delete, otherwise omit
                _ if e.perm_changed_after(cursor) => out.push(del),
                _ => {}
            },
        }
    }
    Ok(json(&json!({
        "changes": out,
        // Sync S-2: below `min_cursor` (bootstrap page with more to follow) the cursor carries the
        // page's `min_cursor` as floor, so the next request is not refused with 410
        "next_cursor": format_feed_page_cursor(&page.meta.server_uuid, page.next_seq, page.meta.min_cursor),
        "has_more": page.has_more,
        "perm_epoch": page.meta.perm_epoch,
    })))
}

pub async fn ids(v2: V2, Caller(p): Caller, Query(q): Query<HashMap<String, String>>) -> V2Result<Response> {
    let kind =
        q.get("kind").and_then(|k| Kind::parse(k)).ok_or_else(|| V2Error(DomainError::field("kind", "Required: document, tag, …")))?;
    let as_of = as_of_seq(&v2).await?;
    // PR-013: the listing is read page by page in `uuid` order (keyset) and each page is written
    // before the next one is read, so neither the row list nor the body is ever held in full. The
    // first page is read before the response starts: permission and database errors keep their status.
    let first = v2.repo.ids_page(&p, kind, None, IDS_PAGE).await?;
    let repo = v2.repo.clone();
    let fetch = move |after: Uuid| {
        let (repo, p) = (repo.clone(), p.clone());
        async move { repo.ids_page(&p, kind, Some(after), IDS_PAGE).await }
    };
    let mut r = Body::from_stream(ids_stream(first, IDS_PAGE, &as_of, fetch)).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    Ok(r)
}

/// Rows per page of `sync/ids` (about 50 bytes each in the body, so about 1 MB per page). A listing
/// up to this size is one query, as before.
const IDS_PAGE: usize = 20_000;

/// `{"items":[["<uuid>",<rev>],…],"as_of_seq":<n|null>}` as a stream with one chunk per page (the
/// same bytes `serde_json` writes for that value). `fetch(last_uuid)` reads the page after
/// `last_uuid`; a page shorter than `limit` is the last one. An error of a later page ends the body
/// early (the client sees a broken transfer, never a complete-looking short list).
fn ids_stream<F, Fut>(
    first: Vec<(Uuid, i64)>,
    limit: usize,
    as_of: &Value,
    fetch: F,
) -> impl Stream<Item = std::io::Result<Bytes>> + Send + 'static
where
    F: FnMut(Uuid) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Vec<(Uuid, i64)>, DomainError>> + Send,
{
    use std::fmt::Write as _;
    enum Next {
        Page(Vec<(Uuid, i64)>),
        Fetch(Uuid),
        Done,
    }
    struct St<F> {
        next: Next,
        sent: usize,
        tail: String,
        fetch: F,
    }
    let st = St { next: Next::Page(first), sent: 0, tail: format!("],\"as_of_seq\":{as_of}}}"), fetch };
    futures::stream::unfold(st, move |mut st| async move {
        let rows = match std::mem::replace(&mut st.next, Next::Done) {
            Next::Done => return None,
            Next::Page(rows) => rows,
            Next::Fetch(after) => match (st.fetch)(after).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::error!(target: "paperrust.api_v2", "sync/ids: reading a later page failed: {e}");
                    return Some((Err(std::io::Error::other("sync/ids aborted")), st));
                }
            },
        };
        let mut buf = String::with_capacity(rows.len() * 52 + st.tail.len() + 10);
        if st.sent == 0 {
            buf.push_str("{\"items\":[");
        }
        for (u, r) in &rows {
            if st.sent > 0 {
                buf.push(',');
            }
            let _ = write!(buf, "[\"{u}\",{r}]");
            st.sent += 1;
        }
        match rows.last() {
            Some((last, _)) if limit > 0 && rows.len() >= limit => st.next = Next::Fetch(*last),
            _ => buf.push_str(&st.tail),
        }
        Some((Ok(Bytes::from(buf)), st))
    })
}

pub async fn resolve(v2: V2, Caller(p): Caller, V2Json(sel): V2Json<Selection>) -> V2Result<Response> {
    let as_of = as_of_seq(&v2).await?;
    let r = v2.repo.resolve(&p, &sel).await?;
    // field order: documents, as_of_seq, skipped_saved_views (appended last, docs/contract/pl-api-v2.md)
    Ok(json(&json!({ "documents": r.documents, "as_of_seq": as_of, "skipped_saved_views": r.skipped_saved_views })))
}

#[cfg(test)]
mod tests {
    use futures::StreamExt as _;

    use super::*;

    /// PR-013: the paged body is byte-identical to the serialised JSON value for every page boundary,
    /// and no page holds more than `limit` rows.
    #[tokio::test]
    async fn ids_stream_matches_json() {
        const LIMIT: usize = 7;
        for n in [0usize, 1, 2, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT, 2 * LIMIT + 3] {
            let rows: Vec<(Uuid, i64)> = (0..n).map(|i| (Uuid::from_u128(i as u128 + 1), i as i64 * 3)).collect();
            for as_of in [json!(42), Value::Null] {
                let items: Vec<Value> = rows.iter().map(|(u, r)| json!([u, r])).collect();
                let want = serde_json::to_string(&json!({ "items": items, "as_of_seq": as_of })).unwrap();
                let all = rows.clone();
                let page = move |after: Option<Uuid>| -> Vec<(Uuid, i64)> {
                    all.iter().filter(|(u, _)| after.is_none_or(|a| *u > a)).take(LIMIT).copied().collect()
                };
                let first = page(None);
                let fetch = move |after: Uuid| {
                    let rows = page(Some(after));
                    async move { Ok::<_, DomainError>(rows) }
                };
                let chunks: Vec<Bytes> = ids_stream(first, LIMIT, &as_of, fetch).map(|c| c.unwrap()).collect().await;
                assert_eq!(chunks.len(), n / LIMIT + 1, "n = {n}");
                let got: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
                assert_eq!(String::from_utf8(got).unwrap(), want, "n = {n}");
            }
        }
    }

    /// PR-013: a failing later page ends the body with an error instead of closing the JSON.
    #[tokio::test]
    async fn ids_stream_reports_a_failed_page() {
        let first: Vec<(Uuid, i64)> = (1..=3u128).map(|i| (Uuid::from_u128(i), 1)).collect();
        let fetch = |_after: Uuid| async { Err::<Vec<(Uuid, i64)>, _>(DomainError::Internal("db gone".into())) };
        let chunks: Vec<std::io::Result<Bytes>> = ids_stream(first, 3, &Value::Null, fetch).collect().await;
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].is_ok() && chunks[1].is_err());
        assert!(!String::from_utf8(chunks[0].as_ref().unwrap().to_vec()).unwrap().contains("as_of_seq"));
    }

    /// PR-270: the fifth concurrent wait of one credential is refused, another credential still gets
    /// a place, and a finished wait frees its place.
    #[test]
    fn wait_permits_are_counted_per_credential() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer prt_test_a"));
        let a = wait_key(-4711, &h);
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer prt_test_b"));
        let b = wait_key(-4711, &h);
        assert_ne!(a, b);
        assert_ne!(wait_key(-4711, &HeaderMap::new()), wait_key(-4712, &HeaderMap::new()));
        let mut held: Vec<WaitPermit> = (0..MAX_WAITS_PER_TOKEN).map(|_| WaitPermit::acquire(a).unwrap()).collect();
        assert!(WaitPermit::acquire(a).is_none());
        assert!(WaitPermit::acquire(b).is_some());
        held.pop();
        let again = WaitPermit::acquire(a);
        assert!(again.is_some());
        drop(again);
        drop(held);
        assert!(!WAITERS.lock().unwrap().contains_key(&a));
        assert!(!WAITERS.lock().unwrap().contains_key(&b));
    }

    /// AUD-D11: spellings of one credential that authenticate the same way share one count, and an
    /// `Authorization` value no authenticator uses does not open a separate count.
    #[test]
    fn wait_key_ignores_spelling_of_the_credential() {
        let key = |v: &'static [u8]| {
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, HeaderValue::from_bytes(v).unwrap());
            wait_key(-4713, &h)
        };
        let token = key(b"Token abc123");
        for v in [&b"token abc123"[..], b"TOKEN  abc123", b" Token\tabc123 "] {
            assert_eq!(key(v), token, "{}", String::from_utf8_lossy(v));
        }
        let device = key(b"Bearer prt_dev1");
        assert_eq!(key(b"bearer   prt_dev1"), device);
        assert_ne!(device, token);
        assert_ne!(key(b"Bearer prt_dev2"), device, "two devices count separately");
        // session callers: ignored values all map to the per-user count
        let session = wait_key(-4713, &HeaderMap::new());
        for v in [&b"Bearer junk1"[..], b"Bearer junk2", b"Basic YWRtaW46eA==", b"Whatever x"] {
            assert_eq!(key(v), session, "{}", String::from_utf8_lossy(v));
        }
        let mut two = HeaderMap::new();
        two.append(header::AUTHORIZATION, HeaderValue::from_static("Token a"));
        two.append(header::AUTHORIZATION, HeaderValue::from_static("Token b"));
        assert_eq!(wait_key(-4713, &two), session);
    }
}
