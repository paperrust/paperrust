//! Per-route request gate in front of every Rust handler:
//!
//! 1. `POST`/`PUT`/`PATCH` with a form or multipart body on a route that does not parse it
//!    (no [`RouteFlags::accepts_form`] / [`RouteFlags::accepts_multipart`]) is not supported:
//!    below `/api/` DRF's `415 {"detail": "Unsupported media type \"…\" in request."}` (what
//!    DRF answers for a parser the view does not have; parity run 2026-11-20: clearer than the
//!    former 404), elsewhere the 404 of a path without a route (docs/STANDALONE-GAPS.md §5; DRF's
//!    default parsers accept JSON, form and multipart, most Rust handlers only JSON).
//! 0. A request whose DRF format suffix was rejected ([`crate::frontend::urlconf::RejectFormat`],
//!    e.g. `/api/tags/1.5/`) gets DRF's `404 {"detail": "Not found."}` with the view's `Allow`
//!    before any authentication (content negotiation fails in `APIView.initial` first).
//! 2. The request body is buffered up to [`BODY_BUFFER_LIMIT`] (= Django's
//!    `DATA_UPLOAD_MAX_MEMORY_SIZE`, 2.5 MiB). A larger body is **never** handled in Rust:
//!    Django's 400 page (`RequestDataTooBig`). This caps the memory an anonymous client can make
//!    Rust allocate before any permission check (Review 2, H1).
//! 3. A handler answering [`pl_core::markers::DelegateToDjango`] ("case not supported by
//!    PaperRust") gets the 404 of a path without a route.
//! 4. **Streaming routes** ([`Gate::streaming`], `crate::upload::STREAMING_ROUTES`, e.g.
//!    `documents.post_document`): the body is not buffered; the handler reads it itself (file
//!    parts spooled to disk, non-file data limited like Django's `DATA_UPLOAD_MAX_MEMORY_SIZE`).
//!    Such handlers must not answer "not supported".
//! 5. A body that stops arriving for [`BODY_IDLE_TIMEOUT`] ends the request (audit PR-265): `408`
//!    for buffered bodies, a read error for streamed ones.
//!
//! upstream: rest_framework/settings.py@3.16 (DEFAULT_PARSER_CLASSES: JSON, Form, MultiPart),
//! django@5.2.18 conf/global_settings.py (DATA_UPLOAD_MAX_MEMORY_SIZE)

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use hyper::body::Body as _;
use pl_core::RouteFlags;
use pl_core::markers::is_delegation;

/// Largest request body handled (and buffered) in Rust; larger bodies get Django's 400.
pub const BODY_BUFFER_LIMIT: usize = pl_core::body::DATA_UPLOAD_MAX_MEMORY_SIZE;

/// State of the gate of one route.
#[derive(Clone)]
pub struct Gate {
    pub flags: RouteFlags,
    pub limit: usize,
    /// Pass the body through unbuffered (upload routes that spool to disk themselves).
    pub streaming: bool,
    /// `Allow` of the view (all methods of the path), for answers given by the gate itself.
    pub allow: Option<std::sync::Arc<str>>,
}

/// Body that the route cannot parse → reason for the 404.
pub fn unsupported_body(method: &Method, headers: &axum::http::HeaderMap, flags: &RouteFlags) -> Option<&'static str> {
    if !matches!(*method, Method::POST | Method::PUT | Method::PATCH) {
        return None;
    }
    let ct = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match media.as_str() {
        "application/x-www-form-urlencoded" if !flags.accepts_form => Some("form body on a JSON-only route"),
        "multipart/form-data" if !flags.accepts_multipart => Some("multipart body on a JSON-only route"),
        _ => None,
    }
}

enum Buffered {
    /// Whole body in memory.
    Full(Bytes),
    /// Over the limit; the rest of the body is still unread.
    TooLarge(Body),
    /// Reading the body failed (client went away, malformed chunking).
    Failed,
    /// No data arrived for [`BODY_IDLE_TIMEOUT`] (audit PR-265).
    TimedOut,
}

/// Audit PR-265: longest pause between two pieces of a request body (buffered bodies and the
/// streamed bodies of [`Gate::streaming`] routes). A client that sends nothing for this long gets
/// `408 Request Timeout` (buffered) or a read error in the handler (streamed), and the request's
/// task, connection and partial buffer are released. Uploads over slow links are fine as long as
/// data keeps arriving. Together with the header timeout and the connection limit in
/// [`crate::serve`] this bounds what idle clients can hold open.
pub const BODY_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// DoS audit 3: every request body may take at least this long in total, however small it is.
pub const BODY_MIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// DoS audit 3: default of [`body_min_rate`] in bytes per second (16 KiB/s = 128 kbit/s).
pub const DEFAULT_BODY_MIN_RATE: u64 = 16 * 1024;

/// DoS audit 3: lowest average upload rate a request body must keep after
/// [`BODY_MIN_DEADLINE`] (`PAPERRUST_BODY_MIN_RATE` in bytes per second, default
/// [`DEFAULT_BODY_MIN_RATE`], `0` = no total deadline; invalid values → default). Without it a
/// client could trickle one byte every 59 s and keep a request (and its handler) alive for days.
pub fn body_min_rate(lookup: impl Fn(&str) -> Option<String>) -> u64 {
    lookup("PAPERRUST_BODY_MIN_RATE").and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_BODY_MIN_RATE)
}

/// [`body_min_rate`] of this process (read once; a change needs a restart).
fn min_rate() -> u64 {
    static RATE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RATE.get_or_init(|| body_min_rate(pl_core::config::var))
}

/// Total time allowed for a body of `bytes` bytes: `max(BODY_MIN_DEADLINE, bytes / rate)`;
/// `None` with `rate == 0` (no total deadline).
pub fn body_deadline(bytes: u64, rate: u64) -> Option<std::time::Duration> {
    total_deadline(BODY_MIN_DEADLINE, bytes, rate)
}

fn total_deadline(min_total: std::time::Duration, bytes: u64, rate: u64) -> Option<std::time::Duration> {
    if rate == 0 {
        return None;
    }
    Some(min_total.max(std::time::Duration::from_millis(bytes.saturating_mul(1000) / rate)))
}

/// Time limits of one request body (DoS audit 3).
#[derive(Debug, Clone, Copy)]
struct Pace {
    /// Longest pause between two pieces.
    idle: std::time::Duration,
    /// Smallest total deadline.
    min_total: std::time::Duration,
    /// Lowest average rate in bytes per second (`0` = no total deadline).
    rate: u64,
}

impl Pace {
    /// The limits of this process: [`BODY_IDLE_TIMEOUT`], [`BODY_MIN_DEADLINE`], [`body_min_rate`].
    fn current() -> Self {
        Pace { idle: BODY_IDLE_TIMEOUT, min_total: BODY_MIN_DEADLINE, rate: min_rate() }
    }

    /// How long to wait for the next piece: the idle limit, shortened to what is left of the
    /// total deadline for `bytes` (declared or received so far) after `elapsed`. Zero = time is up.
    fn next_wait(&self, bytes: u64, elapsed: std::time::Duration) -> std::time::Duration {
        match total_deadline(self.min_total, bytes, self.rate) {
            Some(total) => self.idle.min(total.saturating_sub(elapsed)),
            None => self.idle,
        }
    }
}

async fn buffer(body: Body, limit: usize) -> Buffered {
    buffer_with(body, limit, Pace::current()).await
}

/// Audit PR-353: the body is collected in **one** growing buffer instead of one `Bytes` handle
/// (and its underlying read buffer) per frame, so the memory of a request does not depend on how
/// finely the client fragments it: at most the limit plus the amortised growth of one buffer
/// (below twice the limit; exactly the declared length when `Content-Length` is known) plus the
/// frame being appended. A body that arrives in a single frame is still passed on without a copy.
///
/// DoS audit 3: besides the idle limit per piece, the whole body must arrive within
/// [`body_deadline`] of its declared size (`Content-Length`) or, without one, of what has arrived
/// so far (`rate` = [`body_min_rate`]); else [`Buffered::TimedOut`] (408).
async fn buffer_with(body: Body, limit: usize, pace: Pace) -> Buffered {
    let hint = body.size_hint();
    if hint.exact() == Some(0) {
        return Buffered::Full(Bytes::new());
    }
    if hint.lower() > limit as u64 {
        return Buffered::TooLarge(body);
    }
    let declared = hint.upper().and_then(|n| usize::try_from(n).ok()).filter(|n| *n <= limit);
    let mut body = body;
    let mut first: Option<Bytes> = None;
    let mut joined: Option<bytes::BytesMut> = None;
    let mut total = 0usize;
    let started = tokio::time::Instant::now();
    loop {
        let wait = pace.next_wait(declared.unwrap_or(total) as u64, started.elapsed());
        let next = match tokio::time::timeout(wait, body.frame()).await {
            Ok(n) => n,
            Err(_) => {
                tracing::debug!(received = total, "request body stalled or too slow: idle timeout or total deadline reached");
                return Buffered::TimedOut;
            }
        };
        match next {
            None => break,
            Some(Err(e)) => {
                tracing::debug!(error = %e, "reading request body failed");
                return Buffered::Failed;
            }
            Some(Ok(frame)) => {
                // Request trailers are not supported by Django either; drop them.
                let Ok(data) = frame.into_data() else { continue };
                if data.is_empty() {
                    continue;
                }
                total += data.len();
                if total > limit {
                    return Buffered::TooLarge(body);
                }
                match (joined.as_mut(), first.take()) {
                    (Some(buf), _) => buf.extend_from_slice(&data),
                    (None, None) => first = Some(data),
                    (None, Some(head)) => {
                        let mut buf = bytes::BytesMut::with_capacity(declared.unwrap_or(total).max(total));
                        buf.extend_from_slice(&head);
                        buf.extend_from_slice(&data);
                        joined = Some(buf);
                    }
                }
            }
        }
    }
    Buffered::Full(match (joined, first) {
        (Some(buf), _) => buf.freeze(),
        (None, Some(one)) => one,
        (None, None) => Bytes::new(),
    })
}

/// Audit PR-265: the body of a streaming route with the idle limit [`BODY_IDLE_TIMEOUT`]: when the
/// client sends nothing for `idle`, the handler's read ends with an error (it then cleans up its
/// spool directory and answers; the connection is closed). An empty body is passed on unchanged
/// so handlers still recognise it by its size hint.
///
/// DoS audit 3: a streamed body must also keep the average rate of [`body_min_rate`] measured
/// from the handler's first read (so waiting for an upload slot before reading does not count):
/// after [`BODY_MIN_DEADLINE`], `received / rate` seconds are allowed; a slower client gets the
/// same read error. Uploads of any size pass as long as they average at least that rate.
pub fn idle_timeout_body(body: Body, idle: std::time::Duration) -> Body {
    rate_limited_body(body, Pace { idle, ..Pace::current() })
}

/// [`idle_timeout_body`] with explicit limits.
fn rate_limited_body(body: Body, pace: Pace) -> Body {
    if body.size_hint().exact() == Some(0) {
        return body;
    }
    struct State {
        body: Body,
        started: Option<tokio::time::Instant>,
        received: u64,
    }
    let init = State { body, started: None, received: 0 };
    let stream = futures::stream::unfold(Some(init), move |state| async move {
        let mut st = state?;
        let started = *st.started.get_or_insert_with(tokio::time::Instant::now);
        loop {
            let wait = pace.next_wait(st.received, started.elapsed());
            match tokio::time::timeout(wait, st.body.frame()).await {
                Err(_) => {
                    tracing::debug!(
                        received = st.received,
                        "streamed request body stalled or too slow: idle timeout or total deadline reached"
                    );
                    let e = std::io::Error::new(std::io::ErrorKind::TimedOut, "request body stalled or too slow");
                    return Some((Err(e), None));
                }
                Ok(None) => return None,
                Ok(Some(Err(e))) => return Some((Err(std::io::Error::other(e)), None)),
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        st.received += data.len() as u64;
                        return Some((Ok(data), Some(st)));
                    }
                }
            }
        }
    });
    Body::from_stream(stream)
}

/// Upper bound for reading and discarding the rest of an oversized body (bytes / time).
const DRAIN_MAX_BYTES: u64 = 64 * 1024 * 1024;
const DRAIN_MAX_TIME: std::time::Duration = std::time::Duration::from_secs(10);

/// Reads and discards the rest of an oversized body (bounded), so the 400 answer reaches the
/// client: closing a socket with unread data makes the OS (notably Windows) send RST, and the
/// client then sees a connection reset instead of the response. Bodies larger than the bound
/// are cut off (the connection closes as before).
pub(crate) async fn drain(mut body: Body) {
    if body.size_hint().lower() > DRAIN_MAX_BYTES {
        return;
    }
    let _ = tokio::time::timeout(DRAIN_MAX_TIME, async {
        let mut seen = 0u64;
        while let Some(Ok(frame)) = body.frame().await {
            if let Ok(data) = frame.into_data() {
                seen += data.len() as u64;
                if seen > DRAIN_MAX_BYTES {
                    break;
                }
            }
        }
    })
    .await;
}

/// The answer for a body the route cannot parse: DRF's 415 below `/api/`, else the 404 of a path
/// without a route.
fn not_supported(parts: &Parts, why: &str, allow: Option<&str>) -> Response {
    let path = parts.uri.path();
    if path == "/api" || path.starts_with("/api/") {
        tracing::debug!(method = %parts.method, path = %crate::frontline::log_path(path), why, "body type not supported by PaperRust: 415");
        let ct = parts.headers.get(header::CONTENT_TYPE).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
        let mut resp = pl_core::ApiError::unsupported_media_type(&ct).into_response();
        if let Some(a) = allow {
            pl_core::route::apply_drf_view_headers(resp.headers_mut(), a);
        }
        return resp;
    }
    tracing::debug!(method = %parts.method, path = %crate::frontline::log_path(path), why, "not supported by PaperRust: 404");
    crate::frontend::not_found(path)
}

pub async fn gate(State(g): State<Gate>, req: Request, next: Next) -> Response {
    if req.extensions().get::<crate::frontend::urlconf::RejectFormat>().is_some() {
        let mut resp = pl_core::ApiError::not_found().into_response();
        if let Some(a) = g.allow.as_deref() {
            pl_core::route::apply_drf_view_headers(resp.headers_mut(), a);
        }
        return resp;
    }
    if let Some(reason) = unsupported_body(req.method(), req.headers(), &g.flags) {
        let (parts, _) = req.into_parts();
        return not_supported(&parts, reason, g.allow.as_deref());
    }
    if g.streaming {
        let resp = next.run(req.map(|b| idle_timeout_body(b, BODY_IDLE_TIMEOUT))).await;
        if is_delegation(&resp) {
            // A streaming handler must not answer "not supported" (it may have consumed the body).
            tracing::error!("streaming route answered \"not supported\"");
            return pl_core::ApiError::internal("delegation from a streaming route").into_response();
        }
        return resp;
    }
    let (parts, body) = req.into_parts();
    let t0 = std::time::Instant::now();
    let buffered = buffer(body, g.limit).await;
    if let Some(t) = parts.extensions.get::<crate::frontline::AccessTrace>() {
        t.set_gate(t0.elapsed());
    }
    match buffered {
        Buffered::Full(bytes) => {
            let path = parts.uri.path().to_owned();
            let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
            if is_delegation(&resp) {
                tracing::debug!(path = %crate::frontline::log_path(&path), "handler answered \"not supported\": 404");
                return crate::frontend::not_found(&path);
            }
            resp
        }
        Buffered::TooLarge(rest) => {
            // docs/STANDALONE-GAPS.md §5: `RequestDataTooBig` → Django's 400 page (JSON/form
            // bodies count against DATA_UPLOAD_MAX_MEMORY_SIZE).
            tracing::debug!(path = %crate::frontline::log_path(parts.uri.path()), "body over the limit: 400");
            drain(rest).await;
            pl_core::ApiError::django_bad_request().into_response()
        }
        Buffered::Failed => pl_core::ApiError::django_bad_request().into_response(),
        Buffered::TimedOut => {
            let mut resp = axum::http::StatusCode::REQUEST_TIMEOUT.into_response();
            resp.headers_mut().insert(header::CONNECTION, axum::http::HeaderValue::from_static("close"));
            resp
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn content_types() {
        let f = RouteFlags::default();
        let mut h = HeaderMap::new();
        assert_eq!(unsupported_body(&Method::POST, &h, &f), None);
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert_eq!(unsupported_body(&Method::POST, &h, &f), None);
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("Multipart/Form-Data; boundary=x"));
        assert!(unsupported_body(&Method::PATCH, &h, &f).is_some());
        assert_eq!(unsupported_body(&Method::GET, &h, &f), None);
        let f = RouteFlags { accepts_multipart: true, ..RouteFlags::default() };
        assert_eq!(unsupported_body(&Method::PATCH, &h, &f), None);
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-www-form-urlencoded"));
        assert!(unsupported_body(&Method::PUT, &h, &f).is_some());
    }

    #[tokio::test]
    async fn buffering_limit() {
        match buffer(Body::from("abc"), 3).await {
            Buffered::Full(b) => assert_eq!(&b[..], b"abc"),
            _ => panic!("expected full"),
        }
        let chunks = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from("ab")), Ok(Bytes::from("cd"))]);
        assert!(matches!(buffer(Body::from_stream(chunks), 3).await, Buffered::TooLarge(_)));
    }

    /// PR-353: many small fragments end up in one buffer with the same content as one large frame.
    #[tokio::test]
    async fn fragments_are_joined_into_one_buffer() {
        let want: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let parts: Vec<Result<Bytes, std::io::Error>> = want.chunks(7).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        match buffer(Body::from_stream(futures::stream::iter(parts)), 10_000).await {
            Buffered::Full(b) => assert_eq!(&b[..], &want[..]),
            _ => panic!("expected full"),
        }
        // empty frames neither count nor allocate
        let parts = vec![Ok::<_, std::io::Error>(Bytes::new()), Ok(Bytes::from("x")), Ok(Bytes::new())];
        match buffer(Body::from_stream(futures::stream::iter(parts)), 1).await {
            Buffered::Full(b) => assert_eq!(&b[..], b"x"),
            _ => panic!("expected full"),
        }
    }

    /// PR-265: a body that stops arriving ends after the idle timeout, buffered and streamed.
    #[tokio::test]
    async fn stalled_body_times_out() {
        use futures::StreamExt as _;
        let idle = std::time::Duration::from_millis(50);
        let stalled = || futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from("ab"))]).chain(futures::stream::pending());
        let pace = Pace { idle, min_total: BODY_MIN_DEADLINE, rate: DEFAULT_BODY_MIN_RATE };
        assert!(matches!(buffer_with(Body::from_stream(stalled()), 100, pace).await, Buffered::TimedOut));
        let mut body = idle_timeout_body(Body::from_stream(stalled()), idle);
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(&first[..], b"ab");
        let err = body.frame().await.unwrap().unwrap_err();
        assert!(format!("{err:?}").contains("stalled"), "{err:?}");
        // complete bodies pass unchanged, empty ones keep their size hint
        let mut ok = idle_timeout_body(Body::from("abc"), idle);
        assert_eq!(&ok.frame().await.unwrap().unwrap().into_data().unwrap()[..], b"abc");
        assert!(ok.frame().await.is_none());
        assert_eq!(idle_timeout_body(Body::empty(), idle).size_hint().exact(), Some(0));
    }

    /// DoS audit 3 (written 2026-12-11, not yet run): total deadline formula and setting.
    #[test]
    fn body_deadline_formula() {
        use std::time::Duration;
        assert_eq!(body_deadline(0, DEFAULT_BODY_MIN_RATE), Some(BODY_MIN_DEADLINE));
        assert_eq!(body_deadline(512 * 1024, DEFAULT_BODY_MIN_RATE), Some(BODY_MIN_DEADLINE), "32 s < 60 s minimum");
        let max_buffered = BODY_BUFFER_LIMIT as u64;
        assert_eq!(body_deadline(max_buffered, DEFAULT_BODY_MIN_RATE), Some(Duration::from_secs(max_buffered / DEFAULT_BODY_MIN_RATE)));
        assert_eq!(body_deadline(1 << 30, 0), None, "0 = no total deadline");
        let pace = Pace { idle: Duration::from_secs(60), min_total: BODY_MIN_DEADLINE, rate: DEFAULT_BODY_MIN_RATE };
        assert_eq!(pace.next_wait(0, Duration::from_secs(50)), Duration::from_secs(10));
        assert_eq!(pace.next_wait(0, Duration::from_secs(70)), Duration::ZERO);
        // 6.25 MiB at 16 KiB/s = 400 s in total: after 150 s the idle limit (60 s) is shorter, after 350 s
        // only the 50 s left of the total deadline remain
        assert_eq!(pace.next_wait(32 * 1024 * 200, Duration::from_secs(150)), Duration::from_secs(60), "idle limit first");
        assert_eq!(pace.next_wait(32 * 1024 * 200, Duration::from_secs(350)), Duration::from_secs(50), "400 s for 6.25 MiB");
        assert_eq!(Pace { rate: 0, ..pace }.next_wait(0, Duration::from_secs(7000)), Duration::from_secs(60));
        assert_eq!(body_min_rate(|_| None), DEFAULT_BODY_MIN_RATE);
        assert_eq!(body_min_rate(|_| Some("0".into())), 0);
        assert_eq!(body_min_rate(|_| Some("4096".into())), 4096);
        assert_eq!(body_min_rate(|_| Some("slow".into())), DEFAULT_BODY_MIN_RATE);
    }

    /// DoS audit 3: a body that trickles (always within the idle limit) still ends at the total
    /// deadline, buffered (408) and streamed (read error). Scaled-down limits, real time.
    #[tokio::test]
    async fn trickling_body_hits_the_total_deadline() {
        use futures::StreamExt as _;
        use std::time::Duration;
        // idle 300 ms, total at least 700 ms, 1000 B/s: one byte every 150 ms never pauses long
        // enough for the idle limit, but the total deadline ends it
        let pace = Pace { idle: Duration::from_millis(300), min_total: Duration::from_millis(700), rate: 1000 };
        let trickle = || {
            futures::stream::unfold((), |()| async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from_static(b"x")), ()))
            })
            .boxed()
        };
        let t0 = std::time::Instant::now();
        assert!(matches!(buffer_with(Body::from_stream(trickle()), 1000, pace).await, Buffered::TimedOut));
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(650) && took < Duration::from_secs(3), "ended at the total deadline: {took:?}");
        let t0 = std::time::Instant::now();
        let mut body = rate_limited_body(Body::from_stream(trickle()), pace);
        let mut got = 0;
        let err = loop {
            match body.frame().await {
                Some(Ok(_)) => got += 1,
                Some(Err(e)) => break e,
                None => panic!("stream ended without error"),
            }
        };
        assert!(got >= 1 && format!("{err:?}").contains("too slow"), "{got} {err:?}");
        assert!(t0.elapsed() < Duration::from_secs(3));
        // without a minimum rate only the idle limit applies: the trickle keeps going
        let mut body = rate_limited_body(Body::from_stream(trickle()), Pace { rate: 0, ..pace });
        for _ in 0..8 {
            assert!(body.frame().await.unwrap().is_ok());
        }
    }
}
