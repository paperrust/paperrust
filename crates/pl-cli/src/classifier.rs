//! `document_create_classifier` (= task `train_classifier`) with pl-classifier.
//!
//! upstream: src/documents/management/commands/document_create_classifier.py,
//! src/documents/tasks.py (`train_classifier`), src/documents/classifier.py (`train`: data,
//! labels, content in blocks) – v3.4.2. Model file: PaperRust format (pl-classifier §5),
//! `PAPERRUST_CLASSIFIER_MODEL_FILE` or `DATA_DIR/paperrust_classifier.model` (like pl-consumer).

use std::path::PathBuf;
use std::time::Instant;

use std::sync::{Arc, Mutex};

use sqlx::{PgPool, Row};

use crate::args;
use crate::ctx::Ctx;
use crate::{CliError, CliResult};

pub const MATCH_AUTO: i16 = 6;

pub fn model_file(c: &Ctx) -> PathBuf {
    pl_core::config::classifier_model_file(pl_core::config::var, &c.cfg.data_dir)
}

pub fn match_threshold() -> f64 {
    pl_core::config::var("PAPERLESS_CLASSIFIER_MATCH_THRESHOLD").and_then(|v| v.trim().parse().ok()).unwrap_or(0.3)
}

/// Result like the return value of the task.
pub const NO_AUTO: &str = "No automatic matching items, not training";
pub const TRAINED: &str = "Training completed successfully";
pub const UNCHANGED: &str = "Training data unchanged";

/// `train_classifier(status_callback=…)`. Needs a multi-thread runtime (content is reloaded
/// blocking in the synchronous callback, like upstream in blocks of 1000).
pub async fn train_classifier(c: &Ctx, notify: &mut dyn FnMut(&str)) -> CliResult<&'static str> {
    let pool = &c.pool;
    let path = model_file(c);
    let any_auto: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM documents_tag WHERE matching_algorithm = 6)
             OR EXISTS (SELECT 1 FROM documents_documenttype WHERE matching_algorithm = 6)
             OR EXISTS (SELECT 1 FROM documents_correspondent WHERE matching_algorithm = 6)
             OR EXISTS (SELECT 1 FROM documents_storagepath WHERE matching_algorithm = 6)",
    )
    .fetch_one(pool)
    .await?;
    if !any_auto {
        tracing::info!(target: "paperless.tasks", "{NO_AUTO}");
        if path.exists() {
            tracing::info!(target: "paperless.tasks", "Removing {} so it won't be used", path.display());
            let _ = std::fs::remove_file(&path);
        }
        return Ok(NO_AUTO);
    }
    let key = c.cfg.secret_key.as_bytes().to_vec();
    let mut model = pl_classifier::load_classifier(&path, &key, false).map_err(|e| CliError::Other(e.to_string()))?.unwrap_or_default();
    let docs = training_docs(pool).await?;
    let language = pl_classifier::Language::from_ocr_language(&c.cfg.ocr_language);
    let handle = tokio::runtime::Handle::current();
    let pool2 = pool.clone();
    // PR-005: a failed batch must abort the training. `train` only accepts `Vec<Option<String>>`, so the
    // error is kept here and the batch is answered with the wrong length (-> `ContentMismatch`,
    // nothing is trained or saved). `None` stays what it is upstream: the document vanished meanwhile.
    let failure: FetchFailure = Default::default();
    let fetch = guarded_fetch(failure.clone(), move |chunk: &[i64]| -> Result<Vec<Option<String>>, String> {
        let ids: Vec<i32> = chunk.iter().map(|i| *i as i32).collect();
        // runs inside block_in_place (see below)
        let rows: Vec<(i32, String)> = handle
            .block_on(async {
                sqlx::query_as("SELECT id, content FROM documents_document WHERE id = ANY($1)").bind(&ids).fetch_all(&pool2).await
            })
            .map_err(|e| e.to_string())?;
        let mut map: std::collections::HashMap<i64, String> = rows.into_iter().map(|(id, c)| (i64::from(id), c)).collect();
        Ok(chunk.iter().map(|id| map.remove(id)).collect())
    });
    let trained = tokio::task::block_in_place(|| model.train(docs, language, fetch, &pl_classifier::TrainOptions::default(), Some(notify)));
    if let Some(e) = take_failure(&failure) {
        tracing::error!(target: "paperless.tasks", "Classifier training aborted, reading document content failed: {e}");
        return Err(CliError::Command(format!(
            "Reading document content failed, the classifier was not trained and the existing model is unchanged: {e}"
        )));
    }
    if matches!(trained, Err(pl_classifier::ClassifierError::NoTrainingData)) {
        // PR-437: the document query succeeded and returned nothing to train on – a model from an
        // earlier training must not keep classifying (same as the "no AUTO items" branch above).
        match pl_classifier::remove_model(&path) {
            Ok(true) => tracing::info!(target: "paperless.tasks", "No training data, removed {} so it won't be used", path.display()),
            Ok(false) => {}
            Err(e) => tracing::warn!(target: "paperless.tasks", "No training data, but {} could not be removed: {e}", path.display()),
        }
    }
    let trained = trained.map_err(|e| CliError::Other(e.to_string()))?;
    if trained {
        tracing::info!(target: "paperless.tasks", "Saving updated classifier model to {}...", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        model.save(&path, &key).map_err(|e| CliError::Other(e.to_string()))?;
        Ok(TRAINED)
    } else {
        Ok(UNCHANGED)
    }
}

/// First error of the content loader (PR-005).
type FetchFailure = Arc<Mutex<Option<String>>>;

fn take_failure(f: &FetchFailure) -> Option<String> {
    f.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Wraps a fallible content loader for `Classifier::train`: on the first error it remembers the
/// message and returns an empty batch (wrong length, the trainer aborts); later batches are no
/// longer loaded.
fn guarded_fetch(
    failure: FetchFailure,
    mut inner: impl FnMut(&[i64]) -> Result<Vec<Option<String>>, String>,
) -> impl FnMut(&[i64]) -> Vec<Option<String>> {
    move |chunk: &[i64]| {
        let mut slot = failure.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Vec::new();
        }
        match inner(chunk) {
            Ok(v) => v,
            Err(e) => {
                *slot = Some(e);
                Vec::new()
            }
        }
    }
}

/// `Document.objects.exclude(tags__is_inbox_tag=True).order_by("pk")` + AUTO labels.
async fn training_docs(pool: &PgPool) -> CliResult<Vec<pl_classifier::TrainingDoc>> {
    let rows = sqlx::query(
        "SELECT d.id, d.modified,
                CASE WHEN c.matching_algorithm = 6 THEN c.id END,
                CASE WHEN t.matching_algorithm = 6 THEN t.id END,
                CASE WHEN s.matching_algorithm = 6 THEN s.id END,
                COALESCE((SELECT array_agg(g.id ORDER BY g.id) FROM documents_document_tags dt
                          JOIN documents_tag g ON g.id = dt.tag_id WHERE dt.document_id = d.id AND g.matching_algorithm = 6), '{}')
         FROM documents_document d
         LEFT JOIN documents_correspondent c ON c.id = d.correspondent_id
         LEFT JOIN documents_documenttype t ON t.id = d.document_type_id
         LEFT JOIN documents_storagepath s ON s.id = d.storage_path_id
         WHERE d.deleted_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM documents_document_tags dt JOIN documents_tag g ON g.id = dt.tag_id
                           WHERE dt.document_id = d.id AND g.is_inbox_tag)
         ORDER BY d.id",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let modified: chrono::DateTime<chrono::Utc> = r.try_get(1)?;
        let tags: Vec<i32> = r.try_get(5)?;
        out.push(pl_classifier::TrainingDoc {
            pk: i64::from(r.try_get::<i32, _>(0)?),
            modified_us: modified.timestamp_micros(),
            correspondent: r.try_get::<Option<i32>, _>(2)?.map(i64::from),
            document_type: r.try_get::<Option<i32>, _>(3)?.map(i64::from),
            storage_path: r.try_get::<Option<i32>, _>(4)?.map(i64::from),
            tags: tags.into_iter().map(i64::from).collect(),
        });
    }
    Ok(out)
}

/// Loaded model as `pl_matching::Classifier` (retagger).
pub fn load_for_matching(c: &Ctx) -> Option<pl_consumer::native::ThresholdClassifier> {
    let key = c.cfg.secret_key.as_bytes().to_vec();
    match pl_classifier::load_classifier(&model_file(c), &key, false) {
        Ok(Some(model)) => Some(pl_consumer::native::ThresholdClassifier { model, threshold: match_threshold() }),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(target: "paperless.classifier", "Unknown error while loading document classification model: {e}");
            None
        }
    }
}

pub async fn command(argv: Vec<String>) -> CliResult {
    args::parse(&argv, &[], 0)?;
    let c = Ctx::connect().await?;
    let start = Instant::now();
    let mut notify = |m: &str| println!("  {m}");
    let result = train_classifier(&c, &mut notify).await;
    match result {
        Ok(_) => {
            println!("✓ Classifier training complete ({:.1}s)", start.elapsed().as_secs_f64());
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-005: a failed batch is not turned into empty content; the loader stops and the error is kept.
    #[test]
    fn failed_batch_aborts_instead_of_empty_content() {
        let failure: FetchFailure = Default::default();
        let mut calls = 0;
        let mut fetch = guarded_fetch(failure.clone(), |chunk: &[i64]| {
            calls += 1;
            if chunk[0] == 3 { Err("connection reset".to_string()) } else { Ok(chunk.iter().map(|i| Some(format!("doc {i}"))).collect()) }
        });
        assert_eq!(fetch(&[1, 2]), vec![Some("doc 1".to_string()), Some("doc 2".to_string())]);
        // wrong length: `Classifier::train` answers this with `ContentMismatch` and trains nothing
        assert!(fetch(&[3, 4]).is_empty());
        assert!(fetch(&[5]).is_empty());
        drop(fetch);
        assert_eq!(calls, 2, "no further batches after the first error");
        assert_eq!(take_failure(&failure).as_deref(), Some("connection reset"));
    }
}
