// upstream: src/documents/views.py@v3.4.2 (BulkDownloadView.post, DocumentSelectionMixin._resolve_document_ids)
//           src/documents/serialisers.py@v3.4.2 (DocumentListSerializer, DocumentSelectionSerializer,
//           BulkDownloadSerializer)
//           src/documents/bulk_download.py@v3.4.2 (strategies, _filename_only, _formatted_filepath)
//           rest_framework 3.18 (fields.py: ListField, IntegerField, BooleanField, ChoiceField,
//           DictField; serializers.py: to_internal_value / errors; parsers.py: JSONParser)

use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use pl_authz::perms::VIEW_DOCUMENTS_PERMISSIONS;
use pl_authz::{AuthError, AuthUser, User};
use pl_core::AppState;
use serde_json::{Map, Value, json};

use crate::compat;
use crate::db::{self, DocRow};
use crate::docfile::{self, Ctx};
use crate::naming;
use crate::perms;
use crate::resolve;
use crate::serve::{self, TempGuard};
use crate::zipw::{self, Method, ZipWriter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Archive,
    Originals,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Deflated,
    Bzip2,
    Lzma,
}

/// Compression choices PaperRust cannot produce: the choice name. Since audit PR-126 the ZIP
/// writer knows all four upstream methods (`ZIP_STORED`, `ZIP_DEFLATED`, `ZIP_BZIP2`,
/// `ZIP_LZMA`), so this is `None` for every choice.
pub fn unsupported_compression(c: Compression) -> Option<&'static str> {
    match c {
        Compression::None | Compression::Deflated | Compression::Bzip2 | Compression::Lzma => None,
    }
}

/// 400 body for [`unsupported_compression`] (DRF field-error shape).
pub fn unsupported_compression_error(name: &str) -> serde_json::Value {
    serde_json::json!({"compression": [format!("\"{name}\" is not supported by PaperRust. Use \"none\" or \"deflated\".")]})
}

/// `DocumentSelectionMixin._resolve_document_ids` for `all=true` (set by pl-server: pl-files
/// cannot depend on pl-documents).
#[derive(Clone)]
pub struct SelectionResolver(pub std::sync::Arc<SelectionResolveFn>);

/// `(state, user, filters, excluded_documents) -> ids`.
pub type SelectionResolveFn = dyn Fn(
        AppState,
        User,
        Option<serde_json::Map<String, Value>>,
        Vec<i64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<i64>, pl_core::ApiError>> + Send>>
    + Send
    + Sync;

#[derive(Debug)]
pub struct Validated {
    pub documents: Option<Vec<i64>>,
    pub all: bool,
    pub excluded: Vec<i64>,
    /// `filters` (dict) for `all=true`.
    pub filters: Option<serde_json::Map<String, Value>>,
    pub content: Content,
    pub compression: Compression,
    pub follow_formatting: bool,
}

/// Python `str(value)` / `type(value).__name__` for JSON input (for DRF messages).
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                if f.fract() == 0.0 && f.abs() < 1e16 { format!("{f:.1}") } else { format!("{f}") }
            } else {
                n.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// DRF `IntegerField.to_internal_value`.
fn drf_int(v: &Value) -> Result<i64, &'static str> {
    if v.is_null() {
        return Err("This field may not be null.");
    }
    if let Value::String(s) = v
        && s.chars().count() > 1000
    {
        return Err("String value too large.");
    }
    let s = py_str(v);
    // re_decimal = r'\.0*\s*$'
    let stripped = match s.rfind('.') {
        Some(i) if s[i + 1..].trim_end().chars().all(|c| c == '0') => s[..i].to_string(),
        _ => s.clone(),
    };
    match resolve::py_int(&stripped) {
        Ok(Some(i)) => Ok(i),
        _ => Err("A valid integer is required."),
    }
}

/// DRF `ListField(child=IntegerField())`. Errors as DRF renders them.
pub fn drf_int_list(v: &Value) -> Result<Vec<i64>, Value> {
    if v.is_null() {
        return Err(json!(["This field may not be null."]));
    }
    let Value::Array(items) = v else {
        return Err(json!([format!("Expected a list of items but got type \"{}\".", py_type(v))]));
    };
    let mut out = Vec::with_capacity(items.len());
    let mut errors = Map::new();
    for (i, item) in items.iter().enumerate() {
        match drf_int(item) {
            Ok(n) => out.push(n),
            Err(e) => {
                errors.insert(i.to_string(), json!([e]));
            }
        }
    }
    if errors.is_empty() { Ok(out) } else { Err(Value::Object(errors)) }
}

/// DRF `BooleanField.to_internal_value`.
pub fn drf_bool(v: &Value) -> Result<bool, Value> {
    match v {
        Value::Null => Err(json!(["This field may not be null."])),
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => match n.as_f64() {
            Some(1.0) => Ok(true),
            Some(0.0) => Ok(false),
            _ => Err(json!(["Must be a valid boolean."])),
        },
        Value::String(s) => match s.to_lowercase().as_str() {
            "t" | "y" | "yes" | "true" | "on" | "1" => Ok(true),
            "f" | "n" | "no" | "false" | "off" | "0" => Ok(false),
            _ => Err(json!(["Must be a valid boolean."])),
        },
        _ => Err(json!(["Must be a valid boolean."])),
    }
}

/// DRF `ChoiceField.to_internal_value` (choices compared via `str(data)`).
fn drf_choice<'a>(v: &Value, choices: &[&'a str]) -> Result<&'a str, Value> {
    if v.is_null() {
        return Err(json!(["This field may not be null."]));
    }
    let s = py_str(v);
    match choices.iter().find(|c| **c == s) {
        Some(c) => Ok(c),
        None => Err(json!([format!("\"{s}\" is not a valid choice.")])),
    }
}

pub enum ValidationOutcome {
    Ok(Validated),
    Errors(Value),
}

/// `BulkDownloadSerializer(data=...).is_valid()` – field order: documents, all, filters,
/// excluded_documents, content, compression, follow_formatting; then `validate()`.
pub async fn validate(db: &sqlx::PgPool, data: &Value) -> Result<ValidationOutcome, sqlx::Error> {
    let Value::Object(obj) = data else {
        let msg = if data.is_null() {
            "No data provided".to_string()
        } else {
            format!("Invalid data. Expected a dictionary, but got {}.", py_type(data))
        };
        return Ok(ValidationOutcome::Errors(json!({ "non_field_errors": [msg] })));
    };
    let mut errors = Map::new();

    let mut documents = None;
    if let Some(v) = obj.get("documents") {
        match drf_int_list(v) {
            Ok(ids) => {
                // validate_documents -> _validate_document_id_list
                let n = db::count_existing(db, &ids).await?;
                if n as usize != ids.len() {
                    errors.insert("documents".into(), json!(["Some documents in documents don't exist or were specified twice."]));
                } else {
                    documents = Some(ids);
                }
            }
            Err(e) => {
                errors.insert("documents".into(), e);
            }
        }
    }
    let mut all = false;
    if let Some(v) = obj.get("all") {
        match drf_bool(v) {
            Ok(b) => all = b,
            Err(e) => {
                errors.insert("all".into(), e);
            }
        }
    }
    let mut filters = None;
    if let Some(v) = obj.get("filters") {
        match v {
            Value::Object(m) => filters = Some(m.clone()),
            Value::Null => {
                errors.insert("filters".into(), json!(["This field may not be null."]));
            }
            other => {
                errors.insert("filters".into(), json!([format!("Expected a dictionary of items but got type \"{}\".", py_type(other))]));
            }
        }
    }
    let mut excluded = Vec::new();
    if let Some(v) = obj.get("excluded_documents") {
        match drf_int_list(v) {
            Ok(ids) => excluded = ids,
            Err(e) => {
                errors.insert("excluded_documents".into(), e);
            }
        }
    }
    let mut content = Content::Archive;
    if let Some(v) = obj.get("content") {
        match drf_choice(v, &["archive", "originals", "both"]) {
            Ok("originals") => content = Content::Originals,
            Ok("both") => content = Content::Both,
            Ok(_) => content = Content::Archive,
            Err(e) => {
                errors.insert("content".into(), e);
            }
        }
    }
    let mut compression = Compression::None;
    if let Some(v) = obj.get("compression") {
        match drf_choice(v, &["none", "deflated", "bzip2", "lzma"]) {
            Ok("deflated") => compression = Compression::Deflated,
            Ok("bzip2") => compression = Compression::Bzip2,
            Ok("lzma") => compression = Compression::Lzma,
            Ok(_) => compression = Compression::None,
            Err(e) => {
                errors.insert("compression".into(), e);
            }
        }
    }
    let mut follow_formatting = false;
    if let Some(v) = obj.get("follow_formatting") {
        match drf_bool(v) {
            Ok(b) => follow_formatting = b,
            Err(e) => {
                errors.insert("follow_formatting".into(), e);
            }
        }
    }
    if !errors.is_empty() {
        return Ok(ValidationOutcome::Errors(Value::Object(errors)));
    }

    // DocumentSelectionSerializer.validate
    if !all {
        if !excluded.is_empty() {
            return Ok(ValidationOutcome::Errors(json!({
                "non_field_errors": ["excluded_documents is only supported when all is true."]
            })));
        }
        if documents.is_none() {
            return Ok(ValidationOutcome::Errors(json!({
                "non_field_errors": ["documents is required unless all is true."]
            })));
        }
    }
    Ok(ValidationOutcome::Ok(Validated { documents, all, excluded, filters, content, compression, follow_formatting }))
}

/// DRF media type check for `JSONParser` (`media_type_matches("application/json", ct)`).
fn is_json_content_type(ct: &str) -> bool {
    let main = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let (t, s) = main.split_once('/').unwrap_or((main.as_str(), ""));
    (t == "application" || t == "*") && (s == "json" || s == "*")
}

/// One entry to add: source path, archive name.
struct Planned {
    src: Option<PathBuf>,
    name: String,
    /// Source lies in the archive directory (else: originals directory).
    archive: bool,
}

/// `BulkArchiveStrategy.make_unique_filename`: first `counter` (0, 1, 2, …) whose public file
/// name is not in the archive yet.
///
/// Upstream starts at 0 for every document, which is quadratic for many documents with the same
/// public name (audit PR-125). Names are only ever added, so for one `(folder, name, extension)`
/// every counter below the last one handed out is still taken: the search continues there and
/// yields the same names with linear work.
#[derive(Default)]
struct UniqueNames {
    /// Normalized names already in the archive (`zipf.namelist()`).
    taken: std::collections::HashSet<String>,
    /// Next counter to try per `(folder, document string, extension)`.
    next: std::collections::HashMap<(&'static str, String, &'static str), u32>,
}

impl UniqueNames {
    fn unique(&mut self, folder: &'static str, doc_str: &str, ext: &'static str) -> String {
        let counter = self.next.entry((folder, doc_str.to_string(), ext)).or_insert(0);
        loop {
            let candidate = format!("{folder}{}", naming::public_filename(doc_str, ext, *counter));
            *counter = counter.saturating_add(1);
            // Review 1 N10: `filename in zipf.namelist()` compares normalized names
            if !name_taken(&self.taken, &candidate) {
                break candidate;
            }
        }
    }

    fn insert(&mut self, name: &str) {
        self.taken.insert(zipw::normalize_arcname(name));
    }
}

/// `BulkArchiveStrategy.make_unique_filename` + `add_document` for all docs, in order.
async fn plan(cx: Ctx<'_>, docs: &[DocRow], content: Content, follow_formatting: bool) -> Result<Vec<Planned>, sqlx::Error> {
    let mut out: Vec<Planned> = Vec::new();
    let mut names = UniqueNames::default();
    // `Document.file_type` per MIME type, resolved once (`image/tiff` asks the app config).
    let mut extensions: std::collections::HashMap<String, &'static str> = std::collections::HashMap::new();

    for doc in docs {
        let context = resolve::root_of(cx.db, doc).await?;
        // (archive?, folder)
        let mut parts: Vec<(bool, &'static str)> = Vec::new();
        match content {
            Content::Originals => parts.push((false, "")),
            Content::Archive => parts.push((doc.has_archive_version(), "")),
            Content::Both => {
                if doc.has_archive_version() {
                    parts.push((true, "archive/"));
                }
                parts.push((false, "originals/"));
            }
        }
        for (archive, folder) in parts {
            let src = if archive { docfile::archive_path(cx, doc) } else { docfile::source_path(cx, doc).await? };
            let name = if follow_formatting {
                // _formatted_filepath: Path(folder) / (archive_filename | filename)
                let f = if archive && doc.has_archive_version() {
                    doc.archive_filename.clone().unwrap_or_default()
                } else {
                    doc.filename.clone().unwrap_or_default()
                };
                let joined = if folder.is_empty() { f } else { format!("{folder}{f}") };
                zipw::normalize_arcname(&joined)
            } else {
                // `get_public_filename(archive, counter)`, same parts as `docfile::public_filename`
                let ext = if archive {
                    ".pdf"
                } else {
                    match extensions.get(&doc.mime_type) {
                        Some(e) => *e,
                        None => {
                            let e = docfile::file_type(cx, &doc.mime_type).await?;
                            extensions.insert(doc.mime_type.clone(), e);
                            e
                        }
                    }
                };
                let doc_str = naming::document_str(context.created, context.correspondent.as_deref(), &context.title);
                names.unique(folder, &doc_str, ext)
            };
            names.insert(&name);
            out.push(Planned { src, name, archive });
        }
    }
    Ok(out)
}

/// `filename in zipf.namelist()`: the stored names are normalized, so is the candidate.
fn name_taken(names: &std::collections::HashSet<String>, candidate: &str) -> bool {
    names.contains(&zipw::normalize_arcname(candidate))
}

/// POST /api/documents/bulk_download/
pub async fn bulk_download(State(state): State<AppState>, headers: HeaderMap, auth: Result<AuthUser, AuthError>, body: Bytes) -> Response {
    // initial(): IsAuthenticated + ViewDocumentsPermissions (POST -> documents.view_document)
    let auth = match auth {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = auth.require_perms_by_method(VIEW_DOCUMENTS_PERMISSIONS) {
        return e.into_response();
    }
    handle(&state, &headers, auth.user(), &body).await
}

async fn handle(state: &AppState, headers: &HeaderMap, user: &User, body: &[u8]) -> Response {
    let cx = Ctx::new(state);
    let db = cx.db;

    // request.data (JSONParser only)
    let data: Value = if body.is_empty() {
        json!({})
    } else {
        let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !is_json_content_type(ct) {
            return compat::drf_detail(StatusCode::UNSUPPORTED_MEDIA_TYPE, &format!("Unsupported media type \"{ct}\" in request."));
        }
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => {
                return compat::drf_detail(StatusCode::BAD_REQUEST, &format!("JSON parse error - {e}"));
            }
        }
    };

    let v = match validate(db, &data).await {
        Ok(ValidationOutcome::Ok(v)) => v,
        Ok(ValidationOutcome::Errors(e)) => return compat::drf_json(StatusCode::BAD_REQUEST, &e),
        Err(e) => return compat::internal("bulk validate", e),
    };
    // All four upstream choices are produced since audit PR-126; the check stays for a build
    // that should ever lack a codec again.
    if let Some(name) = unsupported_compression(v.compression) {
        return compat::drf_json(StatusCode::BAD_REQUEST, &unsupported_compression_error(name));
    }
    // `all=true`: `_resolve_document_ids` over the filter dict (resolver from pl-documents,
    // installed by pl-server; docs/STANDALONE-GAPS.md §4.1).
    let ids = if v.all {
        // pl-server always installs the resolver; without it the server is misconfigured (500).
        let Some(SelectionResolver(r)) = state.service::<SelectionResolver>() else {
            return compat::internal("bulk download", "selection resolver for all=true not installed");
        };
        match r(state.clone(), user.clone(), v.filters.clone(), v.excluded.clone()).await {
            Ok(ids) => ids,
            Err(e) => return e.into_response(),
        }
    } else {
        v.documents.clone().unwrap_or_default()
    };

    let result = async {
        let docs = db::load_docs_ordered(db, &ids).await?;
        let doc_ids: Vec<i64> = docs.iter().map(|d| d.id).collect();
        if perms::any_not_permitted(db, user, &doc_ids).await? {
            return Ok::<_, sqlx::Error>(Err(compat::insufficient_permissions()));
        }
        let mut versioned = Vec::with_capacity(docs.len());
        for d in &docs {
            let root = resolve::root_of(db, d).await?;
            versioned.push(db::latest_version(db, &root, false).await?);
        }
        Ok(Ok(plan(cx, &versioned, v.content, v.follow_formatting).await?))
    }
    .await;
    let planned = match result {
        Ok(Ok(p)) => p,
        Ok(Err(r)) => return r,
        Err(e) => return compat::internal("bulk plan", e),
    };

    let method = match v.compression {
        Compression::None => Method::Stored,
        Compression::Deflated => Method::Deflated,
        Compression::Bzip2 => Method::Bzip2,
        Compression::Lzma => Method::Lzma,
    };
    // Resource budget (audit PR-122): a slot per archive that exists in SCRATCH_DIR, held until
    // the response body is dropped, and a size limit per archive.
    let budget = Budget::current();
    let slot = match tokio::time::timeout(SLOT_WAIT, slots().acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        // closed semaphore (never happens) or still busy after the wait
        Ok(Err(_)) | Err(_) => return busy_response(),
    };
    let roots = Roots { originals: cx.cfg.originals_dir.clone(), archive: cx.cfg.archive_dir.clone() };
    let scratch = cx.cfg.scratch_dir.clone();
    let tz = cx.cfg.tz;
    // The task owns the slot and gives it back with the archive: when the request is cancelled
    // while it runs, tokio drops the result, which removes the file and frees the slot.
    let built =
        tokio::task::spawn_blocking(move || build_zip(planned, method, &scratch, tz, &roots, budget.max_bytes).map(|b| (b, slot))).await;
    let (built, slot) = match built {
        Ok(Ok(v)) => v,
        Ok(Err(BuildError::TooLarge { total, limit })) => {
            tracing::warn!(total, limit, "bulk download refused: selection exceeds PAPERRUST_BULK_DOWNLOAD_MAX_BYTES");
            return compat::drf_json(StatusCode::BAD_REQUEST, &too_large_error(limit));
        }
        Ok(Err(BuildError::Io(e))) => return compat::internal("bulk zip", e),
        Err(e) => return compat::internal("bulk zip task", e),
    };
    let BuiltZip { file, guard, len } = built;
    let file = tokio::fs::File::from_std(file);
    let mut r = Response::new(serve::file_body_guarded(file, (guard, slot)));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment; filename=\"documents.zip\""));
    r
}

// ---------------------------------------------------------------------------------------------
// Resource budget of bulk downloads (audit PR-122, docs/contract/pl-files.md Known difference 13).
//
// Every bulk download materializes its whole archive in SCRATCH_DIR, the directory the ingest
// works in as well. Without a limit, a few parallel downloads of a large selection fill that
// disk. Budget: at most `PAPERRUST_BULK_DOWNLOAD_MAX_PARALLEL` archives exist at a time (being
// built or streamed), each of at most `PAPERRUST_BULK_DOWNLOAD_MAX_BYTES` of source files, so
// the scratch space used by bulk downloads is bounded by their product.
// ---------------------------------------------------------------------------------------------

/// Default for `PAPERRUST_BULK_DOWNLOAD_MAX_PARALLEL`.
pub const DEFAULT_MAX_PARALLEL: usize = 2;
/// Default for `PAPERRUST_BULK_DOWNLOAD_MAX_BYTES` (8 GiB of source files per archive).
pub const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// How long a request waits for a free slot before it is answered 503.
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    /// Sum of the source file sizes one archive may have; `0` = unlimited.
    max_bytes: u64,
}

impl Budget {
    fn current() -> Budget {
        Budget { max_bytes: parse_limit(pl_core::config::var("PAPERRUST_BULK_DOWNLOAD_MAX_BYTES").as_deref(), DEFAULT_MAX_BYTES) }
    }
}

/// Non-negative integer setting; missing, empty or invalid → `default`.
fn parse_limit(value: Option<&str>, default: u64) -> u64 {
    value.map(str::trim).filter(|s| !s.is_empty()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(default)
}

/// Process-wide slots for archives in SCRATCH_DIR (size fixed at the first bulk download).
fn slots() -> std::sync::Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SLOTS
        .get_or_init(|| {
            let n = parse_limit(pl_core::config::var("PAPERRUST_BULK_DOWNLOAD_MAX_PARALLEL").as_deref(), DEFAULT_MAX_PARALLEL as u64);
            let n = usize::try_from(n).unwrap_or(DEFAULT_MAX_PARALLEL).clamp(1, 64);
            std::sync::Arc::new(tokio::sync::Semaphore::new(n))
        })
        .clone()
}

/// 400 body for a selection above the size limit (DRF shape).
pub fn too_large_error(limit: u64) -> Value {
    json!({"non_field_errors": [format!(
        "The selected documents exceed the bulk download limit of {limit} bytes (PAPERRUST_BULK_DOWNLOAD_MAX_BYTES). Select fewer documents."
    )]})
}

/// 503 while all slots stay busy.
fn busy_response() -> Response {
    let mut r = compat::drf_detail(StatusCode::SERVICE_UNAVAILABLE, "Too many bulk downloads are in progress. Try again later.");
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
    r
}

/// The media directories the sources must really lie in (audit PR-123).
struct Roots {
    originals: PathBuf,
    archive: PathBuf,
}

/// A finished archive. Field order matters: on drop the handle is closed before the guard
/// removes the file (an open file cannot be removed on Windows).
struct BuiltZip {
    file: std::fs::File,
    /// Removes the archive when dropped. It travels with the file from the blocking task to the
    /// response body, so there is no moment in which a cancelled request leaves the archive
    /// behind (audit PR-121); on Unix it is already unlinked and the guard is empty.
    guard: TempGuard,
    len: u64,
}

#[derive(Debug)]
enum BuildError {
    TooLarge { total: u64, limit: u64 },
    Io(std::io::Error),
}

impl From<std::io::Error> for BuildError {
    fn from(e: std::io::Error) -> Self {
        BuildError::Io(e)
    }
}

/// New temp file that only the service account can read from its first byte on (audit PR-120:
/// SCRATCH_DIR may be shared and the umask is usually 022). Windows: the file inherits the ACL
/// of SCRATCH_DIR, like the scratch directories of pl-pdfops.
fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    o.open(path)
}

/// Write the archive into a temp file in SCRATCH_DIR, rewind it and hand it back.
fn build_zip(
    planned: Vec<Planned>,
    method: Method,
    scratch_dir: &std::path::Path,
    tz: chrono_tz::Tz,
    roots: &Roots,
    max_bytes: u64,
) -> Result<BuiltZip, BuildError> {
    use std::io::{Seek, SeekFrom};
    // Budget first, before anything is written: sum of the source sizes.
    let mut sources = Vec::with_capacity(planned.len());
    let mut total: u64 = 0;
    for p in planned {
        let Some(src) = p.src else {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "path rejected").into());
        };
        // Missing source files are an error (500 upstream, exception in `zipf.write`).
        total = total.saturating_add(std::fs::metadata(&src)?.len());
        if max_bytes != 0 && total > max_bytes {
            return Err(BuildError::TooLarge { total, limit: max_bytes });
        }
        // PR-123: a stored name that leaves its media directory through a link is not exported.
        let root = if p.archive { &roots.archive } else { &roots.originals };
        if !serve::is_within(root, &src)? {
            tracing::warn!(path = %src.display(), "bulk download: refusing a file that leaves its media directory through a link");
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "path rejected").into());
        }
        sources.push((src, p.name));
    }
    std::fs::create_dir_all(scratch_dir)?;
    let path = scratch_dir.join(format!("tmp{}-compressed-archive", uuid::Uuid::new_v4().simple()));
    let file = create_private_file(&path)?;
    // From here on every exit removes the file: `z` (declared later) is dropped first and
    // closes the handle, then the guard deletes.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut guard = TempGuard(Some(path.clone()));
    let mut z = ZipWriter::new(file, method, tz);
    for (src, name) in sources {
        z.write_file(&src, &name)?;
    }
    let mut file = z.finish()?;
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    // Unix: unlink now like upstream (the open handle keeps the data); elsewhere, or if the
    // unlink fails, the guard removes the file when the response body or an unused result is
    // dropped.
    #[cfg(unix)]
    {
        if std::fs::remove_file(&path).is_ok() {
            guard.0 = None;
        }
    }
    Ok(BuiltZip { file, guard, len })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 1 N4 (checked against DRF 3.18.3 of the reference): `BooleanField` compares lower-case,
    /// `"tRuE"`/`"yES"` are valid, unknown values are not.
    #[test]
    fn name_taken_normalizes_candidate() {
        let mut names = std::collections::HashSet::new();
        names.insert(zipw::normalize_arcname("a/./b.pdf"));
        assert!(name_taken(&names, "a/./b.pdf"));
        assert!(name_taken(&names, "a/b.pdf"));
        assert!(!name_taken(&names, "a/c.pdf"));
    }

    /// The upstream algorithm: start at counter 0 for every document.
    fn naive_unique(taken: &mut std::collections::HashSet<String>, folder: &str, doc_str: &str, ext: &str) -> String {
        let mut counter = 0u32;
        loop {
            let candidate = format!("{folder}{}", naming::public_filename(doc_str, ext, counter));
            if name_taken(taken, &candidate) {
                counter += 1;
            } else {
                taken.insert(zipw::normalize_arcname(&candidate));
                return candidate;
            }
        }
    }

    /// Audit PR-125: same names as upstream's restart-at-0 search, …
    #[test]
    fn unique_names_match_the_upstream_search() {
        let mut names = UniqueNames::default();
        let mut taken = std::collections::HashSet::new();
        let long = "x".repeat(400);
        let docs: [(&'static str, &str, &'static str); 12] = [
            ("", "2024-01-01 ACME Invoice", ".pdf"),
            ("", "2024-01-01 ACME Invoice", ".pdf"),
            ("originals/", "2024-01-01 ACME Invoice", ".pdf"),
            ("", "2024-01-01 ACME Invoice", ".png"),
            ("", "2024-01-01 ACME Invoice", ".pdf"),
            ("", &long, ".pdf"),
            ("", &long, ".pdf"),
            ("archive/", "2024-01-01 ACME Invoice", ".pdf"),
            ("", "2024-01-01 ACME Invoice_01", ".pdf"),
            ("", "2024-01-01 ACME Invoice", ".pdf"),
            ("", "2024-01-01 ACME Invoice_01", ".pdf"),
            ("originals/", "2024-01-01 ACME Invoice", ".pdf"),
        ];
        for (folder, s, ext) in docs {
            let got = names.unique(folder, s, ext);
            names.insert(&got);
            assert_eq!(got, naive_unique(&mut taken, folder, s, ext));
        }
        assert_eq!(names.taken, taken);
    }

    /// … with linear instead of quadratic work: 20 000 documents with one public name need one
    /// candidate each (the restart-at-0 search would build 200 million names).
    #[test]
    fn unique_names_are_linear_for_equal_names() {
        let n = 20_000u32;
        let mut names = UniqueNames::default();
        let started = std::time::Instant::now();
        for i in 0..n {
            let name = names.unique("", "2024-01-01 Same Title", ".pdf");
            if i == 0 {
                assert_eq!(name, "2024-01-01 Same Title.pdf");
            }
            names.insert(&name);
        }
        assert_eq!(names.taken.len(), n as usize, "all names unique");
        assert_eq!(names.next.values().copied().collect::<Vec<_>>(), vec![n], "one candidate per document");
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "planning took {:?}", started.elapsed());
    }

    fn scratch() -> PathBuf {
        let d = std::env::temp_dir().join(format!("plfiles-bulk-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("originals")).unwrap();
        std::fs::create_dir_all(d.join("archive")).unwrap();
        std::fs::create_dir_all(d.join("scratch")).unwrap();
        d
    }

    fn roots(d: &std::path::Path) -> Roots {
        Roots { originals: d.join("originals"), archive: d.join("archive") }
    }

    fn planned(d: &std::path::Path, files: &[(&str, usize)]) -> Vec<Planned> {
        files
            .iter()
            .map(|(name, size)| {
                let src = d.join("originals").join(name);
                std::fs::write(&src, vec![b'a'; *size]).unwrap();
                Planned { src: Some(src), name: (*name).to_string(), archive: false }
            })
            .collect()
    }

    fn scratch_files(d: &std::path::Path) -> usize {
        std::fs::read_dir(d.join("scratch")).map(|r| r.count()).unwrap_or(0)
    }

    /// Audit PR-121: an archive whose result nobody takes (request cancelled while or right
    /// after it was built) is removed, on every platform; so is one that fails half way.
    #[test]
    fn unused_or_failed_archives_are_removed() {
        let d = scratch();
        let built =
            build_zip(planned(&d, &[("a.txt", 10), ("b.txt", 20)]), Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 0)
                .unwrap();
        assert!(built.len > 30);
        // Unix unlinks at once, elsewhere the file exists while the result is alive
        assert_eq!(scratch_files(&d), if cfg!(unix) { 0 } else { 1 });
        drop(built);
        assert_eq!(scratch_files(&d), 0, "dropping the unused result must remove the archive");

        // second source missing: error, nothing left behind
        let mut p = planned(&d, &[("c.txt", 10)]);
        p.push(Planned { src: Some(d.join("originals").join("missing.txt")), name: "missing.txt".into(), archive: false });
        assert!(matches!(build_zip(p, Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 0), Err(BuildError::Io(_))));
        assert_eq!(scratch_files(&d), 0);
        // rejected path (traversal guard): error as before
        let p = vec![Planned { src: None, name: "x".into(), archive: false }];
        assert!(matches!(build_zip(p, Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 0), Err(BuildError::Io(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Audit PR-122: a selection above the size budget fails in a controlled way before
    /// anything is written; one within the budget is built.
    #[test]
    fn size_budget_is_enforced_before_writing() {
        let d = scratch();
        let files = [("a.bin", 600usize), ("b.bin", 600)];
        let r = build_zip(planned(&d, &files), Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 1000);
        assert!(matches!(r, Err(BuildError::TooLarge { total: 1200, limit: 1000 })), "{:?}", r.map(|b| b.len));
        assert_eq!(scratch_files(&d), 0, "nothing may be written for a refused export");
        assert!(build_zip(planned(&d, &files), Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 1200).is_ok());
        // 0 = unlimited
        assert!(build_zip(planned(&d, &files), Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 0).is_ok());
        assert_eq!(scratch_files(&d), 0);
        assert_eq!(
            too_large_error(1000),
            json!({"non_field_errors": ["The selected documents exceed the bulk download limit of 1000 bytes (PAPERRUST_BULK_DOWNLOAD_MAX_BYTES). Select fewer documents."]})
        );
        assert_eq!(parse_limit(None, 7), 7);
        assert_eq!(parse_limit(Some(""), 7), 7);
        assert_eq!(parse_limit(Some("x"), 7), 7);
        assert_eq!(parse_limit(Some(" 0 "), 7), 0);
        assert_eq!(parse_limit(Some("123"), 7), 123);
        let busy = busy_response();
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()), Some("30"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Audit PR-122: the slot is held as long as the response body lives and freed with it.
    #[test]
    fn slot_lives_as_long_as_the_body() {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(rt) => rt,
            Err(e) => panic!("runtime: {e}"),
        };
        rt.block_on(async {
            let d = scratch();
            let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
            let slot = sem.clone().acquire_owned().await.unwrap();
            let built =
                build_zip(planned(&d, &[("a.txt", 10)]), Method::Stored, &d.join("scratch"), chrono_tz::UTC, &roots(&d), 0).unwrap();
            let body = serve::file_body_guarded(tokio::fs::File::from_std(built.file), (built.guard, slot));
            assert_eq!(sem.available_permits(), 0);
            assert!(tokio::time::timeout(std::time::Duration::from_millis(20), sem.clone().acquire_owned()).await.is_err());
            drop(body);
            assert_eq!(sem.available_permits(), 1);
            assert_eq!(scratch_files(&d), 0, "the archive is removed with the body");
            let _ = std::fs::remove_dir_all(&d);
        });
    }

    /// Audit PR-120: the archive is private to the service account from its creation on.
    #[cfg(unix)]
    #[test]
    fn archive_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = scratch();
        let p = d.join("scratch").join("t");
        let f = create_private_file(&p).unwrap();
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        // never an existing file (no following of a planted name)
        assert!(create_private_file(&p).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drf_bool_is_case_insensitive_like_drf_3_18() {
        assert_eq!(drf_bool(&json!("tRuE")), Ok(true));
        assert_eq!(drf_bool(&json!("yES")), Ok(true));
        assert!(drf_bool(&json!("maybe")).is_err());
    }

    #[test]
    fn ints_like_drf() {
        assert_eq!(drf_int(&json!(5)), Ok(5));
        assert_eq!(drf_int(&json!("5")), Ok(5));
        assert_eq!(drf_int(&json!(5.0)), Ok(5));
        assert_eq!(drf_int(&json!("5.00 ")), Ok(5));
        assert!(drf_int(&json!(5.5)).is_err());
        assert!(drf_int(&json!(true)).is_err());
        assert!(drf_int(&json!("x")).is_err());
        assert_eq!(drf_int_list(&json!([1, "a"])).unwrap_err(), json!({"1": ["A valid integer is required."]}));
        assert_eq!(drf_int_list(&json!("1")).unwrap_err(), json!(["Expected a list of items but got type \"str\"."]));
    }

    #[test]
    fn choices_and_bools() {
        assert_eq!(drf_choice(&json!("both"), &["archive", "both"]), Ok("both"));
        assert_eq!(drf_choice(&json!("x"), &["archive"]).unwrap_err(), json!(["\"x\" is not a valid choice."]));
        assert_eq!(drf_bool(&json!("TRUE")), Ok(true));
        assert_eq!(drf_bool(&json!(0)), Ok(false));
        assert!(drf_bool(&json!("maybe")).is_err());
    }

    #[test]
    fn content_types() {
        assert!(is_json_content_type("application/json"));
        assert!(is_json_content_type("Application/JSON; charset=utf-8"));
        assert!(!is_json_content_type("text/plain"));
        assert!(!is_json_content_type(""));
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;

    /// Audit PR-126: bzip2/lzma are produced like upstream, no choice is refused any more.
    #[test]
    fn unsupported_compressions() {
        assert_eq!(unsupported_compression(Compression::Bzip2), None);
        assert_eq!(unsupported_compression(Compression::Lzma), None);
        assert_eq!(unsupported_compression(Compression::Deflated), None);
        assert_eq!(unsupported_compression(Compression::None), None);
        assert_eq!(
            unsupported_compression_error("lzma"),
            serde_json::json!({"compression": ["\"lzma\" is not supported by PaperRust. Use \"none\" or \"deflated\"."]})
        );
    }
}
