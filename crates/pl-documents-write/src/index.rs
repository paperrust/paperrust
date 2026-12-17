// upstream: src/documents/views.py@v3.4.2 (update/destroy/notes/TrashView: get_backend().add_or_update /
//           remove / batch_update), src/documents/search/_backend.py@v3.4.2 (SearchIndexLockError →
//           index_document / remove_document_from_index with countdown=60), src/documents/tasks.py@v3.4.2
//
//! Keep the search index up to date. `PAPERRUST_INDEX_WRITER`:
//!
//! * `queue` (default; old name `celery`): task `documents.tasks.index_document(document_id)`
//!   or `remove_document_from_index(doc_id)` into the PaperRust queue (not monitored →
//!   no PaperlessTask row, like upstream).
//! * `rust`: synchronously via pl-indexer (like upstream in the request); if the lock is taken
//!   (`WriteOutcome::Deferred`), the task is enqueued with `countdown=60` via pl-queue.
//! * `off`: nothing.

use serde_json::{Map, Value};

use pl_core::AppState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Via the queue (default).
    Queue,
    Rust,
    Off,
}

pub fn mode(state: &AppState) -> Mode {
    match state.config().env.get("PAPERRUST_INDEX_WRITER").unwrap_or("queue").to_ascii_lowercase().as_str() {
        "rust" | "inline" | "native" => Mode::Rust,
        "off" | "none" => Mode::Off,
        _ => Mode::Queue,
    }
}

/// The queue attached by pl-server; otherwise (tools) a PgQueue on the pool.
fn queue(state: &AppState) -> Option<std::sync::Arc<dyn pl_queue::TaskQueue>> {
    match state.service::<std::sync::Arc<dyn pl_queue::TaskQueue>>() {
        Some(q) => Some(q),
        None => match pl_queue::QueueConfig::from_env(&state.config().env) {
            Ok(cfg) => Some(pl_queue::from_config(&cfg, state)),
            Err(e) => {
                tracing::error!("queue config: {e}");
                None
            }
        },
    }
}

/// Task options of an index task for document `arg` (positional argument, like upstream).
fn index_opts(arg: i64, countdown: Option<f64>) -> pl_queue::EnqueueOptions {
    pl_queue::EnqueueOptions { args: vec![Value::from(arg)], countdown, ..Default::default() }
}

async fn enqueue(state: &AppState, task: &str, arg: i64, countdown: Option<f64>) {
    let Some(q) = queue(state) else { return };
    if let Err(e) = q.enqueue(task, Map::new(), index_opts(arg, countdown)).await {
        tracing::error!("enqueue {task}: {e:?}");
    }
}

/// Enqueue, unless the same task is already waiting.
///
/// Load suite (s2, 30 users): every change enqueued its own `index_document` task, even if one
/// was already waiting for the same document; the queue grew faster than the worker processed
/// it. A waiting task only reads the state from the DB at execution - the caller has already
/// committed its change by then, so the waiting task covers it. A task that is already running
/// does not count as waiting (it may have read the state already), so a change during a running
/// indexing still gets its own task.
///
/// Audit PR-205: check and insert are one step in the queue
/// (`TaskQueue::enqueue_unless_waiting`: advisory lock per task and arguments, in one
/// transaction), so concurrent writers - also of several server processes - leave one waiting
/// task. A queue backend without that step enqueues as upstream.
async fn enqueue_once(state: &AppState, task: &str, id: i64) {
    let Some(q) = queue(state) else { return };
    match q.enqueue_unless_waiting(task, Map::new(), index_opts(id, None)).await {
        Ok(Some(_)) => {}
        Ok(None) => tracing::debug!(target: "paperless.search", "{task}({id}) already queued, not queued again"),
        Err(e) => tracing::error!("enqueue {task}: {e:?}"),
    }
}

/// `get_backend().add_or_update(document)` for the documents `ids`.
pub async fn add_or_update(state: &AppState, ids: &[i64]) {
    match mode(state) {
        Mode::Off => {}
        Mode::Queue => {
            for id in ids {
                enqueue_once(state, "documents.tasks.index_document", *id).await;
            }
        }
        Mode::Rust => {
            let ix = pl_indexer::Indexer::new(pl_indexer::IndexerConfig::from_env());
            for id in ids {
                match ix.add_or_update(state.db(), *id).await {
                    Ok(pl_indexer::WriteOutcome::Deferred) => {
                        enqueue(state, "documents.tasks.index_document", *id, Some(60.0)).await;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(target: "paperless.search", "index add_or_update {id}: {e}"),
                }
            }
        }
    }
}

/// `get_backend().remove(pk)`.
pub async fn remove(state: &AppState, ids: &[i64]) {
    match mode(state) {
        Mode::Off => {}
        Mode::Queue => {
            for id in ids {
                enqueue(state, "documents.tasks.remove_document_from_index", *id, None).await;
            }
        }
        Mode::Rust => {
            let ix = pl_indexer::Indexer::new(pl_indexer::IndexerConfig::from_env());
            for id in ids {
                match ix.remove(*id).await {
                    Ok(pl_indexer::WriteOutcome::Deferred) => {
                        enqueue(state, "documents.tasks.remove_document_from_index", *id, Some(60.0)).await;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(target: "paperless.search", "index remove {id}: {e}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit PR-205: the twin check of the queue compares task name, `args` and `kwargs`; the
    /// index tasks must therefore always be built the same way (one positional id, no kwargs,
    /// no countdown/expiry - a task with a future `eta` is not found as "waiting").
    #[test]
    fn index_task_options_are_canonical() {
        let o = index_opts(4711, None);
        assert_eq!(o.args, vec![Value::from(4711)]);
        assert!(o.countdown.is_none() && o.eta.is_none() && o.expires.is_none() && o.queue.is_none());
        assert_eq!(index_opts(4711, Some(60.0)).countdown, Some(60.0));
    }
}
