//! HTTP server loop (instead of `axum::serve`) so hyper can preserve header-name
//! case end to end and connections support `Upgrade` (WebSocket tunnelling).

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tower::ServiceExt;

/// DoS audit 1(a): a new connection must send its first byte within this time. hyper-util's
/// automatic HTTP/1-or-2 detection (`ReadVersion`) itself waits forever, and the HTTP/1 header
/// timeout only starts after the detection, so without this a client that connects and sends
/// nothing would hold a connection slot for good.
pub const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(10);

/// DoS audit 1(f): longest time for the complete request head of an HTTP/1 request (was 60 s).
/// hyper also applies it to an idle keep-alive connection waiting for its next request, so idle
/// HTTP/1 connections close after this time (the client simply opens a new one).
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// DoS audit 1(c): a connection with no successful read or write for this long is closed while
/// none of its requests is being handled (client stopped reading a response, half-sent request,
/// idle HTTP/2 connection whose client no longer answers). A sync long poll (at most 30 s
/// without traffic), a download that keeps moving and a WebSocket (handed over after the upgrade,
/// with its own heartbeat and send timeout in [`crate::ws`]) are not affected.
pub const CONN_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// While a handler of the connection is still working (no response yet), the idle limit is this
/// long instead of [`CONN_IDLE_TIMEOUT`]: slow legitimate handlers (large exports, bulk edits)
/// produce no traffic until they answer. Body stalls inside a handler are caught earlier by the
/// body timeouts in [`crate::body`]; this is the backstop for handlers that read a body without the
/// gate.
pub const CONN_BUSY_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// DoS audit 1(b): HTTP/2 keep-alive ping interval; a client that does not answer the ping within
/// [`H2_KEEP_ALIVE_TIMEOUT`] loses the connection.
pub const H2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// See [`H2_KEEP_ALIVE_INTERVAL`].
pub const H2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Most concurrent streams (requests) on one HTTP/2 connection (hyper's default is 200).
pub const H2_MAX_CONCURRENT_STREAMS: u32 = 64;

/// DoS audit 1: largest HTTP/1 read/write buffer per connection (hyper's default is ~400 KiB,
/// its minimum 8 KiB). It bounds the request head, so 64 KiB leaves room for large cookie
/// headers (browsers stay far below) while one connection can no longer pin 400 KiB.
pub const H1_MAX_BUF_SIZE: usize = 64 * 1024;

/// DoS audit 1(d): connection slots only loopback clients may use, so the local health check
/// (`/__rs/health`, supervisors, container health check) still gets in when remote clients have
/// filled every other slot.
pub const LOOPBACK_RESERVED_CONNECTIONS: usize = 8;

/// Default of [`max_connections_per_ip`].
pub const DEFAULT_MAX_CONNECTIONS_PER_IP: usize = 128;

/// Default of [`max_requests_in_flight`].
pub const DEFAULT_MAX_REQUESTS_IN_FLIGHT: usize = 512;

/// Smallest accepted value of [`max_requests_in_flight`].
pub const MIN_REQUESTS_IN_FLIGHT: usize = 16;

/// At most one warning per limit within this period (the log must not become the next bottleneck).
const LIMIT_WARN_EVERY: Duration = Duration::from_secs(60);

/// What a refused connection gets before it is closed (best effort, HTTP/1 only).
const REFUSED_RESPONSE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

/// Serve `app` on `listener` until `shutdown` resolves; then stop accepting and give
/// open connections up to 10 s to finish.
pub async fn serve(listener: TcpListener, app: Router, shutdown: impl Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .preserve_header_case(true)
        .title_case_headers(false)
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT)
        .max_buf_size(H1_MAX_BUF_SIZE);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(H2_KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(H2_KEEP_ALIVE_TIMEOUT)
        .max_concurrent_streams(H2_MAX_CONCURRENT_STREAMS);
    let graceful = GracefulShutdown::new();
    tokio::pin!(shutdown);
    // C2: FORCE_SCRIPT_NAME like granian `GRANIAN_URL_PATH_PREFIX` + Django `path_info`.
    let script_name = script_name().map(str::to_string);
    // Audit PR-265 / DoS audit 1(d): finite budget of open connections (slow or idle clients,
    // WebSockets and long polls included), a share per client address, and a reserve for loopback.
    // Every connection is accepted and checked; one over a limit gets a short 503 and is closed, so
    // the accept loop never stalls and the local health check still gets in.
    let limits = Arc::new(ConnLimits::from_lookup(pl_core::config::var));
    tracing::info!(
        max_connections = limits.max,
        max_connections_per_ip = limits.per_ip,
        loopback_reserved = limits.reserve,
        trusted_proxies = limits.trusted.len(),
        "connection limits (PAPERRUST_MAX_CONNECTIONS, PAPERRUST_MAX_CONNECTIONS_PER_IP)"
    );
    // DoS audit 2: bound on requests being handled at the same time (HTTP/2 multiplies requests
    // per connection). Leaked once per `serve` call (once per process; tests call it a few times).
    let requests: &'static RequestLimiter = Box::leak(Box::new(RequestLimiter::new(max_requests_in_flight(pl_core::config::var))));
    tracing::info!(max_requests_in_flight = requests.max, "request limit (PAPERRUST_MAX_REQUESTS_IN_FLIGHT)");
    let mut last_refusal_warn: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(v) => v,
                    Err(e) => {
                        // e.g. EMFILE; back off briefly instead of spinning.
                        tracing::warn!(error = %e, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let guard = match limits.admit(peer.ip()) {
                    Ok(g) => g,
                    Err(refusal) => {
                        if last_refusal_warn.is_none_or(|t| t.elapsed() >= LIMIT_WARN_EVERY) {
                            last_refusal_warn = Some(tokio::time::Instant::now());
                            tracing::warn!(
                                peer = %peer.ip(),
                                reason = refusal.as_str(),
                                "connection refused (PAPERRUST_MAX_CONNECTIONS / PAPERRUST_MAX_CONNECTIONS_PER_IP); further refusals within 60 s are not logged"
                            );
                        }
                        // Best effort: a non-blocking write into the fresh socket's send buffer.
                        let _ = stream.try_write(REFUSED_RESPONSE);
                        drop(stream);
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let app = app.clone();
                let sn = script_name.clone();
                let slot = ConnectionSlot(Arc::new(guard));
                let held_slot = slot.clone();
                let activity = Arc::new(Activity::new());
                let act = activity.clone();
                let peer_is_loopback = peer.ip().to_canonical().is_loopback();
                let svc = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
                    req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
                    req.extensions_mut().insert(slot.clone());
                    if let Some(u) = sn.as_deref().and_then(|sn| strip_script_name(req.uri(), sn)) {
                        *req.uri_mut() = u;
                    }
                    let busy = BusyGuard::new(&act);
                    let exempt = peer_is_loopback && req.uri().path() == crate::frontline::HEALTH_PATH;
                    let admission = if exempt { Admission::Exempt } else { requests.try_begin() };
                    // Held by this request's future until the handler answered.
                    let held: Option<Held> = match admission {
                        Admission::Exempt => None,
                        Admission::Refused => {
                            return futures::future::Either::Left(std::future::ready(Ok::<_, std::convert::Infallible>(overloaded())));
                        }
                        // Writing requests run detached ([`crate::detach`]): the permit is shared
                        // through the request so it moves with the detached handler.
                        Admission::Admitted(p) if crate::detach::detached(req.method()) => {
                            let shared = InFlight(Arc::new(p));
                            req.extensions_mut().insert(shared.clone());
                            Some(Held::Shared(shared))
                        }
                        Admission::Admitted(p) => Some(Held::Own(p)),
                    };
                    let app = app.clone();
                    futures::future::Either::Right(async move {
                        let _busy = busy;
                        let _held = held;
                        app.oneshot(req.map(Body::new)).await
                    })
                });
                let io = IdleIo { inner: stream, activity: activity.clone() };
                let conn = builder.serve_connection_with_upgrades(TokioIo::new(io), svc);
                let conn = graceful.watch(conn.into_owned());
                tokio::spawn(async move {
                    tokio::select! {
                        r = conn => {
                            if let Err(e) = r {
                                tracing::debug!(error = %e, "connection ended with error");
                            }
                        }
                        () = idle_watchdog(activity) => {
                            tracing::debug!(peer = %peer.ip(), "connection closed: no traffic within the idle timeout");
                        }
                    }
                    drop(held_slot);
                });
            }
            () = &mut shutdown => break,
        }
    }
    drop(listener);
    tokio::select! {
        () = graceful.shutdown() => {}
        () = tokio::time::sleep(Duration::from_secs(10)) => {
            tracing::warn!("open connections did not finish within 10 s");
        }
    }
    Ok(())
}

/// Default of [`max_connections`].
pub const DEFAULT_MAX_CONNECTIONS: usize = 2048;

/// Audit PR-265: most connections open at the same time (`PAPERRUST_MAX_CONNECTIONS`, default
/// [`DEFAULT_MAX_CONNECTIONS`], at least 16; invalid values → default). There is deliberately no
/// "unlimited".
pub fn max_connections(lookup: impl Fn(&str) -> Option<String>) -> usize {
    lookup("PAPERRUST_MAX_CONNECTIONS").and_then(|v| v.trim().parse::<usize>().ok()).map_or(DEFAULT_MAX_CONNECTIONS, |n| {
        n.clamp(16, tokio::sync::Semaphore::MAX_PERMITS)
    })
}

/// `PAPERLESS_FORCE_SCRIPT_NAME` (environment, configuration file, UI) without trailing `/`;
/// `None` if empty.
fn script_name_from_env() -> Option<String> {
    let v = pl_core::config::Env::from_process().get("PAPERLESS_FORCE_SCRIPT_NAME").map(str::to_string)?;
    normalize_script_name(&v)
}

/// `/docs/` → `/docs`; empty or `/` → `None`.
pub fn normalize_script_name(v: &str) -> Option<String> {
    let v = v.trim_end_matches('/');
    (!v.is_empty()).then(|| v.to_string())
}

/// The connection slot of the request's connection (audit PR-265), in the request extensions.
/// A handler that takes the connection over (WebSocket upgrade) keeps a clone, so the upgraded
/// connection still counts against the limits (global and per address) until it ends.
#[derive(Clone)]
pub struct ConnectionSlot(#[allow(dead_code)] Arc<ConnGuard>);

/// DoS audit 1(d): most connections one client address may hold open at the same time
/// (`PAPERRUST_MAX_CONNECTIONS_PER_IP`, default [`DEFAULT_MAX_CONNECTIONS_PER_IP`], `0` = no
/// per-address limit; invalid values → default). Loopback clients and trusted proxies
/// (`PAPERLESS_TRUSTED_PROXIES`) are exempt; IPv6 clients count per /64 network.
pub fn max_connections_per_ip(lookup: impl Fn(&str) -> Option<String>) -> usize {
    lookup("PAPERRUST_MAX_CONNECTIONS_PER_IP").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(DEFAULT_MAX_CONNECTIONS_PER_IP)
}

/// DoS audit 2: most requests handled at the same time (`PAPERRUST_MAX_REQUESTS_IN_FLIGHT`,
/// default [`DEFAULT_MAX_REQUESTS_IN_FLIGHT`], at least [`MIN_REQUESTS_IN_FLIGHT`]; invalid values →
/// default). No "unlimited", like [`max_connections`].
pub fn max_requests_in_flight(lookup: impl Fn(&str) -> Option<String>) -> usize {
    lookup("PAPERRUST_MAX_REQUESTS_IN_FLIGHT")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(DEFAULT_MAX_REQUESTS_IN_FLIGHT, |n| n.clamp(MIN_REQUESTS_IN_FLIGHT, usize::MAX / 2))
}

/// `PAPERLESS_TRUSTED_PROXIES` (comma-separated, like `Env::list`).
fn trusted_proxies(lookup: impl Fn(&str) -> Option<String>) -> Vec<String> {
    lookup("PAPERLESS_TRUSTED_PROXIES")
        .map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// Key of the per-address count: IPv4 address, or the /64 network of an IPv6 address (one
/// IPv6 site usually holds a whole /64, so counting single addresses would be no limit).
pub fn addr_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !(u64::MAX as u128))),
        v4 => v4,
    }
}

/// Why a connection was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// All slots for this kind of client are taken.
    Full,
    /// The client address already holds its share.
    PerAddress,
}

impl Refusal {
    fn as_str(self) -> &'static str {
        match self {
            Refusal::Full => "connection limit reached",
            Refusal::PerAddress => "per-address connection limit reached",
        }
    }
}

/// Connection limits (DoS audit 1(d)): total, loopback reserve, per address.
pub struct ConnLimits {
    max: usize,
    reserve: usize,
    per_ip: usize,
    trusted: Vec<String>,
    open: AtomicUsize,
    by_addr: Mutex<HashMap<IpAddr, usize>>,
}

impl ConnLimits {
    pub fn new(max: usize, per_ip: usize, trusted: Vec<String>) -> Self {
        // Keep at least half of the slots for remote clients even with a tiny limit.
        let reserve = LOOPBACK_RESERVED_CONNECTIONS.min(max / 2);
        ConnLimits { max, reserve, per_ip, trusted, open: AtomicUsize::new(0), by_addr: Mutex::new(HashMap::new()) }
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::new(max_connections(&lookup), max_connections_per_ip(&lookup), trusted_proxies(&lookup))
    }

    /// Admit a connection from `ip` or say why not. Called once per accepted connection (not per
    /// request); the per-address map is only touched for remote, untrusted clients.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Result<ConnGuard, Refusal> {
        let ip = ip.to_canonical();
        let local = ip.is_loopback();
        let cap = if local { self.max } else { self.max - self.reserve };
        if self.open.fetch_add(1, Ordering::AcqRel) >= cap {
            self.open.fetch_sub(1, Ordering::AcqRel);
            return Err(Refusal::Full);
        }
        let mut guard = ConnGuard { limits: self.clone(), key: None };
        if !local && self.per_ip > 0 && !pl_core::client::is_trusted_proxy(ip, &self.trusted) {
            let key = addr_key(ip);
            let mut map = self.by_addr.lock().unwrap_or_else(|p| p.into_inner());
            let n = map.entry(key).or_insert(0);
            if *n >= self.per_ip {
                drop(map);
                // `guard` gives the global slot back.
                return Err(Refusal::PerAddress);
            }
            *n += 1;
            guard.key = Some(key);
        }
        Ok(guard)
    }

    /// Connections open right now.
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }
}

/// One admitted connection; gives its slots back when dropped.
pub struct ConnGuard {
    limits: Arc<ConnLimits>,
    key: Option<IpAddr>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            let mut map = self.limits.by_addr.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(n) = map.get_mut(&key) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    map.remove(&key);
                }
            }
        }
        self.limits.open.fetch_sub(1, Ordering::AcqRel);
    }
}

/// DoS audit 2: requests being handled right now, bounded. A request over the bound gets `503`
/// with `Retry-After: 1` at once (no queue, so an overload cannot build up waiting work).
pub struct RequestLimiter {
    max: usize,
    active: AtomicUsize,
    /// Milliseconds since `born` of the last "limit reached" warning (+1; 0 = never).
    warned_ms: AtomicU64,
    born: std::time::Instant,
}

/// Outcome of [`RequestLimiter::try_begin`].
pub enum Admission {
    Admitted(RequestPermit),
    Refused,
    /// Not counted (local health check).
    Exempt,
}

impl RequestLimiter {
    pub fn new(max: usize) -> Self {
        RequestLimiter { max, active: AtomicUsize::new(0), warned_ms: AtomicU64::new(0), born: std::time::Instant::now() }
    }

    /// One atomic add (and a subtraction on refusal or when the permit drops).
    pub fn try_begin(&'static self) -> Admission {
        if self.active.fetch_add(1, Ordering::AcqRel) >= self.max {
            self.active.fetch_sub(1, Ordering::AcqRel);
            self.warn_full();
            return Admission::Refused;
        }
        Admission::Admitted(RequestPermit(self))
    }

    /// Requests being handled right now.
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    fn warn_full(&self) {
        let now = self.born.elapsed().as_millis() as u64 + 1;
        let last = self.warned_ms.load(Ordering::Relaxed);
        if (last == 0 || now.saturating_sub(last) >= LIMIT_WARN_EVERY.as_millis() as u64)
            && self.warned_ms.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            tracing::warn!(
                max_requests_in_flight = self.max,
                "request limit reached: answering 503 (PAPERRUST_MAX_REQUESTS_IN_FLIGHT); further refusals within 60 s are not logged"
            );
        }
    }
}

/// One counted request; gives its place back when dropped.
pub struct RequestPermit(&'static RequestLimiter);

impl Drop for RequestPermit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The in-flight permit of a writing request, in the request extensions, so
/// [`crate::detach::middleware`] can move it into the detached handler task (DoS audit 5).
#[derive(Clone)]
pub struct InFlight(#[allow(dead_code)] pub(crate) Arc<RequestPermit>);

/// How a request's future holds its permit.
enum Held {
    Own(#[allow(dead_code)] RequestPermit),
    Shared(#[allow(dead_code)] InFlight),
}

/// Answer for a request over [`max_requests_in_flight`].
fn overloaded() -> hyper::Response<Body> {
    let mut r = hyper::Response::new(Body::from(r#"{"detail":"Server is busy, please try again in a moment."}"#));
    *r.status_mut() = hyper::StatusCode::SERVICE_UNAVAILABLE;
    let h = r.headers_mut();
    h.insert(hyper::header::RETRY_AFTER, hyper::header::HeaderValue::from_static("1"));
    h.insert(hyper::header::CONTENT_TYPE, hyper::header::HeaderValue::from_static("application/json"));
    h.insert(hyper::header::CACHE_CONTROL, hyper::header::HeaderValue::from_static("no-store"));
    r
}

/// Traffic bookkeeping of one connection for [`idle_watchdog`] (DoS audit 1(a), 1(c)).
pub struct Activity {
    limits: IdleLimits,
    start: tokio::time::Instant,
    /// Milliseconds since `start` of the last successful read or write, +1 (0 = nothing read yet).
    last_ms: AtomicU64,
    /// Requests of this connection whose handler has not answered yet.
    busy: AtomicUsize,
}

impl Activity {
    pub fn new() -> Self {
        Self::with_limits(IdleLimits::DEFAULT)
    }

    fn with_limits(limits: IdleLimits) -> Self {
        Activity { limits, start: tokio::time::Instant::now(), last_ms: AtomicU64::new(0), busy: AtomicUsize::new(0) }
    }

    /// One timestamp and one relaxed store per successful IO operation.
    #[inline]
    fn touch(&self) {
        let ms = self.start.elapsed().as_millis() as u64 + 1;
        self.last_ms.store(ms, Ordering::Relaxed);
    }

    /// When the connection counts as idle if nothing happens until then.
    fn deadline(&self) -> tokio::time::Instant {
        self.start + self.limits.deadline(self.last_ms.load(Ordering::Relaxed), self.busy.load(Ordering::Relaxed) > 0)
    }
}

impl Default for Activity {
    fn default() -> Self {
        Self::new()
    }
}

/// The idle limits of a connection (production: [`IdleLimits::DEFAULT`]).
#[derive(Debug, Clone, Copy)]
pub struct IdleLimits {
    pub first_byte: Duration,
    pub idle: Duration,
    pub busy: Duration,
}

impl IdleLimits {
    pub const DEFAULT: IdleLimits = IdleLimits { first_byte: FIRST_BYTE_TIMEOUT, idle: CONN_IDLE_TIMEOUT, busy: CONN_BUSY_IDLE_TIMEOUT };

    /// Offset from the connection start at which it counts as idle: `first_byte` before the first
    /// byte, else the last traffic plus `idle` (or `busy` while a handler is still working).
    /// `last_ms` as in [`Activity`].
    pub fn deadline(&self, last_ms: u64, busy: bool) -> Duration {
        if last_ms == 0 {
            return self.first_byte;
        }
        let limit = if busy { self.busy } else { self.idle };
        Duration::from_millis(last_ms - 1) + limit
    }
}

/// Resolves once the connection has been idle past its deadline. Wakes about once per idle period
/// (not per IO operation): after a wake-up with traffic in between it just sleeps until the new
/// deadline.
async fn idle_watchdog(activity: Arc<Activity>) {
    loop {
        let deadline = activity.deadline();
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep_until(deadline).await;
    }
}

/// Marks a request of the connection as being handled (see [`CONN_BUSY_IDLE_TIMEOUT`]).
struct BusyGuard(Arc<Activity>);

impl BusyGuard {
    fn new(a: &Arc<Activity>) -> Self {
        a.busy.fetch_add(1, Ordering::Relaxed);
        BusyGuard(a.clone())
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The TCP stream with traffic bookkeeping ([`Activity::touch`] on every successful read or write).
pub struct IdleIo<T> {
    inner: T,
    activity: Arc<Activity>,
}

impl<T: AsyncRead + Unpin> AsyncRead for IdleIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(r, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.activity.touch();
        }
        r
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for IdleIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, buf);
        if matches!(r, Poll::Ready(Ok(n)) if n > 0) {
            self.activity.touch();
        }
        r
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if matches!(r, Poll::Ready(Ok(n)) if n > 0) {
            self.activity.touch();
        }
        r
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The script name of this process (read once; a change needs a restart, like the path stripping
/// in [`serve`]). Used for the paths the server writes into pages and redirects (audit PR-286).
pub fn script_name() -> Option<&'static str> {
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NAME.get_or_init(script_name_from_env).as_deref()
}

/// C2 – incoming paths under `FORCE_SCRIPT_NAME` (upstream: granian `url_path_prefix`, Django
/// `ASGIRequest.path_info = scope["path"].removeprefix(script_name)`): `/<sn>/api/…` → `/api/…`,
/// `/<sn>` → `/`. Paths without the prefix (the proxy has already removed it) stay unchanged, as with
/// Django. Deviation: only whole path segments (`/<sn>x` stays), upstream cuts there too.
pub fn strip_script_name(uri: &hyper::Uri, sn: &str) -> Option<hyper::Uri> {
    let path = uri.path();
    let rest = path.strip_prefix(sn)?;
    let rest = if rest.is_empty() {
        "/"
    } else if rest.starts_with('/') {
        rest
    } else {
        return None;
    };
    let pq = match uri.query() {
        Some(q) => format!("{rest}?{q}"),
        None => rest.to_string(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(pq.parse().ok()?);
    hyper::Uri::from_parts(parts).ok()
}

#[cfg(test)]
mod script_name_tests {
    use super::strip_script_name;

    #[test]
    fn strips_whole_segment_prefix() {
        let u = |s: &str| s.parse::<hyper::Uri>().unwrap();
        assert_eq!(strip_script_name(&u("/paperless/api/documents/?page=2"), "/paperless").unwrap(), u("/api/documents/?page=2"));
        assert_eq!(strip_script_name(&u("/paperless"), "/paperless").unwrap(), u("/"));
        assert_eq!(strip_script_name(&u("/paperless/"), "/paperless").unwrap(), u("/"));
        assert!(strip_script_name(&u("/api/documents/"), "/paperless").is_none());
        assert!(strip_script_name(&u("/paperlessx/api/"), "/paperless").is_none());
        assert_eq!(strip_script_name(&u("http://h:8000/p/x"), "/p").unwrap(), u("http://h:8000/x"));
    }

    #[test]
    fn script_name_is_normalised() {
        use super::normalize_script_name as n;
        assert_eq!(n("/docs/").as_deref(), Some("/docs"));
        assert_eq!(n("/a/b").as_deref(), Some("/a/b"));
        assert_eq!(n("/"), None);
        assert_eq!(n(""), None);
    }

    /// PR-265: the connection budget is always finite.
    #[test]
    fn connection_limit_is_finite() {
        use super::{DEFAULT_MAX_CONNECTIONS, max_connections};
        assert_eq!(max_connections(|_| None), DEFAULT_MAX_CONNECTIONS);
        assert_eq!(max_connections(|_| Some("300".into())), 300);
        assert_eq!(max_connections(|_| Some("0".into())), 16, "no unlimited setting");
        assert_eq!(max_connections(|_| Some("viele".into())), DEFAULT_MAX_CONNECTIONS);
    }
}

/// DoS audit items 1 and 2 (pure logic; written 2026-12-11, not yet run).
#[cfg(test)]
mod dos_tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn settings_defaults_and_bounds() {
        assert_eq!(max_connections_per_ip(|_| None), DEFAULT_MAX_CONNECTIONS_PER_IP);
        assert_eq!(max_connections_per_ip(|_| Some("0".into())), 0, "0 switches the per-address limit off");
        assert_eq!(max_connections_per_ip(|_| Some(" 32 ".into())), 32);
        assert_eq!(max_connections_per_ip(|_| Some("x".into())), DEFAULT_MAX_CONNECTIONS_PER_IP);
        assert_eq!(max_requests_in_flight(|_| None), DEFAULT_MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(max_requests_in_flight(|_| Some("0".into())), MIN_REQUESTS_IN_FLIGHT, "no unlimited setting");
        assert_eq!(max_requests_in_flight(|_| Some("2000".into())), 2000);
        assert_eq!(trusted_proxies(|_| Some(" 10.0.0.0/8, ,::1 ".into())), vec!["10.0.0.0/8".to_string(), "::1".to_string()]);
        assert!(trusted_proxies(|_| None).is_empty());
    }

    #[test]
    fn ipv6_counts_per_slash_64() {
        assert_eq!(addr_key(ip("2001:db8:1:2:aaaa::1")), addr_key(ip("2001:db8:1:2:bbbb::2")));
        assert_ne!(addr_key(ip("2001:db8:1:2::1")), addr_key(ip("2001:db8:1:3::1")));
        assert_eq!(addr_key(ip("::ffff:192.0.2.1")), ip("192.0.2.1"), "mapped IPv4 counts as IPv4");
        assert_ne!(addr_key(ip("192.0.2.1")), addr_key(ip("192.0.2.2")));
    }

    /// Per-address share, exemptions and release on drop.
    #[test]
    fn per_address_limit() {
        let l = Arc::new(ConnLimits::new(64, 2, vec!["198.51.100.7".into()]));
        let a = l.admit(ip("192.0.2.1")).unwrap();
        let _b = l.admit(ip("192.0.2.1")).unwrap();
        assert_eq!(l.admit(ip("192.0.2.1")).err(), Some(Refusal::PerAddress));
        assert_eq!(l.open(), 2, "a refused connection gives its global slot back");
        let _other = l.admit(ip("192.0.2.2")).unwrap();
        // loopback and trusted proxies are not limited per address
        let lo: Vec<_> = (0..5).map(|_| l.admit(ip("127.0.0.1")).unwrap()).collect();
        let px: Vec<_> = (0..5).map(|_| l.admit(ip("198.51.100.7")).unwrap()).collect();
        assert_eq!(lo.len() + px.len(), 10);
        drop(a);
        assert!(l.admit(ip("192.0.2.1")).is_ok(), "slot is free again after a connection ended");
        // 0 = off
        let off = Arc::new(ConnLimits::new(64, 0, vec![]));
        let many: Vec<_> = (0..10).map(|_| off.admit(ip("192.0.2.9")).unwrap()).collect();
        assert_eq!(many.len(), 10);
    }

    /// Remote clients cannot take the loopback reserve: the local health check still gets in.
    #[test]
    fn loopback_reserve() {
        let l = Arc::new(ConnLimits::new(16, 0, vec![]));
        let remote: Vec<_> = (0..16).filter_map(|i| l.admit(ip(&format!("192.0.2.{}", i + 1))).ok()).collect();
        assert_eq!(remote.len(), 16 - LOOPBACK_RESERVED_CONNECTIONS);
        assert_eq!(l.admit(ip("192.0.2.200")).err(), Some(Refusal::Full));
        let local: Vec<_> = (0..LOOPBACK_RESERVED_CONNECTIONS).map(|_| l.admit(ip("::1")).unwrap()).collect();
        assert_eq!(local.len(), LOOPBACK_RESERVED_CONNECTIONS);
        assert_eq!(l.admit(ip("127.0.0.1")).err(), Some(Refusal::Full), "the total stays finite");
        drop(remote);
        assert_eq!(l.open(), LOOPBACK_RESERVED_CONNECTIONS);
    }

    #[test]
    fn request_limit_refuses_over_the_bound_and_recovers() {
        let r: &'static RequestLimiter = Box::leak(Box::new(RequestLimiter::new(2)));
        let a = r.try_begin();
        let b = r.try_begin();
        assert!(matches!(a, Admission::Admitted(_)) && matches!(b, Admission::Admitted(_)));
        assert!(matches!(r.try_begin(), Admission::Refused));
        assert_eq!(r.active(), 2);
        drop(a);
        assert!(matches!(r.try_begin(), Admission::Admitted(_)), "place is free again (and dropped at once)");
        assert_eq!(r.active(), 1);
        let resp = overloaded();
        assert_eq!(resp.status(), hyper::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers()[hyper::header::RETRY_AFTER], "1");
    }

    /// Idle deadlines: first byte, idle without a running handler, longer while a handler works.
    /// A 30 s long poll and a heartbeat every 30 s stay well inside the limits.
    #[test]
    fn idle_deadlines() {
        let d = IdleLimits::DEFAULT;
        assert_eq!(d.deadline(0, false), FIRST_BYTE_TIMEOUT);
        assert_eq!(d.deadline(1, false), CONN_IDLE_TIMEOUT);
        assert_eq!(d.deadline(5_001, false), Duration::from_secs(5) + CONN_IDLE_TIMEOUT);
        assert_eq!(d.deadline(5_001, true), Duration::from_secs(5) + CONN_BUSY_IDLE_TIMEOUT);
        assert!(CONN_IDLE_TIMEOUT > Duration::from_secs(30) * 2, "sync long poll (30 s) must fit with margin");
        assert!(CONN_IDLE_TIMEOUT > Duration::from_secs(pl_queue::events::HEARTBEAT_INTERVAL_SECS) * 2);
        assert!(HEADER_READ_TIMEOUT < CONN_IDLE_TIMEOUT && FIRST_BYTE_TIMEOUT < HEADER_READ_TIMEOUT);
        assert!(H2_KEEP_ALIVE_TIMEOUT < H2_KEEP_ALIVE_INTERVAL);
        const { assert!(H1_MAX_BUF_SIZE >= 8192, "hyper panics below 8 KiB") };
    }

    /// The watchdog fires after the idle period without traffic and not while traffic continues
    /// (scaled-down limits, real time).
    #[tokio::test]
    async fn watchdog_closes_only_idle_connections() {
        let ms = Duration::from_millis;
        let limits = IdleLimits { first_byte: ms(100), idle: ms(300), busy: ms(2000) };
        // nothing sent at all: first-byte timeout
        let t0 = std::time::Instant::now();
        idle_watchdog(Arc::new(Activity::with_limits(limits))).await;
        assert!(t0.elapsed() >= ms(90) && t0.elapsed() < ms(1500), "{:?}", t0.elapsed());
        // traffic every 100 ms keeps it open; it closes about 300 ms after the last traffic
        let a = Arc::new(Activity::with_limits(limits));
        a.touch();
        let w = tokio::spawn(idle_watchdog(a.clone()));
        for _ in 0..8 {
            tokio::time::sleep(ms(100)).await;
            assert!(!w.is_finished(), "closed despite traffic");
            a.touch();
        }
        let last = std::time::Instant::now();
        w.await.unwrap();
        assert!(last.elapsed() >= ms(280), "{:?}", last.elapsed());
        // a running handler extends the limit
        let a = Arc::new(Activity::with_limits(limits));
        a.touch();
        let busy = BusyGuard::new(&a);
        let w = tokio::spawn(idle_watchdog(a.clone()));
        tokio::time::sleep(ms(700)).await;
        assert!(!w.is_finished(), "slow handler is not cut off after the idle limit");
        drop(busy);
        tokio::time::timeout(ms(3000), w).await.expect("closes once idle and not busy").unwrap();
    }

    /// IdleIo records reads and writes and forwards vectored writes.
    #[tokio::test]
    async fn idle_io_touches_on_traffic() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (client, server) = tokio::io::duplex(64);
        let a = Arc::new(Activity::new());
        let mut io = IdleIo { inner: server, activity: a.clone() };
        let mut client = client;
        assert_eq!(a.last_ms.load(Ordering::Relaxed), 0);
        client.write_all(b"GET").await.unwrap();
        let mut buf = [0u8; 3];
        io.read_exact(&mut buf).await.unwrap();
        assert!(a.last_ms.load(Ordering::Relaxed) > 0, "read counted");
        a.last_ms.store(0, Ordering::Relaxed);
        io.write_all(b"ok").await.unwrap();
        assert!(a.last_ms.load(Ordering::Relaxed) > 0, "write counted");
    }
}
