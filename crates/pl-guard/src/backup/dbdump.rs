//! Database dump without `pg_dump`: all tables in schema `public` via `COPY … TO STDOUT`
//! (text format) in one read transaction (`REPEATABLE READ`, i.e. a consistent state), gzip-compressed.
//!
//! The schema itself is **not** included: it is created on restore with
//! `paperrust manage migrate` in the same version. [`restore`] then empties the backed-up
//! tables (and only those, see [`truncate_scope`]) and restores the rows via `COPY … FROM STDIN`
//! (one transaction; Django's foreign keys are `DEFERRABLE INITIALLY DEFERRED`, own triggers are
//! switched off briefly and get their previous mode back), afterwards the sequences are set to
//! the progress stored in the dump.
//!
//! Format (before gzip):
//! ```text
//! PAPERRUST-DBDUMP 1\n
//! T {"table":"documents_tag","columns":["id","name",…]}\n
//! D <length>\n<COPY text>      (any number of times)
//! E\n                          (end of table)
//! S {"sequence":"auth_user_id_seq","last_value":42}\n   (after the tables; only sequences
//!                               in `public` that have been used; missing in older dumps)
//! Z\n                          (end)
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

const MAGIC: &str = "PAPERRUST-DBDUMP 1";
/// Longest accepted control line (`T {…}` with all column names of a table).
const MAX_LINE: usize = 4 * 1024 * 1024;
/// `COPY` data is passed on in pieces of at most this size, whatever length a chunk declares.
const COPY_PIECE: usize = 1024 * 1024;
/// Schema with the old guardian permission tables: its rows belong to the replaced state and
/// are emptied together with the tables they reference (contract, finding C6-2).
const LEGACY_SCHEMA: &str = "ngx_legacy";

#[derive(Debug, Serialize, Deserialize)]
struct TableHeader {
    table: String,
    columns: Vec<String>,
}

/// Progress of a sequence at dump time (`last_value` of a sequence that has been used).
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct SequenceState {
    sequence: String,
    last_value: i64,
}

/// Result of a dump.
#[derive(Debug, Default, Clone)]
pub struct DumpStats {
    pub tables: usize,
    /// uncompressed bytes
    pub bytes: u64,
}

fn qi(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Tables in schema `public` (alphabetical) with their writable columns.
async fn tables(conn: &mut sqlx::PgConnection) -> Result<Vec<TableHeader>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.table_name::text AS t, array_agg(c.column_name::text ORDER BY c.ordinal_position) AS cols
         FROM information_schema.columns c
         JOIN information_schema.tables t ON t.table_schema = c.table_schema AND t.table_name = c.table_name AND t.table_type = 'BASE TABLE'
         WHERE c.table_schema = 'public' AND c.is_generated = 'NEVER'
         GROUP BY c.table_name ORDER BY c.table_name",
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(|r| Ok(TableHeader { table: r.try_get("t")?, columns: r.try_get("cols")? })).collect()
}

/// Create (or truncate) `out` readable by the owner only: the dump is the whole database in
/// plaintext.
fn create_private(out: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let f = o.open(out)?;
    #[cfg(unix)]
    {
        // an already existing file keeps its old mode on open
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(f)
}

/// Write the dump to `out` (gzip). The file is private to the owner (Unix: mode 0600); a
/// failed dump removes the partial plaintext file again.
pub async fn dump(pool: &PgPool, out: &Path) -> Result<DumpStats, String> {
    let res = dump_to(pool, out).await;
    if res.is_err() {
        let _ = std::fs::remove_file(out);
    }
    res
}

async fn dump_to(pool: &PgPool, out: &Path) -> Result<DumpStats, String> {
    let file = create_private(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut gz = flate2::write::GzEncoder::new(std::io::BufWriter::new(file), flate2::Compression::new(6));
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await.map_err(|e| e.to_string())?;
    let list = tables(&mut tx).await.map_err(|e| e.to_string())?;
    let w = |gz: &mut flate2::write::GzEncoder<_>, b: &[u8]| gz.write_all(b).map_err(|e: std::io::Error| e.to_string());
    w(&mut gz, format!("{MAGIC}\n").as_bytes())?;
    let mut stats = DumpStats::default();
    for t in &list {
        let header = serde_json::to_string(t).map_err(|e| e.to_string())?;
        w(&mut gz, format!("T {header}\n").as_bytes())?;
        let cols = t.columns.iter().map(|c| qi(c)).collect::<Vec<_>>().join(", ");
        let stmt = format!("COPY (SELECT {cols} FROM public.{}) TO STDOUT", qi(&t.table));
        {
            let mut s = tx.copy_out_raw(&stmt).await.map_err(|e| format!("{}: {e}", t.table))?;
            while let Some(chunk) = s.try_next().await.map_err(|e| format!("{}: {e}", t.table))? {
                w(&mut gz, format!("D {}\n", chunk.len()).as_bytes())?;
                w(&mut gz, &chunk)?;
                stats.bytes += chunk.len() as u64;
            }
        }
        w(&mut gz, b"E\n")?;
        stats.tables += 1;
    }
    // sequence progress: a restore must not hand out ids again that were already used and
    // deleted before the dump (max(id)+1 alone would do that)
    let seqs = sqlx::query("SELECT sequencename::text AS s, last_value FROM pg_sequences WHERE schemaname = 'public' ORDER BY 1")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format!("sequences: {e}"))?;
    for r in seqs {
        let last: Option<i64> = r.try_get("last_value").map_err(|e| e.to_string())?;
        if let Some(last_value) = last {
            let st = SequenceState { sequence: r.try_get("s").map_err(|e| e.to_string())?, last_value };
            w(&mut gz, format!("S {}\n", serde_json::to_string(&st).map_err(|e| e.to_string())?).as_bytes())?;
        }
    }
    w(&mut gz, b"Z\n")?;
    tx.rollback().await.map_err(|e| e.to_string())?;
    let mut inner = gz.finish().map_err(|e| e.to_string())?;
    inner.flush().map_err(|e| e.to_string())?;
    Ok(stats)
}

/// Result of the restore.
#[derive(Debug, Default, Clone)]
pub struct RestoreStats {
    pub tables: usize,
    /// tables in the dump that do not exist in the target database (skipped)
    pub skipped: Vec<String>,
    pub rows: u64,
}

/// One control line, at most [`MAX_LINE`] bytes (a damaged dump must not make us read an
/// arbitrarily long "line" into memory).
fn read_line(r: &mut impl BufRead) -> Result<String, String> {
    let mut buf = Vec::new();
    (&mut *r).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf).map_err(|e| e.to_string())?;
    if buf.is_empty() {
        return Err("database dump ends unexpectedly".into());
    }
    if buf.len() > MAX_LINE {
        return Err("damaged database dump (control line too long)".into());
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|_| "damaged database dump (control line is not UTF-8)".to_string())
}

/// Declared length of a `D <length>` line.
fn chunk_len(line: &str) -> Option<u64> {
    line.strip_prefix("D ").and_then(|n| n.parse::<u64>().ok())
}

/// A table with its schema.
type Tbl = (String, String);

/// Tables that have to be emptied together with the restored ones because a foreign key
/// (directly or over several steps) points from them to a restored table. `edges`:
/// (referencing table, referenced table). The restored tables themselves are not returned.
pub fn truncate_scope(restored: &[Tbl], edges: &[(Tbl, Tbl)]) -> Vec<Tbl> {
    let mut scope: std::collections::BTreeSet<&Tbl> = restored.iter().collect();
    let mut extra: Vec<Tbl> = Vec::new();
    loop {
        let before = scope.len();
        for (child, parent) in edges {
            if scope.contains(parent) && scope.insert(child) {
                extra.push(child.clone());
            }
        }
        if scope.len() == before {
            break;
        }
    }
    extra.sort();
    extra
}

/// Statement that gives a trigger its previous firing mode back (`pg_trigger.tgenabled`) after
/// it was disabled for the restore. `Ok(None)`: it was disabled before and stays disabled.
fn trigger_restore_sql(table: &str, trigger: &str, state: &str) -> Result<Option<String>, String> {
    let mode = match state {
        "D" => return Ok(None),
        "O" => "ENABLE",
        "R" => "ENABLE REPLICA",
        "A" => "ENABLE ALWAYS",
        other => return Err(format!("trigger {trigger} on {table}: unknown mode {other:?}")),
    };
    Ok(Some(format!("ALTER TABLE public.{} {mode} TRIGGER {}", qi(table), qi(trigger))))
}

/// Value a sequence is set to after the restore (as "last value handed out"): the progress
/// stored in the dump, but never below the largest restored id. `None`: leave the sequence
/// at its start (empty table, sequence never used).
fn sequence_value(max_id: Option<i64>, saved: Option<i64>) -> Option<i64> {
    match (max_id, saved) {
        (Some(m), Some(s)) => Some(m.max(s)),
        (m, s) => m.or(s),
    }
}

/// Tables of the dump that do not exist in the target database (in dump order).
pub fn missing_tables(in_dump: &[String], existing: &[String]) -> Vec<String> {
    in_dump.iter().filter(|t| !existing.contains(t)).cloned().collect()
}

/// Missing tables mean lost data (e.g. the target was migrated with an older version):
/// refuse unless the caller explicitly allows skipping them.
pub fn check_missing_tables(missing: &[String], allow_missing: bool) -> Result<(), String> {
    if missing.is_empty() || allow_missing {
        return Ok(());
    }
    Err(format!(
        "{} table(s) of the dump do not exist in the target database: {}. Run `paperrust manage migrate` with the same          version first, or pass --allow-missing-tables to skip them (their rows are not restored)",
        missing.len(),
        missing.join(", ")
    ))
}

/// Restore a dump into a **migrated** database. Existing rows of the backed-up
/// tables are replaced. Tables of the dump missing in the target fail the restore
/// (before anything is changed) unless `allow_missing` is set; then they are skipped
/// and listed in [`RestoreStats::skipped`].
///
/// Only the tables of the dump are emptied. Tables of the target that are not in the dump keep
/// their rows, triggers and sequences. If such a table references a restored table by a
/// foreign key it would have to be emptied as well: that is done only if it has no rows or
/// belongs to the legacy schema `ngx_legacy`; otherwise the restore stops before any change.
pub async fn restore(pool: &PgPool, dump_file: &Path, allow_missing: bool) -> Result<RestoreStats, String> {
    let f = std::fs::File::open(dump_file).map_err(|e| format!("{}: {e}", dump_file.display()))?;
    let mut r = BufReader::new(flate2::read::GzDecoder::new(f));
    if read_line(&mut r)? != MAGIC {
        return Err("not a PaperRust database dump".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let existing: Vec<String> = sqlx::query_scalar("SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' ORDER BY 1")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    // 0. checks before any change (pre-scan of the whole dump, without holding it in memory:
    //    a damaged dump fails here)
    let p = dump_file.to_path_buf();
    let in_dump = tokio::task::spawn_blocking(move || tables_in_dump(&p)).await.map_err(|e| e.to_string())??;
    check_missing_tables(&missing_tables(&in_dump, &existing), allow_missing)?;
    let mut restored: Vec<String> = Vec::new();
    for t in &in_dump {
        if restored.contains(t) {
            return Err(format!("damaged database dump (table {t} appears twice)"));
        }
        if existing.contains(t) {
            restored.push(t.clone());
        }
    }
    // tables outside the dump that reference restored tables
    let edges: Vec<(Tbl, Tbl)> = sqlx::query(
        "SELECT DISTINCT cn.nspname::text AS cs, c.relname::text AS ct, pn.nspname::text AS ps, p.relname::text AS pt
         FROM pg_constraint k
         JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace cn ON cn.oid = c.relnamespace
         JOIN pg_class p ON p.oid = k.confrelid JOIN pg_namespace pn ON pn.oid = p.relnamespace
         WHERE k.contype = 'f' AND k.conrelid <> k.confrelid",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?
    .iter()
    .map(|r| Ok(((r.try_get("cs")?, r.try_get("ct")?), (r.try_get("ps")?, r.try_get("pt")?))))
    .collect::<Result<_, sqlx::Error>>()
    .map_err(|e| e.to_string())?;
    let restored_q: Vec<Tbl> = restored.iter().map(|t| ("public".to_string(), t.clone())).collect();
    let extra = truncate_scope(&restored_q, &edges);
    let fq = |(s, t): &Tbl| format!("{}.{}", qi(s), qi(t));
    let truncate: Vec<String> = restored_q.iter().chain(extra.iter()).map(fq).collect();
    if !truncate.is_empty() {
        // lock first, so that the "has no rows" check below still holds at TRUNCATE
        sqlx::query(sqlx::AssertSqlSafe(&*format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", truncate.join(", "))))
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("LOCK TABLE: {e}"))?;
    }
    let mut blocking: Vec<String> = Vec::new();
    for t in extra.iter().filter(|t| t.0 != LEGACY_SCHEMA) {
        let has_rows: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(&*format!("SELECT EXISTS (SELECT 1 FROM {})", fq(t))))
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        if has_rows {
            blocking.push(format!("{}.{}", t.0, t.1));
        }
    }
    if !blocking.is_empty() {
        return Err(format!(
            "{} table(s) that are not part of the backup contain rows and reference tables that would be replaced: {}. \
             Restoring would delete these rows, so nothing was changed. Move or empty these tables first, then restore again",
            blocking.len(),
            blocking.join(", ")
        ));
    }
    // 1. own triggers of the restored tables off while no checks are pending yet
    //    (PostgreSQL forbids ALTER TABLE with deferred trigger events). Each trigger is
    //    switched individually and gets its previous mode back in step 4.
    let triggers: Vec<(String, String, String)> = sqlx::query(
        "SELECT c.relname::text AS tbl, t.tgname::text AS trg, t.tgenabled::text AS st
         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND NOT t.tgisinternal AND c.relname::text = ANY($1) ORDER BY 1, 2",
    )
    .bind(&restored)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?
    .iter()
    .map(|r| Ok((r.try_get("tbl")?, r.try_get("trg")?, r.try_get("st")?)))
    .collect::<Result<_, sqlx::Error>>()
    .map_err(|e| e.to_string())?;
    let mut reenable: Vec<String> = Vec::new();
    for (tbl, trg, st) in &triggers {
        if let Some(sql) = trigger_restore_sql(tbl, trg, st)? {
            reenable.push(sql);
            sqlx::query(sqlx::AssertSqlSafe(&*format!("ALTER TABLE public.{} DISABLE TRIGGER {}", qi(tbl), qi(trg))))
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("{tbl}: {e}"))?;
        }
    }
    // 2. check foreign keys only at the end (Django: DEFERRABLE INITIALLY DEFERRED), empty the
    //    restored tables. No CASCADE: every table that is emptied is named here, so PostgreSQL
    //    refuses if anything else still references them (instead of silently emptying it).
    sqlx::query("SET CONSTRAINTS ALL DEFERRED").execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if !truncate.is_empty() {
        sqlx::query(sqlx::AssertSqlSafe(&*format!("TRUNCATE {} RESTART IDENTITY", truncate.join(", "))))
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("TRUNCATE: {e}"))?;
    }
    // 3. restore tables
    let mut stats = RestoreStats::default();
    let mut sequences: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    loop {
        let line = read_line(&mut r)?;
        if line == "Z" {
            break;
        }
        if let Some(st) = line.strip_prefix("S ") {
            let st: SequenceState = serde_json::from_str(st).map_err(|e| format!("damaged database dump (sequence): {e}"))?;
            sequences.insert(st.sequence, st.last_value);
            continue;
        }
        let Some(h) = line.strip_prefix("T ") else {
            return Err(format!("damaged database dump (unexpected line {:?})", line.chars().take(40).collect::<String>()));
        };
        let h: TableHeader = serde_json::from_str(h).map_err(|e| e.to_string())?;
        let present = restored.contains(&h.table);
        if !present {
            stats.skipped.push(h.table.clone());
        }
        let cols = h.columns.iter().map(|c| qi(c)).collect::<Vec<_>>().join(", ");
        let mut copy = if present {
            Some(
                tx.copy_in_raw(&format!("COPY public.{} ({cols}) FROM STDIN", qi(&h.table)))
                    .await
                    .map_err(|e| format!("{}: {e}", h.table))?,
            )
        } else {
            None
        };
        loop {
            let l = read_line(&mut r)?;
            if l == "E" {
                break;
            }
            let Some(mut left) = chunk_len(&l) else {
                return Err("damaged database dump (bad chunk header)".into());
            };
            // pass the data on in bounded pieces: the declared length never sizes a buffer
            while left > 0 {
                let take = left.min(COPY_PIECE as u64) as usize;
                let mut buf = vec![0u8; take];
                r.read_exact(&mut buf).map_err(|e| format!("damaged database dump (chunk shorter than declared): {e}"))?;
                if let Some(c) = copy.as_mut() {
                    c.send(buf).await.map_err(|e| format!("{}: {e}", h.table))?;
                }
                left -= take as u64;
            }
        }
        if let Some(c) = copy {
            stats.rows += c.finish().await.map_err(|e| format!("{}: {e}", h.table))?;
            stats.tables += 1;
        }
    }
    // 4. check foreign keys now (afterwards no events are pending), triggers back to their
    //    previous mode
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE").execute(&mut *tx).await.map_err(|e| format!("foreign keys: {e}"))?;
    for sql in &reenable {
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str())).execute(&mut *tx).await.map_err(|e| format!("triggers: {e}"))?;
    }
    reset_sequences(&mut tx, &restored, &sequences).await.map_err(|e| format!("sequences: {e}"))?;
    tx.commit().await.map_err(|e| format!("commit (foreign keys checked here): {e}"))?;
    Ok(stats)
}

/// Set the sequences (serial/identity) of the restored tables: to the progress stored in the
/// dump, at least to max(id) (see [`sequence_value`]). Dumps without sequence lines (older
/// versions) fall back to max(id). Sequences of other tables are not touched.
async fn reset_sequences(
    conn: &mut sqlx::PgConnection,
    restored: &[String],
    saved: &std::collections::HashMap<String, i64>,
) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT s.oid::regclass::text AS seq, s.relname::text AS seqname, sn.nspname::text AS seqschema,
                t.relname::text AS tbl, a.attname::text AS col
         FROM pg_class s
         JOIN pg_namespace sn ON sn.oid = s.relnamespace
         JOIN pg_depend d ON d.objid = s.oid AND d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass
         JOIN pg_class t ON t.oid = d.refobjid
         JOIN pg_namespace n ON n.oid = t.relnamespace AND n.nspname = 'public'
         JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid
         WHERE s.relkind = 'S' AND d.deptype IN ('a', 'i') AND t.relname::text = ANY($1)",
    )
    .bind(restored)
    .fetch_all(&mut *conn)
    .await?;
    for r in rows {
        let seq: String = r.try_get("seq")?;
        let seqname: String = r.try_get("seqname")?;
        let seqschema: String = r.try_get("seqschema")?;
        let tbl: String = r.try_get("tbl")?;
        let col: String = r.try_get("col")?;
        let max_id: Option<i64> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(&*format!("SELECT max({})::bigint FROM public.{}", qi(&col), qi(&tbl))))
                .fetch_one(&mut *conn)
                .await?;
        let saved = if seqschema == "public" { saved.get(&seqname).copied() } else { None };
        if let Some(v) = sequence_value(max_id, saved) {
            sqlx::query(sqlx::AssertSqlSafe(&*format!("SELECT setval('{}', $1, true)", seq.replace('\'', "''"))))
                .bind(v)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// Table list of a dump (for `backup list --verbose` and tests), without a database.
pub fn tables_in_dump(dump_file: &Path) -> Result<Vec<String>, String> {
    let f = std::fs::File::open(dump_file).map_err(|e| e.to_string())?;
    let mut r = BufReader::new(flate2::read::GzDecoder::new(f));
    if read_line(&mut r)? != MAGIC {
        return Err("not a PaperRust database dump".into());
    }
    let mut out = Vec::new();
    loop {
        let line = read_line(&mut r)?;
        if line == "Z" {
            return Ok(out);
        }
        if let Some(h) = line.strip_prefix("T ") {
            let h: TableHeader = serde_json::from_str(h).map_err(|e| e.to_string())?;
            out.push(h.table);
            continue;
        }
        if let Some(n) = chunk_len(&line) {
            let got = std::io::copy(&mut (&mut r).take(n), &mut std::io::sink()).map_err(|e| e.to_string())?;
            if got != n {
                return Err("damaged database dump (chunk shorter than declared)".into());
            }
            continue;
        }
        if line == "E" || line.starts_with("S ") {
            continue;
        }
        return Err(format!("damaged database dump (unexpected line {:?})", line.chars().take(40).collect::<String>()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(super::qi("a\"b"), "\"a\"\"b\"");
    }

    /// Regression: tables missing in the target schema were skipped silently (only a count
    /// was printed); now the restore fails with their names unless explicitly allowed.
    #[test]
    fn missing_tables_fail_unless_allowed() {
        let dump: Vec<String> = ["documents_tag", "paperrust_new", "auth_user"].iter().map(|s| s.to_string()).collect();
        let existing: Vec<String> = ["auth_user", "documents_tag"].iter().map(|s| s.to_string()).collect();
        let missing = missing_tables(&dump, &existing);
        assert_eq!(missing, vec!["paperrust_new".to_string()]);
        let e = check_missing_tables(&missing, false).unwrap_err();
        assert!(e.contains("paperrust_new") && e.contains("--allow-missing-tables"), "{e}");
        assert!(check_missing_tables(&missing, true).is_ok());
        assert!(check_missing_tables(&[], false).is_ok());
    }

    fn t(schema: &str, name: &str) -> Tbl {
        (schema.to_string(), name.to_string())
    }

    /// PR-155: only tables that reference a restored table (also over several steps) join the
    /// TRUNCATE; unrelated tables of the target are never part of it.
    #[test]
    fn truncate_scope_follows_foreign_keys_only() {
        let restored = vec![t("public", "auth_user"), t("public", "documents_document")];
        let edges = vec![
            (t("public", "documents_document"), t("public", "auth_user")),
            (t("ngx_legacy", "guardian_userobjectpermission"), t("public", "auth_user")),
            (t("other", "audit"), t("ngx_legacy", "guardian_userobjectpermission")),
            (t("public", "plugin_notes"), t("public", "plugin_topics")),
        ];
        assert_eq!(truncate_scope(&restored, &edges), vec![t("ngx_legacy", "guardian_userobjectpermission"), t("other", "audit")]);
        assert_eq!(truncate_scope(&restored, &[]), Vec::<Tbl>::new());
    }

    /// PR-396: every trigger gets its own previous mode back; a disabled one stays disabled.
    #[test]
    fn trigger_modes_are_restored_individually() {
        assert_eq!(trigger_restore_sql("t", "trg", "D").unwrap(), None);
        assert_eq!(trigger_restore_sql("t", "trg", "O").unwrap().unwrap(), "ALTER TABLE public.\"t\" ENABLE TRIGGER \"trg\"");
        assert!(trigger_restore_sql("t", "trg", "R").unwrap().unwrap().contains("ENABLE REPLICA TRIGGER"));
        assert!(trigger_restore_sql("t", "trg", "A").unwrap().unwrap().contains("ENABLE ALWAYS TRIGGER"));
        assert!(trigger_restore_sql("t", "trg", "x").is_err());
    }

    /// PR-395: an id that was used and deleted before the dump is not handed out again.
    #[test]
    fn sequence_keeps_the_progress_of_the_source() {
        assert_eq!(sequence_value(Some(7), Some(9)), Some(9), "id 8 and 9 were deleted before the dump");
        assert_eq!(sequence_value(Some(7), Some(3)), Some(7));
        assert_eq!(sequence_value(None, Some(9)), Some(9), "all rows deleted");
        assert_eq!(sequence_value(Some(7), None), Some(7), "dump of an older version");
        assert_eq!(sequence_value(None, None), None);
    }

    fn gz_file(dir: &Path, content: &[u8]) -> std::path::PathBuf {
        let p = dir.join("d.gz");
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&p).unwrap(), flate2::Compression::fast());
        gz.write_all(content).unwrap();
        gz.finish().unwrap();
        p
    }

    /// PR-160: a declared chunk length beyond the data, an endless control line or an unknown
    /// line fail the pre-scan (which runs before anything is changed) without a big allocation.
    #[test]
    fn damaged_dumps_fail_the_prescan() {
        let d = tempfile::tempdir().unwrap();
        let head = "PAPERRUST-DBDUMP 1\nT {\"table\":\"a\",\"columns\":[\"id\"]}\n";
        let e = tables_in_dump(&gz_file(d.path(), format!("{head}D 18446744073709551615\n1\nE\nZ\n").as_bytes())).unwrap_err();
        assert!(e.contains("shorter than declared"), "{e}");
        let e = tables_in_dump(&gz_file(d.path(), format!("{head}X\nZ\n").as_bytes())).unwrap_err();
        assert!(e.contains("unexpected line"), "{e}");
        let mut long = head.as_bytes().to_vec();
        long.extend(std::iter::repeat_n(b'x', MAX_LINE + 10));
        let e = tables_in_dump(&gz_file(d.path(), &long)).unwrap_err();
        assert!(e.contains("too long"), "{e}");
        // sequence lines are part of the format
        let ok = format!("{head}E\nS {{\"sequence\":\"a_id_seq\",\"last_value\":9}}\nZ\n");
        assert_eq!(tables_in_dump(&gz_file(d.path(), ok.as_bytes())).unwrap(), vec!["a".to_string()]);
    }

    /// PR-157: the plaintext dump file is private to the owner.
    #[cfg(unix)]
    #[test]
    fn dump_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("db.gz");
        std::fs::write(&p, b"old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(create_private(&p).unwrap());
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// The pre-scan reads table names from a dump file without a database.
    #[test]
    fn tables_in_dump_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("d.gz");
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&p).unwrap(), flate2::Compression::fast());
        gz.write_all(
            b"PAPERRUST-DBDUMP 1
T {\"table\":\"a\",\"columns\":[\"id\"]}
D 2
1
E
T {\"table\":\"b\",\"columns\":[\"id\"]}
E
Z
",
        )
        .unwrap();
        gz.finish().unwrap();
        assert_eq!(tables_in_dump(&p).unwrap(), vec!["a".to_string(), "b".to_string()]);
    }
}
