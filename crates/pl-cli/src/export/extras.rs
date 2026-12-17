//! PaperRust extensions in export and import (tests/chaos C6, docs/contract/pl-cli.md "Extras").
//!
//! The upstream format (`manifest.json`, Django's serializer) only knows the models of paperless-ngx.
//! PaperRust's own data – "else" branches and AI conditions of the workflows, workflow history,
//! system settings, roles, ASN ranges, life areas, folders, term aliases, detected deadlines,
//! AI history, question history, scanners, processed mails – was so far **lost** when backing up
//! with `document_exporter` (finding C6-1). It is now stored in a separate file [`FILE_NAME`] next to
//! `manifest.json`: paperless-ngx ignores it on the way back, PaperRust's `document_importer`
//! loads it after the upstream models in the same transaction.
//!
//! Format: `{"version": 1, "tables": {"<table>": [{column: value, …}, …], …}}` (rows as
//! `row_to_json`). On import the rows of the contained tables are replaced (default rows
//! of the fresh installation, e.g. built-in roles, give way to the backed-up ones); only columns that exist
//! in source **and** target are written, then the sequences are adjusted.
//!
//! The file is written and read as a stream, [`BATCH_ROWS`] rows at a time (PR-444), from the same
//! database snapshot as `manifest.json` (PR-324). Before the import deletes anything the whole
//! file is checked ([`validate`], PR-443).
//!
//! Not included (with reason; each one is listed in docs/contract/pl-cli.md "Extras"):
//! encrypted settings (`paperrust_setting.secret_ct`, the key is tied to the target system –
//! re-enter secrets after restoring), device/MCP tokens (`paperrust_device_token`,
//! `paperrust_ai_mcp_scope`: reissue access), derived or operational states (counters, grant
//! index, sync, queue, backup, protection and check states, `paperrust_doc_date_state`,
//! `paperrust_ai_job` – are rebuilt).

use std::io::Write;
use std::path::Path;

use serde::de::{DeserializeSeed, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sqlx::{PgConnection, Row};

use crate::{CliError, CliResult};

/// File name next to `manifest.json`.
pub const FILE_NAME: &str = "paperrust-extras.json";
/// Format version.
pub const VERSION: i64 = 1;

/// Tables in insertion order (foreign keys first), with optional row selection.
pub const TABLES: &[(&str, Option<&str>)] = &[
    ("paperrust_role_config", None),
    ("paperrust_role", None),
    ("paperrust_role_assignment", None),
    ("paperrust_setting", Some("secret_ct IS NULL")),
    // who changed which setting when (secrets are stored as '***' there); PR-230
    ("paperrust_setting_history", None),
    ("paperrust_asn_config", None),
    ("paperrust_asn_range", None),
    ("paperrust_asn_print", None),
    ("paperrust_life_area", None),
    // folder view (pl-api-v2 folders): tree, document → folder, shares – parents first
    ("paperrust_folder", None),
    ("paperrust_document_folder", None),
    ("paperrust_folder_grant", None),
    // original checksum of shrunk documents (pl-consumer source_checksum, duplicate detection)
    ("paperrust_source_checksum", None),
    ("paperrust_taxonomy_alias", None),
    ("paperrust_workflow_ext", None),
    ("paperrust_workflow_else_action", None),
    ("paperrust_workflow_run", None),
    ("paperrust_doc_date", None),
    // per user: deadline done / snoozed until (PR-230; cannot be rebuilt)
    ("paperrust_timeline_state", None),
    // evidence which version is a redacted one (checksum watch list, PR-230)
    ("paperrust_redaction", None),
    ("paperrust_ai_prompt", None),
    // PR-254: `_claim.*` rows are short-lived claims of a running process, not options
    ("paperrust_ai_option", Some("left(key, 7) <> '_claim.'")),
    ("paperrust_ai_audit", None),
    ("paperrust_ai_review", None),
    // original OCR text next to the AI text of the last AI run (revert/compare, PR-230)
    ("paperrust_ai_transcript", None),
    ("paperrust_ask_conversation", None),
    ("paperrust_ask_message", None),
    ("paperrust_scanner", None),
    ("paperrust_scan_device", None),
    // upstream table that the upstream exporter does not back up: without it the mail fetch after a
    // restore fetches already processed mails again (duplicates caught only via the checksum).
    ("paperless_mail_processedmail", None),
];

fn ident(t: &str) -> String {
    format!("\"{}\"", t.replace('"', "\"\""))
}

async fn table_exists(conn: &mut PgConnection, t: &str) -> CliResult<bool> {
    let ok: bool = sqlx::query_scalar("SELECT to_regclass('public.' || quote_ident($1)) IS NOT NULL").bind(t).fetch_one(&mut *conn).await?;
    Ok(ok)
}

async fn columns(conn: &mut PgConnection, t: &str) -> CliResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT column_name::text FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1 \
         AND is_generated = 'NEVER' ORDER BY ordinal_position",
    )
    .bind(t)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(|r| r.try_get::<String, _>(0).map_err(CliError::from)).collect()
}

/// Rows held in memory at once, on export and on import (PR-444). The memory needed for the
/// extension data is bounded by this many rows of the widest table (import: up to three such
/// batches – one being parsed, one in the hand-over, one being inserted), not by the table size.
pub const BATCH_ROWS: usize = 500;

/// Writes all existing extension tables as one JSON document to `out`, row batch by row batch
/// (server-side cursor). Must run inside a transaction: the caller's snapshot decides what is
/// read – the exporter passes the transaction of the main manifest, so both parts of the backup
/// show the same database state (PR-324). Returns the number of rows.
pub async fn dump_to(conn: &mut PgConnection, out: &mut (dyn Write + Send)) -> CliResult<usize> {
    let mut total = 0usize;
    write!(out, "{{\n  \"version\": {VERSION},\n  \"tables\": {{")?;
    let mut first_table = true;
    for (t, filter) in TABLES {
        if !table_exists(conn, t).await? {
            continue;
        }
        if !first_table {
            out.write_all(b",")?;
        }
        first_table = false;
        write!(out, "\n    {}: [", crate::pyjson::dumps(&Value::String((*t).to_string()), None))?;
        let w = filter.map(|f| format!(" WHERE {f}")).unwrap_or_default();
        sqlx::raw_sql(sqlx::AssertSqlSafe(&*format!(
            "DECLARE pl_cli_extras NO SCROLL CURSOR FOR SELECT row_to_json(x)::text FROM {} x{w} ORDER BY 1",
            ident(t)
        )))
        .execute(&mut *conn)
        .await?;
        let mut first_row = true;
        loop {
            let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(&*format!("FETCH {BATCH_ROWS} FROM pl_cli_extras"))).fetch_all(&mut *conn).await?;
            if rows.is_empty() {
                break;
            }
            for r in &rows {
                // one row = one JSON object on one line, as PostgreSQL wrote it
                let line: String = r.try_get(0)?;
                out.write_all(if first_row { b"\n      " } else { b",\n      " })?;
                first_row = false;
                out.write_all(line.as_bytes())?;
                total += 1;
            }
        }
        sqlx::raw_sql("CLOSE pl_cli_extras").execute(&mut *conn).await?;
        out.write_all(if first_row { b"]" } else { b"\n    ]" })?;
    }
    out.write_all(if first_table { b"}\n}" } else { b"\n  }\n}" })?;
    Ok(total)
}

// ------------------------------------------------------------------ Reading (stream)

/// Piece of the extras file in reading order.
#[derive(Debug)]
enum Event {
    Version(Value),
    /// start of a table; the following [`Event::Rows`] belong to it
    Table(String),
    Rows(Vec<Value>),
}

type Sink<'a> = &'a mut dyn FnMut(Event) -> Result<(), String>;

struct TopSeed<'a> {
    f: Sink<'a>,
    batch: usize,
}

impl<'de> DeserializeSeed<'de> for TopSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for TopSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object with \"version\" and \"tables\"")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let TopSeed { f, batch } = self;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "version" => {
                    let v: Value = map.next_value()?;
                    f(Event::Version(v)).map_err(A::Error::custom)?;
                }
                "tables" => map.next_value_seed(TablesSeed { f: &mut *f, batch })?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

struct TablesSeed<'a> {
    f: Sink<'a>,
    batch: usize,
}

impl<'de> DeserializeSeed<'de> for TablesSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for TablesSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"tables\" as an object of table name -> rows")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let TablesSeed { f, batch } = self;
        while let Some(name) = map.next_key::<String>()? {
            f(Event::Table(name.clone())).map_err(A::Error::custom)?;
            map.next_value_seed(RowsSeed { f: &mut *f, batch, table: &name })?;
        }
        Ok(())
    }
}

struct RowsSeed<'a> {
    f: Sink<'a>,
    batch: usize,
    table: &'a str,
}

impl<'de> DeserializeSeed<'de> for RowsSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RowsSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "an array of rows for table \"{}\"", self.table)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let RowsSeed { f, batch, table } = self;
        let mut buf: Vec<Value> = Vec::new();
        while let Some(v) = seq.next_element::<Value>()? {
            if !v.is_object() {
                return Err(A::Error::custom(format!("table \"{table}\": a row is not an object")));
            }
            buf.push(v);
            if buf.len() >= batch.max(1) {
                f(Event::Rows(std::mem::take(&mut buf))).map_err(A::Error::custom)?;
            }
        }
        if !buf.is_empty() {
            f(Event::Rows(buf)).map_err(A::Error::custom)?;
        }
        Ok(())
    }
}

/// Reads the extras file piece by piece; at most `batch` rows are in memory at once.
fn read_stream(path: &Path, batch: usize, f: Sink<'_>) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::with_capacity(1 << 16, file));
    TopSeed { f, batch }.deserialize(&mut de).map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())
}

/// What the file contains for one table (after the structural check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TableInfo {
    pub name: String,
    pub rows: usize,
    /// column names of the rows (all rows of a table have the same ones)
    pub keys: Vec<String>,
}

fn invalid(msg: impl std::fmt::Display) -> CliError {
    CliError::Command(format!("{FILE_NAME} is damaged, nothing was changed: {msg}"))
}

/// Structural check of the whole file without touching the database (PR-443): known version,
/// `tables` present, every table value an array of objects, the same columns in every row of a
/// table, no table twice. Only after this may the import delete anything.
pub(crate) fn validate(path: &Path) -> CliResult<Vec<TableInfo>> {
    let mut version: Option<Value> = None;
    let mut tables: Vec<TableInfo> = Vec::new();
    let mut sorted_keys: Vec<String> = Vec::new();
    let mut seen_tables = false;
    let r = read_stream(path, BATCH_ROWS, &mut |ev| {
        match ev {
            Event::Version(v) => version = Some(v),
            Event::Table(name) => {
                seen_tables = true;
                if tables.iter().any(|t| t.name == name) {
                    return Err(format!("table \"{name}\" appears twice"));
                }
                tables.push(TableInfo { name, rows: 0, keys: Vec::new() });
            }
            Event::Rows(rows) => {
                let Some(t) = tables.last_mut() else { return Err("rows without a table".into()) };
                for row in &rows {
                    let Some(o) = row.as_object() else { return Err(format!("table \"{}\": a row is not an object", t.name)) };
                    let mut keys: Vec<String> = o.keys().cloned().collect();
                    keys.sort_unstable();
                    if t.rows == 0 {
                        if keys.is_empty() {
                            return Err(format!("table \"{}\": a row has no columns", t.name));
                        }
                        t.keys = o.keys().cloned().collect();
                        sorted_keys = keys;
                    } else if keys != sorted_keys {
                        return Err(format!("table \"{}\": row {} has other columns than the first row", t.name, t.rows + 1));
                    }
                    t.rows += 1;
                }
            }
        }
        Ok(())
    });
    r.map_err(invalid)?;
    let v = version.as_ref().and_then(Value::as_i64).unwrap_or(0);
    if v != VERSION {
        return Err(CliError::Command(format!("{FILE_NAME}: unsupported version {v} (expected {VERSION})")));
    }
    // an object without "tables" (or with an empty one) restores nothing; a missing key is an error
    if !seen_tables && !has_tables_key(path) {
        return Err(CliError::Command(format!("{FILE_NAME}: missing \"tables\"")));
    }
    Ok(tables)
}

/// `"tables"` present at the top level (also when empty).
fn has_tables_key(path: &Path) -> bool {
    struct Keys;
    impl<'de> Visitor<'de> for Keys {
        type Value = bool;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut found = false;
            while let Some(k) = map.next_key::<String>()? {
                found |= k == "tables";
                map.next_value::<IgnoredAny>()?;
            }
            Ok(found)
        }
    }
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(file));
    serde::Deserializer::deserialize_map(&mut de, Keys).unwrap_or(false)
}

/// How the rows of one table are written.
struct Plan {
    table: &'static str,
    cols: String,
    overriding: bool,
    has_id: bool,
}

/// Loads the tables of an extras file (in the import's transaction). Returns the row count.
///
/// Order (PR-443): 1. structural check of the whole file ([`validate`]), 2. check against the
/// target schema (every table with rows needs at least one column that exists here), 3. only then
/// empty the contained tables, 4. fill them batch by batch ([`BATCH_ROWS`], PR-444). Any error
/// before step 3 leaves the target untouched; an error later rolls back with the import.
pub async fn load_file(conn: &mut PgConnection, path: &Path) -> CliResult<usize> {
    let infos = validate(path)?;
    let mut plans: Vec<Plan> = Vec::new();
    let mut usable: Vec<&'static str> = Vec::new();
    for info in &infos {
        if !TABLES.iter().any(|(t, _)| *t == info.name) {
            println!("Skipping {} from {FILE_NAME}: not a table this version restores", info.name);
        }
    }
    // insertion order of TABLES (foreign keys first), not the order in the file
    for (t, _) in TABLES {
        let Some(info) = infos.iter().find(|i| i.name == *t) else { continue };
        if !table_exists(conn, t).await? {
            println!("Skipping {t} from {FILE_NAME}: table does not exist in this version");
            continue;
        }
        usable.push(t);
        if info.rows == 0 {
            continue;
        }
        let have = columns(conn, t).await?;
        let keys: Vec<&String> = info.keys.iter().filter(|k| have.iter().any(|c| c == *k)).collect();
        if keys.is_empty() {
            return Err(invalid(format!("table \"{t}\" has {} row(s) but none of its columns exists here", info.rows)));
        }
        // identity columns with GENERATED ALWAYS need OVERRIDING SYSTEM VALUE
        let overriding: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1 \
             AND identity_generation = 'ALWAYS')",
        )
        .bind(*t)
        .fetch_one(&mut *conn)
        .await?;
        plans.push(Plan {
            table: t,
            cols: keys.iter().map(|k| ident(k)).collect::<Vec<_>>().join(", "),
            overriding,
            has_id: keys.iter().any(|k| *k == "id"),
        });
    }
    // everything checked: empty all affected tables (reverse order), then fill
    for t in usable.iter().rev() {
        sqlx::query(sqlx::AssertSqlSafe(&*format!("DELETE FROM {}", ident(t)))).execute(&mut *conn).await?;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Event>(1);
    let file = path.to_path_buf();
    let reader = tokio::task::spawn_blocking(move || {
        read_stream(&file, BATCH_ROWS, &mut |ev| tx.blocking_send(ev).map_err(|_| "aborted".to_string()))
    });
    let mut total = 0usize;
    let mut current: Option<&Plan> = None;
    let mut failed: Option<CliError> = None;
    while let Some(ev) = rx.recv().await {
        match ev {
            Event::Version(_) => {}
            Event::Table(name) => current = plans.iter().find(|p| p.table == name),
            Event::Rows(rows) => {
                let Some(p) = current else { continue };
                let n = rows.len();
                let overriding = if p.overriding { " OVERRIDING SYSTEM VALUE" } else { "" };
                let r = sqlx::query(sqlx::AssertSqlSafe(&*format!(
                    "INSERT INTO {tbl} ({cols}){overriding} SELECT {cols} FROM json_populate_recordset(NULL::{tbl}, $1::json)",
                    tbl = ident(p.table),
                    cols = p.cols
                )))
                .bind(Value::Array(rows))
                .execute(&mut *conn)
                .await;
                if let Err(e) = r {
                    failed = Some(CliError::Command(format!("{FILE_NAME}: could not restore {}: {e}", p.table)));
                    break;
                }
                total += n;
            }
        }
    }
    // a closed receiver ends the reader
    drop(rx);
    let read = reader.await;
    if let Some(e) = failed {
        return Err(e);
    }
    match read {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(invalid(e)),
        Err(e) => return Err(CliError::Other(format!("{FILE_NAME}: reader task failed: {e}"))),
    }
    // adjust the sequence of the id column (if present)
    for p in plans.iter().filter(|p| p.has_id) {
        sqlx::query(sqlx::AssertSqlSafe(&*format!(
            "SELECT setval(s, coalesce((SELECT max(id) FROM {tbl}), 1), (SELECT max(id) FROM {tbl}) IS NOT NULL) \
             FROM pg_get_serial_sequence($1, 'id') s WHERE s IS NOT NULL",
            tbl = ident(p.table)
        )))
        .bind(format!("public.{}", p.table))
        .execute(&mut *conn)
        .await?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_order_has_parents_first() {
        let pos = |t: &str| TABLES.iter().position(|(x, _)| *x == t).unwrap();
        assert!(pos("paperrust_role") < pos("paperrust_role_assignment"));
        assert!(pos("paperrust_ai_audit") < pos("paperrust_ai_review"));
        assert!(pos("paperrust_ask_conversation") < pos("paperrust_ask_message"));
        assert!(pos("paperrust_folder") < pos("paperrust_document_folder"));
        assert!(pos("paperrust_folder") < pos("paperrust_folder_grant"));
        // secrets and access credentials are not included
        assert!(!TABLES.iter().any(|(t, _)| *t == "paperrust_device_token" || *t == "paperrust_ai_mcp_scope"));
        assert_eq!(TABLES.iter().find(|(t, _)| *t == "paperrust_setting").unwrap().1, Some("secret_ct IS NULL"));
    }

    /// PR-230: user states and evidence that cannot be rebuilt are part of the backup.
    #[test]
    fn user_states_and_evidence_are_backed_up() {
        for t in ["paperrust_timeline_state", "paperrust_redaction", "paperrust_ai_transcript", "paperrust_setting_history"] {
            assert!(TABLES.iter().any(|(x, _)| *x == t), "{t}");
        }
        let mut names: Vec<&str> = TABLES.iter().map(|(t, _)| *t).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TABLES.len(), "no table twice");
    }

    #[test]
    fn quoting() {
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
    }

    fn file(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(FILE_NAME);
        std::fs::write(&p, content).unwrap();
        (d, p)
    }

    /// PR-444: rows arrive in batches of at most the given size, in file order.
    #[test]
    fn stream_reads_in_batches() {
        let rows: Vec<String> = (0..7).map(|i| format!("{{\"id\": {i}, \"name\": \"n{i}\"}}")).collect();
        let (_d, p) = file(&format!(
            "{{\"version\": 1, \"other\": [1, {{\"x\": 2}}], \"tables\": {{\"a\": [{}], \"b\": [], \"c\": [{{\"k\": null}}]}}}}",
            rows.join(", ")
        ));
        let mut log: Vec<String> = Vec::new();
        read_stream(&p, 3, &mut |ev| {
            log.push(match ev {
                Event::Version(v) => format!("v{v}"),
                Event::Table(t) => format!("t:{t}"),
                Event::Rows(r) => format!("r{}", r.len()),
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(log, ["v1", "t:a", "r3", "r3", "r1", "t:b", "t:c", "r1"]);
        let info = validate(&p).unwrap();
        assert_eq!(info.len(), 3);
        assert_eq!(info[0], TableInfo { name: "a".into(), rows: 7, keys: vec!["id".into(), "name".into()] });
        assert_eq!(info[1].rows, 0);
    }

    /// PR-443: a wrongly typed table value or an unexpected row structure is an error of the
    /// structural check – it runs before the import deletes anything.
    #[test]
    fn damaged_file_is_rejected_before_any_change() {
        for (bad, why) in [
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": \"oops\"}}", "table value is a string"),
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": {\"id\": 1}}}", "table value is an object"),
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": null}}", "table value is null"),
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": [1, 2]}}", "rows are numbers"),
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": [{}]}}", "row without columns"),
            ("{\"version\": 1, \"tables\": {\"paperrust_role\": [{\"id\": 1}, {\"name\": \"x\"}]}}", "rows differ"),
            ("{\"version\": 1, \"tables\": {\"a\": [], \"a\": []}}", "table twice"),
            ("{\"version\": 1, \"tables\": [1]}", "tables is an array"),
            ("{\"version\": 1, \"tables\": {\"a\": [{\"id\": 1}]", "truncated"),
            ("[]", "not an object"),
        ] {
            let (_d, p) = file(bad);
            let e = validate(&p).unwrap_err().to_string();
            assert!(e.contains("is damaged, nothing was changed"), "{why}: {e}");
        }
        let (_d, p) = file("{\"version\": 2, \"tables\": {}}");
        assert!(validate(&p).unwrap_err().to_string().contains("unsupported version 2"));
        let (_d, p) = file("{\"version\": 1}");
        assert!(validate(&p).unwrap_err().to_string().contains("missing \"tables\""));
        let (_d, p) = file("{\"tables\": {}, \"version\": 1}");
        assert!(validate(&p).unwrap().is_empty());
    }
}
