//! `document_importer`.
//!
//! upstream: src/documents/management/commands/document_importer.py (v3.4.2): `pre_check`,
//! `load_metadata`, `load_manifest_files`, `check_manifest_validity`, `decrypt_secret_fields`,
//! `load_data_to_database` (delete ContentType/Permission, `bulk_create(update_conflicts=True)`
//! per model in batches, m2m `.set()`, `check_constraints`, `sequence_reset_sql`),
//! `_import_files_from_manifest`, afterwards `document_index reindex`.
//! Django behavior: `Field.to_python`, `Field.get_default`, `pre_save` (auto_now/auto_now_add →
//! now, also on import), collector cascade (CASCADE/SET_NULL/PROTECT).
//!
//! paperless-ngx 3.5 exports carry `format` on every `documents.note` (#14626, migration
//! documents.0030_note_format); it is written when `documents_note.format` exists in the target
//! (always after `manage migrate`, `pl_documents_write.0001_paperrust_note_format`), otherwise
//! skipped – like the treenode fields ([`super::tagtree`]).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sqlx::{Connection, PgConnection, Row};

use super::descriptor::{self, Field, Model};
use super::fernet::{self, Fernet};
use super::medialock::MediaLock;
use super::safepath;
use super::zip::{ZipReader, is_zipfile};
use super::*;
use crate::args::{self, flag, value};
use crate::ctx::Ctx;
use crate::pyjson::py_float_repr;
use crate::{CliError, CliResult};

const OPTS: &[args::Opt] =
    &[args::PROGRESS, flag(&["--data-only"], "data_only"), value(&["--passphrase"], "passphrase"), value(&["--batch-size"], "batch_size")];

#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    pub source: PathBuf,
    pub data_only: bool,
    pub passphrase: Option<String>,
    pub batch_size: usize,
    /// Rebuild the search index after the import (upstream always; tests can switch it off).
    pub reindex: bool,
}

pub async fn command(argv: Vec<String>) -> CliResult {
    let a = args::parse(&argv, OPTS, 1)?;
    let Some(source) = a.positionals.first() else {
        return Err(CliError::Usage("the following arguments are required: source".into()));
    };
    let c = Ctx::connect().await?;
    let opts = ImportOptions {
        source: PathBuf::from(source),
        data_only: a.flag("data_only"),
        passphrase: a.value("passphrase").map(str::to_string),
        batch_size: a.int("batch_size")?.unwrap_or(500).max(1) as usize,
        reindex: true,
    };
    import(&c, &opts).await
}

// ------------------------------------------------------------------ Reading the manifest (stream)

/// Reads a JSON array element by element (like `ijson.items(f, "item", use_float=True)`).
pub struct ManifestIter {
    r: BufReader<std::fs::File>,
    path: PathBuf,
    started: bool,
    done: bool,
}

impl ManifestIter {
    pub fn open(path: &Path) -> CliResult<ManifestIter> {
        let f = std::fs::File::open(path)?;
        Ok(ManifestIter { r: BufReader::with_capacity(1 << 16, f), path: path.to_path_buf(), started: false, done: false })
    }

    fn err(&self, msg: &str) -> CliError {
        CliError::Command(format!("Failed to parse manifest file {}: {msg}", self.path.display()))
    }

    fn peek(&mut self) -> CliResult<Option<u8>> {
        loop {
            let buf = self.r.fill_buf()?;
            let Some(&b) = buf.first() else { return Ok(None) };
            if b.is_ascii_whitespace() {
                self.r.consume(1);
                continue;
            }
            return Ok(Some(b));
        }
    }

    fn byte(&mut self) -> CliResult<Option<u8>> {
        let mut one = [0u8; 1];
        match self.r.read(&mut one)? {
            0 => Ok(None),
            _ => Ok(Some(one[0])),
        }
    }

    fn next_record(&mut self) -> CliResult<Option<Value>> {
        if self.done {
            return Ok(None);
        }
        if !self.started {
            self.started = true;
            match self.peek()? {
                Some(b'[') => self.r.consume(1),
                Some(_) => return Err(self.err("expected a JSON array")),
                None => return Err(self.err("Incomplete JSON content")),
            }
            if self.peek()? == Some(b']') {
                self.r.consume(1);
                self.done = true;
                return Ok(None);
            }
        } else {
            match self.peek()? {
                Some(b',') => self.r.consume(1),
                Some(b']') => {
                    self.r.consume(1);
                    self.done = true;
                    return Ok(None);
                }
                _ => return Err(self.err("expected ',' or ']'")),
            }
        }
        // collect one element up to the end of its bracketing
        let mut buf = Vec::new();
        let mut depth = 0i32;
        let mut in_str = false;
        let mut esc = false;
        let first = self.peek()?.ok_or_else(|| self.err("Incomplete JSON content"))?;
        if first != b'{' && first != b'[' {
            // scalar (does not occur in the manifest): read up to , or ]
            loop {
                match self.r.fill_buf()?.first().copied() {
                    Some(b',') | Some(b']') | None => break,
                    Some(b) => {
                        buf.push(b);
                        self.r.consume(1);
                    }
                }
            }
        } else {
            loop {
                let Some(b) = self.byte()? else { return Err(self.err("Incomplete JSON content")) };
                buf.push(b);
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                    continue;
                }
                match b {
                    b'"' => in_str = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        serde_json::from_slice(&buf).map(Some).map_err(|e| self.err(&e.to_string()))
    }
}

impl Iterator for ManifestIter {
    type Item = CliResult<Value>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.next_record() {
            Ok(Some(v)) => Some(Ok(v)),
            Ok(None) => None,
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

// ------------------------------------------------------------------ Field values (to_python)

/// Python `str(value)` for JSON values (CharField.to_python).
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => py_float_repr(f),
            _ => n.to_string(),
        },
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn deser(model: &str, pk: &Value, field: &str, v: &Value, why: &str) -> CliError {
    CliError::Command(format!(
        "Could not coerce {field}={} for {model}(pk={}): {why}",
        crate::pyjson::dumps(v, None),
        crate::pyjson::dumps(pk, None)
    ))
}

/// A bound parameter.
#[derive(Debug, Clone)]
pub enum Param {
    Text(Option<String>),
    Json(Option<Value>),
}

fn is_text_type(db_type: &str) -> bool {
    db_type.starts_with("varchar") || db_type == "text" || db_type.starts_with("character varying")
}

/// `Field.to_python(value)` → text form for `$n::text::<db_type>`.
fn to_python(model: &str, pk: &Value, f: &Field, v: &Value) -> CliResult<Param> {
    if f.db_type == "jsonb" {
        return Ok(Param::Json(if v.is_null() { None } else { Some(v.clone()) }));
    }
    if v.is_null() {
        return Ok(Param::Text(None));
    }
    let it = f.internal_type.as_str();
    let s = match it {
        "BooleanField" | "NullBooleanField" => match v {
            Value::Bool(b) => b.to_string(),
            Value::Number(n) if n.as_i64() == Some(1) => "true".into(),
            Value::Number(n) if n.as_i64() == Some(0) => "false".into(),
            Value::String(s) if matches!(s.as_str(), "t" | "True" | "1") => "true".into(),
            Value::String(s) if matches!(s.as_str(), "f" | "False" | "0") => "false".into(),
            _ => return Err(deser(model, pk, &f.name, v, "value must be either True or False.")),
        },
        "AutoField"
        | "BigAutoField"
        | "SmallAutoField"
        | "IntegerField"
        | "BigIntegerField"
        | "SmallIntegerField"
        | "PositiveIntegerField"
        | "PositiveSmallIntegerField"
        | "PositiveBigIntegerField"
        | "ForeignKey"
        | "OneToOneField" => match v {
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => i.to_string(),
                (None, Some(f)) if f.is_finite() => (f.trunc() as i64).to_string(),
                _ => return Err(deser(model, pk, &f.name, v, "value must be an integer.")),
            },
            Value::String(s) if s.trim().parse::<i64>().is_ok() => s.trim().to_string(),
            Value::Bool(b) => (*b as i64).to_string(),
            _ => {
                // FK to models with a text primary key
                if f.kind == "fk" && f.db_type.starts_with("varchar") {
                    py_str(v)
                } else {
                    return Err(deser(model, pk, &f.name, v, "value must be an integer."));
                }
            }
        },
        "FloatField" => match v {
            Value::Number(n) => n.as_f64().map(py_float_repr).unwrap_or_else(|| n.to_string()),
            Value::String(s) if s.trim().parse::<f64>().is_ok() => s.trim().to_string(),
            _ => return Err(deser(model, pk, &f.name, v, "value must be a float.")),
        },
        "DateTimeField" | "DateField" | "TimeField" => match v {
            Value::String(s) => s.clone(),
            _ => return Err(deser(model, pk, &f.name, v, "value has an invalid format.")),
        },
        _ => py_str(v),
    };
    Ok(Param::Text(Some(s)))
}

/// `Field.get_default()` or `pre_save(add=True)` for missing fields.
fn default_param(f: &Field, now: &str, today: &str) -> Param {
    if f.db_type == "jsonb" {
        return match (&f.default.kind[..], f.default.name.as_deref()) {
            ("value", _) => Param::Json(f.default.value.clone().filter(|v| !v.is_null())),
            ("callable", Some("builtins.dict")) => Param::Json(Some(Value::Object(Map::new()))),
            ("callable", Some("builtins.list")) => Param::Json(Some(Value::Array(Vec::new()))),
            _ => Param::Json(None),
        };
    }
    match (&f.default.kind[..], f.default.name.as_deref()) {
        ("value", _) => match &f.default.value {
            None | Some(Value::Null) => Param::Text(None),
            Some(Value::Bool(b)) => Param::Text(Some(b.to_string())),
            Some(v) => Param::Text(Some(py_str(v))),
        },
        ("callable", Some(n)) if n.ends_with("timezone.now") => Param::Text(Some(now.to_string())),
        ("callable", Some(n)) if n.ends_with("date.today") => Param::Text(Some(today.to_string())),
        _ => {
            let empty_ok = matches!(
                f.internal_type.as_str(),
                "CharField"
                    | "TextField"
                    | "SlugField"
                    | "FilePathField"
                    | "FileField"
                    | "EmailField"
                    | "URLField"
                    | "GenericIPAddressField"
            );
            if empty_ok && !f.null { Param::Text(Some(String::new())) } else { Param::Text(None) }
        }
    }
}

// ------------------------------------------------------------------ DB loading

use super::noteformat::{FIELD as NOTE_FORMAT_FIELD, NOTE_MODEL};

/// (column values, m2m lists per field index, primary key)
type PendingRow = (Vec<Param>, Vec<(usize, Vec<i64>)>, Param);

struct Pending {
    rows: Vec<PendingRow>,
}

struct Loader<'a> {
    d: &'a descriptor::Descriptor,
    batch: usize,
    pending: BTreeMap<String, Pending>,
    order: Vec<String>,
    loaded: Vec<String>,
    now: String,
    today: String,
    /// `documents_tag` without treenode columns (PaperRust migration) → skip these fields.
    skip_treenode: bool,
    /// `documents_note.format` exists in the target: the extra field (paperless-ngx 3.5 model)
    note_format: Option<Field>,
    /// Table → is a compatibility view of the own data model (docs/DATAMODEL-V2.md):
    /// `INSERT … ON CONFLICT` does not work there (INSTEAD-OF trigger), UPDATE + INSERT instead.
    views: BTreeMap<String, bool>,
}

impl Loader<'_> {
    fn insert_columns<'s>(&'s self, model: &'s Model) -> Vec<&'s Field> {
        let mut cols: Vec<&Field> = model
            .fields
            .iter()
            .filter(|f| !f.generated && !(self.skip_treenode && super::tagtree::is_derived(&model.label, &f.name)))
            .collect();
        if model.label == NOTE_MODEL
            && let Some(f) = &self.note_format
        {
            // model field order of paperless-ngx 3.5: …, note, format, created, …
            let at = cols.iter().position(|c| c.name == "note").map_or(cols.len(), |i| i + 1);
            cols.insert(at, f);
        }
        cols
    }

    fn add(&mut self, rec: &Value) -> CliResult<Option<String>> {
        let label = rec.get("model").and_then(Value::as_str).unwrap_or_default().to_string();
        let Some(model) = self.d.models.get(&label) else {
            return Err(CliError::Command(format!("Invalid model identifier: {label}")));
        };
        let pk = rec.get("pk").cloned().unwrap_or(Value::Null);
        let empty = Map::new();
        let fields = rec.get("fields").and_then(Value::as_object).unwrap_or(&empty);
        for name in fields.keys() {
            if label == NOTE_MODEL && name == NOTE_FORMAT_FIELD {
                continue;
            }
            if model.fields.iter().all(|f| &f.name != name) && model.m2m.iter().all(|m| &m.name != name) {
                let class = label.split('.').nth(1).unwrap_or(&label);
                return Err(CliError::Command(format!("{class} has no field named '{name}'")));
            }
        }
        let mut params = Vec::new();
        let cols = self.insert_columns(model);
        for f in &cols {
            let p = if f.primary_key {
                match to_python(&label, &pk, f, &pk)? {
                    Param::Text(None) => {
                        return Err(CliError::Command(format!(
                            "Could not coerce pk={} for {label}: missing",
                            crate::pyjson::dumps(&pk, None)
                        )));
                    }
                    p => p,
                }
            } else if f.auto_now || f.auto_now_add {
                Param::Text(Some(self.now.clone()))
            } else {
                match fields.get(&f.name) {
                    Some(v) => to_python(&label, &pk, f, v)?,
                    None => default_param(f, &self.now, &self.today),
                }
            };
            params.push(p);
        }
        let mut m2m = Vec::new();
        for (i, m) in model.m2m.iter().enumerate() {
            if let Some(v) = fields.get(&m.name) {
                let mut ids = Vec::new();
                for x in v.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let id = match x {
                        Value::Number(n) => n.as_i64(),
                        Value::String(s) => s.trim().parse().ok(),
                        _ => None,
                    }
                    .ok_or_else(|| deser(&label, &pk, &m.name, x, "value must be an integer."))?;
                    ids.push(id);
                }
                m2m.push((i, ids));
            }
        }
        let pk_param = params.first().cloned().unwrap_or(Param::Text(None));
        let pk_param = cols.iter().position(|f| f.primary_key).and_then(|i| params.get(i).cloned()).unwrap_or(pk_param);
        let entry = self.pending.entry(label.clone()).or_insert_with(|| Pending { rows: Vec::new() });
        if !self.order.contains(&label) {
            self.order.push(label.clone());
        }
        entry.rows.push((params, m2m, pk_param));
        let full = entry.rows.len() >= self.batch;
        Ok(full.then_some(label))
    }

    async fn flush(&mut self, conn: &mut PgConnection, label: &str) -> CliResult {
        let Some(p) = self.pending.remove(label) else { return Ok(()) };
        if p.rows.is_empty() {
            return Ok(());
        }
        let Some(model) = self.d.models.get(label) else { return Ok(()) };
        let is_view = match self.views.get(&model.table) {
            Some(v) => *v,
            None => {
                let v: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace                       WHERE n.nspname = current_schema() AND c.relname = $1 AND c.relkind = 'v')",
                )
                .bind(&model.table)
                .fetch_one(&mut *conn)
                .await?;
                self.views.insert(model.table.clone(), v);
                v
            }
        };
        let cols = self.insert_columns(model);
        let col_names: Vec<String> = cols.iter().map(|f| format!("\"{}\"", f.column)).collect();
        let mut vals = String::new();
        let mut n = 0;
        for (ri, _) in p.rows.iter().enumerate() {
            if ri > 0 {
                vals.push_str(", ");
            }
            vals.push('(');
            for (ci, f) in cols.iter().enumerate() {
                if ci > 0 {
                    vals.push_str(", ");
                }
                n += 1;
                if f.db_type == "jsonb" {
                    vals.push_str(&format!("${n}::jsonb"));
                } else if is_text_type(&f.db_type) {
                    vals.push_str(&format!("${n}::text"));
                } else {
                    vals.push_str(&format!("${n}::text::{}", f.db_type));
                }
            }
            vals.push(')');
        }
        let updates: Vec<String> =
            cols.iter().filter(|f| !f.primary_key).map(|f| format!("\"{0}\" = EXCLUDED.\"{0}\"", f.column)).collect();
        let statements: Vec<String> = if is_view {
            // compatibility view: first update existing rows, then insert missing ones (like
            // Django's save(): UPDATE, otherwise INSERT)
            let t = &model.table;
            let pk = &model.pk_column;
            let sets: Vec<String> = cols.iter().filter(|f| !f.primary_key).map(|f| format!("\"{0}\" = v.\"{0}\"", f.column)).collect();
            let mut st = Vec::new();
            if !sets.is_empty() {
                st.push(format!(
                    "UPDATE \"{t}\" AS t SET {} FROM (VALUES {vals}) AS v ({}) WHERE t.\"{pk}\" = v.\"{pk}\"",
                    sets.join(", "),
                    col_names.join(", ")
                ));
            }
            st.push(format!(
                "INSERT INTO \"{t}\" ({cl}) SELECT * FROM (VALUES {vals}) AS v ({cl})                  WHERE NOT EXISTS (SELECT 1 FROM \"{t}\" x WHERE x.\"{pk}\" = v.\"{pk}\")",
                cl = col_names.join(", ")
            ));
            st
        } else {
            vec![format!(
                "INSERT INTO \"{}\" ({}) VALUES {vals} ON CONFLICT (\"{}\") DO UPDATE SET {}",
                model.table,
                col_names.join(", "),
                model.pk_column,
                updates.join(", ")
            )]
        };
        for sql in &statements {
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
            for (params, _, _) in &p.rows {
                for prm in params {
                    q = match prm {
                        Param::Text(t) => q.bind(t.clone()),
                        Param::Json(j) => q.bind(j.clone().map(sqlx::types::Json)),
                    };
                }
            }
            q.execute(&mut *conn).await.map_err(import_failed)?;
        }
        if !self.loaded.iter().any(|l| l == label) {
            self.loaded.push(label.to_string());
        }
        // m2m .set()
        for (_, m2m, pkp) in &p.rows {
            let Param::Text(Some(pk)) = pkp else { continue };
            let Ok(pk) = pk.parse::<i64>() else { continue };
            for (mi, ids) in m2m {
                let m = &model.m2m[*mi];
                sqlx::query(sqlx::AssertSqlSafe(&*format!(
                    "DELETE FROM \"{t}\" WHERE \"{s}\" = $1 AND NOT (\"{d}\" = ANY($2::int8[]))",
                    t = m.through_table,
                    s = m.src_column,
                    d = m.dst_column
                )))
                .bind(pk)
                .bind(ids)
                .execute(&mut *conn)
                .await
                .map_err(import_failed)?;
                if !ids.is_empty() {
                    sqlx::query(sqlx::AssertSqlSafe(&*format!(
                        "INSERT INTO \"{t}\" (\"{s}\", \"{d}\") SELECT $1, x FROM unnest($2::int8[]) WITH ORDINALITY AS u(x, o)
                         WHERE NOT EXISTS (SELECT 1 FROM \"{t}\" WHERE \"{s}\" = $1 AND \"{d}\" = u.x) ORDER BY o",
                        t = m.through_table,
                        s = m.src_column,
                        d = m.dst_column
                    )))
                    .bind(pk)
                    .bind(crate::pyset::missing_targets_order(ids))
                    .execute(&mut *conn)
                    .await
                    .map_err(import_failed)?;
                }
            }
        }
        Ok(())
    }

    async fn flush_all(&mut self, conn: &mut PgConnection) -> CliResult {
        let labels: Vec<String> = self.order.iter().filter(|l| self.pending.contains_key(*l)).cloned().collect();
        for l in labels {
            self.flush(conn, &l).await?;
        }
        Ok(())
    }
}

fn import_failed(e: sqlx::Error) -> CliError {
    CliError::Command(format!("Database import failed: {e}"))
}

/// `Model.objects.all().delete()` with Django's cascade (fk_refs from the descriptor).
pub(crate) fn cascade_delete<'a>(
    conn: &'a mut PgConnection,
    d: &'a descriptor::Descriptor,
    label: &'a str,
    ids: Vec<i64>,
) -> futures_lite::BoxFuture<'a, CliResult> {
    Box::pin(async move {
        if ids.is_empty() {
            return Ok(());
        }
        for r in d.fk_refs.iter().filter(|r| r.target == label) {
            match r.on_delete.as_deref() {
                Some("CASCADE") => {
                    let rows = sqlx::query(sqlx::AssertSqlSafe(&*format!(
                        "DELETE FROM \"{}\" WHERE \"{}\" = ANY($1::int8[]) RETURNING \"{}\"::text",
                        r.table, r.column, r.pk_column
                    )))
                    .bind(&ids)
                    .fetch_all(&mut *conn)
                    .await?;
                    if let Some(m) = d.models.values().find(|m| m.table == r.table) {
                        let child: Vec<i64> = rows.iter().filter_map(|x| x.try_get::<String, _>(0).ok()?.parse().ok()).collect();
                        let lbl = m.label.clone();
                        cascade_delete(conn, d, &lbl, child).await?;
                    }
                }
                Some("SET_NULL") => {
                    sqlx::query(sqlx::AssertSqlSafe(&*format!(
                        "UPDATE \"{0}\" SET \"{1}\" = NULL WHERE \"{1}\" = ANY($1::int8[])",
                        r.table, r.column
                    )))
                    .bind(&ids)
                    .execute(&mut *conn)
                    .await?;
                }
                Some("PROTECT") | Some("RESTRICT") => {
                    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(&*format!(
                        "SELECT count(*) FROM \"{}\" WHERE \"{}\" = ANY($1::int8[])",
                        r.table, r.column
                    )))
                    .bind(&ids)
                    .fetch_one(&mut *conn)
                    .await?;
                    if n > 0 {
                        return Err(CliError::Command(format!(
                            "Cannot delete some instances of model '{label}' because they are referenced through protected foreign keys: '{}'",
                            r.table
                        )));
                    }
                }
                _ => {}
            }
        }
        if let Some(m) = d.models.get(label) {
            sqlx::query(sqlx::AssertSqlSafe(&*format!("DELETE FROM \"{}\" WHERE \"{}\" = ANY($1::int8[])", m.table, m.pk_column)))
                .bind(&ids)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    })
}

mod futures_lite {
    pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
}

async fn delete_all(conn: &mut PgConnection, d: &descriptor::Descriptor, label: &str) -> CliResult {
    let Some(m) = d.models.get(label) else { return Ok(()) };
    let ids: Vec<i64> =
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(&*format!("SELECT \"{}\"::int8 FROM \"{}\"", m.pk_column, m.table)))
            .fetch_all(&mut *conn)
            .await?;
    cascade_delete(conn, d, label, ids).await
}

// ------------------------------------------------------------------ Flow

struct Source {
    dir: PathBuf,
    tmp: Option<PathBuf>,
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Some(t) = &self.tmp {
            let _ = std::fs::remove_dir_all(t);
        }
    }
}

/// The manifests of an export: `manifest.json` and, for a `--split-manifest` export, its parts.
///
/// PR-417: an export of PaperRust names its parts in `metadata.json` (`listed`); then exactly these
/// are read and a missing one is an error. Older exports (and paperless-ngx) do not: the parts are
/// found by walking the folder like upstream – but an unreadable folder or entry is an error now
/// instead of silently counting as "no parts there".
fn manifest_paths(dir: &Path, listed: Option<&[String]>) -> CliResult<Vec<PathBuf>> {
    let mut out = vec![dir.join("manifest.json")];
    if let Some(names) = listed {
        for n in names {
            match safepath::source_in(dir, n)? {
                Some(p) => out.push(p),
                None => {
                    return Err(CliError::Command(format!(
                        "The export lists the manifest part \"{n}\", but that file is missing. The export is incomplete; nothing was imported."
                    )));
                }
            }
        }
        return Ok(out);
    }
    let mut extra = Vec::new();
    // `Path.glob("**/…")` does not descend into directory symlinks; PaperRust additionally depth ≤ 64
    // (review C-N2)
    fn walk(p: &Path, out: &mut Vec<PathBuf>, depth: usize) -> CliResult {
        if depth > MAX_WALK_DEPTH {
            return Ok(());
        }
        let unreadable = |e: std::io::Error| {
            CliError::Command(format!(
                "Cannot read the export folder {}: {e}. Manifest parts in it would be skipped; nothing was imported.",
                p.display()
            ))
        };
        // directory order of the file system like Python's `Path.glob` (os.scandir): first the
        // files of this folder, then the subfolders
        let mut dirs = Vec::new();
        for e in std::fs::read_dir(p).map_err(unreadable)? {
            let e = e.map_err(unreadable)?;
            let path = e.path();
            let ft = e.file_type().map_err(unreadable)?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                dirs.push(path);
            } else if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("-manifest.json")) {
                out.push(path);
            }
        }
        for d in dirs {
            walk(&d, out, depth + 1)?;
        }
        Ok(())
    }
    walk(dir, &mut extra, 0)?;
    out.extend(extra);
    Ok(out)
}

/// `__paperrust_split_manifests__` from `metadata.json` (PR-417): a list of archive names.
fn listed_split_manifests(metadata: &Value) -> CliResult<Option<Vec<String>>> {
    let Some(v) = metadata.get(EXPORTER_SPLIT_MANIFESTS_NAME) else { return Ok(None) };
    let bad = || CliError::Command(format!("metadata.json: {EXPORTER_SPLIT_MANIFESTS_NAME} must be a list of file names"));
    let list = v.as_array().ok_or_else(bad)?;
    list.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(bad)).collect::<CliResult<Vec<_>>>().map(Some)
}

/// What the manifests contain of the tables the import replaces completely (PR-416).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ManifestSummary {
    content_types: usize,
    permissions: usize,
}

/// PR-416: the import deletes all content types and permissions first – and with them, by cascade,
/// user and group permissions, object permissions and the audit log – and expects the manifest to
/// bring them back. Every export of paperless-ngx/PaperRust contains both; a manifest without them
/// is incomplete and is refused before anything is deleted.
fn require_system_records(s: &ManifestSummary) -> CliResult {
    if s.content_types > 0 && s.permissions > 0 {
        return Ok(());
    }
    Err(CliError::Command(format!(
        "The manifest is incomplete: it contains {} content type(s) and {} permission(s). The import replaces these tables and \
         everything that depends on them (user and group permissions, object permissions, audit log). Nothing was changed.",
        s.content_types, s.permissions
    )))
}

/// Rows that hang on content types/permissions and are deleted with them (label, table).
const DEPENDENT_TABLES: &[(&str, &str)] = &[
    ("audit log entries", "auditlog_logentry"),
    ("user object permissions", "guardian_userobjectpermission"),
    ("group object permissions", "guardian_groupobjectpermission"),
    ("user permissions", "auth_user_user_permissions"),
    ("group permissions", "auth_group_permissions"),
];

async fn dependent_counts(conn: &mut PgConnection) -> CliResult<Vec<i64>> {
    let mut out = Vec::with_capacity(DEPENDENT_TABLES.len());
    for (_, t) in DEPENDENT_TABLES {
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('public.' || quote_ident($1)) IS NOT NULL").bind(*t).fetch_one(&mut *conn).await?;
        let n: i64 = if exists {
            sqlx::query_scalar(sqlx::AssertSqlSafe(&*format!("SELECT count(*) FROM \"{t}\""))).fetch_one(&mut *conn).await?
        } else {
            0
        };
        out.push(n);
    }
    Ok(out)
}

/// Says what the import did to rights and audit data that existed before (PR-416).
fn replaced_notes(before: &[i64], after: &[i64]) -> Vec<String> {
    DEPENDENT_TABLES
        .iter()
        .zip(before.iter().zip(after.iter()))
        .filter(|(_, (b, a))| **b > 0 && a < b)
        .map(|((label, _), (b, a))| {
            format!("Existing {label}: {b} before the import, {a} after it (replaced by the content of the export)")
        })
        .collect()
}

pub async fn import(c: &Ctx, o: &ImportOptions) -> CliResult {
    let d = descriptor::get();
    // PR-207: first decide an earlier import whose commit was never confirmed
    resolve_pending_import(c).await?;
    let src = std::path::absolute(&o.source).unwrap_or_else(|_| o.source.clone());
    let source = if is_zipfile(&src) {
        let mut z = ZipReader::open(&src)?;
        let bad = z.unsupported_methods();
        if !bad.is_empty() {
            let mut names: Vec<String> = bad
                .iter()
                .map(|m| match m {
                    12 => "bzip2".to_string(),
                    14 => "lzma".to_string(),
                    93 => "zstd".to_string(),
                    o => format!("method {o}"),
                })
                .collect();
            names.sort();
            let mut msg = format!("This archive uses compression this Python version cannot read ({}).", names.join(", "));
            if names.iter().any(|n| n == "zstd") {
                msg.push_str(" zstd archives require Python 3.14+.");
            }
            return Err(CliError::Command(msg));
        }
        std::fs::create_dir_all(&c.cfg.scratch_dir)?;
        let tmp = c.cfg.scratch_dir.join(format!("import-{}", uuid::Uuid::new_v4().simple()));
        // PR-425: readable for this account only, from the start (documents, manifest data)
        super::private::create_dir(&tmp)?;
        let s = Source { dir: tmp.clone(), tmp: Some(tmp.clone()) };
        if o.data_only {
            // PR-427: only manifests, metadata and extras – not the whole media stock
            let limit = z.default_unzip_limit();
            z.extract_filtered(&tmp, limit, &super::zip::is_data_entry)?;
        } else {
            z.extract_all(&tmp)?;
        }
        s
    } else {
        Source { dir: src.clone(), tmp: None }
    };
    let dir = source.dir.clone();

    // pre_check
    if !dir.exists() {
        return Err(CliError::Command("That path doesn't exist".into()));
    }
    if std::fs::read_dir(&dir).is_err() && !dir.is_file() {
        return Err(CliError::Command("That path doesn't appear to be readable".into()));
    }
    // PR-312: a directory export whose publication was interrupted is completed first, so that
    // manifest, metadata and files belong to one generation
    if source.tmp.is_none() && dir.is_dir() && super::exporter::recover_publication(&dir)? {
        println!("Completed the interrupted publication of this export");
    }
    if !o.data_only {
        for docdir in [&c.cfg.originals_dir, &c.cfg.archive_dir] {
            if let Some(f) = first_file(docdir) {
                let rel = f.strip_prefix(docdir).unwrap_or(&f).to_string_lossy().replace('\\', "/");
                println!("Found file {rel}, this might indicate a non-empty installation");
            }
        }
    }
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_user WHERE NOT username = ANY($1)")
        .bind(&d.excluded_usernames)
        .fetch_one(&c.pool)
        .await?;
    if users != 0 {
        println!("Found existing user(s), this might indicate a non-empty installation");
    }
    let docs: i64 = sqlx::query_scalar("SELECT count(*) FROM documents_document").fetch_one(&c.pool).await?;
    if docs != 0 {
        println!("Found existing documents(s), this might indicate a non-empty installation");
    }
    if !dir.join("manifest.json").exists() {
        return Err(CliError::Command("That directory doesn't appear to contain a manifest.json file.".into()));
    }

    // load_metadata
    let mut crypt: Option<Fernet> = None;
    let version_path = dir.join("version.json");
    let metadata_path = dir.join("metadata.json");
    let mut version: Option<String> = None;
    let mut split_list: Option<Vec<String>> = None;
    if !version_path.exists() && !metadata_path.exists() {
        println!("No version.json or metadata.json file located");
    } else if metadata_path.exists() {
        let data: Value =
            serde_json::from_slice(&std::fs::read(&metadata_path)?).map_err(|e| CliError::Other(format!("metadata.json: {e}")))?;
        version = data.get("version").and_then(Value::as_str).map(str::to_string);
        split_list = listed_split_manifests(&data)?;
        if let Some(cs) = data.get(EXPORTER_CRYPTO_SETTINGS_NAME) {
            let Some(pass) = &o.passphrase else {
                return Err(CliError::Command("No passphrase was given, but this export contains encrypted fields".into()));
            };
            let algo = cs.get(EXPORTER_CRYPTO_ALGO_NAME).and_then(Value::as_str).unwrap_or_default();
            if algo != "pbkdf2_sha256" {
                return Err(CliError::Command(format!("{algo} is an unknown key derivation function")));
            }
            let (iters, size) = crypto_params(cs)?;
            let salt = cs.get(EXPORTER_CRYPTO_SALT_NAME).and_then(Value::as_str).unwrap_or_default();
            crypt = Some(fernet::derive(pass, salt, iters, size).map_err(CliError::Command)?);
        }
    } else {
        let data: Value =
            serde_json::from_slice(&std::fs::read(&version_path)?).map_err(|e| CliError::Other(format!("version.json: {e}")))?;
        version = data.get("version").and_then(Value::as_str).map(str::to_string);
    }
    if let Some(v) = &version
        && v != &d.version
    {
        println!("Version mismatch: Currently {}, importing {v}. Continuing, but import may fail.", d.version);
    }

    let paths = manifest_paths(&dir, split_list.as_deref())?;

    // check_manifest_validity
    println!("Checking the manifest");
    let summary = check_manifest_validity(&dir, &paths, o.data_only)?;
    // PR-416: before anything is deleted
    require_system_records(&summary)?;

    // load_data_to_database
    let mut conn = c.pool.acquire().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(sqlx::AssertSqlSafe(&*format!("SET LOCAL TimeZone = '{}'", c.cfg.time_zone.replace('\'', "")))).execute(&mut *tx).await?;
    let now: String =
        sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')").fetch_one(&mut *tx).await?;
    let today = chrono::Utc::now().with_timezone(&c.cfg.tz).date_naive().format("%Y-%m-%d").to_string();
    let r = async {
        let before = dependent_counts(&mut tx).await?;
        delete_all(&mut tx, d, "contenttypes.contenttype").await?;
        delete_all(&mut tx, d, "auth.permission").await?;
        sqlx::raw_sql("SET CONSTRAINTS ALL DEFERRED").execute(&mut *tx).await?;
        let skip_treenode = !super::tagtree::has_columns(&mut tx).await?;
        let note_format = if super::noteformat::has_column(&mut tx).await? { super::noteformat::field(d) } else { None };
        let mut loader = Loader {
            d,
            batch: o.batch_size,
            pending: BTreeMap::new(),
            order: Vec::new(),
            loaded: Vec::new(),
            now,
            today,
            skip_treenode,
            note_format,
            views: BTreeMap::new(),
        };
        for p in &paths {
            for rec in ManifestIter::open(p)? {
                let mut rec = rec?;
                if let Some(f) = &crypt {
                    decrypt_record(f, &mut rec)?;
                }
                if let Some(full) = loader.add(&rec)? {
                    loader.flush(&mut tx, &full).await?;
                }
            }
        }
        loader.flush_all(&mut tx).await?;
        // PaperRust extensions (tests/chaos C6): after the upstream models, same transaction
        let extras_path = dir.join(super::extras::FILE_NAME);
        if extras_path.is_file() {
            // checked completely before it deletes anything (PR-443), read in batches (PR-444)
            let n = super::extras::load_file(&mut tx, &extras_path).await?;
            println!("Restored {n} PaperRust extension row(s)");
        }
        // _finalize_db_load: check_constraints + sequence_reset_sql
        sqlx::raw_sql("SET CONSTRAINTS ALL IMMEDIATE").execute(&mut *tx).await.map_err(import_failed)?;
        sqlx::raw_sql("SET CONSTRAINTS ALL DEFERRED").execute(&mut *tx).await?;
        for label in &loader.loaded {
            let Some(m) = d.models.get(label) else { continue };
            if !m.has_auto_pk() {
                continue;
            }
            sqlx::query(sqlx::AssertSqlSafe(&*format!(
                // compatibility view (docs/DATAMODEL-V2.md): no own sequence, the column has
                // nextval('<native>_id_seq') as default → this sequence
                "SELECT setval(coalesce(pg_get_serial_sequence('\"{t}\"','{c}'), \
                   (SELECT substring(pg_get_expr(ad.adbin, ad.adrelid) FROM 'nextval\\(''([^'']+)''') \
                      FROM pg_attrdef ad JOIN pg_attribute at ON at.attrelid = ad.adrelid AND at.attnum = ad.adnum \
                     WHERE ad.adrelid = '\"{t}\"'::regclass AND at.attname = '{c}')), \
                   coalesce(max(\"{c}\"), 1), max(\"{c}\") IS NOT null) FROM \"{t}\"",
                t = m.table,
                c = m.pk_column
            )))
            .execute(&mut *tx)
            .await?;
        }
        for note in replaced_notes(&before, &dependent_counts(&mut tx).await?) {
            println!("{note}");
        }
        // PR-207: the id of this transaction is the marker to ask the database for its outcome
        let xid: i64 = sqlx::query_scalar("SELECT txid_current()").fetch_one(&mut *tx).await?;
        Ok::<i64, CliError>(xid)
    }
    .await;
    let xid = match r {
        Ok(xid) => xid,
        Err(e) => {
            println!("Database import failed");
            match &version {
                Some(v) if v != &d.version => println!("Version mismatch: Currently {}, importing {v}", d.version),
                _ => println!("No version information present"),
            }
            let _ = tx.rollback().await;
            return Err(e);
        }
    };

    // PaperRust (Known difference): copy the files BEFORE the commit, still inside the transaction
    // (upstream commits first, so a failed copy - disk full, unreadable export - leaves documents
    // without files). On a copy failure or a rolled back commit the media folders are put back to
    // their previous state: created files removed, replaced files restored (PR-004).
    let mut copied = Copied::default();
    if !o.data_only {
        let done = import_files(c, &mut tx, &dir, &paths, &mut copied).await;
        if let Err(e) = done {
            println!("Copying the files failed; the database import was rolled back");
            let _ = tx.rollback().await;
            report_cleanup(&roll_back_files(&copied));
            return Err(e);
        }
    }
    let database = if o.data_only { None } else { db_identity(&c.pool).await };
    if let Err(e) = tx.commit().await {
        println!("Database commit failed");
        // PR-207: "no confirmation" is not "rolled back". Only remove the files when the database
        // says the transaction was aborted; if it was saved, the import is complete; if nobody can
        // tell right now, keep everything and note it for the next run.
        match commit_outcome(&c.pool, xid).await {
            CommitOutcome::Committed => {
                println!("The connection broke during the commit, but the database confirms that the import was saved");
            }
            CommitOutcome::Aborted => {
                report_cleanup(&roll_back_files(&copied));
                return Err(e.into());
            }
            CommitOutcome::Unknown if o.data_only => return Err(e.into()),
            CommitOutcome::Unknown => {
                let journal = pending_import_path(&c.cfg.data_dir);
                let noted = match store_pending(&journal, &PendingImport { xid, database, copied }) {
                    Ok(()) => format!("They are noted in {}.", journal.display()),
                    Err(je) => format!("Writing the note {} failed ({je}).", journal.display()),
                };
                return Err(CliError::Command(format!(
                    "The database did not confirm the commit ({e}) and could not be asked for its outcome. The copied files were \
                     kept, so that an import that was saved stays complete. {noted} Run document_importer again when the database \
                     is reachable: it then removes the files or keeps them, depending on whether the import was saved."
                )));
            }
        }
    }
    discard_backups(&copied);
    if o.data_only {
        println!("Data only import completed");
    }

    println!("Updating search index...");
    if o.reindex {
        crate::index::reindex(c, &crate::index::ReindexArgs::default()).await?;
    }
    drop(source);
    Ok(())
}

/// Maximum for `__key_iters__` (upstream writes 1 000 000; PaperRust rejects values above
/// 10 000 000 and 0, review C-N1 – otherwise hours of CPU load or silently truncated values).
pub(crate) const MAX_KEY_ITERATIONS: u64 = 10_000_000;

/// Check `__key_iters__`/`__key_size__` from `metadata.json` (Fernet needs exactly 32 bytes).
pub(crate) fn crypto_params(cs: &Value) -> CliResult<(u32, usize)> {
    let iters = match cs.get(EXPORTER_CRYPTO_KEY_ITERATIONS_NAME) {
        None => 1_000_000,
        Some(v) => v.as_u64().filter(|n| (1..=MAX_KEY_ITERATIONS).contains(n)).ok_or_else(|| {
            CliError::Command(format!("Invalid key iteration count {v} in metadata.json (allowed: 1 to {MAX_KEY_ITERATIONS})"))
        })?,
    };
    let size = match cs.get(EXPORTER_CRYPTO_KEY_SIZE_NAME) {
        None => 32,
        Some(v) => v
            .as_u64()
            .filter(|n| *n == 32)
            .ok_or_else(|| CliError::Command(format!("Invalid key size {v} in metadata.json (expected 32)")))?,
    };
    Ok((u32::try_from(iters).map_err(|_| CliError::Command("Invalid key iteration count".into()))?, size as usize))
}

/// Recursion depth for directory traversals (review C-N2).
pub(crate) const MAX_WALK_DEPTH: usize = 64;

fn first_file(dir: &Path) -> Option<PathBuf> {
    first_file_at(dir, 0)
}

fn first_file_at(dir: &Path, depth: usize) -> Option<PathBuf> {
    if depth > MAX_WALK_DEPTH {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        // do not follow directory symlinks (like `glob("**/*")`), the entry itself counts
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if let Some(f) = first_file_at(&p, depth + 1) {
                return Some(f);
            }
        } else {
            return Some(p);
        }
    }
    None
}

/// `check_manifest_validity`; PaperRust additionally checks containment (review H2/M4).
fn check_manifest_validity(dir: &Path, paths: &[PathBuf], data_only: bool) -> CliResult<ManifestSummary> {
    let mut summary = ManifestSummary::default();
    for p in paths {
        for rec in ManifestIter::open(p)? {
            let rec = rec?;
            match rec.get("model").and_then(Value::as_str) {
                Some("contenttypes.contenttype") => summary.content_types += 1,
                Some("auth.permission") => summary.permissions += 1,
                _ => {}
            }
            // PaperRust (review H2): also check stored file names with --data-only
            if rec.get("model").and_then(Value::as_str) == Some("documents.document") {
                check_stored_names(&rec)?;
            }
            // PaperRust (audit PR-141): the slug of a share link bundle becomes a file name in the
            // worker and both slugs are part of public URLs; also checked with --data-only.
            check_share_slug(&rec)?;
            if data_only {
                continue;
            }
            match rec.get("model").and_then(Value::as_str) {
                Some("documents.document") => check_document(dir, &rec)?,
                Some("documents.sharelinkbundle") => {
                    if let Some(f) = rec.get(EXPORTER_SHARE_LINK_BUNDLE_NAME).and_then(Value::as_str)
                        && safepath::source_in(dir, f)?.is_none()
                    {
                        return Err(CliError::Command(format!(
                            "The manifest file refers to \"{f}\" which does not appear to be in the source directory."
                        )));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(summary)
}

/// PaperRust (audit PR-141): `fields.slug` of `documents.sharelink` / `documents.sharelinkbundle`
/// must have the form the application itself generates (`get_random_string(50)`: ASCII letters,
/// digits, `_`; at most 50 characters). Upstream takes it unchecked. A record without a slug is
/// left to the database (NOT NULL).
fn check_share_slug(rec: &Value) -> CliResult {
    let Some(model @ ("documents.sharelink" | "documents.sharelinkbundle")) = rec.get("model").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(slug) = rec.get("fields").and_then(|f| f.get("slug")) else {
        return Ok(());
    };
    if slug.as_str().is_some_and(pl_fields_views::bundle_task::is_safe_slug) {
        return Ok(());
    }
    let pk = rec.get("pk").cloned().unwrap_or(Value::Null);
    Err(CliError::Command(format!("The manifest file contains a record ({model}, pk={pk}) with an unsafe slug; nothing was imported.")))
}

/// PaperRust (review H2): `fields.filename`/`archive_filename` of a document must be safe
/// relative paths (upstream takes them unchecked and later writes to
/// `ORIGINALS_DIR / filename`).
fn check_stored_names(rec: &Value) -> CliResult {
    let Some(fields) = rec.get("fields") else { return Ok(()) };
    for name in ["filename", "archive_filename"] {
        if let Some(v) = fields.get(name).and_then(Value::as_str)
            && !v.is_empty()
            && !safepath::is_safe_relative(v)
        {
            let pk = rec.get("pk").cloned().unwrap_or(Value::Null);
            return Err(CliError::Command(format!(
                "Document {pk} has an unsafe {name} \"{v}\" (must be relative, without \"..\" or a drive)."
            )));
        }
    }
    Ok(())
}

fn check_document(dir: &Path, rec: &Value) -> CliResult {
    let Some(doc_file) = rec.get(EXPORTER_FILE_NAME).and_then(Value::as_str) else {
        return Err(CliError::Command("The manifest file contains a record which does not refer to an actual document file.".into()));
    };
    let Some(p) = safepath::source_in(dir, doc_file)? else {
        return Err(CliError::Command(format!(
            "The manifest file refers to \"{doc_file}\" which does not appear to be in the source directory."
        )));
    };
    std::fs::File::open(&p).map_err(|_| CliError::Command(format!("Failed to read from original file {}", p.display())))?;
    if let Some(t) = rec.get(EXPORTER_THUMBNAIL_NAME).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        safepath::source_in(dir, t)?;
    }
    if let Some(a) = rec.get(EXPORTER_ARCHIVE_NAME).and_then(Value::as_str) {
        let Some(ap) = safepath::source_in(dir, a)? else {
            return Err(CliError::Command(format!("The manifest file refers to {a} which does not appear to be in the source directory.")));
        };
        std::fs::File::open(&ap).map_err(|_| CliError::Command(format!("Failed to read from archive file {}", ap.display())))?;
    }
    Ok(())
}

fn decrypt_record(f: &Fernet, rec: &mut Value) -> CliResult {
    let d = descriptor::get();
    let label = rec.get("model").and_then(Value::as_str).unwrap_or_default().to_string();
    let Some(cf) = d.crypt_fields.iter().find(|c| c.model_name == label) else { return Ok(()) };
    let Some(fields) = rec.get_mut("fields").and_then(Value::as_object_mut) else { return Ok(()) };
    for name in &cf.fields {
        if let Some(Value::String(s)) = fields.get(name)
            && !s.is_empty()
        {
            let plain =
                f.decrypt_string(s).map_err(|_| CliError::Command("cryptography.fernet.InvalidToken (wrong passphrase?)".into()))?;
            fields.insert(name.clone(), Value::String(plain));
        }
    }
    Ok(())
}

/// What an import run did in the media folders, for the way back (PR-004) and for the note of an
/// unconfirmed commit (PR-207).
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Copied {
    /// files that did not exist before
    created: Vec<PathBuf>,
    /// `(target, backup)`: a file that was already there was moved aside before it was replaced
    replaced: Vec<(PathBuf, PathBuf)>,
}

/// Digests of the bytes a copy wrote (PR-415).
#[derive(Debug, PartialEq, Eq)]
struct Digests {
    sha256: String,
    /// only computed when the manifest carries a 32-digit (MD5) checksum
    md5: Option<String>,
}

fn backup_path(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_owned();
    os.push(format!(".paperrust-import-bak-{}", uuid::Uuid::new_v4().simple()));
    PathBuf::from(os)
}

/// Copies `src` to `dst` (content + mtime/atime like `copy_file_with_basic_stats`) and returns the
/// digests of the copied bytes.
///
/// PR-004: a file that already exists at `dst` (archive, thumbnail, share link bundle of a
/// document id that is taken) is not overwritten but moved aside first and recorded in
/// `t.replaced`; a new file is recorded in `t.created` – also when the copy then fails half-way.
/// [`roll_back_files`] restores exactly the previous state.
fn copy_tracked(src: &Path, dst: &Path, t: &mut Copied, want_md5: bool) -> std::io::Result<Digests> {
    use sha2::Digest;
    // open the source first: a missing source changes nothing at the target
    let mut input = std::fs::File::open(src)?;
    let meta = input.metadata()?;
    let known = t.created.iter().any(|p| p == dst) || t.replaced.iter().any(|(p, _)| p == dst);
    if !known {
        if std::fs::symlink_metadata(dst).is_ok() {
            let backup = backup_path(dst);
            std::fs::rename(dst, &backup)?;
            t.replaced.push((dst.to_path_buf(), backup));
        } else {
            t.created.push(dst.to_path_buf());
        }
    }
    let mut out = std::fs::File::create(dst)?;
    let mut sha = sha2::Sha256::new();
    let mut md5 = want_md5.then(::md5::Md5::new);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        if let Some(m) = md5.as_mut() {
            m.update(&buf[..n]);
        }
        std::io::Write::write_all(&mut out, &buf[..n])?;
    }
    let mut times = std::fs::FileTimes::new();
    if let Ok(m) = meta.modified() {
        times = times.set_modified(m);
    }
    if let Ok(a) = meta.accessed() {
        times = times.set_accessed(a);
    }
    let _ = out.set_times(times);
    Ok(Digests { sha256: fernet::hex_encode(&sha.finalize()), md5: md5.map(|m| fernet::hex_encode(&m.finalize())) })
}

/// Undoes the file changes of a failed import run: removes what it created and puts back what it
/// replaced. Returns the paths that could not be restored.
fn roll_back_files(t: &Copied) -> Vec<(PathBuf, std::io::Error)> {
    let mut failed = Vec::new();
    for p in t.created.iter().rev() {
        match std::fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push((p.clone(), e)),
        }
    }
    for (target, backup) in t.replaced.iter().rev() {
        if std::fs::symlink_metadata(backup).is_err() {
            // already put back by an earlier attempt
            continue;
        }
        match std::fs::remove_file(target) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                failed.push((target.clone(), e));
                continue;
            }
            _ => {}
        }
        if let Err(e) = std::fs::rename(backup, target) {
            failed.push((backup.clone(), e));
        }
    }
    failed
}

/// After a confirmed commit the set-aside files are no longer needed.
fn discard_backups(t: &Copied) {
    for (_, backup) in &t.replaced {
        if let Err(e) = std::fs::remove_file(backup)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            println!("Could not remove the replaced file {}: {e}; please delete it manually", backup.display());
        }
    }
}

fn report_cleanup(failed: &[(PathBuf, std::io::Error)]) {
    if failed.is_empty() {
        println!("Copied files were removed again, replaced files were put back");
    } else {
        println!("Could not restore {} file(s); please check them manually:", failed.len());
        for (p, e) in failed {
            println!("  {}: {e}", p.display());
        }
    }
}

/// PR-415: the copied bytes must match the checksum the manifest states for them. SHA-256 (64
/// digits) is the format of paperless-ngx 3.x; a 32-digit value is the MD5 of an export from
/// before `documents.0016_sha256_checksums` – it is verified as MD5 and `Ok(Some(sha256))` tells
/// the caller to store the SHA-256 instead, as the regular integrity check expects. Without a
/// checksum in the manifest there is nothing to compare.
fn verify_digest(pk: i64, what: &str, file: &str, expected: Option<&str>, got: &Digests) -> CliResult<Option<String>> {
    let Some(expected) = expected.map(str::trim).filter(|e| !e.is_empty()) else { return Ok(None) };
    let mismatch = |found: &str| {
        CliError::Command(format!(
            "Document {pk}: the {what} file \"{file}\" does not match its checksum in the manifest \
             (expected {expected}, found {found}). The export is damaged or its files were mixed up; nothing was imported."
        ))
    };
    match expected.len() {
        64 if expected.eq_ignore_ascii_case(&got.sha256) => Ok(None),
        64 => Err(mismatch(&got.sha256)),
        32 => match got.md5.as_deref() {
            Some(m) if expected.eq_ignore_ascii_case(m) => Ok(Some(got.sha256.clone())),
            Some(m) => Err(mismatch(m)),
            None => Err(CliError::Other(format!("Document {pk}: MD5 of the {what} file was not computed"))),
        },
        n => Err(CliError::Command(format!(
            "Document {pk}: the {what} checksum in the manifest has an unsupported format ({n} characters; SHA-256 or MD5 expected). Nothing was imported."
        ))),
    }
}

fn is_md5(checksum: Option<&str>) -> bool {
    checksum.is_some_and(|c| c.trim().len() == 32)
}

// ------------------------------------------------------------------ Unconfirmed commit (PR-207)

/// What the database says about the import transaction after a commit that was not confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitOutcome {
    Committed,
    Aborted,
    Unknown,
}

/// `txid_status()` → outcome; `in progress` and "no longer known" (NULL) are not a decision.
fn outcome_from_status(status: Option<&str>) -> CommitOutcome {
    match status {
        Some("committed") => CommitOutcome::Committed,
        Some("aborted") => CommitOutcome::Aborted,
        _ => CommitOutcome::Unknown,
    }
}

const COMMIT_PROBES: u32 = 5;

/// Asks the database on a fresh connection whether transaction `xid` was committed
/// (`txid_status`, PostgreSQL ≥ 10): the reliable marker for "was the import saved?".
async fn commit_outcome(pool: &sqlx::PgPool, xid: i64) -> CommitOutcome {
    for attempt in 0..COMMIT_PROBES {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        match sqlx::query_scalar::<_, Option<String>>("SELECT txid_status($1)").bind(xid).fetch_one(pool).await {
            Ok(s) if s.as_deref() == Some("in progress") => continue,
            Ok(s) => return outcome_from_status(s.as_deref()),
            Err(_) => continue,
        }
    }
    CommitOutcome::Unknown
}

/// Identifies the database cluster and database, so that a transaction id is never judged against
/// another database.
async fn db_identity(pool: &sqlx::PgPool) -> Option<String> {
    let cluster =
        sqlx::query_scalar::<_, String>("SELECT (SELECT system_identifier::text FROM pg_control_system()) || '/' || current_database()")
            .fetch_one(pool)
            .await;
    match cluster {
        Ok(id) => Some(id),
        // pg_control_system() not allowed for this role: server address and database name
        Err(_) => sqlx::query_scalar::<_, String>(
            "SELECT coalesce(host(inet_server_addr()), 'local') || ':' || coalesce(inet_server_port()::text, '') || '/' || current_database()",
        )
        .fetch_one(pool)
        .await
        .ok(),
    }
}

/// Note of an import whose commit was not confirmed: the files it copied stay until the database
/// can say whether the import was saved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PendingImport {
    xid: i64,
    database: Option<String>,
    copied: Copied,
}

fn pending_import_path(data_dir: &Path) -> PathBuf {
    data_dir.join("paperrust_import_pending.json")
}

fn store_pending(path: &Path, p: &PendingImport) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(p).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

fn load_pending(path: &Path) -> CliResult<Option<PendingImport>> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|e| CliError::Command(format!("The note of an earlier unconfirmed import, {}, is unreadable: {e}", path.display())))
}

/// Decides an earlier import whose commit was not confirmed, now that the database is reachable
/// again: saved → the files stay (set-aside files are dropped); not saved → the files are removed
/// and replaced ones put back. If the database cannot tell, nothing is touched and the new import
/// is refused.
async fn resolve_pending_import(c: &Ctx) -> CliResult {
    let journal = pending_import_path(&c.cfg.data_dir);
    let Some(p) = load_pending(&journal)? else { return Ok(()) };
    let same_db = p.database.is_some() && p.database == db_identity(&c.pool).await;
    let outcome = if same_db { commit_outcome(&c.pool, p.xid).await } else { CommitOutcome::Unknown };
    match outcome {
        CommitOutcome::Committed => {
            discard_backups(&p.copied);
            println!("An earlier import whose commit was not confirmed was saved by the database; its files are kept");
        }
        CommitOutcome::Aborted => {
            println!("An earlier import whose commit was not confirmed was not saved by the database");
            report_cleanup(&roll_back_files(&p.copied));
        }
        CommitOutcome::Unknown => {
            return Err(CliError::Command(format!(
                "An earlier import ended with an unconfirmed commit, and this database can no longer tell whether it was saved. \
                 Its files are listed in {}. Check whether its documents exist; then delete that note (and, only if the documents \
                 do not exist, the files under \"created\") before importing again.",
                journal.display()
            )));
        }
    }
    std::fs::remove_file(&journal)?;
    Ok(())
}

/// `ApplicationConfiguration.objects.first()` on the import transaction (the imported row is
/// not yet visible to other connections); same columns as `pl_files::db::app_config`.
async fn app_config_in(conn: &mut PgConnection) -> Result<Option<pl_files::db::AppConfigRow>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT app_logo, remote_ocr_engine, remote_ocr_api_key, remote_ocr_endpoint \
         FROM paperless_applicationconfiguration ORDER BY id ASC LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        None => Ok(None),
        Some(r) => Ok(Some(pl_files::db::AppConfigRow {
            app_logo: r.try_get("app_logo")?,
            remote_ocr_engine: r.try_get("remote_ocr_engine")?,
            remote_ocr_api_key: r.try_get("remote_ocr_api_key")?,
            remote_ocr_endpoint: r.try_get("remote_ocr_endpoint")?,
        })),
    }
}

/// `_import_files_from_manifest`, run on the (uncommitted) import transaction `conn`. Every file
/// it creates or replaces is recorded in `copied` (see [`copy_tracked`]); original and archive
/// are compared with their manifest checksums while they are copied (PR-415).
async fn import_files(c: &Ctx, conn: &mut PgConnection, dir: &Path, paths: &[PathBuf], copied: &mut Copied) -> CliResult {
    for d in [&c.cfg.originals_dir, &c.cfg.thumbnail_dir, &c.cfg.archive_dir, &c.cfg.share_link_bundle_dir] {
        std::fs::create_dir_all(d)?;
    }
    println!("Copy files into PaperRust...");
    let app_cfg = app_config_in(conn).await?;
    let remote_tiff = pl_files::db::remote_ocr_active(app_cfg.as_ref(), &c.cfg);
    let mut bundles: Vec<(i64, String)> = Vec::new();
    let mut by_pk: HashMap<i64, ()> = HashMap::new();
    for p in paths {
        for rec in ManifestIter::open(p)? {
            let rec = rec?;
            let model = rec.get("model").and_then(Value::as_str).unwrap_or_default();
            let pk = rec.get("pk").and_then(Value::as_i64).unwrap_or_default();
            if model == "documents.sharelinkbundle" {
                if let Some(b) = rec.get(EXPORTER_SHARE_LINK_BUNDLE_NAME).and_then(Value::as_str) {
                    bundles.push((pk, b.to_string()));
                }
                continue;
            }
            if model != "documents.document" {
                continue;
            }
            by_pk.insert(pk, ());
            let Some(doc) = pl_consumer::db::load_document(&mut *conn, pk).await? else {
                return Err(CliError::Command(format!("Document matching query does not exist. (pk={pk})")));
            };
            let doc_file = rec.get(EXPORTER_FILE_NAME).and_then(Value::as_str).unwrap_or_default();
            let thumb = rec.get(EXPORTER_THUMBNAIL_NAME).and_then(Value::as_str).filter(|s| !s.is_empty());
            let archive = rec.get(EXPORTER_ARCHIVE_NAME).and_then(Value::as_str).filter(|s| !s.is_empty());
            let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
            let file_type = pl_files::naming::default_file_extension(&doc.mime_type, remote_tiff && doc.mime_type == "image/tiff");
            let fname = match doc.filename.as_deref() {
                Some(f) if !f.is_empty() => f.to_string(),
                _ => format!("{pk:07}{file_type}"),
            };
            let source_path = safepath::target_in(&c.cfg.originals_dir, &fname, "original")?;
            if source_path.is_file() {
                return Err(CliError::Command(format!("FileExistsError: {}", source_path.display())));
            }
            if let Some(parent) = source_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let digests =
                copy_tracked(&safepath::existing_source_in(dir, doc_file)?, &source_path, copied, is_md5(Some(doc.checksum.as_str())))?;
            if let Some(sha) = verify_digest(pk, "original", doc_file, Some(doc.checksum.as_str()), &digests)? {
                // old MD5 checksum verified: store the SHA-256 the integrity check expects
                sqlx::query("UPDATE documents_document SET checksum = $2 WHERE id = $1")
                    .bind(pk as i32)
                    .bind(&sha)
                    .execute(&mut *conn)
                    .await?;
            }
            if let Some(t) = thumb {
                copy_tracked(&safepath::existing_source_in(dir, t)?, &c.thumbnail_path(pk), copied, false)?;
            }
            if let Some(a) = archive {
                let Some(af) = doc.archive_filename.as_deref() else {
                    return Err(CliError::Command(format!("Document {pk} has an archive file in the export but no archive_filename")));
                };
                let ap = safepath::target_in(&c.cfg.archive_dir, af, "archive file")?;
                if let Some(parent) = ap.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let expected = doc.archive_checksum.as_deref();
                let digests = copy_tracked(&safepath::existing_source_in(dir, a)?, &ap, copied, is_md5(expected))?;
                if let Some(sha) = verify_digest(pk, "archive", a, expected, &digests)? {
                    sqlx::query("UPDATE documents_document SET archive_checksum = $2 WHERE id = $1")
                        .bind(pk as i32)
                        .bind(&sha)
                        .execute(&mut *conn)
                        .await?;
                }
            }
        }
    }
    for (pk, arc) in bundles {
        let fp: Option<String> = sqlx::query_scalar("SELECT file_path FROM documents_sharelinkbundle WHERE id = $1")
            .bind(pk as i32)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
        // ShareLinkBundle.absolute_file_path: not absolute (on Windows also `\x`/`C:x`), after
        // resolve() inside SHARE_LINK_BUNDLE_DIR (review M5)
        let target = fp.and_then(|f| bundle_target(&c.cfg.share_link_bundle_dir, &f));
        let Some(target) = target else {
            return Err(CliError::Command(format!("Share link bundle {pk} does not have a valid file path.")));
        };
        let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        copy_tracked(&safepath::existing_source_in(dir, &arc)?, &target, copied, false)?;
    }
    Ok(())
}

/// `ShareLinkBundle.absolute_file_path` (models.py:1225-1237).
pub(crate) fn bundle_target(bundle_dir: &Path, file_path: &str) -> Option<PathBuf> {
    let rel = Path::new(file_path);
    if file_path.is_empty() || file_path.contains('\0') || rel.is_absolute() || rel.has_root() {
        return None;
    }
    if rel.components().any(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)) {
        return None;
    }
    let target = bundle_dir.join(rel);
    pl_templating::validate_path_in_root(&target, bundle_dir).ok()?;
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_iter_streams_records() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("m.json");
        std::fs::write(&p, "[{\n  \"a\": \"x]}\\\"\",\n  \"b\": [1, 2.0]\n},\n{\"c\": {}}\n]").unwrap();
        let v: Vec<Value> = ManifestIter::open(&p).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0]["a"], "x]}\"");
        assert!(v[0]["b"][1].is_f64());
        std::fs::write(&p, "[]").unwrap();
        assert_eq!(ManifestIter::open(&p).unwrap().count(), 0);
        std::fs::write(&p, "[{\"a\": 1}").unwrap();
        assert!(ManifestIter::open(&p).unwrap().any(|r| r.is_err()));
    }

    fn backups_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".paperrust-import-bak-")).count()
    }

    /// PR-004: a failed import puts the media folders back byte for byte – files this run created
    /// are removed, files it replaced (archive, thumbnail, bundle of a taken id) are restored.
    #[test]
    fn failed_import_restores_previous_files() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.pdf");
        std::fs::write(&src, b"abc").unwrap();
        let mut t = Copied::default();
        let new = d.path().join("originals/0000001.pdf");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        let dg = copy_tracked(&src, &new, &mut t, true).unwrap();
        assert_eq!(dg.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(dg.md5.as_deref(), Some("900150983cd24fb0d6963f7d28e17f72"));
        let existing = d.path().join("thumb.webp");
        std::fs::write(&existing, b"old thumbnail").unwrap();
        assert_eq!(copy_tracked(&src, &existing, &mut t, false).unwrap().md5, None);
        assert_eq!(std::fs::read(&existing).unwrap(), b"abc");
        // the same target again: still one backup, of the original content
        copy_tracked(&src, &existing, &mut t, false).unwrap();
        assert_eq!(backups_in(d.path()), 1);
        // a missing source changes nothing and records nothing
        let untouched = d.path().join("archive.pdf");
        std::fs::write(&untouched, b"keep").unwrap();
        assert!(copy_tracked(&d.path().join("missing.pdf"), &untouched, &mut t, false).is_err());
        assert!(copy_tracked(&d.path().join("missing.pdf"), &d.path().join("x.pdf"), &mut t, false).is_err());
        assert_eq!(t.created, vec![new.clone()]);
        assert_eq!(t.replaced.len(), 1);
        assert!(roll_back_files(&t).is_empty());
        assert!(!new.exists());
        assert_eq!(std::fs::read(&existing).unwrap(), b"old thumbnail", "replaced file restored byte for byte");
        assert_eq!(std::fs::read(&untouched).unwrap(), b"keep");
        assert_eq!(backups_in(d.path()), 0);
        assert!(src.exists());
        // rolling back twice (retry after a note) is harmless
        assert!(roll_back_files(&t).is_empty());
        assert_eq!(std::fs::read(&existing).unwrap(), b"old thumbnail");
    }

    /// PR-004: after a confirmed commit the new content stays and the set-aside files go.
    #[test]
    fn committed_import_drops_backups() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.webp");
        std::fs::write(&src, b"new").unwrap();
        let existing = d.path().join("0000001.webp");
        std::fs::write(&existing, b"old").unwrap();
        let mut t = Copied::default();
        copy_tracked(&src, &existing, &mut t, false).unwrap();
        discard_backups(&t);
        assert_eq!(std::fs::read(&existing).unwrap(), b"new");
        assert_eq!(backups_in(d.path()), 0);
    }

    /// PR-415: original and archive must match the manifest checksum; an old MD5 is verified as MD5
    /// and replaced by the SHA-256.
    #[test]
    fn copied_bytes_must_match_manifest_checksum() {
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        let got = Digests { sha256: sha.into(), md5: Some(md5.into()) };
        assert_eq!(verify_digest(1, "original", "a.pdf", Some(sha), &got).unwrap(), None);
        assert_eq!(verify_digest(1, "original", "a.pdf", Some(&sha.to_uppercase()), &got).unwrap(), None);
        assert_eq!(verify_digest(1, "original", "a.pdf", Some(md5), &got).unwrap().as_deref(), Some(sha));
        // nothing stated: nothing to compare
        assert_eq!(verify_digest(1, "archive", "a.pdf", None, &got).unwrap(), None);
        assert_eq!(verify_digest(1, "archive", "a.pdf", Some(""), &got).unwrap(), None);
        let other_sha = "0".repeat(64);
        let e = verify_digest(7, "original", "a.pdf", Some(&other_sha), &got).unwrap_err().to_string();
        assert!(e.contains("Document 7") && e.contains("does not match its checksum"), "{e}");
        let e = verify_digest(7, "archive", "a-archive.pdf", Some(&"f".repeat(32)), &got).unwrap_err().to_string();
        assert!(e.contains("archive file \"a-archive.pdf\" does not match"), "{e}");
        assert!(verify_digest(7, "original", "a.pdf", Some("abc123"), &got).unwrap_err().to_string().contains("unsupported format"));
        assert!(is_md5(Some(md5)) && !is_md5(Some(sha)) && !is_md5(None));
    }

    /// PR-207: only a definite answer of the database decides; the note of an unconfirmed commit
    /// survives a restart.
    #[test]
    fn unconfirmed_commit_is_noted_not_guessed() {
        assert_eq!(outcome_from_status(Some("committed")), CommitOutcome::Committed);
        assert_eq!(outcome_from_status(Some("aborted")), CommitOutcome::Aborted);
        assert_eq!(outcome_from_status(Some("in progress")), CommitOutcome::Unknown);
        assert_eq!(outcome_from_status(None), CommitOutcome::Unknown);
        let d = tempfile::tempdir().unwrap();
        let p = pending_import_path(d.path());
        assert_eq!(load_pending(&p).unwrap(), None);
        let note = PendingImport {
            xid: 4711,
            database: Some("7000000000000000001/paperless".into()),
            copied: Copied {
                created: vec![d.path().join("a.pdf")],
                replaced: vec![(d.path().join("t.webp"), d.path().join("t.webp.bak"))],
            },
        };
        store_pending(&p, &note).unwrap();
        assert_eq!(load_pending(&p).unwrap(), Some(note));
        std::fs::write(&p, b"{broken").unwrap();
        assert!(load_pending(&p).is_err(), "an unreadable note is never ignored");
    }

    /// PR-416: a manifest without content types or permissions is refused before anything is
    /// deleted; the summary counts them over all manifest parts.
    #[test]
    fn incomplete_manifest_is_refused() {
        assert!(require_system_records(&ManifestSummary { content_types: 30, permissions: 120 }).is_ok());
        for s in [
            ManifestSummary::default(),
            ManifestSummary { content_types: 30, permissions: 0 },
            ManifestSummary { content_types: 0, permissions: 9 },
        ] {
            let e = require_system_records(&s).unwrap_err().to_string();
            assert!(e.contains("incomplete") && e.contains("Nothing was changed"), "{e}");
        }
        let d = tempfile::tempdir().unwrap();
        let m = serde_json::json!([
            {"model": "contenttypes.contenttype", "pk": 1, "fields": {"app_label": "documents", "model": "document"}},
            {"model": "contenttypes.contenttype", "pk": 2, "fields": {"app_label": "documents", "model": "tag"}},
            {"model": "auth.permission", "pk": 1, "fields": {"name": "x", "content_type": 1, "codename": "view_document"}},
            {"model": "documents.tag", "pk": 1, "fields": {"name": "t"}}
        ]);
        std::fs::write(d.path().join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        let s = check_manifest_validity(d.path(), &manifest_paths(d.path(), None).unwrap(), true).unwrap();
        assert_eq!(s, ManifestSummary { content_types: 2, permissions: 1 });
        // the note about replaced rights/audit data names only what shrank
        let notes = replaced_notes(&[12, 0, 3, 5, 5], &[0, 0, 3, 9, 1]);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("audit log entries: 12 before the import, 0 after it"), "{notes:?}");
        assert!(notes[1].contains("group permissions: 5 before the import, 1 after it"), "{notes:?}");
    }

    /// PR-417: the parts named in metadata.json must all be there; nothing else is read.
    #[test]
    fn listed_split_manifests_must_exist() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("json")).unwrap();
        std::fs::write(d.path().join("manifest.json"), b"[]").unwrap();
        std::fs::write(d.path().join("json").join("a-manifest.json"), b"[]").unwrap();
        std::fs::write(d.path().join("json").join("stray-manifest.json"), b"[]").unwrap();
        let meta = serde_json::json!({"version": "3.4.2", EXPORTER_SPLIT_MANIFESTS_NAME: ["json/a-manifest.json", "json/b-manifest.json"]});
        let listed = listed_split_manifests(&meta).unwrap().unwrap();
        let e = manifest_paths(d.path(), Some(&listed)).unwrap_err().to_string();
        assert!(e.contains("json/b-manifest.json") && e.contains("missing"), "{e}");
        std::fs::write(d.path().join("json").join("b-manifest.json"), b"[]").unwrap();
        let paths = manifest_paths(d.path(), Some(&listed)).unwrap();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("stray-manifest.json")));
        // a part outside the export folder is refused
        assert!(manifest_paths(d.path(), Some(&["../x-manifest.json".to_string()])).is_err());
        // exports without the list (paperless-ngx, older PaperRust): found by walking
        assert_eq!(listed_split_manifests(&serde_json::json!({"version": "3.4.2"})).unwrap(), None);
        assert_eq!(manifest_paths(d.path(), None).unwrap().len(), 4);
        assert!(listed_split_manifests(&serde_json::json!({EXPORTER_SPLIT_MANIFESTS_NAME: "x"})).is_err());
        assert!(listed_split_manifests(&serde_json::json!({EXPORTER_SPLIT_MANIFESTS_NAME: [1]})).is_err());
    }

    /// PR-417: a folder that cannot be read is an error, not "no manifest parts in there".
    #[cfg(unix)]
    #[test]
    fn unreadable_folder_fails_the_manifest_search() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tempfile::tempdir().unwrap();
        let locked = d.path().join("2024");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("x-manifest.json"), b"[]").unwrap();
        std::fs::write(d.path().join("manifest.json"), b"[]").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable_anyway = std::fs::read_dir(&locked).is_ok();
        let r = manifest_paths(d.path(), None);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable_anyway {
            // (root reads everything; then there is nothing to test)
            assert!(r.unwrap_err().to_string().contains("Cannot read the export folder"));
        }
    }

    /// Export directory with one document record (fields/export names freely selectable).
    fn prepared_export(fields: Value, extra: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("export");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("0000001.pdf"), b"%PDF-1.4").unwrap();
        std::fs::write(d.path().join("secret.txt"), b"host secret").unwrap();
        let mut rec = serde_json::json!({"model": "documents.document", "pk": 1, "fields": fields, EXPORTER_FILE_NAME: "0000001.pdf"});
        for (k, v) in extra {
            rec[*k] = Value::String((*v).to_string());
        }
        std::fs::write(src.join("manifest.json"), serde_json::to_vec(&Value::Array(vec![rec])).unwrap()).unwrap();
        (d, src)
    }

    fn validity(src: &Path, data_only: bool) -> Result<(), String> {
        check_manifest_validity(src, &manifest_paths(src, None).map_err(|e| e.to_string())?, data_only)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// H2: `filename`/`archive_filename` from the manifest must not leave ORIGINALS_DIR/ARCHIVE_DIR.
    #[test]
    fn h2_unsafe_stored_filenames_rejected() {
        let (_d, ok) =
            prepared_export(serde_json::json!({"filename": "2024/Firma/Rechnung.pdf", "archive_filename": "2024/Firma/Rechnung.pdf"}), &[]);
        validity(&ok, false).unwrap();
        // upstream on Windows stores `\` as the separator – valid
        let (_dw, okw) = prepared_export(serde_json::json!({"filename": "ACME Corp\\2019\\Letter (edited).pdf"}), &[]);
        validity(&okw, false).unwrap();
        for (field, bad) in [
            ("archive_filename", "/home/paperless/.ssh/authorized_keys"),
            ("filename", "../../escape.pdf"),
            ("filename", "a\\..\\..\\escape.pdf"),
            ("filename", "\\escape.pdf"),
            ("archive_filename", "C:\\Windows\\escape.pdf"),
            ("filename", "C:escape.pdf"),
        ] {
            let (_d, src) = prepared_export(Value::Object(Map::from_iter([(field.to_string(), Value::from(bad))])), &[]);
            let e = validity(&src, false).unwrap_err();
            assert!(e.contains(&format!("unsafe {field}")), "{bad}: {e}");
            // also with --data-only (no file copying, but the value ends up in the DB)
            assert!(validity(&src, true).is_err(), "{bad}");
        }
        // second line of defense when copying
        let root = _d.path().join("originals");
        std::fs::create_dir_all(&root).unwrap();
        assert!(safepath::target_in(&root, "/etc/passwd", "original").is_err());
    }

    /// M4: `__exported_*` names may only point to files in the import directory.
    #[test]
    fn m4_source_paths_outside_import_dir_rejected() {
        let (_d, src) = prepared_export(serde_json::json!({}), &[]);
        validity(&src, false).unwrap();
        // None = absolute path to the host file
        for (key, rel) in [
            (EXPORTER_FILE_NAME, Some("../secret.txt")),
            (EXPORTER_FILE_NAME, None),
            (EXPORTER_ARCHIVE_NAME, Some("../secret.txt")),
            (EXPORTER_ARCHIVE_NAME, None),
            (EXPORTER_THUMBNAIL_NAME, Some("../secret.txt")),
            (EXPORTER_THUMBNAIL_NAME, Some("..\\secret.txt")),
        ] {
            let (d2, src2) = prepared_export(serde_json::json!({}), &[]);
            let bad = rel.map(str::to_string).unwrap_or_else(|| d2.path().join("secret.txt").to_string_lossy().into_owned());
            let (_d3, src3) = prepared_export(serde_json::json!({}), &[(key, bad.as_str())]);
            std::fs::write(_d3.path().join("secret.txt"), b"host secret").unwrap();
            let e = validity(&src3, false).unwrap_err();
            assert!(e.contains("outside of the source directory"), "{key}={bad}: {e}");
            drop(src2);
        }
        // share link bundles likewise
        let m = serde_json::json!([{"model": "documents.sharelinkbundle", "pk": 1, "fields": {"file_path": "b.zip"}, EXPORTER_SHARE_LINK_BUNDLE_NAME: "../secret.txt"}]);
        std::fs::write(src.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(validity(&src, false).unwrap_err().contains("outside of the source directory"));
    }

    /// PR-141: unsafe slugs of share links and bundles are refused, also with `--data-only`.
    #[test]
    fn pr141_unsafe_share_slugs_are_refused() {
        let rec = |model: &str, slug: Value| serde_json::json!({"model": model, "pk": 7, "fields": {"slug": slug}});
        let good = "aB3_".repeat(12);
        for model in ["documents.sharelink", "documents.sharelinkbundle"] {
            assert!(check_share_slug(&rec(model, Value::String(good.clone()))).is_ok());
            for bad in ["", "../x", "a/b", r"a\b", "a.zip", "C:x", "con", "ä", &"a".repeat(51)] {
                let e = check_share_slug(&rec(model, Value::String(bad.to_string()))).unwrap_err().to_string();
                assert!(e.contains("unsafe slug") && e.contains("pk=7"), "{bad:?}: {e}");
            }
            assert!(check_share_slug(&rec(model, Value::Null)).is_err());
            // no slug at all: left to the database
            assert!(check_share_slug(&serde_json::json!({"model": model, "pk": 1, "fields": {}})).is_ok());
        }
        // other models may carry any `slug`
        assert!(check_share_slug(&rec("documents.tag", Value::String("../x".into()))).is_ok());
        let d = tempfile::tempdir().unwrap();
        let m = serde_json::json!([rec("documents.sharelinkbundle", Value::String("../../x".into()))]);
        std::fs::write(d.path().join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        for data_only in [false, true] {
            assert!(validity(d.path(), data_only).unwrap_err().contains("unsafe slug"));
        }
    }

    /// PR-415: MD5 of the workspace crate `md-5` (RFC 1321 vector), as used by `copy_hashed`.
    #[test]
    fn pr415_md5_vector() {
        use ::md5::Digest as _;
        let mut h = ::md5::Md5::new();
        h.update(b"message ");
        h.update(b"digest");
        assert_eq!(fernet::hex_encode(&h.finalize()), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    /// M5: target of the share link bundles like `absolute_file_path` (relative_to after resolve), also on Windows.
    #[test]
    fn m5_share_link_bundle_target_contained() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("share_link_bundles");
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(bundle_target(&root, "ab/c.zip"), Some(root.join("ab/c.zip")));
        // same as upstream: lexical `..` that stays inside is allowed
        assert!(bundle_target(&root, "ab/../c.zip").is_some());
        for bad in ["", "/etc/x.zip", "\\x.zip", "C:\\x.zip", "C:x.zip", "../x.zip", "a/../../x.zip", "..\\x.zip"] {
            if !cfg!(windows) && (bad.contains('\\') || bad.starts_with("C:")) {
                // on Linux `\` and `C:` are ordinary characters of a file name (stays inside)
                continue;
            }
            assert_eq!(bundle_target(&root, bad), None, "{bad}");
        }
    }

    /// C-N1: PBKDF2 iterations and key length from metadata.json are bounded.
    #[test]
    fn crypto_params_bounded() {
        assert_eq!(crypto_params(&serde_json::json!({})).unwrap(), (1_000_000, 32));
        assert_eq!(
            crypto_params(&serde_json::json!({EXPORTER_CRYPTO_KEY_ITERATIONS_NAME: 1_000_000, EXPORTER_CRYPTO_KEY_SIZE_NAME: 32})).unwrap(),
            (1_000_000, 32)
        );
        for bad in [
            serde_json::json!(0),
            serde_json::json!(4_000_000_000u64),
            serde_json::json!(u64::MAX),
            serde_json::json!("1000"),
            serde_json::json!(-1),
        ] {
            assert!(crypto_params(&serde_json::json!({EXPORTER_CRYPTO_KEY_ITERATIONS_NAME: bad})).is_err(), "{bad}");
        }
        // previously `vec![0u8; key_size]` from input data
        assert!(crypto_params(&serde_json::json!({EXPORTER_CRYPTO_KEY_SIZE_NAME: 1u64 << 40})).is_err());
    }

    /// C-N2: manifest search without endless recursion (depth limit; symlinks are not followed).
    #[test]
    fn manifest_walk_depth_limited() {
        let d = tempfile::tempdir().unwrap();
        let mut deep = d.path().to_path_buf();
        for i in 0..(MAX_WALK_DEPTH + 5) {
            deep.push(format!("{}", i % 10));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("x-manifest.json"), b"[]").unwrap();
        std::fs::write(d.path().join("0").join("a-manifest.json"), b"[]").unwrap();
        let paths = manifest_paths(d.path(), None).unwrap();
        assert_eq!(paths.len(), 2, "{paths:?}");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.path(), d.path().join("loop")).unwrap();
            assert_eq!(manifest_paths(d.path(), None).unwrap().len(), 2);
            assert!(first_file(d.path()).is_some());
        }
    }

    fn loader(d: &descriptor::Descriptor, note_format: bool) -> Loader<'_> {
        Loader {
            d,
            batch: 100,
            pending: BTreeMap::new(),
            order: Vec::new(),
            loaded: Vec::new(),
            now: "n".into(),
            today: "t".into(),
            skip_treenode: true,
            note_format: if note_format { super::noteformat::field(d) } else { None },
            views: BTreeMap::new(),
        }
    }

    fn texts(l: &Loader<'_>) -> Vec<Option<String>> {
        l.pending[NOTE_MODEL].rows[0]
            .0
            .iter()
            .map(|p| match p {
                Param::Text(t) => t.clone(),
                Param::Json(_) => None,
            })
            .collect()
    }

    /// paperless-ngx 3.5 exports: `format` on every note is accepted; written when the column
    /// exists (after `note`), defaulting to `plain`, and skipped otherwise.
    #[test]
    fn ngx_3_5_note_format_accepted() {
        let d = descriptor::get();
        let rec = serde_json::json!({"model": "documents.note", "pk": 7, "fields": {
            "deleted_at": null, "restored_at": null, "transaction_id": null, "note": "**x**",
            "format": "markdown", "created": "2026-11-17T10:00:00Z", "document": 1, "user": 2}});
        let mut l = loader(d, true);
        l.add(&rec).unwrap();
        let names: Vec<&str> = l.insert_columns(&d.models[NOTE_MODEL]).iter().map(|f| f.column.as_str()).collect();
        assert_eq!(names, ["id", "deleted_at", "restored_at", "transaction_id", "note", "format", "created", "document_id", "user_id"]);
        assert_eq!(texts(&l)[5].as_deref(), Some("markdown"));
        // 3.4.2 / PaperRust export without the field → default plain
        let mut old = rec.clone();
        old["fields"].as_object_mut().unwrap().remove("format");
        let mut l = loader(d, true);
        l.add(&old).unwrap();
        assert_eq!(texts(&l)[5].as_deref(), Some("plain"));
        // target without the column: field skipped, no error
        let mut l = loader(d, false);
        l.add(&rec).unwrap();
        assert_eq!(texts(&l).len(), 8);
        assert!(!l.insert_columns(&d.models[NOTE_MODEL]).iter().any(|f| f.name == "format"));
        // other unknown fields still fail like Django
        let mut bad = rec.clone();
        bad["fields"]["colour"] = Value::from(1);
        assert!(loader(d, true).add(&bad).unwrap_err().to_string().contains("has no field named 'colour'"));
        let f = super::noteformat::field(d).unwrap();
        assert_eq!(f.db_type, "varchar(16)");
        assert!(is_text_type(&f.db_type));
    }

    #[test]
    fn to_python_conversions() {
        let d = descriptor::get();
        let doc = &d.models["documents.document"];
        let f = doc.field("archive_serial_number").unwrap();
        assert!(
            matches!(to_python("documents.document", &Value::from(1), f, &Value::from(5.0)).unwrap(), Param::Text(Some(ref s)) if s == "5")
        );
        let title = doc.field("title").unwrap();
        assert!(
            matches!(to_python("documents.document", &Value::from(1), title, &Value::from(1.5)).unwrap(), Param::Text(Some(ref s)) if s == "1.5")
        );
        let filename = doc.field("filename").unwrap();
        assert!(matches!(default_param(filename, "n", "t"), Param::Text(None)));
        let created = doc.field("created").unwrap();
        assert!(matches!(default_param(created, "n", "t"), Param::Text(Some(ref s)) if s == "t"));
    }
}
