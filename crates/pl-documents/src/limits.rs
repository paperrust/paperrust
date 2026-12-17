//! Concurrency limits for expensive document reads (DoS audit 2026-12, PaperRust extension).
//!
//! * Blocking work of `/metadata/` and `/suggestions/` (file parsing, language detection, date
//!   parser, classifier loading) runs under one gate per kind with one slot per CPU thread;
//!   further requests wait up to [`BLOCKING_WAIT`], then 503 with `Retry-After`.
//! * `GET /api/documents/` with `page_size` above [`LARGE_PAGE`] (upstream allows up to 100 000,
//!   each row may carry the full `content`): at most [`LARGE_PAGE_SLOTS`] such responses are built
//!   at the same time, further ones wait up to [`LARGE_PAGE_WAIT`]. Pages up to [`LARGE_PAGE`]
//!   take no slot.
//! * At most [`LIST_PER_USER`] document list requests of one user run at the same time (they
//!   wait up to [`LIST_PER_USER_WAIT`]), so one account cannot occupy the whole database pool.
//!
//! The API itself is unchanged (same page sizes, same responses); only an overloaded server makes
//! requests wait or answers 503.

use std::time::Duration;

use pl_core::overload::{Gate, KeyedGate, cores};
use pl_core::{ApiError, ApiResult};

/// Longest wait for a metadata/suggestions slot.
pub const BLOCKING_WAIT: Duration = Duration::from_secs(10);
/// Metadata extraction running at the same time.
pub static METADATA: Gate = Gate::new(cores, BLOCKING_WAIT);
/// Suggestion computations (date parser, classifier loading) running at the same time.
pub static SUGGESTIONS: Gate = Gate::new(cores, BLOCKING_WAIT);

/// Page sizes above this take a [`LARGE_PAGES`] slot.
pub const LARGE_PAGE: u64 = 1000;
/// Large pages built at the same time.
pub const LARGE_PAGE_SLOTS: usize = 2;
/// Longest wait for a large-page slot.
pub const LARGE_PAGE_WAIT: Duration = Duration::from_secs(30);

fn large_page_slots() -> usize {
    LARGE_PAGE_SLOTS
}

/// Slots for large document list pages.
pub static LARGE_PAGES: Gate = Gate::new(large_page_slots, LARGE_PAGE_WAIT);

/// Document list requests of one user running at the same time. Above the few parallel lists
/// of the web UI (dashboard widgets wait briefly at most), below the default pool size (10).
pub const LIST_PER_USER: usize = 6;
/// Longest wait for a per-user list slot.
pub const LIST_PER_USER_WAIT: Duration = Duration::from_secs(30);

/// Per-user slots for document list requests.
pub static LIST_PER_USER_GATE: KeyedGate = KeyedGate::new(LIST_PER_USER, LIST_PER_USER_WAIT);

/// Does a page of this size need a [`LARGE_PAGES`] slot?
pub fn is_large_page(page_size: u64) -> bool {
    page_size > LARGE_PAGE
}

/// Run blocking work under a slot of `gate` (the slot moves into the task, so a cancelled request
/// keeps it until the work ends). `what` names the task in the 500 log text.
pub async fn spawn_gated<T: Send + 'static>(
    gate: &'static Gate,
    what: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    let slot = gate.enter().await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        f()
    })
    .await
    .map_err(|e| ApiError::internal(format!("{what} task: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages up to 1000 rows never take a large-page slot; the limits are what the contract says.
    #[test]
    fn large_page_threshold() {
        assert!(!is_large_page(25));
        assert!(!is_large_page(1000));
        assert!(is_large_page(1001));
        assert!(is_large_page(pl_core::pagination::MAX_PAGE_SIZE));
        assert_eq!(LARGE_PAGES.capacity(), 2);
        assert!(METADATA.capacity() >= 1 && SUGGESTIONS.capacity() >= 1);
    }

    /// Blocking work runs and returns its value under a slot; the slot is free afterwards.
    #[tokio::test]
    async fn spawn_gated_returns_and_frees() {
        let before = METADATA.available();
        let v = spawn_gated(&METADATA, "test", || 41 + 1).await.ok();
        assert_eq!(v, Some(42));
        assert_eq!(METADATA.available(), before);
    }
}
