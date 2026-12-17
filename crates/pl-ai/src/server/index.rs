//! LLM index tasks and similarity retrieval – upstream `paperless_ai/indexing.py` (v3.4.2):
//! `update_llm_index(rebuild, document_ids)`, `llm_index_add_or_update_document`,
//! `llm_index_remove_document`, `llm_index_compact`, `retrieve_similar_nodes`,
//! `queue_llm_index_update_if_needed`, `llm_index_exists`.
//!
//! For the worker (W1) the entry points are [`llmindex_index`],
//! [`update_document_in_llm_index`], [`remove_document_from_llm_index`] (Celery names
//! `documents.tasks.llmindex_index` / `update_document_in_llm_index` / `remove_document_from_llm_index`;
//! the last two receive the **document id** in Rust instead of a Python object).

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use pl_core::AppState;
use serde_json::{Map, Value, json};
use sqlx::Row;

use crate::config::AiConfig;
use crate::embedding::{Embedder, build_llm_index_text};
use crate::llm::LlmError;
use crate::locks::{self, COMPACTION_LOCK_TIMEOUT, RwGuard, WriteLock};
use crate::node::build_document_nodes;
use crate::tokenizer::truncate_embedding_query;
use crate::vector_store::{DocFilter, Hit, Row as VRow, VecStore};

/// `_INDEX_STREAM_CHUNK_SIZE`.
const STREAM_CHUNK: i64 = 1000;

/// Error of an index task (`type(exc).__name__`, `str(exc)`).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{error_type}: {message}")]
pub struct AiTaskError {
    pub error_type: String,
    pub message: String,
    /// Falls under `autoretry_for` (only `LLMTimeoutError` for `apply_ai_suggestions`).
    pub autoretry: bool,
}

impl AiTaskError {
    pub fn new(t: &str, m: impl Into<String>) -> Self {
        Self { error_type: t.into(), message: m.into(), autoretry: false }
    }
}

impl From<LlmError> for AiTaskError {
    fn from(e: LlmError) -> Self {
        match e {
            LlmError::Timeout => Self { error_type: "LLMTimeoutError".into(), message: String::new(), autoretry: true },
            LlmError::Provider(_) => Self::new("LLMProviderError", ""),
            LlmError::InvalidConfig(m) => Self::new("ValueError", m),
            // tests/chaos C4: retry connection errors like timeouts (AI service briefly
            // gone, e.g. Ollama restart) – upstream only for LLMTimeoutError.
            LlmError::Transport(m) => Self { error_type: "ConnectError".into(), message: m, autoretry: true },
        }
    }
}

fn store_err(e: impl std::fmt::Display) -> AiTaskError {
    AiTaskError::new("OperationalError", e.to_string())
}

/// `settings.LLM_INDEX_DIR`.
pub fn index_dir(state: &AppState) -> PathBuf {
    locks::index_dir(&state.config().data_dir)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, AiTaskError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| AiTaskError::new("RuntimeError", e.to_string()))
}

async fn write_lock(dir: PathBuf) -> Result<WriteLock, AiTaskError> {
    blocking(move || WriteLock::acquire(&dir)).await?.map_err(store_err)
}

async fn read_lock(dir: PathBuf) -> Result<RwGuard, AiTaskError> {
    blocking(move || RwGuard::read(&dir)).await?.map_err(store_err)
}

/// `llm_index_exists()`.
pub async fn llm_index_exists(state: &AppState) -> Result<bool, AiTaskError> {
    let dir = index_dir(state);
    let _g = read_lock(dir.clone()).await?;
    let st = VecStore::open(&dir, None).map_err(store_err)?;
    st.table_exists().map_err(store_err)
}

/// A document with everything `build_document_node` needs.
#[derive(Debug, Clone)]
pub struct IndexDoc {
    pub id: i64,
    pub modified_iso: String,
    pub text: String,
    pub metadata: Map<String, Value>,
}

fn py_float(f: f64) -> String {
    pl_core::json::python_float_repr(f)
}

/// `str(CustomFieldInstance)` = `"<name> : <value_for_search>"`.
fn cf_instance_str(name: &str, data_type: &str, r: &sqlx::postgres::PgRow, extra: &Option<Value>) -> String {
    let none = "None".to_string();
    let v: String = match data_type {
        "string" => r.try_get::<Option<String>, _>("value_text").ok().flatten().unwrap_or(none),
        "url" => r.try_get::<Option<String>, _>("value_url").ok().flatten().unwrap_or(none),
        "longtext" => r.try_get::<Option<String>, _>("value_long_text").ok().flatten().unwrap_or(none),
        "monetary" => r.try_get::<Option<String>, _>("value_monetary").ok().flatten().unwrap_or(none),
        "date" => r.try_get::<Option<NaiveDate>, _>("value_date").ok().flatten().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or(none),
        "boolean" => {
            r.try_get::<Option<bool>, _>("value_bool").ok().flatten().map(|b| if b { "True" } else { "False" }.to_string()).unwrap_or(none)
        }
        "integer" => r.try_get::<Option<i32>, _>("value_int").ok().flatten().map(|i| i.to_string()).unwrap_or(none),
        "float" => r.try_get::<Option<f64>, _>("value_float").ok().flatten().map(py_float).unwrap_or(none),
        "documentlink" => {
            r.try_get::<Option<Value>, _>("value_document_ids").ok().flatten().map(|v| crate::node::py_repr(&v)).unwrap_or(none)
        }
        "select" => {
            let sel: Option<String> = r.try_get("value_select").ok().flatten();
            match sel {
                None => none,
                Some(id) => extra
                    .as_ref()
                    .and_then(|e| e.get("select_options"))
                    .and_then(Value::as_array)
                    .and_then(|opts| opts.iter().find(|o| o.get("id").and_then(Value::as_str) == Some(id.as_str())))
                    .and_then(|o| o.get("label"))
                    .map(crate::node::py_str)
                    .unwrap_or(none),
            }
        }
        _ => none,
    };
    format!("{name} : {v}")
}

/// Root documents (`Document.objects.filter(root_document__isnull=True)`), optionally only `ids`
/// (already root ids), in blocks from `after_id`.
pub async fn load_index_docs(state: &AppState, ids: Option<&[i64]>, after_id: i64, limit: i64) -> Result<Vec<IndexDoc>, AiTaskError> {
    let db = state.db();
    let ids32: Option<Vec<i32>> = ids.map(|v| v.iter().map(|i| *i as i32).collect());
    let sql = format!(
        "SELECT d.id, d.title, d.filename, d.archive_serial_number, d.created, d.added, d.modified, \
         c.name AS correspondent, dt.name AS document_type, sp.name AS storage_path, ({}) AS eff, \
         COALESCE((SELECT array_agg(t.name ORDER BY t.name, t.id) FROM documents_document_tags x JOIN documents_tag t ON t.id = x.tag_id WHERE x.document_id = d.id), '{{}}') AS tags \
         FROM documents_document d \
         LEFT JOIN documents_correspondent c ON c.id = d.correspondent_id \
         LEFT JOIN documents_documenttype dt ON dt.id = d.document_type_id \
         LEFT JOIN documents_storagepath sp ON sp.id = d.storage_path_id \
         WHERE d.root_document_id IS NULL AND d.deleted_at IS NULL AND d.id > $1 AND ($2::int[] IS NULL OR d.id = ANY($2)) \
         ORDER BY d.id LIMIT $3",
        crate::server::data::EFFECTIVE_CONTENT
    );
    let rows =
        sqlx::query(sqlx::AssertSqlSafe(&*sql)).bind(after_id as i32).bind(ids32).bind(limit).fetch_all(db).await.map_err(store_err)?;
    let doc_ids: Vec<i32> = rows.iter().filter_map(|r| r.try_get::<i32, _>("id").ok()).collect();
    // notes (Note.objects, ordering created)
    let notes =
        sqlx::query("SELECT document_id, note FROM documents_note WHERE document_id = ANY($1) AND deleted_at IS NULL ORDER BY created, id")
            .bind(&doc_ids)
            .fetch_all(db)
            .await
            .map_err(store_err)?;
    let cfs = sqlx::query(
        "SELECT i.document_id, f.name, f.data_type, f.extra_data, i.value_text, i.value_url, i.value_long_text, i.value_monetary, \
         i.value_date, i.value_bool, i.value_int, i.value_float, i.value_document_ids, i.value_select \
         FROM documents_customfieldinstance i JOIN documents_customfield f ON f.id = i.field_id \
         WHERE i.document_id = ANY($1) AND i.deleted_at IS NULL ORDER BY i.created, i.id",
    )
    .bind(&doc_ids)
    .fetch_all(db)
    .await
    .map_err(store_err)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: i32 = r.try_get("id").map_err(store_err)?;
        let n: Vec<String> = notes
            .iter()
            .filter(|x| x.try_get::<i32, _>("document_id").ok() == Some(id))
            .filter_map(|x| x.try_get::<String, _>("note").ok())
            .collect();
        let c: Vec<(String, String)> = cfs
            .iter()
            .filter(|x| x.try_get::<i32, _>("document_id").ok() == Some(id))
            .map(|x| {
                let name: String = x.try_get("name").unwrap_or_default();
                let dt: String = x.try_get("data_type").unwrap_or_default();
                let extra: Option<Value> = x.try_get("extra_data").ok().flatten();
                (name.clone(), cf_instance_str(&name, &dt, x, &extra))
            })
            .collect();
        let content: String = r.try_get::<Option<String>, _>("eff").ok().flatten().unwrap_or_default();
        let text = build_llm_index_text(&n, &c, &content);
        let created: Option<NaiveDate> = r.try_get("created").ok();
        let added: Option<DateTime<Utc>> = r.try_get("added").ok();
        let modified: DateTime<Utc> = r.try_get("modified").map_err(store_err)?;
        let modified_iso = pl_core::datetime::python_isoformat(&modified);
        let mut m = Map::new();
        m.insert("document_id".into(), json!(id.to_string()));
        m.insert("title".into(), json!(r.try_get::<String, _>("title").unwrap_or_default()));
        m.insert("tags".into(), json!(r.try_get::<Vec<String>, _>("tags").unwrap_or_default()));
        m.insert("correspondent".into(), json!(r.try_get::<Option<String>, _>("correspondent").ok().flatten()));
        m.insert("document_type".into(), json!(r.try_get::<Option<String>, _>("document_type").ok().flatten()));
        m.insert("filename".into(), json!(r.try_get::<Option<String>, _>("filename").ok().flatten()));
        m.insert("storage_path".into(), json!(r.try_get::<Option<String>, _>("storage_path").ok().flatten()));
        m.insert("archive_serial_number".into(), json!(r.try_get::<Option<i32>, _>("archive_serial_number").ok().flatten()));
        m.insert("created".into(), json!(created.map(|d| d.format("%Y-%m-%d").to_string())));
        m.insert("added".into(), json!(added.map(|d| pl_core::datetime::python_isoformat(&d))));
        m.insert("modified".into(), json!(modified_iso));
        out.push(IndexDoc { id: i64::from(id), modified_iso, text, metadata: m });
    }
    Ok(out)
}

/// `build_document_node` + `_embed_nodes`.
pub async fn embed_document(cfg: &AiConfig, emb: &Embedder, d: &IndexDoc) -> Result<Vec<VRow>, AiTaskError> {
    let nodes = build_document_nodes(&d.id.to_string(), &d.text, &d.metadata, cfg.llm_embedding_chunk_size as usize, |_| {
        uuid::Uuid::new_v4().to_string()
    })
    .map_err(|e| AiTaskError::new("ValueError", e.0))?;
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let texts: Vec<String> = nodes.iter().map(|n| n.embed_content()).collect();
    let embs = emb.embed_texts(&texts).await?;
    Ok(nodes.into_iter().zip(embs).map(|(node, embedding)| VRow { node, embedding }).collect())
}

/// What a compaction attempt did (audit PR-250).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactOutcome {
    /// The index file was rewritten.
    Done,
    /// Nothing to do (no index, pending migration, or not bloated enough without `force`).
    NotNeeded,
    /// Readers were active for the whole lock timeout; the index is unchanged.
    Deferred,
    /// The compaction or its lock failed; the index is unchanged.
    Failed(String),
}

/// Compaction under exclusive access; skip if there are active readers.
fn compact_excl(dir: &std::path::Path, st: &mut VecStore, force: bool) -> CompactOutcome {
    match RwGuard::exclusive(dir, COMPACTION_LOCK_TIMEOUT) {
        Ok(_g) => match st.compact(force) {
            Ok(true) => CompactOutcome::Done,
            Ok(false) => CompactOutcome::NotNeeded,
            Err(e) => {
                tracing::warn!(target: "pl_ai", error = %e, "LLM index compaction failed");
                CompactOutcome::Failed(e.to_string())
            }
        },
        Err(locks::RwError::Timeout) => {
            tracing::info!(target: "pl_ai", "Skipping LLM index compaction: index readers are active; will retry next run.");
            CompactOutcome::Deferred
        }
        Err(e) => {
            tracing::warn!(target: "pl_ai", error = %e, "LLM index compaction lock failed");
            CompactOutcome::Failed(e.to_string())
        }
    }
}

/// Result of an explicit compaction as the task result: only a compaction that ran (or had nothing
/// to do) is a success; a deferred or failed one is an error the caller sees.
pub fn compact_result(o: CompactOutcome) -> Result<(), AiTaskError> {
    match o {
        CompactOutcome::Done | CompactOutcome::NotNeeded => Ok(()),
        CompactOutcome::Deferred => {
            Err(AiTaskError::new("LLMIndexBusy", "LLM index compaction deferred: index readers are active; run it again later."))
        }
        CompactOutcome::Failed(m) => Err(AiTaskError::new("OperationalError", format!("LLM index compaction failed: {m}"))),
    }
}

/// What to do with an embedded document snapshot once the index write lock is held (audit PR-248).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexWrite {
    /// The snapshot is still the current revision: write it.
    Write,
    /// The document is gone or in the trash: remove its entries, write nothing.
    Remove,
    /// The document changed after the snapshot: the embedding is outdated, embed again.
    Stale,
}

/// Compares the embedded `snapshot` with the document as it is in the database now (`None` = no
/// living root document with this id).
pub fn index_write_decision(snapshot: &IndexDoc, current: Option<&IndexDoc>) -> IndexWrite {
    match current {
        None => IndexWrite::Remove,
        Some(c) if c.modified_iso == snapshot.modified_iso && c.text == snapshot.text && c.metadata == snapshot.metadata => {
            IndexWrite::Write
        }
        Some(_) => IndexWrite::Stale,
    }
}

/// Attempts of [`update_document_in_llm_index`] to catch up with a document that keeps changing.
const UPDATE_ATTEMPTS: usize = 3;

/// upstream `update_llm_index(rebuild=, document_ids=)` → message text.
pub async fn update_llm_index(
    state: &AppState,
    cfg: &AiConfig,
    mut rebuild: bool,
    document_ids: Option<Vec<i64>>,
) -> Result<String, AiTaskError> {
    let dir = index_dir(state);
    {
        let _w = write_lock(dir.clone()).await?;
        let st = VecStore::open(&dir, None).map_err(store_err)?;
        if st.has_pending_migration().map_err(store_err)? {
            // upstream runs the structural migration v1→v2; PaperRust rebuilds (contract).
            tracing::warn!(target: "pl_ai", "LLM index has an older schema; forcing rebuild.");
            rebuild = true;
        }
    }
    let any_docs: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM documents_document WHERE root_document_id IS NULL AND deleted_at IS NULL)")
            .fetch_one(state.db())
            .await
            .map_err(store_err)?;
    if !any_docs && !rebuild && !llm_index_exists(state).await? {
        tracing::warn!(target: "pl_ai", "No documents found to index.");
        return Ok("No documents found to index.".into());
    }
    let model_name = cfg.configured_embedding_model_name();
    if !rebuild {
        let _r = read_lock(dir.clone()).await?;
        let st = VecStore::open(&dir, None).map_err(store_err)?;
        if st.table_exists().map_err(store_err)? && st.config_mismatch(&model_name).map_err(store_err)? {
            tracing::warn!(target: "pl_ai", "Embedding model changed; forcing LLM index rebuild.");
            rebuild = true;
        }
    }
    if !any_docs {
        tracing::warn!(target: "pl_ai", "No documents found to index.");
    }
    let emb = Embedder::from_config(cfg)?;
    let _w = write_lock(dir.clone()).await?;
    let mut st = VecStore::open(&dir, Some(&model_name)).map_err(store_err)?;
    let msg: String = if rebuild || !st.table_exists().map_err(store_err)? {
        tracing::info!(target: "pl_ai", "Rebuilding LLM index.");
        // PR-247: the rebuild is one SQLite transaction. The last complete index stays queryable
        // until the commit; a provider or database error in the middle rolls back to it.
        st.begin_rebuild().map_err(store_err)?;
        let mut after = 0i64;
        let mut failed: Option<AiTaskError> = None;
        'rebuild: loop {
            let docs = match load_index_docs(state, None, after, STREAM_CHUNK).await {
                Ok(d) => d,
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            };
            let Some(last) = docs.last() else { break };
            after = last.id;
            for d in &docs {
                let added = match embed_document(cfg, &emb, d).await {
                    Ok(rows) => st.rebuild_add(&rows).map_err(store_err),
                    Err(e) => Err(e),
                };
                if let Err(e) = added {
                    failed = Some(e);
                    break 'rebuild;
                }
            }
        }
        if let Some(e) = failed {
            st.rollback_rebuild();
            tracing::warn!(target: "pl_ai", error = %e, "LLM index rebuild failed; the previous index stays active");
            return Err(e);
        }
        st.commit_rebuild().map_err(store_err)?;
        "LLM index rebuilt successfully.".to_string()
    } else {
        let scoped: Option<Vec<i64>> = match document_ids {
            None => None,
            Some(ids) => {
                let ids32: Vec<i32> = ids.iter().map(|i| *i as i32).collect();
                let r: Vec<i32> = sqlx::query_scalar(
                    "SELECT DISTINCT COALESCE(root_document_id, id) FROM documents_document WHERE id = ANY($1) AND deleted_at IS NULL",
                )
                .bind(&ids32)
                .fetch_all(state.db())
                .await
                .map_err(store_err)?;
                Some(r.into_iter().map(i64::from).collect())
            }
        };
        let existing = st.get_modified_times().map_err(store_err)?;
        let mut changed = 0;
        let mut after = 0i64;
        loop {
            let docs = load_index_docs(state, scoped.as_deref(), after, STREAM_CHUNK).await?;
            let Some(last) = docs.last() else { break };
            after = last.id;
            for d in &docs {
                if existing.get(&d.id.to_string()) == Some(&d.modified_iso) {
                    continue;
                }
                let rows = embed_document(cfg, &emb, d).await?;
                st.upsert_document(d.id, &rows).map_err(store_err)?;
                changed += 1;
            }
        }
        if changed > 0 { "LLM index updated successfully.".into() } else { "No changes detected in LLM index.".into() }
    };
    let d2 = dir.clone();
    st = blocking(move || {
        // opportunistic: outcome is logged, the index update itself succeeded
        let _ = compact_excl(&d2, &mut st, false);
        st
    })
    .await?;
    drop(st);
    Ok(msg)
}

/// Celery `documents.tasks.llmindex_index(rebuild=False)`: only if the index is enabled.
pub async fn llmindex_index(state: &AppState, rebuild: bool) -> Result<Value, AiTaskError> {
    let cfg = crate::server::effective_config(state).await.map_err(|e| AiTaskError::new("ValueError", e.status().to_string()))?;
    if !cfg.llm_index_enabled() {
        tracing::info!(target: "pl_ai", "LLM index is disabled, skipping update.");
        return Ok(Value::Null);
    }
    Ok(Value::String(update_llm_index(state, &cfg, rebuild, None).await?))
}

/// `llm_index_add_or_update_document(document)` (versions via their root document).
pub async fn update_document_in_llm_index(state: &AppState, document_id: i64) -> Result<(), AiTaskError> {
    let cfg = crate::server::effective_config(state).await.map_err(|e| AiTaskError::new("ValueError", e.status().to_string()))?;
    if !cfg.llm_index_enabled() {
        return Ok(());
    }
    let root = crate::server::data::root_id(state.db(), document_id)
        .await
        .map_err(|e| AiTaskError::new("DatabaseError", e.status().to_string()))?;
    let mut docs = load_index_docs(state, Some(&[root]), 0, 1).await?;
    if docs.is_empty() {
        return Ok(());
    }
    let emb = Embedder::from_config(&cfg)?;
    let dir = index_dir(state);
    // PR-248: the embedding is computed without the lock (network), so the document can change or
    // be deleted meanwhile. Under the write lock the snapshot is compared with the database again:
    // only the current revision is written, a deleted document is removed instead of re-created,
    // an outdated snapshot is embedded again (a slow old task never overwrites a newer one).
    for _ in 0..UPDATE_ATTEMPTS {
        let Some(d) = docs.first() else { break };
        let rows = embed_document(&cfg, &emb, d).await?;
        let _w = write_lock(dir.clone()).await?;
        let current = load_index_docs(state, Some(&[root]), 0, 1).await?;
        let decision = index_write_decision(d, current.first());
        if decision == IndexWrite::Stale {
            drop(_w);
            docs = current;
            continue;
        }
        let st = VecStore::open(&dir, Some(&cfg.configured_embedding_model_name())).map_err(store_err)?;
        if st.has_pending_migration().map_err(store_err)? {
            tracing::warn!(target: "pl_ai", document = d.id, "Skipping incremental LLM index update: the index requires a rebuild first.");
            return Ok(());
        }
        return match decision {
            IndexWrite::Remove => st.delete(root).map_err(store_err),
            _ => st.upsert_document(d.id, &rows).map_err(store_err),
        };
    }
    tracing::info!(target: "pl_ai", document = root, "LLM index update skipped: the document kept changing; its newest change updates the index");
    Ok(())
}

/// `llm_index_remove_document(document)`.
pub async fn remove_document_from_llm_index(state: &AppState, document_id: i64) -> Result<(), AiTaskError> {
    let cfg = crate::server::effective_config(state).await.map_err(|e| AiTaskError::new("ValueError", e.status().to_string()))?;
    if !cfg.llm_index_enabled() {
        return Ok(());
    }
    let dir = index_dir(state);
    let _w = write_lock(dir.clone()).await?;
    let st = VecStore::open(&dir, None).map_err(store_err)?;
    if st.has_pending_migration().map_err(store_err)? {
        return Ok(());
    }
    st.delete(document_id).map_err(store_err)
}

/// `llm_index_compact()`. PR-250: an explicit compaction that was deferred (readers active) or that
/// failed is reported as an error instead of looking successful ([`compact_result`]).
pub async fn llm_index_compact(state: &AppState) -> Result<(), AiTaskError> {
    compact_result(llm_index_compact_report(state).await?)
}

/// Explicit compaction with its outcome (done, not needed, deferred, failed).
pub async fn llm_index_compact_report(state: &AppState) -> Result<CompactOutcome, AiTaskError> {
    let dir = index_dir(state);
    let _w = write_lock(dir.clone()).await?;
    let mut st = VecStore::open(&dir, None).map_err(store_err)?;
    blocking(move || compact_excl(&dir, &mut st, true)).await
}

/// Enqueueing an index task (pl-server hooks the PaperRust queue in via
/// `AppState::services`; otherwise the shared dispatch `pl_core::tasks::send_task`).
pub trait AiTaskSink: Send + Sync {
    fn enqueue(&self, name: &str, kwargs: Map<String, Value>, trigger_source: &str) -> futures::future::BoxFuture<'_, Result<(), String>>;
}

/// Hooked-in sink (`state.inner.services`).
#[derive(Clone)]
pub struct AiTasks(pub Arc<dyn AiTaskSink>);

/// Enqueue a task.
pub async fn enqueue(state: &AppState, name: &str, kwargs: Map<String, Value>, trigger_source: &str) -> Result<(), String> {
    if let Some(AiTasks(sink)) = state.inner.services.get::<AiTasks>() {
        return sink.enqueue(name, kwargs, trigger_source).await;
    }
    let mut req = pl_core::tasks::TaskRequest::new(name).trigger_source(trigger_source);
    for (k, v) in kwargs {
        req = req.kwarg(&k, v);
    }
    pl_core::tasks::send_task(state, req).await.map(|_| ()).map_err(|e| e.status().to_string())
}

/// Key of the claim row in `paperrust_ai_option` (not an option: [`crate::options::KEYS`] ignores it).
pub const QUEUE_CLAIM_KEY: &str = "_claim.llm_index_queue";

/// Atomic claim "I enqueue the index build" (audit PR-254): one statement, won by exactly one caller
/// per five minutes across all processes (same window as the "recently created" check below).
pub const QUEUE_CLAIM_SQL: &str = "INSERT INTO paperrust_ai_option (key, value, updated) VALUES ($1, to_jsonb($2::text), now()) \
     ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated = now() \
     WHERE paperrust_ai_option.updated < now() - interval '5 minutes' RETURNING key";

/// Serializes check and enqueue inside this process.
fn queue_gate() -> &'static tokio::sync::Mutex<()> {
    static G: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    G.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// `queue_llm_index_update_if_needed(rebuild=, reason=)`.
///
/// PR-254: check and enqueue are one unit. Concurrent first requests (chat, MCP, similar
/// documents) share one build: inside the process a mutex serializes them, across processes the
/// claim row [`QUEUE_CLAIM_SQL`] is won by one caller only.
pub async fn queue_llm_index_update_if_needed(state: &AppState, rebuild: bool, reason: &str) -> bool {
    let _gate = queue_gate().lock().await;
    let token = uuid::Uuid::new_v4().to_string();
    let claim: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar(QUEUE_CLAIM_SQL).bind(QUEUE_CLAIM_KEY).bind(&token).fetch_optional(state.db()).await;
    let claimed = match claim {
        Ok(Some(_)) => true,
        // another process enqueued within the window
        Ok(None) => return false,
        // table not installed yet: the process-wide gate and the task check below still apply
        Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some("42P01") => false,
        Err(e) => {
            tracing::warn!(target: "pl_ai", error = %e, "could not claim the LLM index build");
            return false;
        }
    };
    let queued = queue_llm_index_update_checked(state, rebuild, reason).await;
    if !queued && claimed {
        // nothing was enqueued by us: give the claim back so the next request can try again
        if let Err(e) = sqlx::query("DELETE FROM paperrust_ai_option WHERE key = $1 AND value = to_jsonb($2::text)")
            .bind(QUEUE_CLAIM_KEY)
            .bind(&token)
            .execute(state.db())
            .await
        {
            tracing::warn!(target: "pl_ai", error = %e, "could not release the LLM index build claim");
        }
    }
    queued
}

async fn queue_llm_index_update_checked(state: &AppState, rebuild: bool, reason: &str) -> bool {
    let busy: Result<bool, sqlx::Error> = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM documents_paperlesstask WHERE task_type = 'llm_index' AND status IN ('PENDING','STARTED')) \
         OR EXISTS(SELECT 1 FROM documents_paperlesstask WHERE task_type = 'llm_index' AND date_created >= now() - interval '5 minutes')",
    )
    .fetch_one(state.db())
    .await;
    match busy {
        Ok(true) => return false,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(target: "pl_ai", error = %e, "could not check LLM index tasks");
            return false;
        }
    }
    let mut kw = Map::new();
    kw.insert("rebuild".into(), Value::Bool(rebuild));
    match enqueue(state, "documents.tasks.llmindex_index", kw, "system").await {
        Ok(()) => {
            tracing::warn!(target: "pl_ai", "Queued LLM index update{}: {reason}", if rebuild { " (rebuild)" } else { "" });
            true
        }
        Err(e) => {
            tracing::warn!(target: "pl_ai", error = %e, "could not queue LLM index update");
            false
        }
    }
}

/// `retrieve_similar_nodes(document, top_k, document_ids)` – similarity without the document itself.
pub async fn retrieve_similar_nodes(
    state: &AppState,
    cfg: &AiConfig,
    doc_id: i64,
    title: &str,
    content: &str,
    top_k: usize,
    allowed: Option<&[i64]>,
) -> Result<Vec<Hit>, AiTaskError> {
    if allowed.is_some_and(|a| a.is_empty()) {
        return Ok(Vec::new());
    }
    if !llm_index_exists(state).await? {
        queue_llm_index_update_if_needed(state, false, "LLM index not found for similarity query.").await;
        return Ok(Vec::new());
    }
    let mut filters = Vec::new();
    if let Some(a) = allowed {
        filters.push(DocFilter::In(a.to_vec()));
    }
    filters.push(DocFilter::Ne(doc_id));
    let query = truncate_embedding_query(&format!("{title}\n{content}"), cfg.llm_embedding_chunk_size as usize);
    let emb = Embedder::from_config(cfg)?;
    // PR-250: network call before the index read lock
    let qv = emb.embed_query(&query).await?;
    let dir = index_dir(state);
    let _r = read_lock(dir.clone()).await?;
    let st = VecStore::open(&dir, None).map_err(store_err)?;
    let hits = st.query(&qv, top_k, &filters).map_err(store_err)?;
    let Some(a) = allowed else { return Ok(hits) };
    Ok(hits.into_iter().filter(|h| h.node.document_id().is_some_and(|d| a.contains(&d))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(modified: &str, text: &str) -> IndexDoc {
        let mut m = Map::new();
        m.insert("title".into(), json!("T"));
        IndexDoc { id: 7, modified_iso: modified.into(), text: text.into(), metadata: m }
    }

    /// PR-248: only the current revision is written; a deleted document is removed, not re-created.
    #[test]
    fn stale_or_deleted_snapshots_are_not_written() {
        let snap = doc("2026-01-01T10:00:00+00:00", "old text");
        assert_eq!(index_write_decision(&snap, Some(&snap.clone())), IndexWrite::Write);
        // a newer revision exists (slow old task)
        assert_eq!(index_write_decision(&snap, Some(&doc("2026-01-01T10:00:05+00:00", "new text"))), IndexWrite::Stale);
        // same timestamp but other content (note or custom field changed)
        assert_eq!(index_write_decision(&snap, Some(&doc("2026-01-01T10:00:00+00:00", "old text + note"))), IndexWrite::Stale);
        let mut renamed = snap.clone();
        renamed.metadata.insert("title".into(), json!("Other"));
        assert_eq!(index_write_decision(&snap, Some(&renamed)), IndexWrite::Stale);
        // deleted or moved to the trash while the embedding was computed
        assert_eq!(index_write_decision(&snap, None), IndexWrite::Remove);
    }

    /// PR-250: an explicit compaction says what happened.
    #[test]
    fn compaction_outcome_is_reported() {
        assert!(compact_result(CompactOutcome::Done).is_ok());
        assert!(compact_result(CompactOutcome::NotNeeded).is_ok());
        let d = compact_result(CompactOutcome::Deferred).unwrap_err();
        assert_eq!(d.error_type, "LLMIndexBusy");
        assert!(d.message.contains("deferred"), "{}", d.message);
        let f = compact_result(CompactOutcome::Failed("disk full".into())).unwrap_err();
        assert!(f.message.contains("failed") && f.message.contains("disk full"), "{}", f.message);
    }

    /// PR-250: the lock path reports its outcome (here: no index yet, nothing to do).
    #[test]
    fn compaction_without_index_is_not_needed() {
        let dir = std::env::temp_dir().join(format!("pl-ai-idx-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = VecStore::open(&dir, Some("m")).unwrap();
        assert_eq!(compact_excl(&dir, &mut st, true), CompactOutcome::NotNeeded);
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PR-254: the claim is one conditional upsert (atomic across processes).
    #[test]
    fn queue_claim_is_one_statement() {
        assert!(QUEUE_CLAIM_SQL.contains("ON CONFLICT (key) DO UPDATE"), "{QUEUE_CLAIM_SQL}");
        assert!(QUEUE_CLAIM_SQL.contains("WHERE paperrust_ai_option.updated < now() - interval '5 minutes'"), "{QUEUE_CLAIM_SQL}");
        assert!(QUEUE_CLAIM_SQL.ends_with("RETURNING key"), "{QUEUE_CLAIM_SQL}");
        assert!(!crate::options::KEYS.contains(&QUEUE_CLAIM_KEY), "the claim row must not be read as an option");
    }

    /// PR-254: concurrent callers inside one process pass the gate one after the other.
    #[tokio::test]
    async fn queue_gate_serializes_callers() {
        let g = queue_gate().lock().await;
        assert!(queue_gate().try_lock().is_err());
        drop(g);
        assert!(queue_gate().try_lock().is_ok());
    }
}
