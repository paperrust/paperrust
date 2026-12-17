// upstream: src/documents/views.py@v3.4.2 (DocumentViewSet.suggestions),
//           src/documents/conditionals.py@v3.4.2 (suggestions_etag, suggestions_last_modified),
//           src/documents/matching.py@v3.4.2 (match_correspondents, match_tags, match_document_types,
//           match_storage_paths with user=request.user), src/documents/classifier.py@v3.4.2
//           (load_classifier), src/documents/plugins/date_parsing/__init__.py@v3.4.2 (get_date_parser),
//           src/paperless/settings/__init__.py@v3.4.2 (NUMBER_OF_SUGGESTED_DATES),
//           src/documents/caching.py@v3.4.2 (get/set/refresh_suggestions_cache, CACHE_50_MINUTES)
//
//! `GET /api/documents/{id}/suggestions/`.
//!
//! Classifier: PaperRust model (pl-classifier, `PAPERRUST_CLASSIFIER_MODEL_FILE` or
//! `DATA_DIR/paperrust_classifier.model`, threshold `PAPERLESS_CLASSIFIER_MATCH_THRESHOLD`) – like
//! the consumer (`pl_consumer::native::FileClassifier`). Matching: pl-matching with the candidates
//! `pl_consumer::db::matchables(…, request.user)`. Date suggestions: `RegexDateParser` with the
//! configuration of `get_date_parser()`.
//!
//! ETag (K2, audit PR-100): upstream takes `classifier_hash`/`classifier_modified` from the
//! Django cache and builds `"<hash>:<NUMBER_OF_SUGGESTED_DATES>"` plus Last-Modified = last document
//! change at training – neither changes when the document or the user's candidates change.
//! PaperRust: ETag = classifier hash (from the loaded model, `last_auto_type_hash`), date count,
//! `modified` of the document, user id and a fingerprint of the candidates the user may see
//! ([`SuggestionKey::etag`]); no Last-Modified. Without a model file or with a different format
//! version: no validator (as upstream). The validator is evaluated only after the permission check.
//!
//! Suggestion cache (K2): like `get/set_suggestions_cache` 50 minutes, valid only with the same
//! classifier version and hash; additionally bound to `modified` of the document, the user, the
//! date count and the candidate fingerprint (upstream deletes the entry on document changes via
//! `clear_document_caches`; in the memory of this process the comparison achieves that here). A hit
//! does not extend the entry (upstream `refresh_suggestions_cache` does).
//! The model stays in memory and is reloaded when the file changes (modification time/size);
//! compiled matching patterns are kept by `pl_matching::cache` (PERF-SCALE Q8).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, FixedOffset, Utc};
use pl_authz::AuthUser;
use pl_authz::models::{CORRESPONDENT, DOCUMENT, DOCUMENT_TYPE, STORAGE_PATH, TAG};
use pl_authz::perms::{ObjRef, has_perms_owner_aware};
use pl_core::{ApiError, AppState, Drf, RequestContext};
use pl_matching::{Classifier, MatchDocument, Matchable};
use serde_json::{Value, json};

use crate::metadata::{conditional, lookup_pk};

type ApiResult<T> = Result<T, ApiError>;

fn model_file(state: &AppState) -> PathBuf {
    let c = state.config();
    pl_core::config::classifier_model_file(|k| c.env.get(k).map(str::to_string), &c.data_dir)
}

fn match_threshold(state: &AppState) -> f64 {
    state.config().env.get("PAPERLESS_CLASSIFIER_MATCH_THRESHOLD").and_then(|v| v.trim().parse().ok()).unwrap_or(0.3)
}

/// Loaded model in memory: re-read only if path, modification time or size of the
/// file change (PERF-SCALE Q8; previously loaded from disk and decrypted on every call).
struct CachedModel {
    path: PathBuf,
    stamp: (std::time::SystemTime, u64),
    model: Arc<pl_classifier::DocumentClassifier>,
}

static MODEL_CACHE: Mutex<Option<CachedModel>> = Mutex::new(None);

/// Modification time + size; `None` = no file (then no classifier, as upstream).
fn file_stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let m = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((m.modified().ok()?, m.len()))
}

/// Model with threshold `PAPERLESS_CLASSIFIER_MATCH_THRESHOLD` (like
/// `pl_consumer::native::ThresholdClassifier`, but on the shared model).
struct SharedClassifier {
    model: Arc<pl_classifier::DocumentClassifier>,
    threshold: f64,
}

impl Classifier for SharedClassifier {
    fn predict_correspondent(&self, content: &str) -> Option<i64> {
        self.model.predict_correspondent(content, self.threshold)
    }
    fn predict_document_type(&self, content: &str) -> Option<i64> {
        self.model.predict_document_type(content, self.threshold)
    }
    fn predict_tags(&self, content: &str) -> Vec<i64> {
        self.model.predict_tags(content)
    }
    fn predict_storage_path(&self, content: &str) -> Option<i64> {
        self.model.predict_storage_path(content, self.threshold)
    }
}

/// `load_classifier()`: missing file → `None`, error → warning + `None`. Via
/// [`MODEL_CACHE`] (same file = same model; result like a fresh load).
fn load_classifier(state: &AppState) -> Option<SharedClassifier> {
    let path = model_file(state);
    let threshold = match_threshold(state);
    let Some(stamp) = file_stamp(&path) else {
        if let Ok(mut g) = MODEL_CACHE.lock() {
            *g = None;
        }
        return None;
    };
    if let Ok(g) = MODEL_CACHE.lock()
        && let Some(c) = g.as_ref().filter(|c| c.path == path && c.stamp == stamp)
    {
        return Some(SharedClassifier { model: Arc::clone(&c.model), threshold });
    }
    let key = state.config().secret_key.as_bytes().to_vec();
    match pl_classifier::load_classifier(&path, &key, false) {
        Ok(Some(model)) => {
            let model = Arc::new(model);
            if let Ok(mut g) = MODEL_CACHE.lock() {
                *g = Some(CachedModel { path, stamp, model: Arc::clone(&model) });
            }
            Some(SharedClassifier { model, threshold })
        }
        Ok(None) => {
            if let Ok(mut g) = MODEL_CACHE.lock() {
                *g = None;
            }
            None
        }
        Err(e) => {
            tracing::warn!(target: "paperless.classifier", "Unknown error while loading document classification model: {e}");
            None
        }
    }
}

/// `settings.NUMBER_OF_SUGGESTED_DATES` (`PAPERLESS_NUMBER_OF_SUGGESTED_DATES`, Standard 3).
fn number_of_suggested_dates(state: &AppState) -> ApiResult<i64> {
    state
        .config()
        .env
        .int("PAPERLESS_NUMBER_OF_SUGGESTED_DATES")
        .map(|v| v.unwrap_or(3))
        .map_err(|e| ApiError::internal(format!("PAPERRUST_NUMBER_OF_SUGGESTED_DATES: {e}")))
}

/// `OcrConfig().language`: `ApplicationConfiguration.language or settings.OCR_LANGUAGE`.
async fn ocr_language(state: &AppState) -> ApiResult<String> {
    let app: Option<Option<String>> = sqlx::query_scalar("SELECT language FROM paperless_applicationconfiguration ORDER BY id LIMIT 1")
        .fetch_optional(state.db())
        .await?;
    Ok(match app.flatten().filter(|l| !l.is_empty()) {
        Some(l) => l,
        None => state.config().env.get("PAPERLESS_OCR_LANGUAGE").unwrap_or("eng").to_string(),
    })
}

/// `get_date_parser()` + `sorted({*islice(parse(filename, content), n)})` as `%Y-%m-%d`.
async fn suggested_dates(state: &AppState, filename: &str, content: &str, n: i64) -> ApiResult<Vec<String>> {
    if n <= 0 {
        return Ok(Vec::new());
    }
    let settings = pl_consumer::settings::ConsumerSettings::from_env().map_err(|e| ApiError::internal(e.0))?;
    let lang = ocr_language(state).await?;
    let now = Utc::now();
    let cfg = pl_matching::DateParserConfig {
        languages: pl_matching::dates::resolve_languages(settings.date_parser_languages.as_deref(), &lang),
        timezone_str: settings.time_zone.name().to_string(),
        ignore_dates: match &settings.ignore_dates_raw {
            Some(raw) => pl_matching::dates::parse_ignore_dates(raw, &settings.date_order, now),
            None => Default::default(),
        },
        reference_time: now.fixed_offset(),
        filename_date_order: settings.filename_date_order.clone(),
        content_date_order: settings.date_order.clone(),
    };
    let (filename, content) = (filename.to_string(), content.to_string());
    // DoS audit 2026-12: one slot per CPU thread, bounded wait, then 503
    crate::limits::spawn_gated(&crate::limits::SUGGESTIONS, "date parser", move || {
        let p = pl_matching::RegexDateParser::new(cfg);
        let set: BTreeSet<DateTime<FixedOffset>> = p.parse(&filename, &content).take(n as usize).collect();
        set.into_iter().map(|d| d.format("%Y-%m-%d").to_string()).collect()
    })
    .await
}

fn ids(v: Vec<&Matchable>) -> Value {
    Value::Array(v.into_iter().map(|m| Value::from(m.id)).collect())
}

/// `CACHE_50_MINUTES`.
const SUGGESTION_TTL: std::time::Duration = std::time::Duration::from_secs(50 * 60);
/// Maximum number of stored suggestions (oldest are evicted first).
const SUGGESTION_CACHE_MAX: usize = 4096;

/// `SuggestionCacheData` + PaperRust binding to document state, user and the user's candidates.
#[derive(Clone)]
struct CachedSuggestions {
    classifier_version: u32,
    classifier_hash: String,
    user_id: i64,
    doc_modified: DateTime<Utc>,
    number_of_dates: i64,
    /// [`Candidates::fingerprint`] at the time the suggestions were computed (audit PR-100)
    candidates: u64,
    suggestions: Value,
    expires: std::time::Instant,
}

/// What the suggestions of one answer are bound to (cache key and HTTP validator).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SuggestionKey {
    /// version and hash of the loaded model
    ident: (u32, String),
    user_id: i64,
    doc_modified: DateTime<Utc>,
    number_of_dates: i64,
    candidates: u64,
}

impl SuggestionKey {
    /// ETag value: classifier hash, date count, document change time, user and candidate
    /// fingerprint. A changed document, a revoked or changed candidate and another user all give
    /// a new validator (audit PR-100; upstream: classifier hash and date count only).
    fn etag(&self) -> String {
        format!(
            "{}:{}:{}:{}:{:016x}",
            self.ident.1,
            self.number_of_dates,
            self.doc_modified.timestamp_micros(),
            self.user_id,
            self.candidates
        )
    }
}

/// The matching candidates the user may see, per type (`matchables(…, Some(user))`).
struct Candidates {
    correspondents: Vec<Matchable>,
    tags: Vec<Matchable>,
    document_types: Vec<Matchable>,
    storage_paths: Vec<Matchable>,
}

impl Candidates {
    /// Hash over everything matching reads from the candidates (ids, names, patterns, algorithm).
    /// Changes whenever a candidate is added, removed, hidden from the user or edited. Stable within
    /// one build of the server; after an update a client simply gets a fresh 200 once.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (kind, list) in [&self.correspondents, &self.tags, &self.document_types, &self.storage_paths].into_iter().enumerate() {
            kind.hash(&mut h);
            list.len().hash(&mut h);
            for m in list {
                m.id.hash(&mut h);
                m.name.hash(&mut h);
                m.match_text.hash(&mut h);
                m.matching_algorithm.hash(&mut h);
                m.is_insensitive.hash(&mut h);
            }
        }
        h.finish()
    }
}

static SUGGESTION_CACHE: Mutex<Option<std::collections::HashMap<i64, CachedSuggestions>>> = Mutex::new(None);

/// Version and hash of the loaded model (`CLASSIFIER_VERSION_KEY`, `CLASSIFIER_HASH_KEY`).
fn classifier_identity(c: &SharedClassifier) -> Option<(u32, String)> {
    Some((c.model.format_version, c.model.last_auto_type_hash.clone()?))
}

/// `get_suggestion_cache`. Unlike upstream's `refresh_suggestions_cache` a hit does **not** extend
/// the entry: it lives 50 minutes from the moment it was computed, so nothing stale can be kept
/// alive by being requested (audit PR-100). The entry only matches with the same candidates
/// ([`Candidates::fingerprint`]), so an id the user may no longer see is never served from here.
fn get_suggestion_cache(doc_id: i64, key: &SuggestionKey) -> Option<Value> {
    let g = SUGGESTION_CACHE.lock().ok()?;
    let map = g.as_ref()?;
    let now = std::time::Instant::now();
    let hit = map.get(&doc_id).filter(|c| {
        c.expires > now
            && c.classifier_version == key.ident.0
            && c.classifier_hash == key.ident.1
            && c.user_id == key.user_id
            && c.doc_modified == key.doc_modified
            && c.number_of_dates == key.number_of_dates
            && c.candidates == key.candidates
    })?;
    Some(hit.suggestions.clone())
}

/// `set_suggestions_cache(document_id, suggestions, classifier)` (without classifier: nothing).
fn set_suggestions_cache(doc_id: i64, key: Option<&SuggestionKey>, v: &Value) {
    let Some(key) = key else { return };
    let Ok(mut g) = SUGGESTION_CACHE.lock() else { return };
    let map = g.get_or_insert_with(std::collections::HashMap::new);
    let now = std::time::Instant::now();
    if map.len() >= SUGGESTION_CACHE_MAX {
        map.retain(|_, c| c.expires > now);
        if map.len() >= SUGGESTION_CACHE_MAX {
            map.clear();
        }
    }
    map.insert(
        doc_id,
        CachedSuggestions {
            classifier_version: key.ident.0,
            classifier_hash: key.ident.1.clone(),
            user_id: key.user_id,
            doc_modified: key.doc_modified,
            number_of_dates: key.number_of_dates,
            candidates: key.candidates,
            suggestions: v.clone(),
            expires: now + SUGGESTION_TTL,
        },
    );
}

/// GET /api/documents/{id}/suggestions/
///
/// Order (audits PR-098, PR-100): object permission on the **root** document first, then the
/// candidates the user may see, and only then the conditional answer. upstream evaluates
/// `condition()` with a validator made of classifier hash and date count before anything else, so a
/// client could keep getting 304 after the document changed or after a candidate was hidden from it.
pub async fn suggestions(
    State(state): State<AppState>,
    ctx: RequestContext,
    auth: AuthUser,
    Path(pk): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let user = auth.require_model_perms(&DOCUMENT)?.clone();
    let indent = ctx.negotiation.indent;
    let db = state.db();
    // get_object_or_404(Document.objects…, pk=pk)
    let Some(pk) = lookup_pk(&pk)? else { return Err(ApiError::not_found_model("Document")) };
    let Some(doc) = pl_files::db::load_doc(db, pk, false).await? else {
        return Err(ApiError::not_found_model("Document"));
    };
    // has_perms_owner_aware(user, "change_document", …) on the root document: a version keeps the
    // owner it had before it was merged, the rights of the document are those of its root (PR-098).
    let root = pl_files::resolve::root_of(db, &doc).await?;
    if !has_perms_owner_aware(db, Some(&user), "change_document", &DOCUMENT, ObjRef { id: root.id, owner_id: root.owner_id }).await? {
        let denied = ApiError::django_text(StatusCode::FORBIDDEN, "Insufficient permissions").into_response();
        return Ok(pl_files::conditional::finish(denied, &method, None, None));
    }
    let mut conn = db.acquire().await?;
    let Some(row) = pl_consumer::db::load_document(&mut conn, pk).await? else {
        return Err(ApiError::not_found_model("Document"));
    };
    let candidates = Candidates {
        correspondents: pl_consumer::db::matchables(&mut conn, &CORRESPONDENT, "Correspondent", Some(&user)).await?,
        tags: pl_consumer::db::matchables(&mut conn, &TAG, "Tag", Some(&user)).await?,
        document_types: pl_consumer::db::matchables(&mut conn, &DOCUMENT_TYPE, "DocumentType", Some(&user)).await?,
        storage_paths: pl_consumer::db::matchables(&mut conn, &STORAGE_PATH, "StoragePath", Some(&user)).await?,
    };
    // FINDINGS B2: do not hold the connection while the classifier is loaded and data is searched
    // (`suggested_dates` → `ocr_language` fetches its own connection from the pool).
    drop(conn);
    let classifier = {
        let st = state.clone();
        crate::limits::spawn_gated(&crate::limits::SUGGESTIONS, "classifier", move || load_classifier(&st)).await?
    };
    let n = number_of_suggested_dates(&state)?;
    let key = classifier.as_ref().and_then(classifier_identity).map(|ident| SuggestionKey {
        ident,
        user_id: user.id,
        doc_modified: row.modified,
        number_of_dates: n,
        candidates: candidates.fingerprint(),
    });
    // `suggestions_etag`: only with a model of the current format version (as upstream: no
    // classifier → no validator). No Last-Modified: the training time of the model says nothing
    // about the document or the user's candidates (Known differences 15).
    let etag = key.as_ref().filter(|k| k.ident.0 == pl_classifier::FORMAT_VERSION).map(SuggestionKey::etag);
    Ok(conditional(&method, &headers, etag, None, || async move {
        view(&state, row, classifier, key, n, candidates).await.map(|body| Drf::ok(body).indent(indent).into_response())
    })
    .await)
}

/// The suggestions for an authorised request (cache, date parser, matching).
async fn view(
    state: &AppState,
    row: pl_consumer::db::DocRow,
    classifier: Option<SharedClassifier>,
    key: Option<SuggestionKey>,
    n: i64,
    candidates: Candidates,
) -> ApiResult<Value> {
    let db = state.db();
    let doc_id = row.id;
    if let Some(key) = &key
        && let Some(cached) = get_suggestion_cache(doc_id, key)
    {
        return Ok(cached);
    }
    let dates = suggested_dates(state, row.filename.as_deref().unwrap_or(""), &row.content, n).await?;
    let mut conn = db.acquire().await?;
    let effective = pl_consumer::workflows::effective_content(&mut conn, &row).await?;
    let filename_for_repr = row.title.clone();
    let inst = pl_consumer::docops::DocInstance::from_db(row);
    let display = inst.repr(&mut conn).await.unwrap_or(filename_for_repr);
    drop(conn);
    let md = MatchDocument { effective_content: Some(effective), display };
    // without await (the classifier is not Send/Sync across await points)
    let un = |e: pl_matching::matching::UnsupportedMatchingAlgorithm| ApiError::internal(e.to_string());
    let (correspondents, tags, document_types, storage_paths) = {
        let cls = classifier.as_ref().map(|c| c as &dyn Classifier);
        (
            ids(pl_matching::matching::match_correspondents(&md, &candidates.correspondents, cls).map_err(un)?),
            ids(pl_matching::matching::match_tags(&md, &candidates.tags, cls).map_err(un)?),
            ids(pl_matching::matching::match_document_types(&md, &candidates.document_types, cls).map_err(un)?),
            ids(pl_matching::matching::match_storage_paths(&md, &candidates.storage_paths, cls).map_err(un)?),
        )
    };

    let resp = json!({
        "correspondents": correspondents,
        "tags": tags,
        "document_types": document_types,
        "storage_paths": storage_paths,
        "dates": dates,
    });
    // Cache the suggestions for later (bound to classifier, document state, user and candidates)
    set_suggestions_cache(doc_id, key.as_ref(), &resp);
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: i64) -> Matchable {
        Matchable {
            id,
            class_name: "Tag".into(),
            name: format!("t{id}"),
            match_text: "x".into(),
            matching_algorithm: 1,
            is_insensitive: true,
        }
    }

    fn cands(tags: &[i64]) -> Candidates {
        Candidates {
            correspondents: vec![cand(1)],
            tags: tags.iter().map(|i| cand(*i)).collect(),
            document_types: vec![],
            storage_paths: vec![],
        }
    }

    fn key(hash: &str, user: i64, t: DateTime<Utc>, n: i64, c: &Candidates) -> SuggestionKey {
        SuggestionKey { ident: (1, hash.to_string()), user_id: user, doc_modified: t, number_of_dates: n, candidates: c.fingerprint() }
    }

    #[test]
    fn suggestion_cache_rules() {
        let t = Utc::now();
        let c = cands(&[1, 2]);
        let k = key("abc", 2, t, 3, &c);
        let v = json!({"tags": [1]});
        set_suggestions_cache(-7, Some(&k), &v);
        assert_eq!(get_suggestion_cache(-7, &k), Some(v.clone()));
        // different hash / user / document state / date count → no hit
        assert_eq!(get_suggestion_cache(-7, &key("x", 2, t, 3, &c)), None);
        assert_eq!(get_suggestion_cache(-7, &key("abc", 3, t, 3, &c)), None);
        assert_eq!(get_suggestion_cache(-7, &key("abc", 2, t + chrono::Duration::seconds(1), 3, &c)), None);
        assert_eq!(get_suggestion_cache(-7, &key("abc", 2, t, 4, &c)), None);
        // without a classifier nothing is stored
        set_suggestions_cache(-8, None, &v);
        assert_eq!(get_suggestion_cache(-8, &k), None);
    }

    /// PR-100: a candidate the user may no longer see changes the cache key and the HTTP validator.
    #[test]
    fn revoked_candidate_invalidates_cache_and_etag() {
        let t = Utc::now();
        let before = cands(&[1, 2]);
        let after = cands(&[1]);
        assert_ne!(before.fingerprint(), after.fingerprint());
        assert_eq!(before.fingerprint(), cands(&[1, 2]).fingerprint());
        // an edited pattern counts too
        let mut edited = cands(&[1, 2]);
        edited.tags[1].match_text = "y".into();
        assert_ne!(before.fingerprint(), edited.fingerprint());
        // same id in another type is another candidate set
        let moved =
            Candidates { correspondents: vec![], tags: vec![cand(1), cand(1), cand(2)], document_types: vec![], storage_paths: vec![] };
        assert_ne!(before.fingerprint(), moved.fingerprint());

        let (kb, ka) = (key("abc", 2, t, 3, &before), key("abc", 2, t, 3, &after));
        set_suggestions_cache(-9, Some(&kb), &json!({"tags": [1, 2]}));
        assert_eq!(get_suggestion_cache(-9, &ka), None);
        assert_ne!(kb.etag(), ka.etag());
        // a document change and another user give new validators as well
        assert_ne!(kb.etag(), key("abc", 2, t + chrono::Duration::microseconds(1), 3, &before).etag());
        assert_ne!(kb.etag(), key("abc", 5, t, 3, &before).etag());
        assert_eq!(kb.etag(), key("abc", 2, t, 3, &cands(&[1, 2])).etag());
    }

    /// PR-100: a hit does not prolong the entry.
    #[test]
    fn cache_hit_does_not_extend_lifetime() {
        let t = Utc::now();
        let c = cands(&[1]);
        let k = key("ttl", 2, t, 3, &c);
        set_suggestions_cache(-10, Some(&k), &json!({}));
        let expires = |id: i64| SUGGESTION_CACHE.lock().unwrap().as_ref().and_then(|m| m.get(&id).map(|c| c.expires));
        let first = expires(-10).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(get_suggestion_cache(-10, &k).is_some());
        assert_eq!(expires(-10), Some(first));
    }
}
