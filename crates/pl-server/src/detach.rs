//! Writing requests run to completion even if the client aborts (FINDINGS B10).
//!
//! hyper/axum drop a handler's future as soon as the client closes the connection
//! (timeout, leaving the page, proxy timeout). A writing handler consists of several,
//! individually committed steps (e.g. PATCH: save → workflows "document updated" →
//! WebSocket → search index; bulk change: commit → enqueue follow-up; upload; notes). If the
//! future was dropped after saving, workflow, search index and notification were missing permanently.
//! Django always finishes a request.
//!
//! Therefore the handler body of every request with an unsafe method (everything except GET, HEAD,
//! OPTIONS, TRACE) runs as its own Tokio task; the request only waits for its result. If the
//! client closes, only the waiting is aborted – the task keeps working until the response (which
//! nobody reads anymore). This applies systematically to all writing routes (Rust handlers and own
//! middleware below), without touching each handler individually. Reading requests may still be
//! aborted (saves work, no side effects).
//!
//! Side effect: a panic in the handler becomes `500 Server Error` instead of a connection abort.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Middleware: run unsafe methods detached (see module docs).
pub async fn middleware(req: Request, next: Next) -> Response {
    if !detached(req.method()) {
        return next.run(req).await;
    }
    let method = req.method().clone();
    let path = crate::frontline::log_path(req.uri().path());
    // Audit PR-266: counted until the handler returns, also after the client has gone.
    let running = Running::start();
    // DoS audit 5: the request's in-flight permit (`PAPERRUST_MAX_REQUESTS_IN_FLIGHT`) moves with
    // the detached handler, so handlers of clients that have gone still count against the bound
    // and cannot pile up without limit.
    let permit = req.extensions().get::<crate::serve::InFlight>().cloned();
    let work = async move {
        let resp = next.run(req).await;
        drop(running);
        drop(permit);
        resp
    };
    match tokio::spawn(work).await {
        Ok(resp) => resp,
        Err(e) => {
            let what = if e.is_panic() { "panicked" } else { "was cancelled" };
            pl_core::ApiError::internal(format!("request handler {what}: {method} {path}")).into_response()
        }
    }
}

/// Methods whose handlers must not be aborted in the middle of their work.
pub fn detached(method: &axum::http::Method) -> bool {
    !method.is_safe()
}

/// Writing handlers currently running in this process (audit PR-266).
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static IDLE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// One running writing handler; counted from start until it is dropped (handler returned,
/// panicked or its task was cancelled).
struct Running;

impl Running {
    fn start() -> Self {
        ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            IDLE.notify_waiters();
        }
    }
}

/// Number of writing handlers still running.
pub fn active() -> usize {
    ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
}

/// How long a regular shutdown waits for writing handlers that are still running (also those
/// whose client has already disconnected) before the process ends anyway.
pub const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// Audit PR-266: wait until no writing handler runs any more, at most `grace`. Returns the number
/// still running at the end (0 = all finished). Called on shutdown after the listener stopped
/// accepting, so no new handlers start.
pub async fn wait_idle(grace: std::time::Duration) -> usize {
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        let notified = IDLE.notified();
        tokio::pin!(notified);
        // Register before the check, so a handler finishing in between is not missed.
        notified.as_mut().enable();
        if active() == 0 {
            return 0;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return active();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Method;
    use axum::routing::{get, post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tower::ServiceExt;

    #[test]
    fn methods() {
        for m in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(detached(&m), "{m}");
        }
        for m in [Method::GET, Method::HEAD, Method::OPTIONS, Method::TRACE] {
            assert!(!detached(&m), "{m}");
        }
    }

    async fn boom() -> &'static str {
        panic!("boom")
    }

    fn app(done: Arc<AtomicBool>) -> Router {
        let d1 = done.clone();
        let d2 = done;
        Router::new()
            .route(
                "/w",
                post(move || {
                    let d = d1.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        d.store(true, Ordering::SeqCst);
                        "ok"
                    }
                }),
            )
            .route(
                "/r",
                get(move || {
                    let d = d2.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        d.store(true, Ordering::SeqCst);
                        "ok"
                    }
                }),
            )
            .route("/p", post(boom))
            .layer(axum::middleware::from_fn(middleware))
    }

    /// Client aborts after 20 ms (future dropped): the writing handler still runs to
    /// completion, the reading one does not.
    #[tokio::test]
    async fn write_survives_client_abort_read_does_not() {
        let done = Arc::new(AtomicBool::new(false));
        let req = Request::builder().method(Method::POST).uri("/w").body(Body::empty()).unwrap();
        let r = tokio::time::timeout(Duration::from_millis(20), app(done.clone()).oneshot(req)).await;
        assert!(r.is_err(), "client gave up");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(done.load(Ordering::SeqCst), "POST handler finished after the client left");

        let done = Arc::new(AtomicBool::new(false));
        let req = Request::builder().method(Method::GET).uri("/r").body(Body::empty()).unwrap();
        let r = tokio::time::timeout(Duration::from_millis(20), app(done.clone()).oneshot(req)).await;
        assert!(r.is_err());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!done.load(Ordering::SeqCst), "GET handler was cancelled");
    }

    /// PR-266: shutdown waits for a writing handler whose client has gone, up to the grace period.
    #[tokio::test]
    async fn shutdown_waits_for_detached_writes() {
        let done = Arc::new(AtomicBool::new(false));
        let req = Request::builder().method(Method::POST).uri("/w").body(Body::empty()).unwrap();
        let r = tokio::time::timeout(Duration::from_millis(20), app(done.clone()).oneshot(req)).await;
        assert!(r.is_err(), "client gave up");
        assert!(active() >= 1, "the handler is still counted");
        // too short: reports what is still running; long enough: waits for the handler
        assert!(wait_idle(Duration::from_millis(1)).await >= 1);
        let started = std::time::Instant::now();
        while !done.load(Ordering::SeqCst) {
            assert!(started.elapsed() < Duration::from_secs(5), "handler did not finish");
            let _ = wait_idle(Duration::from_millis(100)).await;
        }
        assert!(done.load(Ordering::SeqCst), "the detached handler finished before the wait ended");
    }

    /// DoS audit 5 (written 2026-12-11, not yet run): the in-flight permit of a writing request
    /// stays taken until the detached handler finished, also after the client has gone.
    #[tokio::test]
    async fn detached_handler_keeps_its_in_flight_permit() {
        use crate::serve::{Admission, InFlight, RequestLimiter};
        let limiter: &'static RequestLimiter = Box::leak(Box::new(RequestLimiter::new(1)));
        let Admission::Admitted(p) = limiter.try_begin() else { panic!("first request admitted") };
        let done = Arc::new(AtomicBool::new(false));
        let mut req = Request::builder().method(Method::POST).uri("/w").body(Body::empty()).unwrap();
        req.extensions_mut().insert(InFlight(Arc::new(p)));
        let r = tokio::time::timeout(Duration::from_millis(20), app(done.clone()).oneshot(req)).await;
        assert!(r.is_err(), "client gave up");
        assert_eq!(limiter.active(), 1, "permit still held by the detached handler");
        assert!(matches!(limiter.try_begin(), Admission::Refused));
        let started = std::time::Instant::now();
        while limiter.active() > 0 {
            assert!(started.elapsed() < Duration::from_secs(5), "permit not given back");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(done.load(Ordering::SeqCst), "handler finished before the permit was given back");
    }

    #[tokio::test]
    async fn panic_becomes_500() {
        let req = Request::builder().method(Method::POST).uri("/p").body(Body::empty()).unwrap();
        let resp = app(Arc::new(AtomicBool::new(false))).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }
}
