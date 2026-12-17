//! WebSocket `/ws/status/` in Rust (events from the Rust worker over the event bus).
//!
//! upstream: src/paperless/consumers.py@v3.4.2 (StatusConsumer: connect/close, `_can_view`,
//! heartbeat), src/paperless/asgi.py@v3.4.2 (AuthMiddlewareStack: session cookie only),
//! src/paperless/urls.py@v3.4.2 (websocket_urlpatterns `ws/status/$`).
//!
//! * Authentication: `django.contrib.auth.get_user` from the session cookie (Channels'
//!   `AuthMiddlewareStack`; no token/basic auth, no remote-user, no CSRF – like upstream).
//!   Not authenticated → `close()` before `accept()` → HTTP 403 with empty body (granian).
//!   **PaperRust addition:** without a session user, a PaperRust device token
//!   (`Authorization: Bearer prt_…`, same check as the API) is accepted too – the desktop app in
//!   mode 2b relays the socket from its client core (pl-sync-client `wsrelay`), which has no
//!   session cookie. Browsers cannot set `Authorization` on a WebSocket, so this opens nothing for
//!   web pages; other schemes (`Token`, `Basic`) stay rejected like upstream.
//! * **PaperRust addition (security review 2026-11-19):** a session-cookie socket whose
//!   `Origin` header does not match the request host (Django `CsrfViewMiddleware` rules: own
//!   scheme+host or `CSRF_TRUSTED_ORIGINS`, i.e. also `PAPERLESS_URL`) is refused with 403
//!   (Cross-Site WebSocket Hijacking). No `Origin` (non-browser clients) is allowed. Upstream has
//!   no origin validator (`AuthMiddlewareStack` only).
//! * Messages: every `pl_queue::WsPayload` of the [`pl_queue::EventBus`] as `json.dumps(event)`
//!   (`WsPayload::to_ws_text`), `status_update`/`document_updated` only if
//!   [`pl_queue::events::visible_to`] the user; heartbeat `{"type": "heartbeat"}` every 30 s.
//!   Client messages are ignored.
//! * **PaperRust (audit PR-260):** `documents_deleted` is reduced per client to the ids the user
//!   could view (superusers: all); upstream sends the full list to everyone.
//! * **PaperRust (audit PR-259):** the user is not fixed at connect time: before an event is
//!   delivered, rights older than [`REVALIDATE_AFTER`] are read again; a logout, a deactivated
//!   account or a revoked device token closes the socket.

use std::time::Duration;

use axum::Extension;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::SinkExt;
use pl_queue::{EventBus, WsPayload};
use tokio::sync::broadcast::error::RecvError;

/// Path of the status socket (`BASE_URL` = `/`).
pub const PATH: &str = "/ws/status/";

/// The user of a socket (fixed at connect time, like `scope["user"]`).
#[derive(Debug, Clone)]
pub struct SocketUser {
    pub id: i64,
    pub is_superuser: bool,
    pub groups: Vec<i64>,
}

impl SocketUser {
    pub fn can_see(&self, p: &WsPayload) -> bool {
        pl_queue::events::visible_to(p, self.id, self.is_superuser, &self.groups)
    }
}

impl From<&pl_authz::User> for SocketUser {
    fn from(u: &pl_authz::User) -> Self {
        SocketUser { id: u.id, is_superuser: u.is_superuser, groups: u.groups.clone() }
    }
}

/// `scope["user"]` from the session cookie (None = AnonymousUser).
pub async fn session_user(authz: &pl_authz::Authz, headers: &HeaderMap) -> Option<SocketUser> {
    session_account(authz, headers).await.map(|u| SocketUser::from(&u))
}

/// The active account behind the session cookie.
async fn session_account(authz: &pl_authz::Authz, headers: &HeaderMap) -> Option<pl_authz::User> {
    let mut state = pl_authz::SessionState::default();
    match authz.session_user(headers, &mut state).await {
        Ok(Some(u)) if u.is_active => Some(u),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(error = %e, "websocket session lookup failed");
            None
        }
    }
}

/// `Authorization: Bearer prt_…` (the only non-session credential accepted on the socket).
pub fn device_bearer(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().split_once(' '))
        .is_some_and(|(scheme, key)| scheme.eq_ignore_ascii_case("bearer") && key.trim().starts_with(pl_authz::device::PREFIX))
}

/// Socket user from a PaperRust device token (see module docs); revoked/unknown → None.
pub async fn device_user(authz: &pl_authz::Authz, headers: &HeaderMap) -> Option<SocketUser> {
    device_account(authz, headers).await.map(|u| SocketUser::from(&u))
}

/// The active account behind a PaperRust device token.
async fn device_account(authz: &pl_authz::Authz, headers: &HeaderMap) -> Option<pl_authz::User> {
    if !device_bearer(headers) {
        return None;
    }
    match authz.authenticate(&axum::http::Method::GET, PATH, headers).await {
        Ok(ctx) if ctx.method == Some(pl_authz::AuthMethod::DeviceToken) => {
            ctx.user.filter(|u| u.is_active).map(|u| pl_authz::User::clone(&u))
        }
        Ok(_) => None,
        Err(e) => {
            tracing::debug!(error = %e, "websocket device token rejected");
            None
        }
    }
}

/// Security review 2026-11-19: a browser's `Origin` must match the own address –
/// same rules as Django's `CsrfViewMiddleware._origin_verified` (pl-authz `csrf`):
/// `<scheme>://<get_host()>` or an entry from `CSRF_TRUSTED_ORIGINS` (exact or with `*`).
/// Without `Origin` (non-browser) allowed.
/// CORE-REQUEST: make `pl_authz::csrf::origin_verified` public, then call it here.
pub fn origin_allowed(cfg: &pl_authz::AuthConfig, headers: &HeaderMap) -> bool {
    let Some(origin) = pl_authz::csrf::meta_header(headers, "HTTP_ORIGIN") else {
        return true;
    };
    pl_authz::csrf::origin_verified(cfg, headers, &origin)
}

/// HTTP 403 with empty body (Channels closes before accept; granian answers like this).
fn forbidden() -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FORBIDDEN;
    r
}

/// Handler for `GET /ws/status/` (mounted only with PgQueue).
pub async fn status_socket(Extension(authz): Extension<pl_authz::Authz>, Extension(bus): Extension<EventBus>, req: Request) -> Response {
    let (mut parts, _body) = req.into_parts();
    let (account, credential) = match session_account(&authz, &parts.headers).await {
        // Security review 2026-11-19: session cookie only with a matching Origin (CSWSH).
        Some(_) if !origin_allowed(authz.config(), &parts.headers) => {
            tracing::warn!("websocket refused: cross-site Origin");
            return forbidden();
        }
        Some(u) => (u, Credential::Session),
        // Device token: browsers cannot set `Authorization` on the WebSocket.
        None => match device_account(&authz, &parts.headers).await {
            Some(u) => (u, Credential::Device),
            None => return forbidden(),
        },
    };
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        // DoS audit 4: client messages are ignored, so nothing large is ever read (tungstenite's
        // defaults would buffer up to 64 MiB per message).
        Ok(u) => u.max_message_size(MAX_CLIENT_MESSAGE).max_frame_size(MAX_CLIENT_MESSAGE),
        // Not a WebSocket handshake: Django would 404 (no HTTP route for /ws/status/).
        Err(rejection) => return rejection.into_response(),
    };
    // DoS audit 4: at most MAX_SOCKETS_PER_USER sockets per account; the newest is refused.
    let Some(user_slot) = UserSocket::acquire(account.id) else {
        tracing::warn!(user = account.id, max = MAX_SOCKETS_PER_USER, "websocket refused: too many open status sockets for this user");
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return r;
    };
    // Only the credential headers are kept for the later re-checks (PR-259).
    let mut headers = HeaderMap::new();
    for name in [axum::http::header::COOKIE, axum::http::header::AUTHORIZATION] {
        for v in parts.headers.get_all(&name) {
            headers.append(name.clone(), v.clone());
        }
    }
    let live = Live {
        authz,
        headers,
        credential,
        user: SocketUser::from(&account),
        account,
        checked: tokio::time::Instant::now(),
        _slot: parts.extensions.get::<crate::serve::ConnectionSlot>().cloned(),
        _user_slot: user_slot,
    };
    // Subscribe before the upgrade completes so no event between accept and loop is lost.
    let rx = bus.subscribe();
    upgrade.on_upgrade(move |socket| run_socket(socket, live, rx))
}

/// Audit PR-259: how long a socket may keep using the rights it last looked up. Before an event
/// is delivered (and at every heartbeat) rights older than this are read again from the session
/// or device token; a logout, a deactivated account or a revoked device closes the socket, and
/// changed groups / superuser status apply to the next event. So nothing is delivered later than
/// this period after an effective revocation.
pub const REVALIDATE_AFTER: Duration = Duration::from_secs(10);

/// Which credential opened the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Credential {
    Session,
    Device,
}

/// The live identity of an open socket.
struct Live {
    authz: pl_authz::Authz,
    /// `Cookie` and `Authorization` of the handshake.
    headers: HeaderMap,
    credential: Credential,
    account: pl_authz::User,
    user: SocketUser,
    checked: tokio::time::Instant,
    /// Keeps the connection counted against `PAPERRUST_MAX_CONNECTIONS` after the upgrade (PR-265).
    _slot: Option<crate::serve::ConnectionSlot>,
    /// Counts this socket against [`MAX_SOCKETS_PER_USER`] (DoS audit 4).
    _user_slot: UserSocket,
}

/// DoS audit 4: largest client message and frame read from the socket (client messages are
/// ignored; pings and close frames are far smaller).
pub const MAX_CLIENT_MESSAGE: usize = 4096;

/// DoS audit 4: longest time one send to the client may take. A client that stops reading fills
/// its TCP window; after this the socket is closed instead of hanging forever.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// DoS audit 4: most status sockets one account may hold open at the same time (per process).
/// The newest socket over the limit is refused (HTTP 429) rather than closing the oldest: no
/// signalling between sockets is needed, and a holder of the same credentials cannot evict the
/// sockets already open. Sockets of vanished clients are cleared by the heartbeat and
/// [`SEND_TIMEOUT`].
pub const MAX_SOCKETS_PER_USER: usize = 16;

/// Open sockets per account id.
fn user_sockets() -> &'static std::sync::Mutex<std::collections::HashMap<i64, usize>> {
    static OPEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<i64, usize>>> = std::sync::OnceLock::new();
    OPEN.get_or_init(Default::default)
}

/// One open socket of an account (see [`MAX_SOCKETS_PER_USER`]); counted until dropped.
pub struct UserSocket(i64);

impl UserSocket {
    /// `None` if the account already holds [`MAX_SOCKETS_PER_USER`] sockets.
    pub fn acquire(user: i64) -> Option<Self> {
        let mut open = user_sockets().lock().unwrap_or_else(|p| p.into_inner());
        let n = open.entry(user).or_insert(0);
        if *n >= MAX_SOCKETS_PER_USER {
            return None;
        }
        *n += 1;
        Some(UserSocket(user))
    }
}

impl Drop for UserSocket {
    fn drop(&mut self) {
        let mut open = user_sockets().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = open.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                open.remove(&self.0);
            }
        }
    }
}

/// DoS audit 4: send with [`SEND_TIMEOUT`]; `false` = failed or timed out (close the socket).
async fn send_bounded(socket: &mut WebSocket, msg: Message) -> bool {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(msg)).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            tracing::info!("websocket closed: client did not take a message within the send timeout");
            false
        }
    }
}

impl Live {
    /// Re-read the account if the last look-up is older than [`REVALIDATE_AFTER`]. `false`: the
    /// credential is no longer valid (or could not be checked) – the socket must close.
    async fn still_valid(&mut self) -> bool {
        if self.checked.elapsed() < REVALIDATE_AFTER {
            return true;
        }
        let account = match self.credential {
            Credential::Session => session_account(&self.authz, &self.headers).await,
            Credential::Device => device_account(&self.authz, &self.headers).await,
        };
        match account {
            // The same credential must still belong to the same account.
            Some(a) if a.id == self.account.id => {
                self.user = SocketUser::from(&a);
                self.account = a;
                self.checked = tokio::time::Instant::now();
                true
            }
            _ => false,
        }
    }

    /// The event as this user may see it (`None`: not at all).
    async fn visible(&self, p: WsPayload) -> Option<WsPayload> {
        if !self.user.can_see(&p) {
            return None;
        }
        match p {
            WsPayload::DocumentsDeleted { documents } if !self.user.is_superuser => {
                // DoS audit 4: one look-up per account and event, shared by all its sockets.
                let cell = deleted_cache().cell(self.account.id, &documents);
                let seen = cell.get_or_init(|| deleted_visible_to(self.authz.db(), &self.account, &documents)).await;
                restrict_deleted(documents, seen)
            }
            other => Some(other),
        }
    }
}

/// Audit PR-260: of the deleted documents, those the user could view. `documents_deleted` carries
/// no permission data, so the rights are read from the database: the event is sent when documents
/// go to the trash, where the rows and their grants still exist (`include_deleted`). An id whose
/// row is already gone, or a failed look-up, counts as not visible.
async fn deleted_visible_to(db: &sqlx::PgPool, user: &pl_authz::User, ids: &[i64]) -> std::collections::HashSet<i64> {
    let ids32: Vec<i32> = ids.iter().filter_map(|i| i32::try_from(*i).ok()).collect();
    if ids32.is_empty() {
        return Default::default();
    }
    let permitted =
        pl_authz::objects::permitted_document_ids(Some(user), "view_document", true).to_string(sea_query::PostgresQueryBuilder);
    let sql = format!("SELECT id FROM documents_document WHERE id = ANY($1) AND id IN ({permitted})");
    match sqlx::query_scalar::<_, i32>(sqlx::AssertSqlSafe(&*sql)).bind(ids32).fetch_all(db).await {
        Ok(rows) => rows.into_iter().map(i64::from).collect(),
        Err(e) => {
            tracing::debug!(error = %e, user = user.id, "websocket: rights of deleted documents not readable, event withheld");
            Default::default()
        }
    }
}

/// DoS audit 4: how long the result of [`deleted_visible_to`] is shared between the sockets of
/// one account. Every socket receives the same broadcast event within milliseconds; the short
/// lifetime keeps rights changes effective (well below [`REVALIDATE_AFTER`]).
pub const DELETED_CACHE_TTL: Duration = Duration::from_secs(5);

type DeletedSet = std::sync::Arc<tokio::sync::OnceCell<std::collections::HashSet<i64>>>;

/// Cache key: (account id, deleted ids of the event).
type DeletedKey = (i64, Vec<i64>);

/// Short-lived per-event cache: key = (account id, deleted ids of the event).
pub struct DeletedCache {
    ttl: Duration,
    entries: std::sync::Mutex<std::collections::HashMap<DeletedKey, (tokio::time::Instant, DeletedSet)>>,
}

impl Default for DeletedCache {
    fn default() -> Self {
        Self::with_ttl(DELETED_CACHE_TTL)
    }
}

impl DeletedCache {
    pub fn with_ttl(ttl: Duration) -> Self {
        DeletedCache { ttl, entries: Default::default() }
    }

    /// The shared cell for this account and event (created if missing or expired). Expired
    /// entries are dropped on the way, so the map stays small.
    pub fn cell(&self, user: i64, ids: &[i64]) -> DeletedSet {
        let now = tokio::time::Instant::now();
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, (born, _)| now.duration_since(*born) < self.ttl);
        map.entry((user, ids.to_vec())).or_insert_with(|| (now, Default::default())).1.clone()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn deleted_cache() -> &'static DeletedCache {
    static CACHE: std::sync::OnceLock<DeletedCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(DeletedCache::default)
}

/// `documents_deleted` reduced to the ids in `seen` (original order); `None` if none is left.
pub fn restrict_deleted(documents: Vec<i64>, seen: &std::collections::HashSet<i64>) -> Option<WsPayload> {
    let documents: Vec<i64> = documents.into_iter().filter(|d| seen.contains(d)).collect();
    (!documents.is_empty()).then_some(WsPayload::DocumentsDeleted { documents })
}

async fn run_socket(mut socket: WebSocket, mut live: Live, mut rx: tokio::sync::broadcast::Receiver<WsPayload>) {
    let period = Duration::from_secs(pl_queue::events::HEARTBEAT_INTERVAL_SECS);
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !live.still_valid().await {
                    tracing::info!(user = live.user.id, "websocket closed: session or device token no longer valid");
                    break;
                }
                if !send_bounded(&mut socket, Message::Text(pl_queue::events::HEARTBEAT_MESSAGE.into())).await {
                    break;
                }
            }
            ev = rx.recv() => match ev {
                Ok(p) => {
                    if !live.still_valid().await {
                        tracing::info!(user = live.user.id, "websocket closed: session or device token no longer valid");
                        break;
                    }
                    if let Some(p) = live.visible(p).await
                        && !send_bounded(&mut socket, Message::Text(p.to_ws_text().into())).await
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => tracing::warn!(n, user = live.user.id, "websocket client lagging, status events dropped"),
                Err(RecvError::Closed) => break,
            },
            msg = socket.recv() => match msg {
                // StatusConsumer has no receive(): client messages are ignored.
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    // The close handshake must not hang on a client that stopped reading either.
    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.close()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_queue::events::{ProgressStatus, ViewPermissions};

    #[test]
    fn visibility() {
        let u = SocketUser { id: 3, is_superuser: false, groups: vec![7] };
        let su = SocketUser { id: 2, is_superuser: true, groups: vec![] };
        let p = |perms: ViewPermissions| WsPayload::StatusUpdate {
            filename: Some("a.pdf".into()),
            task_id: Some("t".into()),
            current_progress: 0,
            max_progress: 100,
            status: ProgressStatus::Started,
            message: "new_file".into(),
            document_id: None,
            perms,
        };
        assert!(u.can_see(&p(ViewPermissions { owner_id: Some(3), ..Default::default() })));
        assert!(!u.can_see(&p(ViewPermissions { owner_id: Some(4), ..Default::default() })));
        assert!(u.can_see(&p(ViewPermissions { owner_id: Some(4), groups_can_view: vec![7], ..Default::default() })));
        assert!(u.can_see(&p(ViewPermissions { owner_id: None, users_can_view: vec![3], ..Default::default() })));
        assert!(su.can_see(&p(ViewPermissions { owner_id: Some(4), ..Default::default() })));
        assert!(u.can_see(&WsPayload::DocumentsDeleted { documents: vec![1] }));
    }

    /// PR-260: a client only gets the deleted ids it could view; nothing visible → no event.
    #[test]
    fn deleted_ids_are_restricted_per_client() {
        let seen: std::collections::HashSet<i64> = [2, 5].into_iter().collect();
        match restrict_deleted(vec![5, 1, 2, 9], &seen) {
            Some(WsPayload::DocumentsDeleted { documents }) => assert_eq!(documents, vec![5, 2]),
            other => panic!("unexpected {other:?}"),
        }
        assert!(restrict_deleted(vec![1, 9], &seen).is_none());
        assert!(restrict_deleted(vec![], &seen).is_none());
    }

    /// PR-259: the rights of an open socket are re-read within a fixed, short period.
    #[test]
    fn revalidation_period_is_short() {
        assert!(REVALIDATE_AFTER <= Duration::from_secs(pl_queue::events::HEARTBEAT_INTERVAL_SECS));
        assert!(REVALIDATE_AFTER >= Duration::from_secs(1));
    }

    /// Security review 2026-11-19: cross-site WebSocket hijacking – foreign origin rejected,
    /// own host, `CSRF_TRUSTED_ORIGINS` (also with `*`) and missing origin allowed.
    #[test]
    fn origin_check() {
        let mut cfg = pl_authz::AuthConfig::for_tests("s3cret");
        cfg.allowed_hosts = vec!["paperless.example".into(), "localhost".into()];
        cfg.csrf_trusted_origins = vec!["https://trusted.example".into(), "https://*.wild.example".into()];
        let h = |pairs: &[(&str, &str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
            }
            m
        };
        let host = ("host", "paperless.example:8000");
        assert!(origin_allowed(&cfg, &h(&[host])), "no Origin: non-browser client");
        assert!(origin_allowed(&cfg, &h(&[host, ("origin", "http://paperless.example:8000")])));
        assert!(!origin_allowed(&cfg, &h(&[host, ("origin", "https://evil.example")])));
        assert!(!origin_allowed(&cfg, &h(&[host, ("origin", "http://paperless.example:9999")])));
        assert!(!origin_allowed(&cfg, &h(&[host, ("origin", "null")])));
        assert!(origin_allowed(&cfg, &h(&[host, ("origin", "https://trusted.example")])));
        assert!(origin_allowed(&cfg, &h(&[host, ("origin", "https://a.wild.example")])));
        assert!(!origin_allowed(&cfg, &h(&[host, ("origin", "http://a.wild.example")])));
        // host not allowed: only CSRF_TRUSTED_ORIGINS counts
        assert!(!origin_allowed(&cfg, &h(&[("host", "evil.example"), ("origin", "http://evil.example")])));
    }

    /// DoS audit 4 (written 2026-12-11, not yet run): per-account socket cap, newest refused,
    /// slot given back when a socket ends.
    #[test]
    fn sockets_per_user_are_capped() {
        let user = -4711; // id no real account has, so parallel tests do not interfere
        let open: Vec<UserSocket> = (0..MAX_SOCKETS_PER_USER).map(|_| UserSocket::acquire(user).unwrap()).collect();
        assert!(UserSocket::acquire(user).is_none(), "newest socket over the cap is refused");
        assert!(UserSocket::acquire(user - 1).is_some(), "other accounts are not affected");
        drop(open);
        let again = UserSocket::acquire(user);
        assert!(again.is_some(), "slots come back when sockets end");
        drop(again);
        assert!(!user_sockets().lock().unwrap().contains_key(&user), "no entry left for an account without sockets");
    }

    /// DoS audit 4: all sockets of one account share one look-up per event; other accounts and
    /// other events get their own cell; entries expire.
    #[tokio::test]
    async fn deleted_visibility_is_shared_per_user_and_event() {
        let ttl = Duration::from_millis(100);
        let c = DeletedCache::with_ttl(ttl);
        let a1 = c.cell(1, &[5, 6]);
        let a2 = c.cell(1, &[5, 6]);
        assert!(std::sync::Arc::ptr_eq(&a1, &a2), "same account and event: one look-up");
        assert!(!std::sync::Arc::ptr_eq(&a1, &c.cell(2, &[5, 6])), "other account: own look-up");
        assert!(!std::sync::Arc::ptr_eq(&a1, &c.cell(1, &[7])), "other event: own look-up");
        let calls = std::sync::atomic::AtomicUsize::new(0);
        for cell in [&a1, &a2] {
            cell.get_or_init(|| async {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                [5].into_iter().collect()
            })
            .await;
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        tokio::time::sleep(ttl + Duration::from_millis(50)).await;
        let fresh = c.cell(1, &[5, 6]);
        assert!(!std::sync::Arc::ptr_eq(&a1, &fresh), "expired entry is looked up again");
        assert_eq!(c.len(), 1, "expired entries are dropped");
    }

    #[test]
    fn websocket_limits() {
        const { assert!(MAX_CLIENT_MESSAGE >= 125, "control frames (ping/close) must fit") };
        assert!(SEND_TIMEOUT < Duration::from_secs(pl_queue::events::HEARTBEAT_INTERVAL_SECS));
        assert!(DELETED_CACHE_TTL < REVALIDATE_AFTER);
    }

    #[test]
    fn only_device_bearer_tokens_are_considered() {
        let h = |v: &str| {
            let mut m = HeaderMap::new();
            m.insert(axum::http::header::AUTHORIZATION, v.parse().unwrap());
            m
        };
        assert!(device_bearer(&h("Bearer prt_abc")));
        assert!(device_bearer(&h("bearer  prt_abc")));
        assert!(!device_bearer(&h("Token a0a0a0a0")));
        assert!(!device_bearer(&h("Bearer eyJhbGciOi")));
        assert!(!device_bearer(&h("Basic YWRtaW46YWRtaW4=")));
        assert!(!device_bearer(&HeaderMap::new()));
    }
}
