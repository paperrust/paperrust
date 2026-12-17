//! Hand-over to the normal ingestion pipeline (`documents.tasks.consume_file` via
//! `pl_queue::TaskQueue`), exactly like `POST /api/documents/post_document/` (pl-server/upload.rs):
//! file into its own directory under `SCRATCH_DIR`, `ConsumableDocument` + overrides with
//! `owner_id`, then `enqueue_consume`. Workflows, permissions, owner: as with uploading.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use pl_consumer::{ConsumableDocument, DocumentMetadataOverrides, DocumentSource};
use rand::Rng as _;

/// A file for the pipeline.
#[derive(Debug, Clone)]
pub struct IntakeDoc {
    /// File in the spool directory (from [`spool`]).
    pub path: PathBuf,
    /// Original file name (for `overrides.filename`).
    pub filename: String,
    pub title: Option<String>,
    pub owner_id: i64,
    pub source: DocumentSource,
    /// Fixed task id. Handing over the same id again changes nothing in the queue, so a
    /// hand-over whose answer was lost can be repeated without a second import (PR-414,
    /// PR-116). `None` = a new id per call.
    pub task_id: Option<uuid::Uuid>,
}

/// Target of the hand-over (replaceable for tests).
pub trait Intake: Send + Sync {
    /// → task ID (`PaperlessTask.task_id`).
    fn submit(&self, doc: IntakeDoc) -> BoxFuture<'_, Result<String, String>>;

    /// Does the pipeline know the task with this id? `None` = cannot tell (no answer either).
    /// Used after a failed [`Intake::submit`] to tell "not queued" from "queued, answer lost".
    fn is_queued(&self, _task_id: uuid::Uuid) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async { None })
    }
}

/// Outcome of [`hand_over`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handover {
    /// The pipeline has the task (task id). The file now belongs to the consumer.
    Queued(String),
    /// Certainly not queued (last error). The caller may remove the file.
    NotQueued(String),
    /// Unknown whether the task was queued (last error): the file must stay, a later hand-over
    /// with the same task id is harmless.
    Unknown(String),
}

/// Hand `doc` to the pipeline with a fixed task id, up to `attempts` times (`delay` before the
/// second attempt, doubled each time). After a failed attempt the queue is asked whether the
/// task arrived anyway (lost answer after the commit); a repeated attempt uses the same task id,
/// so it can never create a second import.
pub async fn hand_over(intake: &dyn Intake, mut doc: IntakeDoc, attempts: u32, delay: std::time::Duration) -> Handover {
    let task_id = *doc.task_id.get_or_insert_with(uuid::Uuid::new_v4);
    let mut wait = delay;
    let mut last = String::new();
    for attempt in 1..=attempts.max(1) {
        match intake.submit(doc.clone()).await {
            Ok(id) => return Handover::Queued(id),
            Err(e) => last = e,
        }
        if intake.is_queued(task_id).await == Some(true) {
            return Handover::Queued(task_id.to_string());
        }
        if attempt < attempts {
            tokio::time::sleep(wait).await;
            wait = wait.saturating_mul(2);
        }
    }
    match intake.is_queued(task_id).await {
        Some(true) => Handover::Queued(task_id.to_string()),
        Some(false) => Handover::NotQueued(last),
        None => Handover::Unknown(last),
    }
}

/// Production: via the server's queue.
pub struct QueueIntake(pub Arc<dyn pl_queue::TaskQueue>);

impl Intake for QueueIntake {
    fn submit(&self, doc: IntakeDoc) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = ConsumableDocument::new(doc.source, &doc.path).map_err(|e| e.to_string())?;
            let overrides = DocumentMetadataOverrides {
                filename: Some(doc.filename),
                title: doc.title,
                owner_id: Some(doc.owner_id),
                ..Default::default()
            };
            let id = pl_consumer::task::enqueue_consume_with_id(self.0.as_ref(), &input, &overrides, doc.task_id).await?;
            Ok(id.to_string())
        })
    }

    fn is_queued(&self, task_id: uuid::Uuid) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async move { self.0.status(task_id).await.ok().map(|t| t.is_some()) })
    }
}

/// Intake from the `AppState` (queue as a service, set by pl-server).
pub fn from_state(state: &pl_core::AppState) -> Option<Arc<dyn Intake>> {
    let q = state.service::<Arc<dyn pl_queue::TaskQueue>>()?;
    Some(Arc::new(QueueIntake(q)))
}

/// Safe file name (Django `sanitize_file_name` + pathvalidate), default `fallback`.
pub fn safe_name(raw: &str, fallback: &str) -> String {
    let base = pl_core::safepath::sanitize_file_name(raw).unwrap_or_default();
    let s = pl_templating::sanitize_filename(&base, "");
    let s: String = s.chars().take(200).collect();
    if s.trim().is_empty() || s.starts_with('.') { fallback.to_string() } else { s }
}

/// New private directory `SCRATCH_DIR/tmpXXXXXXXX/` with the file `name` → path.
/// The directory remains (the consumer cleans up after ingestion, as with upload).
pub fn spool(scratch: &Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    let dir = spool_dir(scratch)?;
    let p = dir.join(name);
    if let Err(e) = std::fs::write(&p, data) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(p)
}

/// Only the directory (for files written directly there).
pub fn spool_dir(scratch: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(scratch)?;
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    let mut rng = rand::thread_rng();
    for _ in 0..100 {
        let name: String = (0..8).map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char).collect();
        let p = scratch.join(format!("tmp{name}"));
        let r = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                std::fs::DirBuilder::new().mode(0o700).create(&p)
            }
            #[cfg(not(unix))]
            {
                std::fs::DirBuilder::new().create(&p)
            }
        };
        match r {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no usable temporary directory name"))
}

/// Remove the file together with the spool directory (after a failed hand-over).
pub fn discard(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Queue that only records jobs (checks the real kwargs of `enqueue_consume`).
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use pl_queue::{EnqueueOptions, QueueError, TaskInfo};
    use serde_json::{Map, Value};
    use uuid::Uuid;

    /// (task, kwargs, trigger_source)
    pub type Call = (String, Map<String, Value>, Option<String>);

    #[derive(Default)]
    pub struct RecordingQueue {
        pub calls: Mutex<Vec<Call>>,
        /// `EnqueueOptions::task_id` of every call
        pub ids: Mutex<Vec<Option<Uuid>>>,
    }

    impl pl_queue::TaskQueue for RecordingQueue {
        fn enqueue<'a>(
            &'a self,
            task_name: &'a str,
            kwargs: Map<String, Value>,
            opts: EnqueueOptions,
        ) -> BoxFuture<'a, Result<Uuid, QueueError>> {
            Box::pin(async move {
                if let Ok(mut c) = self.calls.lock() {
                    c.push((task_name.to_string(), kwargs, opts.trigger_source.clone()));
                }
                if let Ok(mut i) = self.ids.lock() {
                    i.push(opts.task_id);
                }
                Ok(opts.task_id.unwrap_or_else(Uuid::new_v4))
            })
        }
        fn status(&self, _task_id: Uuid) -> BoxFuture<'_, Result<Option<TaskInfo>, QueueError>> {
            Box::pin(async { Ok(None) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_name("../../etc/passwd", "x.pdf"), "passwd");
        assert_eq!(safe_name("C:\\Scans\\Rechnung 01.pdf", "x.pdf"), "Rechnung 01.pdf");
        assert_eq!(safe_name("", "x.pdf"), "x.pdf");
        assert_eq!(safe_name("..", "x.pdf"), "x.pdf");
        assert_eq!(safe_name(".hidden", "x.pdf"), "x.pdf");
    }

    #[tokio::test]
    async fn queue_intake_sets_owner_and_source() {
        let t = tempfile::tempdir().unwrap();
        let p = spool(t.path(), "scan.pdf", b"%PDF-1.4\n%%EOF\n").unwrap();
        assert!(p.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("tmp"));
        let q = Arc::new(testing::RecordingQueue::default());
        let intake = QueueIntake(q.clone());
        let id = intake
            .submit(IntakeDoc {
                path: p,
                filename: "scan.pdf".into(),
                title: Some("Brief".into()),
                owner_id: 7,
                source: DocumentSource::WebUI,
                task_id: None,
            })
            .await
            .unwrap();
        assert!(!id.is_empty());
        let calls = q.calls.lock().unwrap();
        let (name, kw, trig) = &calls[0];
        assert_eq!(name, "documents.tasks.consume_file");
        assert_eq!(trig.as_deref(), Some("web_ui"));
        assert_eq!(kw["overrides"]["owner_id"], 7);
        assert_eq!(kw["overrides"]["title"], "Brief");
        assert_eq!(kw["input_doc"]["mime_type"], "application/pdf");
    }

    /// Intake that fails the first `fail` submits; `arrived` = the task was queued although the
    /// submit reported an error (answer lost after the commit); `known` = what the queue answers.
    struct Flaky {
        fail: std::sync::atomic::AtomicU32,
        arrived: bool,
        knows: bool,
        ids: std::sync::Mutex<Vec<uuid::Uuid>>,
    }

    impl Flaky {
        fn new(fail: u32, arrived: bool, knows: bool) -> Self {
            Flaky { fail: fail.into(), arrived, knows, ids: Default::default() }
        }
    }

    impl Intake for Flaky {
        fn submit(&self, doc: IntakeDoc) -> BoxFuture<'_, Result<String, String>> {
            use std::sync::atomic::Ordering;
            Box::pin(async move {
                let id = doc.task_id.expect("fixed task id");
                self.ids.lock().unwrap().push(id);
                if self.fail.load(Ordering::SeqCst) > 0 {
                    self.fail.fetch_sub(1, Ordering::SeqCst);
                    return Err("queue down".into());
                }
                Ok(id.to_string())
            })
        }
        fn is_queued(&self, _task_id: uuid::Uuid) -> BoxFuture<'_, Option<bool>> {
            let r = self.knows.then_some(self.arrived);
            Box::pin(async move { r })
        }
    }

    fn doc() -> IntakeDoc {
        IntakeDoc { path: "x.pdf".into(), filename: "x.pdf".into(), title: None, owner_id: 1, source: DocumentSource::WebUI, task_id: None }
    }

    /// PR-414: temporary queue errors are retried with the same task id; the outcomes "not
    /// queued" and "unknown" are told apart.
    #[tokio::test]
    async fn hand_over_retries_with_one_task_id() {
        let ms = std::time::Duration::from_millis(1);
        // two failures, then success: one task id for all three attempts
        let f = Flaky::new(2, false, true);
        let Handover::Queued(id) = hand_over(&f, doc(), 5, ms).await else { panic!("not queued") };
        let ids = f.ids.lock().unwrap().clone();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|i| i.to_string() == id));
        // the answer was lost but the task is in the queue: no second submit
        let f = Flaky::new(u32::MAX, true, true);
        assert!(matches!(hand_over(&f, doc(), 5, ms).await, Handover::Queued(_)));
        assert_eq!(f.ids.lock().unwrap().len(), 1);
        // queue reachable and the task is not there: certainly not queued
        let f = Flaky::new(u32::MAX, false, true);
        assert_eq!(hand_over(&f, doc(), 3, ms).await, Handover::NotQueued("queue down".into()));
        assert_eq!(f.ids.lock().unwrap().len(), 3);
        // queue gives no answer: unknown, the caller keeps the file
        let f = Flaky::new(u32::MAX, false, false);
        assert_eq!(hand_over(&f, doc(), 2, ms).await, Handover::Unknown("queue down".into()));
        // a given task id is used as is
        let fixed = uuid::Uuid::new_v4();
        let f = Flaky::new(0, false, true);
        assert_eq!(hand_over(&f, IntakeDoc { task_id: Some(fixed), ..doc() }, 1, ms).await, Handover::Queued(fixed.to_string()));
    }

    /// The queue intake passes the fixed id on (idempotent enqueue in pl-queue).
    #[tokio::test]
    async fn queue_intake_uses_the_fixed_task_id() {
        let t = tempfile::tempdir().unwrap();
        let p = spool(t.path(), "scan.pdf", b"%PDF-1.4\n%%EOF\n").unwrap();
        let q = Arc::new(testing::RecordingQueue::default());
        let intake = QueueIntake(q.clone());
        let fixed = uuid::Uuid::new_v4();
        let d = IntakeDoc {
            path: p,
            filename: "scan.pdf".into(),
            title: None,
            owner_id: 7,
            source: DocumentSource::WebUI,
            task_id: Some(fixed),
        };
        intake.submit(d).await.unwrap();
        assert_eq!(q.ids.lock().unwrap().as_slice(), &[Some(fixed)]);
        // RecordingQueue::status knows nothing → "not queued"
        assert_eq!(intake.is_queued(fixed).await, Some(false));
    }
}
