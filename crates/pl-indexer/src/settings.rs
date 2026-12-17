// upstream: src/documents/search/_schema.py@v3.4.2 (schema_fingerprint, needs_rebuild,
//           _settings_mismatch, wipe_index, _write_sentinels, open_or_rebuild_index,
//           rebuild_in_progress)
//
// Writer-side lifecycle of the index directory. The schema itself and the
// SCHEMA_VERSION / marker names come from pl-search (single source).

use std::path::Path;

use pl_search::schema::{FIELD_DESCRIPTORS, Kind, REBUILD_MARKER, SCHEMA_VERSION, SETTINGS_FILE, schema_matches};
use tantivy::Index;
use tantivy::directory::MmapDirectory;

use crate::blake2b::blake2b_512_hex;
use crate::error::{IndexerError, Result};
use crate::lock::LOCK_FILE;

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Json => "json",
        Kind::U64 => "u64",
        Kind::Date => "date",
    }
}

/// `json.dumps([list(d) for d in field_descriptors()])` (default separators).
pub fn descriptors_json() -> String {
    let b = |v: bool| if v { "true" } else { "false" };
    let items: Vec<String> = FIELD_DESCRIPTORS
        .iter()
        .map(|d| {
            let tok = match d.tokenizer {
                Some(t) => format!("\"{t}\""),
                None => "null".to_string(),
            };
            format!("[\"{}\", \"{}\", {}, {}, {}, {}]", d.name, kind_name(d.kind), b(d.stored), b(d.indexed), b(d.fast), tok)
        })
        .collect();
    format!("[{}]", items.join(", "))
}

/// `schema_fingerprint()`: blake2b hexdigest of the descriptor JSON.
pub fn schema_fingerprint() -> String {
    blake2b_512_hex(descriptors_json().as_bytes())
}

/// Python `json.dumps(str)` for an ASCII-safe language code (`ensure_ascii`).
fn py_json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Content of `.index_settings.json` exactly as `_write_sentinels` writes it.
pub fn sentinels_json(language: Option<&str>) -> String {
    let lang = match language {
        Some(l) => py_json_str(l),
        None => "null".to_string(),
    };
    format!("{{\"schema_version\": {SCHEMA_VERSION}, \"language\": {lang}, \"schema_fingerprint\": \"{}\"}}", schema_fingerprint())
}

/// `_write_sentinels(index_dir)`.
pub fn write_sentinels(index_dir: &Path, language: Option<&str>) -> Result<()> {
    std::fs::write(index_dir.join(SETTINGS_FILE), sentinels_json(language))?;
    Ok(())
}

/// `_settings_mismatch(index_dir)`: missing/unparsable file or any value differs
/// (schema_version, language, schema_fingerprint).
pub fn settings_mismatch(index_dir: &Path, language: Option<&str>) -> bool {
    let Ok(raw) = std::fs::read_to_string(index_dir.join(SETTINGS_FILE)) else {
        return true;
    };
    let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return true;
    };
    // Python `data.get(...)` on a non-dict raises AttributeError, not ValueError;
    // a JSON non-object is treated as mismatch here (would crash upstream).
    let Some(obj) = data.as_object() else {
        return true;
    };
    // `!= SCHEMA_VERSION`: Python compares int 4 == 4.0 as equal.
    let version_ok = obj.get("schema_version").and_then(|v| v.as_f64()).is_some_and(|v| v == SCHEMA_VERSION as f64)
        && !matches!(obj.get("schema_version"), Some(serde_json::Value::Bool(_)));
    if !version_ok {
        tracing::info!("Search index schema version mismatch - rebuilding.");
        return true;
    }
    let lang_ok = match obj.get("language") {
        None => false,
        Some(serde_json::Value::Null) => language.is_none(),
        Some(serde_json::Value::String(s)) => Some(s.as_str()) == language,
        Some(_) => false,
    };
    if !lang_ok {
        tracing::info!("Search index language changed - rebuilding.");
        return true;
    }
    let fp_ok = obj.get("schema_fingerprint").and_then(|v| v.as_str()).is_some_and(|fp| fp == schema_fingerprint());
    if !fp_ok {
        tracing::info!("Search index schema fingerprint mismatch - rebuilding.");
        return true;
    }
    false
}

/// `needs_rebuild(index_dir)`: rebuild marker present or settings mismatch – or (PR-314) the
/// schema the index really has differs from the expected one (tokenizer, indexed fields, ...)
/// although the settings file says otherwise (restored or imported index).
pub fn needs_rebuild(index_dir: &Path, language: Option<&str>) -> bool {
    if index_dir.join(REBUILD_MARKER).exists() {
        tracing::warn!("Previous search index rebuild did not finish - rebuilding.");
        return true;
    }
    if settings_mismatch(index_dir, language) {
        return true;
    }
    // a missing or unreadable index is the business of the callers (count / open checks)
    if let Ok(index) = Index::open_in_dir(index_dir)
        && !schema_matches(&index.schema())
    {
        tracing::warn!("Search index schema does not match (tokenizer or field options) - rebuilding.");
        return true;
    }
    false
}

/// Directory inside the index directory in which a rebuild builds the new index.
pub const REBUILD_STAGING: &str = ".rebuild-staging";

/// Name of a tantivy segment file: `<32 hex>.<component>` with the components tantivy 0.26 writes
/// (`idx`, `pos`, `term`, `store`, `store.temp`, `fast`, `fieldnorm`, `<opstamp>.del`).
pub fn is_segment_file_name(name: &str) -> bool {
    let Some((id, rest)) = name.split_once('.') else {
        return false;
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return false;
    }
    if matches!(rest, "idx" | "pos" | "term" | "store" | "store.temp" | "fast" | "fieldnorm") {
        return true;
    }
    rest.strip_suffix(".del").is_some_and(|opstamp| !opstamp.is_empty() && opstamp.bytes().all(|b| b.is_ascii_digit()))
}

/// Index file of the Whoosh search index of paperless-ngx 2.x (left in the directory when
/// switching): `_MAIN_<n>.toc`, `MAIN_<id>.seg`, `MAIN_WRITELOCK`.
fn is_whoosh_file_name(name: &str) -> bool {
    name == "MAIN_WRITELOCK"
        || (name.starts_with("MAIN_") && name.ends_with(".seg"))
        || ((name.starts_with("_MAIN_") || name.starts_with("MAIN_")) && name.ends_with(".toc"))
}

/// Bookkeeping files of the index itself (everything except segment files).
fn is_index_control_name(name: &str) -> bool {
    matches!(name, "meta.json" | ".managed.json" | ".tantivy-writer.lock" | ".tantivy-meta.lock")
        || name == SETTINGS_FILE
        || name == REBUILD_MARKER
}

/// Files tantivy itself lists as managed in `index_dir` (`.managed.json`): plain file names only.
pub fn managed_file_names(index_dir: &Path) -> std::collections::HashSet<String> {
    let Ok(raw) = std::fs::read_to_string(index_dir.join(".managed.json")) else {
        return Default::default();
    };
    let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) else {
        return Default::default();
    };
    list.into_iter().filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && n != "." && n != "..").collect()
}

/// Does the FILE `name` provably belong to a search index (PR-448)? A segment file by name, a file
/// the index lists as managed (`managed`, [`managed_file_names`]) or a Whoosh leftover. Everything
/// else in the directory – other files, every sub-directory – is foreign and never deleted.
pub fn is_index_data_file(name: &str, managed: &std::collections::HashSet<String>) -> bool {
    name != LOCK_FILE && (is_segment_file_name(name) || managed.contains(name) || is_whoosh_file_name(name))
}

/// PR-448: refuse to work on a directory whose `meta.json` is valid JSON but not a tantivy index
/// description (another program's data); an unparsable one is a damaged index of ours.
pub fn ensure_not_foreign(index_dir: &Path) -> Result<()> {
    let Ok(raw) = std::fs::read_to_string(index_dir.join("meta.json")) else {
        return Ok(());
    };
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(v) if !(v.get("segments").is_some() && v.get("schema").is_some()) => {
            Err(IndexerError::ForeignIndexDir(index_dir.display().to_string()))
        }
        _ => Ok(()),
    }
}

/// `wipe_index(index_dir)`: remove the index from the directory.
///
/// Differences (contract "Known differences"):
/// * the `.tantivy.lock` file (the cross-process writer lock, which the caller may be holding) is
///   kept; deleting it while held would break the mutual exclusion with the Python writer;
/// * PR-448: upstream deletes every child of the directory, sub-directories recursively. Here only
///   files that provably belong to a search index go ([`is_index_data_file`], the control files and
///   our own staging directory). A wrongly mounted or shared directory keeps its other content.
pub fn wipe_index(index_dir: &Path) -> Result<()> {
    ensure_not_foreign(index_dir)?;
    let managed = managed_file_names(index_dir);
    for entry in std::fs::read_dir(index_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if name == REBUILD_STAGING {
                std::fs::remove_dir_all(&path)?;
            }
            continue;
        }
        if is_index_control_name(&name) || is_index_data_file(&name, &managed) {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// `tantivy.Index(build_schema(), path=...)` (tantivy-py `reuse=True`):
/// `Index::open_or_create(MmapDirectory::open(path), schema)` + tokenizers.
pub fn open_or_create(index_dir: &Path, language: Option<&str>) -> Result<Index> {
    let dir = MmapDirectory::open(index_dir).map_err(tantivy::TantivyError::from)?;
    let index = Index::open_or_create(dir, pl_search::schema::build_schema())?;
    pl_search::tokenizer::register_tokenizers(&index, language);
    Ok(index)
}

/// What `open_or_rebuild_index` did (for logs/tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    /// Directory missing: upstream uses an in-RAM index (nothing written).
    Missing,
    Opened,
    /// Settings mismatch: wiped, recreated empty, sentinels written.
    RecreatedSettings,
    /// `Index.open` failed (corrupt): wiped, recreated empty, sentinels written.
    RecreatedCorrupt,
}

/// Side effects of `open_or_rebuild_index(index_dir)` (run by every process that
/// opens the backend, also before each write batch via `_ensure_open`).
pub fn open_or_rebuild_index(index_dir: &Path, language: Option<&str>) -> Result<OpenOutcome> {
    if !index_dir.exists() {
        return Ok(OpenOutcome::Missing);
    }
    if settings_mismatch(index_dir, language) {
        wipe_index(index_dir)?;
        open_or_create(index_dir, language)?;
        write_sentinels(index_dir, language)?;
        // Known difference (migration check B1, 2026-11-19): the freshly emptied index is incomplete.
        // Upstream relies on the Docker start calling `document_index reindex --if-needed`
        // before any process opens the index; with PaperRust the server opens first, and the
        // worker's rebuild would afterwards have reported "Search index is up to date." (search empty after
        // switching from 2.x). The marker keeps `needs_rebuild` true until a rebuild has finished.
        touch_rebuild_marker(index_dir)?;
        return Ok(OpenOutcome::RecreatedSettings);
    }
    // tantivy-py Index.open = Index::open_in_dir (no schema check). PR-314: an index whose real
    // schema differs (tokenizer, indexed fields) is as unusable as a corrupt one – no query finds
    // the right documents and the writer cannot open it – so it is recreated the same way.
    let problem = match Index::open_in_dir(index_dir) {
        Ok(index) if schema_matches(&index.schema()) => return Ok(OpenOutcome::Opened),
        Ok(_) => "schema does not match (tokenizer or field options)".to_string(),
        Err(e) => e.to_string(),
    };
    tracing::error!("Search index is corrupted or incomplete - rebuilding from scratch: {problem}");
    wipe_index(index_dir)?;
    open_or_create(index_dir, language)?;
    write_sentinels(index_dir, language)?;
    touch_rebuild_marker(index_dir)?; // as above (B1)
    Ok(OpenOutcome::RecreatedCorrupt)
}

/// `rebuild_in_progress`: touch the marker; the caller removes it only on success.
pub fn touch_rebuild_marker(index_dir: &Path) -> Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(index_dir.join(REBUILD_MARKER))?;
    Ok(())
}

pub fn clear_rebuild_marker(index_dir: &Path) -> Result<()> {
    match std::fs::remove_file(index_dir.join(REBUILD_MARKER)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fingerprint stamped by upstream into reference/data/data/index/.index_settings.json
    /// (read-only copy of the value; the reference index is never opened for writing).
    const REFERENCE_FINGERPRINT: &str =
        "cac16f9170382fd53b4ac9d854878783811c87c772ee23363692a2e3bf639b0f2959b4e978fae617830b43df24ca07dfee8d2f9f77eb7943e20c90b3a764a469";

    #[test]
    fn fingerprint_matches_upstream() {
        assert!(
            descriptors_json()
                .starts_with("[[\"id\", \"u64\", true, true, true, null], [\"title\", \"text\", true, true, false, \"paperless_text\"]")
        );
        assert_eq!(schema_fingerprint(), REFERENCE_FINGERPRINT);
        // PR-314: the reader (pl-search `check_index_dir`) compares the stamped value with this constant
        assert_eq!(schema_fingerprint(), pl_search::schema::SCHEMA_FINGERPRINT);
    }

    #[test]
    fn index_file_names() {
        for ok in [
            "0123456789abcdef0123456789abcdef.idx",
            "0123456789abcdef0123456789abcdef.store",
            "0123456789abcdef0123456789abcdef.store.temp",
            "0123456789abcdef0123456789abcdef.fieldnorm",
            "0123456789abcdef0123456789abcdef.42.del",
        ] {
            assert!(is_segment_file_name(ok), "{ok}");
        }
        for foreign in [
            "junk.txt",
            "backup.idx",
            "0123456789abcdef0123456789abcdef.txt",
            "0123456789ABCDEF0123456789ABCDEF.idx",
            "0123456789abcdef0123456789abcdef",
            "0123456789abcdef0123456789abcdef.x.del",
            "db.sqlite3",
            ".tantivy.lock",
        ] {
            assert!(!is_segment_file_name(foreign), "{foreign}");
            assert!(!is_index_data_file(foreign, &Default::default()), "{foreign}");
        }
        assert!(is_index_data_file("_MAIN_1.toc", &Default::default()));
        assert!(is_index_data_file("MAIN_abcdefgh12345678.seg", &Default::default()));
        let managed: std::collections::HashSet<String> = ["odd-name.bin".to_string()].into();
        assert!(is_index_data_file("odd-name.bin", &managed), "listed by the index itself");
    }

    /// PR-448: wiping (settings mismatch, corrupt index) deleted every child of the directory,
    /// sub-directories recursively. Foreign content must survive; the index itself must go.
    #[test]
    fn wipe_keeps_foreign_files_and_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("index");
        std::fs::create_dir_all(dir.join("backups").join("2026")).unwrap();
        std::fs::write(dir.join("backups").join("2026").join("dump.sql"), "precious").unwrap();
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        // a real index next to it
        let index = open_or_create(&dir, Some("en")).unwrap();
        let mut w: tantivy::IndexWriter<tantivy::TantivyDocument> = index.writer(20_000_000).unwrap();
        let mut d = tantivy::TantivyDocument::default();
        d.add_u64(index.schema().get_field("id").unwrap(), 1);
        w.add_document(d).unwrap();
        w.commit().unwrap();
        w.wait_merging_threads().unwrap();
        drop(index);
        std::fs::write(dir.join("_MAIN_1.toc"), b"whoosh").unwrap();
        std::fs::write(dir.join(LOCK_FILE), b"").unwrap();
        assert!(std::fs::read_dir(&dir).unwrap().flatten().any(|e| is_segment_file_name(&e.file_name().to_string_lossy())));

        // no settings file → mismatch → wipe + recreate
        assert_eq!(open_or_rebuild_index(&dir, Some("en")).unwrap(), OpenOutcome::RecreatedSettings);
        assert_eq!(std::fs::read_to_string(dir.join("backups").join("2026").join("dump.sql")).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine");
        assert!(dir.join(LOCK_FILE).exists());
        assert!(!dir.join("_MAIN_1.toc").exists(), "old search index files are removed");
        let fresh = Index::open_in_dir(&dir).unwrap();
        assert_eq!(fresh.reader().unwrap().searcher().num_docs(), 0, "old segments gone, index recreated empty");
        let segs = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| is_segment_file_name(&e.file_name().to_string_lossy())).count();
        assert_eq!(segs, 0, "no stale segment files");
    }

    /// PR-448: a `meta.json` of another program is not overwritten.
    #[test]
    fn foreign_meta_json_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("meta.json"), r#"{"name": "some other application"}"#).unwrap();
        assert!(matches!(open_or_rebuild_index(dir.path(), Some("en")), Err(IndexerError::ForeignIndexDir(_))));
        assert_eq!(std::fs::read_to_string(dir.path().join("meta.json")).unwrap(), r#"{"name": "some other application"}"#);
    }

    /// PR-314: settings file says "current", but the index was built with another tokenizer.
    #[test]
    fn index_with_other_schema_needs_rebuild() {
        use tantivy::schema::{IndexRecordOption, Schema, TextFieldIndexing, TextOptions};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("index");
        std::fs::create_dir_all(&dir).unwrap();
        // same field names and types, every text field with the default tokenizer
        let mut sb = Schema::builder();
        for (_, entry) in pl_search::schema::build_schema().fields() {
            match entry.field_type() {
                tantivy::schema::FieldType::Str(o) => {
                    let mut t = TextOptions::default().set_indexing_options(
                        TextFieldIndexing::default().set_tokenizer("default").set_index_option(IndexRecordOption::WithFreqsAndPositions),
                    );
                    if o.is_stored() {
                        t = t.set_stored();
                    }
                    if entry.is_fast() {
                        t = t.set_fast(tantivy::tokenizer::RAW_TOKENIZER_NAME);
                    }
                    sb.add_text_field(entry.name(), t);
                }
                other => {
                    sb.add_field(tantivy::schema::FieldEntry::new(entry.name().to_string(), other.clone()));
                }
            }
        }
        Index::create_in_dir(&dir, sb.build()).unwrap();
        write_sentinels(&dir, Some("en")).unwrap();
        assert!(!settings_mismatch(&dir, Some("en")), "the stamp alone looks fine");
        assert!(needs_rebuild(&dir, Some("en")));
        assert_eq!(open_or_rebuild_index(&dir, Some("en")).unwrap(), OpenOutcome::RecreatedCorrupt);
        assert!(schema_matches(&Index::open_in_dir(&dir).unwrap().schema()));
    }

    #[test]
    fn sentinels_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        assert!(settings_mismatch(dir.path(), Some("en")));
        write_sentinels(dir.path(), Some("en")).unwrap();
        let raw = std::fs::read_to_string(dir.path().join(SETTINGS_FILE)).unwrap();
        assert_eq!(
            raw,
            format!("{{\"schema_version\": {SCHEMA_VERSION}, \"language\": \"en\", \"schema_fingerprint\": \"{REFERENCE_FINGERPRINT}\"}}")
        );
        assert!(!settings_mismatch(dir.path(), Some("en")));
        assert!(settings_mismatch(dir.path(), Some("de")));
        assert!(settings_mismatch(dir.path(), None));
        write_sentinels(dir.path(), None).unwrap();
        assert!(!settings_mismatch(dir.path(), None));
        assert!(!needs_rebuild(dir.path(), None));
        touch_rebuild_marker(dir.path()).unwrap();
        assert!(needs_rebuild(dir.path(), None));
        clear_rebuild_marker(dir.path()).unwrap();
        assert!(!needs_rebuild(dir.path(), None));
    }

    #[test]
    fn open_or_rebuild_recreates_on_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("junk.txt"), "x").unwrap();
        assert_eq!(open_or_rebuild_index(dir.path(), Some("en")).unwrap(), OpenOutcome::RecreatedSettings);
        // PR-448: a file that is not part of a search index is left alone
        assert!(dir.path().join("junk.txt").exists());
        assert!(dir.path().join("meta.json").exists());
        assert_eq!(open_or_rebuild_index(dir.path(), Some("en")).unwrap(), OpenOutcome::Opened);
        let missing = dir.path().join("nope");
        assert_eq!(open_or_rebuild_index(&missing, Some("en")).unwrap(), OpenOutcome::Missing);
    }

    /// migration check B1: switch from ngx 2.x (Whoosh files, no settings file). If the
    /// server opens the index before the rebuild, `needs_rebuild` must still be true afterwards.
    #[test]
    fn recreated_index_still_needs_rebuild_until_a_rebuild_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("index");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MAIN_1.toc"), b"whoosh").unwrap();
        assert_eq!(open_or_rebuild_index(&dir, Some("en")).unwrap(), OpenOutcome::RecreatedSettings);
        assert!(!settings_mismatch(&dir, Some("en")), "Einstellungen gestempelt wie upstream");
        assert!(needs_rebuild(&dir, Some("en")), "leerer Index darf nicht als aktuell gelten");
        // opening a second time (other process) changes nothing
        assert_eq!(open_or_rebuild_index(&dir, Some("en")).unwrap(), OpenOutcome::Opened);
        assert!(needs_rebuild(&dir, Some("en")));
        // successful rebuild clears the marker
        clear_rebuild_marker(&dir).unwrap();
        assert!(!needs_rebuild(&dir, Some("en")));
    }
}
