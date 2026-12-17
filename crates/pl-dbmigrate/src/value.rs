//! Type conversion source → PostgreSQL and canonical representation for checksums.
//!
//! Every value is brought into a *canonical text form* that
//! (a) is directly usable as PostgreSQL input (COPY text format) and
//! (b) can be reproduced identically from the target (`col::text`).
//! Checksum source = hash over the canonical values before writing,
//! checksum target = hash over the values read back from PostgreSQL, canonicalized again.
//!
//! Django storage formats (upstream Django 5.x, `django/db/backends/*/operations.py`):
//! - SQLite: bool = INTEGER 0/1, DateTimeField = TEXT `YYYY-MM-DD HH:MM:SS[.ffffff]` naive in UTC
//!   (USE_TZ=True), DateField = TEXT `YYYY-MM-DD`, JSONField = TEXT, UUIDField = TEXT 32 hex,
//!   GenericIPAddressField = TEXT, FloatField = REAL.
//! - MySQL/MariaDB: bool = tinyint(1), DATETIME(6) naive in UTC, JSON (MariaDB: LONGTEXT with
//!   json_valid), UUID = char(32).

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use std::fmt::Write as _;

/// Column kind in the target (derived from `udt_name` of the Django schema on PostgreSQL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Float,
    Bool,
    /// varchar(n) / text; `max` = character limit
    Text {
        max: Option<usize>,
    },
    /// timestamp with time zone (Django USE_TZ=True)
    Ts,
    /// timestamp without time zone
    TsNaive,
    Date,
    Time,
    Json,
    Uuid,
    Bytea,
    Numeric,
    Inet,
}

impl Kind {
    pub fn from_udt(udt: &str, max: Option<usize>) -> Option<Kind> {
        Some(match udt {
            "int2" | "int4" | "int8" => Kind::Int,
            "float4" | "float8" => Kind::Float,
            "bool" => Kind::Bool,
            "varchar" | "text" | "bpchar" => Kind::Text { max },
            "timestamptz" => Kind::Ts,
            "timestamp" => Kind::TsNaive,
            "date" => Kind::Date,
            "time" => Kind::Time,
            "json" | "jsonb" => Kind::Json,
            "uuid" => Kind::Uuid,
            "bytea" => Kind::Bytea,
            "numeric" => Kind::Numeric,
            "inet" => Kind::Inet,
            _ => return None,
        })
    }
}

/// Raw value from the source.
#[derive(Debug, Clone)]
pub enum Raw {
    Null,
    Int(i64),
    Real(f64),
    /// TEXT (bytes, because SQLite can also store invalid UTF-8)
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

/// What to do with NUL characters (U+0000)? PostgreSQL allows them neither in `text` nor in `jsonb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NulPolicy {
    /// Abort and report all affected cells (default).
    Fail,
    /// Replace U+0000 with U+FFFD (every cell is listed in the report).
    Replace,
    /// Remove U+0000 (every cell is listed in the report).
    Strip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utf8Policy {
    Fail,
    /// Replace invalid byte sequences with U+FFFD (reported).
    Replace,
}

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub nul: NulPolicy,
    pub utf8: Utf8Policy,
}

/// Result of a conversion.
#[derive(Debug)]
pub enum Conv {
    /// Value can be adopted unchanged (canonical text form, `None` = NULL)
    Ok(Option<String>),
    /// Value was changed according to policy – must be reported
    Fixed(Option<String>, String),
    /// Value cannot be adopted
    Err(String),
}

pub fn convert(kind: Kind, raw: &Raw, policy: Policy) -> Conv {
    if let Raw::Null = raw {
        return Conv::Ok(None);
    }
    match kind {
        Kind::Int => match raw {
            Raw::Int(i) => Conv::Ok(Some(i.to_string())),
            Raw::Real(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Conv::Ok(Some((*f as i64).to_string())),
            Raw::Text(b) => match std::str::from_utf8(b).ok().and_then(|s| s.trim().parse::<i64>().ok()) {
                Some(i) => Conv::Ok(Some(i.to_string())),
                None => Conv::Err(format!("keine Ganzzahl: {}", preview_bytes(b))),
            },
            other => Conv::Err(format!("keine Ganzzahl: {}", preview_raw(other))),
        },
        Kind::Float => match raw {
            Raw::Real(f) => Conv::Ok(Some(fmt_float(*f))),
            Raw::Int(i) => Conv::Ok(Some(fmt_float(*i as f64))),
            Raw::Text(b) => match std::str::from_utf8(b).ok().and_then(parse_float) {
                Some(f) => Conv::Ok(Some(fmt_float(f))),
                None => Conv::Err(format!("keine Gleitkommazahl: {}", preview_bytes(b))),
            },
            other => Conv::Err(format!("keine Gleitkommazahl: {}", preview_raw(other))),
        },
        Kind::Bool => {
            let v = match raw {
                Raw::Int(0) => Some(false),
                Raw::Int(1) => Some(true),
                Raw::Text(b) => match std::str::from_utf8(b).unwrap_or("").trim() {
                    "0" | "f" | "false" | "FALSE" | "False" => Some(false),
                    "1" | "t" | "true" | "TRUE" | "True" => Some(true),
                    _ => None,
                },
                _ => None,
            };
            match v {
                Some(true) => Conv::Ok(Some("t".into())),
                Some(false) => Conv::Ok(Some("f".into())),
                None => Conv::Err(format!("kein Wahrheitswert: {}", preview_raw(raw))),
            }
        }
        Kind::Text { max } => {
            let (s, mut fixes) = match text_of(raw, policy) {
                Ok(x) => x,
                Err(e) => return Conv::Err(e),
            };
            let (s, nulfix) = match apply_nul(s, policy.nul) {
                Ok(x) => x,
                Err(e) => return Conv::Err(e),
            };
            if let Some(f) = nulfix {
                fixes.push(f);
            }
            if let Some(m) = max {
                let n = s.chars().count();
                if n > m {
                    return Conv::Err(format!("Text zu lang für varchar({m}): {n} Zeichen"));
                }
            }
            finish(Some(s), fixes)
        }
        Kind::Ts | Kind::TsNaive => match ts_of(raw) {
            Ok(dt) => Conv::Ok(Some(fmt_ts(&dt, kind == Kind::Ts))),
            Err(e) => Conv::Err(e),
        },
        Kind::Date => match raw {
            Raw::Text(b) => match std::str::from_utf8(b).ok().and_then(parse_date) {
                Some(d) => Conv::Ok(Some(d.format("%Y-%m-%d").to_string())),
                None => Conv::Err(format!("kein Datum (YYYY-MM-DD): {}", preview_bytes(b))),
            },
            other => Conv::Err(format!("kein Datum: {}", preview_raw(other))),
        },
        Kind::Time => match raw {
            Raw::Text(b) => match std::str::from_utf8(b).ok().and_then(parse_time) {
                Some(t) => Conv::Ok(Some(fmt_time(&t))),
                None => Conv::Err(format!("keine Uhrzeit: {}", preview_bytes(b))),
            },
            other => Conv::Err(format!("keine Uhrzeit: {}", preview_raw(other))),
        },
        Kind::Json => {
            let (s, mut fixes) = match text_of(raw, policy) {
                Ok(x) => x,
                Err(e) => return Conv::Err(e),
            };
            // validity by serde_json; the values themselves are kept as written (numbers are not
            // forced through f64, audit PR-303)
            if let Err(e) = serde_json::from_str::<serde::de::IgnoredAny>(&s) {
                return Conv::Err(format!("ungültiges JSON ({e}): {}", preview_str(&s)));
            }
            let mut v = match parse_json(&s) {
                Ok(v) => v,
                Err(e) => return Conv::Err(format!("JSON nicht verlustfrei übernehmbar ({e}): {}", preview_str(&s))),
            };
            let mut n = 0usize;
            count_json_nul(&v, &mut n);
            if n > 0 {
                match policy.nul {
                    NulPolicy::Fail => {
                        return Conv::Err(format!("JSON enthält {n} Zeichenkette(n) mit U+0000 (PostgreSQL jsonb verbietet \\u0000)"));
                    }
                    p => {
                        fix_json_nul(&mut v, p);
                        fixes.push(format!("U+0000 in JSON {}", nul_action(p)));
                    }
                }
            }
            finish(Some(canon_json(&v)), fixes)
        }
        Kind::Uuid => {
            let s = match raw {
                Raw::Text(b) => String::from_utf8_lossy(b).into_owned(),
                Raw::Blob(b) if b.len() == 16 => hex(b),
                other => return Conv::Err(format!("keine UUID: {}", preview_raw(other))),
            };
            match canon_uuid(&s) {
                Some(u) => Conv::Ok(Some(u)),
                None => Conv::Err(format!("keine UUID: {}", preview_str(&s))),
            }
        }
        Kind::Bytea => match raw {
            Raw::Blob(b) => Conv::Ok(Some(format!("\\x{}", hex(b)))),
            // MySQL path returns HEX(col), PostgreSQL path `\x…` as text
            Raw::Text(b) => match unhex(std::str::from_utf8(b).unwrap_or("").trim_start_matches("\\x")) {
                Some(bytes) => Conv::Ok(Some(format!("\\x{}", hex(&bytes)))),
                None => Conv::Ok(Some(format!("\\x{}", hex(b)))),
            },
            other => Conv::Err(format!("keine Binärdaten: {}", preview_raw(other))),
        },
        Kind::Numeric => {
            let s = match raw {
                Raw::Int(i) => i.to_string(),
                Raw::Real(f) => fmt_float(*f),
                Raw::Text(b) => String::from_utf8_lossy(b).trim().to_string(),
                other => return Conv::Err(format!("keine Zahl: {}", preview_raw(other))),
            };
            match canon_numeric(&s) {
                Some(n) => Conv::Ok(Some(n)),
                None => Conv::Err(format!("keine Dezimalzahl: {}", preview_str(&s))),
            }
        }
        Kind::Inet => match raw {
            Raw::Text(b) => {
                let s = String::from_utf8_lossy(b);
                match canon_inet(&s) {
                    Some(v) => Conv::Ok(Some(v)),
                    None => Conv::Err(format!("keine IP-Adresse: {}", preview_str(&s))),
                }
            }
            other => Conv::Err(format!("keine IP-Adresse: {}", preview_raw(other))),
        },
    }
}

fn finish(v: Option<String>, fixes: Vec<String>) -> Conv {
    if fixes.is_empty() { Conv::Ok(v) } else { Conv::Fixed(v, fixes.join("; ")) }
}

fn nul_action(p: NulPolicy) -> &'static str {
    match p {
        NulPolicy::Replace => "durch U+FFFD ersetzt",
        NulPolicy::Strip => "entfernt",
        NulPolicy::Fail => "",
    }
}

fn text_of(raw: &Raw, policy: Policy) -> Result<(String, Vec<String>), String> {
    match raw {
        Raw::Text(b) | Raw::Blob(b) => match String::from_utf8(b.clone()) {
            Ok(s) => Ok((s, vec![])),
            Err(_) => match policy.utf8 {
                Utf8Policy::Fail => Err(format!("ungültiges UTF-8: {}", preview_bytes(b))),
                Utf8Policy::Replace => {
                    Ok((String::from_utf8_lossy(b).into_owned(), vec!["ungültige UTF-8-Bytes durch U+FFFD ersetzt".into()]))
                }
            },
        },
        Raw::Int(i) => Ok((i.to_string(), vec![])),
        Raw::Real(f) => Ok((fmt_float(*f), vec![])),
        Raw::Null => Ok((String::new(), vec![])),
    }
}

fn apply_nul(s: String, p: NulPolicy) -> Result<(String, Option<String>), String> {
    if !s.contains('\0') {
        return Ok((s, None));
    }
    let n = s.matches('\0').count();
    match p {
        NulPolicy::Fail => Err(format!("Text enthält {n} NUL-Zeichen (U+0000), PostgreSQL erlaubt das nicht")),
        NulPolicy::Replace => Ok((s.replace('\0', "\u{FFFD}"), Some(format!("{n}× U+0000 {}", nul_action(p))))),
        NulPolicy::Strip => Ok((s.replace('\0', ""), Some(format!("{n}× U+0000 {}", nul_action(p))))),
    }
}

fn count_json_nul(v: &Json, n: &mut usize) {
    match v {
        Json::Str(s) => {
            if s.contains('\0') {
                *n += 1
            }
        }
        Json::Arr(a) => a.iter().for_each(|x| count_json_nul(x, n)),
        Json::Obj(o) => {
            for (k, x) in o {
                if k.contains('\0') {
                    *n += 1;
                }
                count_json_nul(x, n);
            }
        }
        _ => {}
    }
}

fn fix_str(s: &str, p: NulPolicy) -> String {
    match p {
        NulPolicy::Strip => s.replace('\0', ""),
        _ => s.replace('\0', "\u{FFFD}"),
    }
}

fn fix_json_nul(v: &mut Json, p: NulPolicy) {
    match v {
        Json::Str(s) => *s = fix_str(s, p),
        Json::Arr(a) => a.iter_mut().for_each(|x| fix_json_nul(x, p)),
        Json::Obj(o) => {
            let old = std::mem::take(o);
            for (k, mut x) in old {
                fix_json_nul(&mut x, p);
                o.insert(fix_str(&k, p), x);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Canonical forms
// ---------------------------------------------------------------------------

/// Shortest exact representation (Rust `Display` for f64 is round-trip exact),
/// special values in PostgreSQL notation.
pub fn fmt_float(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else {
        format!("{f}")
    }
}

fn parse_float(s: &str) -> Option<f64> {
    match s.trim() {
        "NaN" | "nan" => Some(f64::NAN),
        "Infinity" | "inf" | "+Infinity" => Some(f64::INFINITY),
        "-Infinity" | "-inf" => Some(f64::NEG_INFINITY),
        t => t.parse::<f64>().ok(),
    }
}

/// UTC timestamp with exactly 6 fractional digits.
pub fn fmt_ts(dt: &NaiveDateTime, with_tz: bool) -> String {
    let base = dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    if with_tz { format!("{base}+00") } else { base }
}

fn fmt_time(t: &NaiveTime) -> String {
    t.format("%H:%M:%S%.6f").to_string()
}

/// Timestamp from text. Without offset = UTC (Django USE_TZ=True stores naive UTC times on
/// SQLite/MySQL). With offset → converted to UTC.
pub fn parse_ts(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    let s = s.strip_suffix('Z').map(|x| format!("{x}+00:00")).unwrap_or_else(|| s.to_string());
    for f in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%dT%H:%M:%S%.f%#z"] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(&s, f) {
            return Some(dt.naive_utc());
        }
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(&s, f) {
            return Some(dt);
        }
    }
    None
}

fn ts_of(raw: &Raw) -> Result<NaiveDateTime, String> {
    match raw {
        Raw::Text(b) => {
            let s = std::str::from_utf8(b).map_err(|_| format!("Zeitstempel kein UTF-8: {}", preview_bytes(b)))?;
            let dt = parse_ts(s).ok_or_else(|| format!("kein Zeitstempel: {}", preview_str(s)))?;
            // More than microseconds would be lost
            if !dt.and_utc().timestamp_subsec_nanos().is_multiple_of(1000) {
                return Err(format!("Zeitstempel genauer als Mikrosekunden: {}", preview_str(s)));
            }
            Ok(dt)
        }
        other => Err(format!("kein Zeitstempel (Typ): {}", preview_raw(other))),
    }
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn parse_time(s: &str) -> Option<NaiveTime> {
    let s = s.trim();
    NaiveTime::parse_from_str(s, "%H:%M:%S%.f").or_else(|_| NaiveTime::parse_from_str(s, "%H:%M")).ok()
}

/// JSON value for the canonical form. Unlike `serde_json::Value` a number keeps its exact decimal
/// value (audit PR-303: `serde_json` without `arbitrary_precision` turns everything that is not
/// an i64/u64 into f64, which rounds long decimals and large integers – and the rounded text was
/// both written to the target and used as the "expected" checksum). Keys are sorted, of
/// duplicate keys the last one wins (like jsonb and serde_json).
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// canonical decimal text, see [`canon_json_number`]
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(std::collections::BTreeMap<String, Json>),
}

/// Longest decimal expansion of a JSON number that is still carried over (digits). PostgreSQL
/// `numeric` allows 16383 digits after the decimal point; a number that needs more (an absurd
/// exponent) is reported instead of being rounded.
const MAX_JSON_NUMBER_DIGITS: usize = 16_000;

/// Exact, canonical decimal form of a JSON number literal: no exponent (`1e2` → `100`, like jsonb
/// prints its numeric), no leading zeros, no trailing fractional zeros, no negative zero. The
/// mathematical value is unchanged; nothing goes through f64.
pub fn canon_json_number(tok: &str) -> Result<String, String> {
    let bad = || format!("keine JSON-Zahl: {}", preview_str(tok));
    let (neg, body) = match tok.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, tok),
    };
    let (mant, exp) = match body.split_once(['e', 'E']) {
        Some((m, e)) => {
            (m, e.strip_prefix('+').unwrap_or(e).parse::<i64>().map_err(|_| format!("Exponent zu groß: {}", preview_str(tok)))?)
        }
        None => (body, 0),
    };
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    // value = 0.<digits> × 10^point
    let all = format!("{int}{frac}");
    let digits = all.trim_start_matches('0');
    let point = (int.len() as i64).saturating_add(exp).saturating_sub((all.len() - digits.len()) as i64);
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        return Ok("0".into());
    }
    let n = digits.len() as i64;
    let len = if point <= 0 { n.saturating_sub(point) } else { n.max(point) };
    if len > MAX_JSON_NUMBER_DIGITS as i64 {
        return Err(format!("Zahl mit mehr als {MAX_JSON_NUMBER_DIGITS} Stellen: {}", preview_str(tok)));
    }
    let mut out = String::with_capacity(len as usize + 3);
    if neg {
        out.push('-');
    }
    if point <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-point) as usize));
        out.push_str(digits);
    } else if point >= n {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (point - n) as usize));
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
    Ok(out)
}

/// Parse JSON text that `serde_json` has already accepted. Never panics on other input; it
/// returns an error instead.
pub fn parse_json(s: &str) -> Result<Json, String> {
    let mut p = JsonParser { s, b: s.as_bytes(), i: 0 };
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() { Err("Zeichen nach dem JSON-Wert".into()) } else { Ok(v) }
}

struct JsonParser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl JsonParser<'_> {
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn lit(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(format!("unerwartetes Zeichen an Stelle {}", self.i))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        let start = self.i;
        let mut j = self.i + 1;
        loop {
            match self.b.get(j) {
                Some(b'"') => break,
                Some(b'\\') => j += 2,
                Some(_) => j += 1,
                None => return Err("Zeichenkette nicht beendet".into()),
            }
        }
        self.i = j + 1;
        serde_json::from_str::<String>(&self.s[start..=j]).map_err(|e| e.to_string())
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 512 {
            return Err("zu tief verschachtelt".into());
        }
        self.ws();
        match self.b.get(self.i) {
            Some(b'n') => self.lit("null", Json::Null),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(a));
                }
                loop {
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(a));
                        }
                        _ => return Err(format!("unerwartetes Zeichen an Stelle {}", self.i)),
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut o = std::collections::BTreeMap::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(o));
                }
                loop {
                    self.ws();
                    if self.b.get(self.i) != Some(&b'"') {
                        return Err(format!("Schlüssel erwartet an Stelle {}", self.i));
                    }
                    let k = self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return Err(format!("':' erwartet an Stelle {}", self.i));
                    }
                    self.i += 1;
                    let v = self.value(depth + 1)?;
                    o.insert(k, v);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(o));
                        }
                        _ => return Err(format!("unerwartetes Zeichen an Stelle {}", self.i)),
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.i;
                while matches!(self.b.get(self.i), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                    self.i += 1;
                }
                canon_json_number(&self.s[start..self.i]).map(Json::Num)
            }
            _ => Err(format!("unerwartetes Zeichen an Stelle {}", self.i)),
        }
    }
}

/// JSON with recursively sorted keys, compact. jsonb reorders keys itself and
/// discards duplicates (last wins – like serde_json); therefore we compare only this form.
pub fn canon_json(v: &Json) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Json, out: &mut String) {
    match v {
        Json::Obj(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::from(k.as_str()).to_string());
                out.push(':');
                write_json(x, out);
            }
            out.push('}');
        }
        Json::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        // jsonb stores numbers as numeric: the exact decimal value, `1e2` printed as `100`. The
        // canonical text is that value without trailing fractional zeros and without negative zero.
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => out.push_str(&serde_json::Value::from(s.as_str()).to_string()),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Null => out.push_str("null"),
    }
}

fn canon_uuid(s: &str) -> Option<String> {
    let h: String = s.trim().chars().filter(|c| *c != '-').collect::<String>().to_ascii_lowercase();
    if h.len() != 32 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

/// Decimal number without superfluous zeros (scale is only relevant for computed columns in the Django schema).
fn canon_numeric(s: &str) -> Option<String> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("nan") {
        return Some("NaN".into());
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if body.contains(['e', 'E']) {
        return body.parse::<f64>().ok().map(|f| fmt_float(if neg { -f } else { f }));
    }
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.is_empty() && frac.is_empty() || !int.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let mut out = String::new();
    if neg && !(int == "0" && frac.is_empty()) {
        out.push('-');
    }
    out.push_str(int);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out)
}

fn canon_inet(s: &str) -> Option<String> {
    let s = s.trim();
    let (addr, mask) = match s.split_once('/') {
        Some((a, m)) => (a, Some(m.parse::<u8>().ok()?)),
        None => (s, None),
    };
    let ip: std::net::IpAddr = addr.parse().ok()?;
    let full = if ip.is_ipv4() { 32 } else { 128 };
    match mask {
        Some(m) if m != full => Some(format!("{ip}/{m}")),
        _ => Some(ip.to_string()),
    }
}

/// Canonical form from the PostgreSQL text output (`col::text`, TimeZone=UTC, bytea_output=hex).
pub fn canon_from_pg(kind: Kind, s: &str) -> Result<String, String> {
    let bad = || format!("unerwarteter PostgreSQL-Wert für {kind:?}: {}", preview_str(s));
    Ok(match kind {
        Kind::Int => s.parse::<i64>().map_err(|_| bad())?.to_string(),
        Kind::Float => fmt_float(parse_float(s).ok_or_else(bad)?),
        Kind::Bool => match s {
            "t" | "true" => "t".into(),
            "f" | "false" => "f".into(),
            _ => return Err(bad()),
        },
        Kind::Text { .. } => s.to_string(),
        Kind::Ts | Kind::TsNaive => fmt_ts(&parse_ts(s).ok_or_else(bad)?, kind == Kind::Ts),
        Kind::Date => parse_date(s).ok_or_else(bad)?.format("%Y-%m-%d").to_string(),
        Kind::Time => fmt_time(&parse_time(s).ok_or_else(bad)?),
        Kind::Json => canon_json(&parse_json(s).map_err(|_| bad())?),
        Kind::Uuid => canon_uuid(s).ok_or_else(bad)?,
        Kind::Bytea => s.to_ascii_lowercase(),
        Kind::Numeric => canon_numeric(s).ok_or_else(bad)?,
        Kind::Inet => canon_inet(s).ok_or_else(bad)?,
    })
}

// ---------------------------------------------------------------------------
// COPY text format
// ---------------------------------------------------------------------------

/// Appends a value in PostgreSQL COPY text format (`\N` = NULL).
pub fn copy_escape(out: &mut Vec<u8>, v: Option<&str>) {
    match v {
        None => out.extend_from_slice(b"\\N"),
        Some(s) => {
            for &b in s.as_bytes() {
                match b {
                    b'\\' => out.extend_from_slice(b"\\\\"),
                    b'\n' => out.extend_from_slice(b"\\n"),
                    b'\r' => out.extend_from_slice(b"\\r"),
                    b'\t' => out.extend_from_slice(b"\\t"),
                    _ => out.push(b),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn preview_str(s: &str) -> String {
    let mut p: String = s.chars().take(60).map(|c| if c == '\0' { '␀' } else { c }).collect();
    if s.chars().count() > 60 {
        p.push('…');
    }
    format!("{p:?}")
}

fn preview_bytes(b: &[u8]) -> String {
    preview_str(&String::from_utf8_lossy(&b[..b.len().min(240)]))
}

fn preview_raw(r: &Raw) -> String {
    match r {
        Raw::Null => "NULL".into(),
        Raw::Int(i) => format!("INTEGER {i}"),
        Raw::Real(f) => format!("REAL {f}"),
        Raw::Text(b) => format!("TEXT {}", preview_bytes(b)),
        Raw::Blob(b) => format!("BLOB ({} Bytes)", b.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Policy = Policy { nul: NulPolicy::Fail, utf8: Utf8Policy::Fail };

    fn ok(kind: Kind, raw: Raw) -> Option<String> {
        match convert(kind, &raw, P) {
            Conv::Ok(v) => v,
            other => panic!("{other:?}"),
        }
    }

    fn t(s: &str) -> Raw {
        Raw::Text(s.as_bytes().to_vec())
    }

    #[test]
    fn sqlite_datetimes() {
        assert_eq!(ok(Kind::Ts, t("2025-01-06 08:00:00")).unwrap(), "2025-01-06 08:00:00.000000+00");
        assert_eq!(ok(Kind::Ts, t("2025-01-06 08:00:00.5")).unwrap(), "2025-01-06 08:00:00.500000+00");
        assert_eq!(ok(Kind::Ts, t("2025-01-06T08:00:00.123456Z")).unwrap(), "2025-01-06 08:00:00.123456+00");
        assert_eq!(ok(Kind::Ts, t("2025-01-06 09:00:00+01:00")).unwrap(), "2025-01-06 08:00:00.000000+00");
        // PostgreSQL output
        assert_eq!(canon_from_pg(Kind::Ts, "2025-01-06 08:00:00+00").unwrap(), "2025-01-06 08:00:00.000000+00");
        assert_eq!(canon_from_pg(Kind::Ts, "2025-01-06 08:00:00.12+00").unwrap(), "2025-01-06 08:00:00.120000+00");
        assert!(matches!(convert(Kind::Ts, &t("gestern"), P), Conv::Err(_)));
        assert!(matches!(convert(Kind::Ts, &t("2025-01-06 08:00:00.1234567"), P), Conv::Err(_)));
    }

    #[test]
    fn bools_ints_floats() {
        assert_eq!(ok(Kind::Bool, Raw::Int(1)).unwrap(), "t");
        assert_eq!(ok(Kind::Bool, Raw::Int(0)).unwrap(), "f");
        assert_eq!(ok(Kind::Bool, t("1")).unwrap(), "t");
        assert!(matches!(convert(Kind::Bool, &Raw::Int(2), P), Conv::Err(_)));
        assert_eq!(ok(Kind::Int, t("42")).unwrap(), "42");
        assert_eq!(ok(Kind::Float, Raw::Real(0.1)).unwrap(), "0.1");
        assert_eq!(canon_from_pg(Kind::Float, "0.1").unwrap(), "0.1");
        assert_eq!(ok(Kind::Float, Raw::Real(1e300)).unwrap(), fmt_float(1e300));
        assert_eq!(canon_from_pg(Kind::Float, "1e+300").unwrap(), fmt_float(1e300));
        assert_eq!(ok(Kind::Float, Raw::Int(3)).unwrap(), canon_from_pg(Kind::Float, "3").unwrap());
    }

    #[test]
    fn text_nul_and_utf8() {
        assert!(matches!(convert(Kind::Text { max: None }, &t("a\0b"), P), Conv::Err(_)));
        let p = Policy { nul: NulPolicy::Replace, utf8: Utf8Policy::Fail };
        match convert(Kind::Text { max: None }, &t("a\0b"), p) {
            Conv::Fixed(Some(v), _) => assert_eq!(v, "a\u{FFFD}b"),
            o => panic!("{o:?}"),
        }
        let bad = Raw::Text(vec![b'a', 0xff, b'b']);
        assert!(matches!(convert(Kind::Text { max: None }, &bad, P), Conv::Err(_)));
        let p = Policy { nul: NulPolicy::Fail, utf8: Utf8Policy::Replace };
        assert!(matches!(convert(Kind::Text { max: None }, &bad, p), Conv::Fixed(..)));
        assert!(matches!(convert(Kind::Text { max: Some(3) }, &t("äöüß"), P), Conv::Err(_)));
        assert_eq!(ok(Kind::Text { max: Some(4) }, t("äöüß")).unwrap(), "äöüß");
        assert_eq!(ok(Kind::Text { max: None }, t("😀 漢字")).unwrap(), "😀 漢字");
    }

    #[test]
    fn json() {
        assert_eq!(ok(Kind::Json, t(r#"{"b": 1, "a": [1.5, "x"]}"#)).unwrap(), r#"{"a":[1.5,"x"],"b":1}"#);
        assert_eq!(canon_from_pg(Kind::Json, r#"{"a": [1.5, "x"], "b": 1}"#).unwrap(), r#"{"a":[1.5,"x"],"b":1}"#);
        assert!(matches!(convert(Kind::Json, &t(r#"{"a": "\u0000"}"#), P), Conv::Err(_)));
        assert!(matches!(convert(Kind::Json, &t("NaN"), P), Conv::Err(_)));
        assert_eq!(
            ok(Kind::Json, t("[-0.0, 1e2, 100000000000000000000]")).unwrap(),
            canon_from_pg(Kind::Json, "[0.0, 100, 100000000000000000000]").unwrap()
        );
        let p = Policy { nul: NulPolicy::Strip, utf8: Utf8Policy::Fail };
        match convert(Kind::Json, &t(r#"{"a\u0000": "x\u0000"}"#), p) {
            Conv::Fixed(Some(v), _) => assert_eq!(v, r#"{"a":"x"}"#),
            o => panic!("{o:?}"),
        }
        // duplicate keys: the last one wins; escapes and non-ASCII text survive
        assert_eq!(
            ok(Kind::Json, t(r#"{"a":1,"b":"\u00e4\n\"x","a":[true,false,null,{}]}"#)).unwrap(),
            r#"{"a":[true,false,null,{}],"b":"ä\n\"x"}"#
        );
        assert!(matches!(convert(Kind::Json, &t("[1,]"), P), Conv::Err(_)));
        assert!(matches!(convert(Kind::Json, &t(""), P), Conv::Err(_)));
    }

    /// Audit PR-303: JSON numbers keep their exact value – written text and checksum are no longer
    /// the f64 rounding of the source value.
    #[test]
    fn json_numbers_are_exact() {
        // f64 would turn these into 0.12345678901234568, 12345678901234567000 and 9007199254740992
        let src = r#"{"amount": 0.1234567890123456789012345, "big": 12345678901234567890.12345, "id": 9007199254740993.0, "n": -18446744073709551617}"#;
        let got = ok(Kind::Json, t(src)).unwrap();
        assert_eq!(
            got,
            r#"{"amount":0.1234567890123456789012345,"big":12345678901234567890.12345,"id":9007199254740993,"n":-18446744073709551617}"#
        );
        // what PostgreSQL returns for the written value compares equal …
        let pg = r#"{"n": -18446744073709551617, "id": 9007199254740993, "big": 12345678901234567890.12345, "amount": 0.1234567890123456789012345}"#;
        assert_eq!(canon_from_pg(Kind::Json, pg).unwrap(), got);
        // … and a value rounded on the way (what the f64 path used to write) does not
        let rounded = r#"{"n": -18446744073709551617, "id": 9007199254740992, "big": 12345678901234567000, "amount": 0.12345678901234568}"#;
        assert_ne!(canon_from_pg(Kind::Json, rounded).unwrap(), got);

        for (lit, want) in [
            ("0", "0"),
            ("-0", "0"),
            ("-0.0e5", "0"),
            ("1.0", "1"),
            ("1.50", "1.5"),
            ("1e2", "100"),
            ("1.5E+3", "1500"),
            ("12.5e-1", "1.25"),
            ("1e-3", "0.001"),
            ("-120e-2", "-1.2"),
            ("0.000", "0"),
            ("100", "100"),
        ] {
            assert_eq!(canon_json_number(lit).unwrap(), want, "{lit}");
        }
        assert_eq!(canon_json_number("1e400").unwrap().len(), 401, "beyond f64, still exact");
        // not transferable without loss: reported, never confirmed as identical
        assert!(canon_json_number("1e100000").is_err());
        assert!(canon_json_number("1e99999999999999999999").is_err());
        assert!(canon_json_number("1e9223372036854775807").is_err());
        assert!(canon_json_number("1e-9223372036854775808").is_err());
        match convert(Kind::Json, &t("[1e-100000]"), P) {
            Conv::Err(m) => assert!(m.contains("verlustfrei"), "{m}"),
            o => panic!("{o:?}"),
        }
        // numbers stored as SQLite REAL/INTEGER in a JSON column
        assert_eq!(ok(Kind::Json, Raw::Real(1.5)).unwrap(), "1.5");
        assert_eq!(ok(Kind::Json, Raw::Int(7)).unwrap(), "7");
    }

    #[test]
    fn misc_types() {
        assert_eq!(ok(Kind::Uuid, t("0123456789abcdef0123456789ABCDEF")).unwrap(), "01234567-89ab-cdef-0123-456789abcdef");
        assert_eq!(ok(Kind::Inet, t("127.0.0.1")).unwrap(), "127.0.0.1");
        assert_eq!(canon_from_pg(Kind::Inet, "127.0.0.1/32").unwrap(), "127.0.0.1");
        assert_eq!(canon_from_pg(Kind::Inet, "::1/128").unwrap(), "::1");
        assert_eq!(ok(Kind::Numeric, t("12.50")).unwrap(), "12.5");
        assert_eq!(ok(Kind::Bytea, Raw::Blob(vec![0, 255])).unwrap(), "\\x00ff");
        assert_eq!(ok(Kind::Date, t("2025-01-06")).unwrap(), "2025-01-06");
        assert!(matches!(convert(Kind::Date, &t("2025-01-06 10:00:00"), P), Conv::Err(_)));
    }

    #[test]
    fn copy_format() {
        let mut v = Vec::new();
        copy_escape(&mut v, Some("a\\b\tc\nd\re"));
        assert_eq!(v, b"a\\\\b\\tc\\nd\\re");
        let mut v = Vec::new();
        copy_escape(&mut v, None);
        assert_eq!(v, b"\\N");
    }
}
