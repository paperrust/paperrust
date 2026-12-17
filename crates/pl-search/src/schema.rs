// upstream: src/documents/search/_schema.py@v3.4.2 (field_descriptors, build_schema,
//           needs_rebuild/_settings_mismatch), src/documents/search/_fields.py (PUBLIC_FIELDS)
//
// Rust only READS the index. `build_schema()` exists so that (a) tests can create
// an index with exactly the layout tantivy-py writes and (b) an opened index can be
// checked against the expected field list (see `schema_matches`).

use std::path::Path;

use tantivy::schema::{
    DateOptions, FieldType, IndexRecordOption, JsonObjectOptions, NumericOptions, Schema, TextFieldIndexing, TextOptions,
};

use crate::tokenizer::{BIGRAM_ANALYZER, PAPERLESS_TEXT, SIMPLE_ANALYZER, SIMPLE_SEARCH_ANALYZER};

/// `SCHEMA_VERSION` stamped into `.index_settings.json`.
///
/// 5 (PaperRust, 2026-12-17): tantivy 0.27 replaced rust-stemmers (an old Snowball release) by
/// frostem (current Snowball), so stems of some words changed; an index stemmed with the old
/// algorithm would miss documents. The bump makes every existing index (also one taken over from
/// paperless-ngx, which writes 4) rebuild once. Known difference in docs/contract/pl-search.md.
pub const SCHEMA_VERSION: i64 = 5;
/// `REBUILD_MARKER`.
pub const REBUILD_MARKER: &str = ".rebuilding";
pub const SETTINGS_FILE: &str = ".index_settings.json";
/// `schema_fingerprint()` of [`FIELD_DESCRIPTORS`]: blake2b-512 of the descriptor JSON, the value
/// upstream and pl-indexer stamp into `.index_settings.json`. A constant because the hash lives in
/// pl-indexer (`settings::schema_fingerprint`, whose tests compare it with this value and with the
/// reference index); change it together with the descriptors.
pub const SCHEMA_FINGERPRINT: &str =
    "cac16f9170382fd53b4ac9d854878783811c87c772ee23363692a2e3bf639b0f2959b4e978fae617830b43df24ca07dfee8d2f9f77eb7943e20c90b3a764a469";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Json,
    U64,
    Date,
}

/// `FieldDescriptor(name, kind, stored, indexed, fast, tokenizer)`.
#[derive(Debug, Clone, Copy)]
pub struct FieldDescriptor {
    pub name: &'static str,
    pub kind: Kind,
    pub stored: bool,
    pub indexed: bool,
    pub fast: bool,
    pub tokenizer: Option<&'static str>,
}

const fn d(name: &'static str, kind: Kind, stored: bool, fast: bool, tokenizer: Option<&'static str>) -> FieldDescriptor {
    FieldDescriptor { name, kind, stored, indexed: true, fast, tokenizer }
}

/// `field_descriptors()`: every field in declaration order (on-disk contract).
pub const FIELD_DESCRIPTORS: &[FieldDescriptor] = &[
    d("id", Kind::U64, true, true, None),
    // PUBLIC_FIELDS
    d("title", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("content", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("correspondent", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("document_type", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("storage_path", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("original_filename", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("tag", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("checksum", Kind::Text, true, false, Some("raw")),
    d("asn", Kind::U64, true, true, None),
    d("page_count", Kind::U64, true, true, None),
    d("num_notes", Kind::U64, true, true, None),
    d("created", Kind::Date, true, true, None),
    d("modified", Kind::Date, true, true, None),
    d("added", Kind::Date, true, true, None),
    d("notes", Kind::Json, true, false, Some(PAPERLESS_TEXT)),
    d("notes_text", Kind::Text, true, false, Some(PAPERLESS_TEXT)),
    d("custom_fields", Kind::Json, true, false, Some(PAPERLESS_TEXT)),
    d("barcodes", Kind::Json, true, false, Some(PAPERLESS_TEXT)),
    // Shadow sort fields - fast, not stored
    d("title_sort", Kind::Text, false, true, Some(SIMPLE_ANALYZER)),
    d("correspondent_sort", Kind::Text, false, true, Some(SIMPLE_ANALYZER)),
    d("type_sort", Kind::Text, false, true, Some(SIMPLE_ANALYZER)),
    // CJK support
    d("bigram_content", Kind::Text, false, false, Some(BIGRAM_ANALYZER)),
    d("bigram_title", Kind::Text, false, false, Some(BIGRAM_ANALYZER)),
    d("bigram_correspondent", Kind::Text, false, false, Some(BIGRAM_ANALYZER)),
    d("bigram_document_type", Kind::Text, false, false, Some(BIGRAM_ANALYZER)),
    d("bigram_tag", Kind::Text, false, false, Some(BIGRAM_ANALYZER)),
    // Simple substring search
    d("simple_title", Kind::Text, false, false, Some(SIMPLE_SEARCH_ANALYZER)),
    d("simple_content", Kind::Text, false, false, Some(SIMPLE_SEARCH_ANALYZER)),
    // Autocomplete
    d("autocomplete_word", Kind::Text, false, false, Some("raw")),
    // Permission filter columns
    d("owner_id", Kind::U64, false, true, None),
    d("viewer_id", Kind::U64, false, true, None),
    d("viewer_group_id", Kind::U64, false, true, None),
];

fn text_options(desc: &FieldDescriptor) -> TextOptions {
    // tantivy-py schemabuilder: index_option "position" =
    // WithFreqsAndPositions; fast -> set_fast(tokenizer); tantivy 0.27 takes "raw" (RAW_TOKENIZER_NAME) for the former None.
    let tok = desc.tokenizer.unwrap_or("default");
    let mut opts = TextOptions::default()
        .set_indexing_options(TextFieldIndexing::default().set_tokenizer(tok).set_index_option(IndexRecordOption::WithFreqsAndPositions));
    if desc.stored {
        opts = opts.set_stored();
    }
    if desc.fast {
        opts = opts.set_fast(tok); // tantivy 0.27: "raw" is RAW_TOKENIZER_NAME (former None)
    }
    opts
}

/// `build_schema()`.
pub fn build_schema() -> Schema {
    let mut sb = Schema::builder();
    for desc in FIELD_DESCRIPTORS {
        match desc.kind {
            Kind::Text => {
                sb.add_text_field(desc.name, text_options(desc));
            }
            Kind::Json => {
                let tok = desc.tokenizer.unwrap_or("default");
                let mut opts = JsonObjectOptions::default().set_indexing_options(
                    TextFieldIndexing::default().set_tokenizer(tok).set_index_option(IndexRecordOption::WithFreqsAndPositions),
                );
                if desc.stored {
                    opts = opts.set_stored();
                }
                sb.add_json_field(desc.name, opts);
            }
            Kind::U64 => {
                let mut opts = NumericOptions::default();
                if desc.stored {
                    opts = opts.set_stored();
                }
                if desc.indexed {
                    opts = opts.set_indexed();
                }
                if desc.fast {
                    opts = opts.set_fast();
                }
                sb.add_u64_field(desc.name, opts);
            }
            Kind::Date => {
                let mut opts = DateOptions::default();
                if desc.stored {
                    opts = opts.set_stored();
                }
                if desc.indexed {
                    opts = opts.set_indexed();
                }
                if desc.fast {
                    opts = opts.set_fast();
                }
                sb.add_date_field(desc.name, opts);
            }
        }
    }
    sb.build()
}

/// Text indexing of a field as the descriptor demands it: indexed or not, the tokenizer, and
/// positions (phrase queries and highlights need them).
fn text_indexing_matches(indexing: Option<&TextFieldIndexing>, desc: &FieldDescriptor) -> bool {
    match indexing {
        None => !desc.indexed,
        Some(i) => {
            desc.indexed
                && i.tokenizer() == desc.tokenizer.unwrap_or("default")
                && i.index_option() == IndexRecordOption::WithFreqsAndPositions
        }
    }
}

/// Check of the schema an opened index really has (its `meta.json`) against every attribute of
/// the expected descriptors: order, name, type, stored, fast, indexed and tokenizer (PR-314; the
/// last two were not compared, so an index with another tokenizer or a field that is not indexed
/// passed and queries found other or no documents). Together with the fingerprint check of
/// [`check_index_dir`] this is the reader's side of upstream's `schema_fingerprint()` comparison.
pub fn schema_matches(schema: &Schema) -> bool {
    let fields: Vec<_> = schema.fields().collect();
    if fields.len() != FIELD_DESCRIPTORS.len() {
        return false;
    }
    fields.iter().zip(FIELD_DESCRIPTORS).all(|((_, entry), desc)| {
        if entry.name() != desc.name {
            return false;
        }
        let kind_and_indexing_ok = match (entry.field_type(), desc.kind) {
            (FieldType::Str(o), Kind::Text) => text_indexing_matches(o.get_indexing_options(), desc),
            (FieldType::JsonObject(o), Kind::Json) => text_indexing_matches(o.get_text_indexing_options(), desc),
            (FieldType::U64(o), Kind::U64) => o.is_indexed() == desc.indexed,
            (FieldType::Date(o), Kind::Date) => o.is_indexed() == desc.indexed,
            _ => false,
        };
        kind_and_indexing_ok && entry.is_fast() == desc.fast && entry.is_stored() == desc.stored
    })
}

/// Why an on-disk index is not usable as-is (upstream would rebuild it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexState {
    Ok,
    Missing,
    /// `.rebuilding` marker present: a rebuild is running or died.
    Rebuilding,
    /// `.index_settings.json` missing, unparsable or not matching.
    SettingsMismatch(String),
}

/// `needs_rebuild()` / `_settings_mismatch()` without the side effects.
pub fn check_index_dir(index_dir: &Path, language: Option<&str>) -> IndexState {
    if !index_dir.exists() {
        return IndexState::Missing;
    }
    if index_dir.join(REBUILD_MARKER).exists() {
        return IndexState::Rebuilding;
    }
    let settings_file = index_dir.join(SETTINGS_FILE);
    let Ok(raw) = std::fs::read_to_string(&settings_file) else {
        return IndexState::SettingsMismatch("settings file missing".into());
    };
    let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return IndexState::SettingsMismatch("settings file unparsable".into());
    };
    if data.get("schema_version").and_then(|v| v.as_i64()) != Some(SCHEMA_VERSION) {
        return IndexState::SettingsMismatch("schema version".into());
    }
    // settings.SEARCH_LANGUAGE may be None -> JSON null.
    let stored_lang = match data.get("language") {
        None => return IndexState::SettingsMismatch("language missing".into()),
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(_) => return IndexState::SettingsMismatch("language".into()),
    };
    if stored_lang != language {
        return IndexState::SettingsMismatch("language".into());
    }
    // `_settings_mismatch`: the stamped fingerprint must be the one of the expected descriptors
    // (PR-314: any value was accepted).
    if data.get("schema_fingerprint").and_then(|v| v.as_str()) != Some(SCHEMA_FINGERPRINT) {
        return IndexState::SettingsMismatch("schema fingerprint".into());
    }
    IndexState::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_self_consistent() {
        let s = build_schema();
        assert!(schema_matches(&s));
        assert_eq!(s.fields().count(), 33);
    }

    /// The expected schema with one field changed by `change` (same order and names).
    fn schema_with(change: impl Fn(&FieldDescriptor) -> FieldDescriptor) -> Schema {
        let mut sb = Schema::builder();
        for d in FIELD_DESCRIPTORS {
            let d = change(d);
            let tok = d.tokenizer.unwrap_or("default");
            let indexing = TextFieldIndexing::default().set_tokenizer(tok).set_index_option(IndexRecordOption::WithFreqsAndPositions);
            match d.kind {
                Kind::Text => {
                    let mut o = TextOptions::default();
                    if d.indexed {
                        o = o.set_indexing_options(indexing);
                    }
                    if d.stored {
                        o = o.set_stored();
                    }
                    if d.fast {
                        o = o.set_fast(tok);
                    }
                    sb.add_text_field(d.name, o);
                }
                Kind::Json => {
                    let mut o = JsonObjectOptions::default();
                    if d.indexed {
                        o = o.set_indexing_options(indexing);
                    }
                    if d.stored {
                        o = o.set_stored();
                    }
                    sb.add_json_field(d.name, o);
                }
                Kind::U64 => {
                    let mut o = NumericOptions::default();
                    if d.stored {
                        o = o.set_stored();
                    }
                    if d.indexed {
                        o = o.set_indexed();
                    }
                    if d.fast {
                        o = o.set_fast();
                    }
                    sb.add_u64_field(d.name, o);
                }
                Kind::Date => {
                    let mut o = DateOptions::default();
                    if d.stored {
                        o = o.set_stored();
                    }
                    if d.indexed {
                        o = o.set_indexed();
                    }
                    if d.fast {
                        o = o.set_fast();
                    }
                    sb.add_date_field(d.name, o);
                }
            }
        }
        sb.build()
    }

    /// PR-314: same field list, but another tokenizer or a field that is not indexed.
    #[test]
    fn schema_with_other_tokenizer_or_unindexed_field_does_not_match() {
        assert!(schema_matches(&schema_with(|d| *d)), "helper builds the expected schema");
        let other_tokenizer = |name: &'static str| {
            schema_with(move |d| if d.name == name { FieldDescriptor { tokenizer: Some("default"), ..*d } } else { *d })
        };
        assert!(!schema_matches(&other_tokenizer("content")));
        assert!(!schema_matches(&other_tokenizer("autocomplete_word")));
        assert!(!schema_matches(&other_tokenizer("notes")), "json field");
        let unindexed =
            |name: &'static str| schema_with(move |d| if d.name == name { FieldDescriptor { indexed: false, ..*d } } else { *d });
        for name in ["title", "custom_fields", "id", "owner_id", "created"] {
            assert!(!schema_matches(&unindexed(name)), "{name} not indexed");
        }
    }

    #[test]
    fn settings_check() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(check_index_dir(dir.path(), Some("en")), IndexState::SettingsMismatch(_)));
        // schema 5 (tantivy 0.27 stemmer): an index written with version 4 (older PaperRust or
        // paperless-ngx) is rebuilt even when its fingerprint matches
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            format!(r#"{{"schema_version": 4, "language": "en", "schema_fingerprint": "{SCHEMA_FINGERPRINT}"}}"#),
        )
        .unwrap();
        assert_eq!(check_index_dir(dir.path(), Some("en")), IndexState::SettingsMismatch("schema version".into()));
        // PR-314: an arbitrary or missing fingerprint is a mismatch
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            format!(r#"{{"schema_version": {SCHEMA_VERSION}, "language": "en", "schema_fingerprint": "x"}}"#),
        )
        .unwrap();
        assert_eq!(check_index_dir(dir.path(), Some("en")), IndexState::SettingsMismatch("schema fingerprint".into()));
        std::fs::write(dir.path().join(SETTINGS_FILE), format!(r#"{{"schema_version": {SCHEMA_VERSION}, "language": "en"}}"#)).unwrap();
        assert_eq!(check_index_dir(dir.path(), Some("en")), IndexState::SettingsMismatch("schema fingerprint".into()));
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            format!(r#"{{"schema_version": {SCHEMA_VERSION}, "language": "en", "schema_fingerprint": "{SCHEMA_FINGERPRINT}"}}"#),
        )
        .unwrap();
        assert_eq!(check_index_dir(dir.path(), Some("en")), IndexState::Ok);
        assert!(matches!(check_index_dir(dir.path(), None), IndexState::SettingsMismatch(_)));
        std::fs::write(dir.path().join(REBUILD_MARKER), "").unwrap();
        assert_eq!(check_index_dir(dir.path(), Some("en")), IndexState::Rebuilding);
    }
}
