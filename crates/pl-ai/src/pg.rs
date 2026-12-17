//! PostgreSQL storage for aliases, AI audit and MCP scopes (`paperrust_taxonomy_alias`,
//! `paperrust_ai_audit`, migration `migrations/0001_paperrust_ai.sql`; `paperrust_ai_mcp_scope`,
//! migration `migrations/0002_paperrust_ai_mcp_scope.sql`).
//!
//! As long as the migration is not applied (phase 1: no own tables):
//! read aliases → empty; store alias → error "alias storage not installed";
//! token scopes → error (fail-closed, audit PR-251: a missing scope table must never widen a token
//! that was restricted; "no entry" and "no table" are different answers).
//!
//! Audit (audit PR-253): the entry is written to `paperrust_ai_audit`; a failed write is retried
//! once and then appended, complete, to the audit spool file ([`PgSideStore::with_audit_spool`],
//! JSON lines in the data directory) and replayed into the table with its original timestamp as
//! soon as the database accepts audit rows again ([`PgSideStore::replay_audit_spool`]). The log
//! (`target = "pl_ai::audit"`) only ever gets object id, action and field names – never values.
//! Without a spool, or if the spool cannot be written either, `audit` returns an error and the
//! tool result says that the audit record is missing.
//!
//! SQL: simple parameterized statements (all values bound, nothing concatenated); sea-query
//! brings no advantage here (own tables, no dynamic filter).

use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use sqlx::{PgPool, Row as _};

use crate::mcp::api::SideStore;
use crate::mcp::backend::{AuditEntry, BResult, BackendError};
use crate::taxonomy::{Alias, TaxonomyKind};

/// Storage in PostgreSQL.
pub struct PgSideStore {
    pool: PgPool,
    /// Directory of the audit spool (durable fallback when the audit table cannot be written).
    audit_spool: Option<PathBuf>,
}

impl PgSideStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool, audit_spool: None }
    }

    /// Audit entries whose database write fails are kept in `dir` (JSON lines, complete entry) and
    /// replayed later. The directory belongs in the data directory: the entries hold document values.
    pub fn with_audit_spool(mut self, dir: impl Into<PathBuf>) -> Self {
        self.audit_spool = Some(dir.into());
        self
    }
}

/// Sub-directory of the data directory for the audit spool.
pub const AUDIT_SPOOL_DIR: &str = "ai-audit-spool";
const SPOOL_FILE: &str = "audit-spool.jsonl";
/// Entries the database refused for good (constraint) or lines that are unreadable; kept for inspection.
const REJECTED_FILE: &str = "audit-rejected.jsonl";
const REPLAY_SUFFIX: &str = ".replay";
/// A replay file older than this belongs to a replay that died; the next replay takes it over.
const REPLAY_STALE: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Tries of one audit write before it goes to the spool.
const AUDIT_ATTEMPTS: usize = 2;

const AUDIT_INSERT_SQL: &str = "INSERT INTO paperrust_ai_audit (actor_id, channel, token_hint, run_id, action, object_kind, object_id, \
     forced, reason, candidates, before, after, confidence, created) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, COALESCE($14, now()))";

/// An audit entry as it is kept in the spool (complete, with the time of the change).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpooledAudit {
    pub at: chrono::DateTime<chrono::Utc>,
    pub actor_id: Option<i64>,
    pub channel: String,
    pub token_hint: Option<String>,
    pub run_id: Option<String>,
    pub action: String,
    pub object_kind: String,
    pub object_id: Option<i64>,
    pub forced: bool,
    pub reason: Option<String>,
    pub candidates: Option<serde_json::Value>,
    pub before: Option<serde_json::Value>,
    pub after: Option<serde_json::Value>,
    pub confidence: Option<f64>,
}

impl SpooledAudit {
    fn from_entry(e: &AuditEntry, at: chrono::DateTime<chrono::Utc>) -> Self {
        Self {
            at,
            actor_id: e.actor_id,
            channel: e.channel.to_string(),
            token_hint: e.token_hint.clone(),
            run_id: e.run_id.clone(),
            action: e.action.to_string(),
            object_kind: e.object_kind.clone(),
            object_id: e.object_id,
            forced: e.forced,
            reason: e.reason.clone(),
            candidates: e.candidates.clone(),
            before: e.before.clone(),
            after: e.after.clone(),
            confidence: e.confidence,
        }
    }
}

async fn insert_audit(pool: &PgPool, e: &SpooledAudit, created: Option<chrono::DateTime<chrono::Utc>>) -> Result<(), sqlx::Error> {
    let run: Option<uuid::Uuid> = e.run_id.as_deref().and_then(|r| uuid::Uuid::parse_str(r).ok());
    sqlx::query(AUDIT_INSERT_SQL)
        .bind(e.actor_id.and_then(|a| i32::try_from(a).ok()))
        .bind(&e.channel)
        .bind(&e.token_hint)
        .bind(run)
        .bind(&e.action)
        .bind(&e.object_kind)
        .bind(e.object_id.and_then(|a| i32::try_from(a).ok()))
        .bind(e.forced)
        .bind(&e.reason)
        .bind(&e.candidates)
        .bind(&e.before)
        .bind(&e.after)
        .bind(e.confidence)
        .bind(created)
        .execute(pool)
        .await
        .map(|_| ())
}

/// The database answered and refused this row (constraint, type): retrying cannot help. A missing
/// table is not such a refusal (the migration may still come).
fn refused_for_good(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(_)) && !undefined_table(e)
}

async fn spool_append(dir: &Path, file: &str, line: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    tokio::fs::create_dir_all(dir).await?;
    let mut o = tokio::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o.open(dir.join(file)).await?;
    let mut buf = line.to_vec();
    buf.push(b'\n');
    f.write_all(&buf).await?;
    f.sync_all().await
}

impl PgSideStore {
    /// Writes the spooled audit entries into `paperrust_ai_audit` (original timestamps). Returns the
    /// number of entries written; entries the database still cannot take stay in the spool.
    pub async fn replay_audit_spool(&self) -> Result<usize, String> {
        let Some(dir) = &self.audit_spool else { return Ok(0) };
        let mut files: Vec<PathBuf> = Vec::new();
        // take the live spool away atomically; writers start a new file
        let mine = dir.join(format!("audit-spool.{}{REPLAY_SUFFIX}", uuid::Uuid::new_v4()));
        if tokio::fs::rename(dir.join(SPOOL_FILE), &mine).await.is_ok() {
            files.push(mine);
        }
        // files of a replay that died
        if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let path = ent.path();
                let is_replay = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(REPLAY_SUFFIX));
                if !is_replay || files.contains(&path) {
                    continue;
                }
                let stale = ent
                    .metadata()
                    .await
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|a| a > REPLAY_STALE);
                if !stale {
                    continue;
                }
                let taken = dir.join(format!("audit-spool.{}{REPLAY_SUFFIX}", uuid::Uuid::new_v4()));
                if tokio::fs::rename(&path, &taken).await.is_ok() {
                    files.push(taken);
                }
            }
        }
        let mut done = 0usize;
        for f in files {
            let text = tokio::fs::read_to_string(&f).await.map_err(|e| e.to_string())?;
            let mut db_down = false;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let Ok(rec) = serde_json::from_str::<SpooledAudit>(line) else {
                    spool_append(dir, REJECTED_FILE, line.as_bytes()).await.map_err(|e| e.to_string())?;
                    continue;
                };
                let res = if db_down { Err(None) } else { insert_audit(&self.pool, &rec, Some(rec.at)).await.map_err(Some) };
                match res {
                    Ok(()) => done += 1,
                    Err(Some(e)) if refused_for_good(&e) => {
                        tracing::error!(target: "pl_ai::audit", action = %rec.action, object_kind = %rec.object_kind, object_id = ?rec.object_id,
                            "spooled ai audit entry was refused by the database; kept in the rejected file");
                        spool_append(dir, REJECTED_FILE, line.as_bytes()).await.map_err(|e| e.to_string())?;
                    }
                    Err(_) => {
                        // database still not usable: keep the entry for the next replay
                        db_down = true;
                        spool_append(dir, SPOOL_FILE, line.as_bytes()).await.map_err(|e| e.to_string())?;
                    }
                }
            }
            tokio::fs::remove_file(&f).await.map_err(|e| e.to_string())?;
        }
        if done > 0 {
            tracing::info!(target: "pl_ai::audit", entries = done, "spooled ai audit entries written to the database");
        }
        Ok(done)
    }

    async fn spool_pending(&self) -> bool {
        match &self.audit_spool {
            Some(dir) => tokio::fs::try_exists(dir.join(SPOOL_FILE)).await.unwrap_or(false),
            None => false,
        }
    }
}

fn undefined_table(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("42P01"))
}

fn kind_from(s: &str) -> Option<TaxonomyKind> {
    TaxonomyKind::parse(s)
}

impl SideStore for PgSideStore {
    fn aliases(&self, kind: TaxonomyKind) -> BoxFuture<'_, BResult<Vec<Alias>>> {
        Box::pin(async move {
            let r = sqlx::query("SELECT kind, target_id, alias, alias_key FROM paperrust_taxonomy_alias WHERE kind = $1 ORDER BY id")
                .bind(kind.as_str())
                .fetch_all(&self.pool)
                .await;
            match r {
                Ok(rows) => Ok(rows
                    .iter()
                    .filter_map(|row| {
                        Some(Alias {
                            kind: kind_from(row.try_get::<String, _>("kind").ok()?.as_str())?,
                            target_id: i64::from(row.try_get::<i32, _>("target_id").ok()?),
                            alias: row.try_get("alias").ok()?,
                            alias_key: row.try_get("alias_key").ok()?,
                            owner_id: None,
                        })
                    })
                    .collect()),
                Err(e) if undefined_table(&e) => Ok(Vec::new()),
                Err(e) => {
                    tracing::error!(target: "pl_ai", error = %e, "alias query failed");
                    Err(BackendError::Internal)
                }
            }
        })
    }

    fn add_alias(&self, alias: Alias, actor_id: Option<i64>) -> BoxFuture<'_, BResult<bool>> {
        Box::pin(async move {
            let target = i32::try_from(alias.target_id).map_err(|_| BackendError::Invalid("target_id out of range".into()))?;
            let actor = actor_id.and_then(|a| i32::try_from(a).ok());
            let r = sqlx::query(
                "INSERT INTO paperrust_taxonomy_alias (kind, target_id, alias, alias_key, source, created_by_id) \
                 VALUES ($1, $2, $3, $4, 'mcp', $5) ON CONFLICT (kind, alias_key, target_id) DO NOTHING",
            )
            .bind(alias.kind.as_str())
            .bind(target)
            .bind(&alias.alias)
            .bind(&alias.alias_key)
            .bind(actor)
            .execute(&self.pool)
            .await;
            match r {
                Ok(done) => Ok(done.rows_affected() > 0),
                Err(e) if undefined_table(&e) => Err(BackendError::Invalid(
                    "alias storage not installed (migration crates/pl-ai/migrations/0001_paperrust_ai.sql pending)".into(),
                )),
                Err(e) => {
                    tracing::error!(target: "pl_ai", error = %e, "alias insert failed");
                    Err(BackendError::Internal)
                }
            }
        })
    }

    fn audit(&self, e: AuditEntry) -> BoxFuture<'_, BResult<()>> {
        Box::pin(async move {
            let rec = SpooledAudit::from_entry(&e, chrono::Utc::now());
            let mut last: Option<sqlx::Error> = None;
            for attempt in 0..AUDIT_ATTEMPTS {
                match insert_audit(&self.pool, &rec, None).await {
                    Ok(()) => {
                        // the table takes entries again: bring in what was spooled meanwhile
                        if self.spool_pending().await
                            && let Err(err) = self.replay_audit_spool().await
                        {
                            tracing::warn!(target: "pl_ai::audit", error = %err, "replaying the ai audit spool failed");
                        }
                        return Ok(());
                    }
                    Err(err) => {
                        let retry = !refused_for_good(&err) && attempt + 1 < AUDIT_ATTEMPTS;
                        last = Some(err);
                        if !retry {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    }
                }
            }
            // PR-253: the change already happened; keep the complete entry durably for a later
            // replay. The log gets no document values (titles, custom field contents, reasons,
            // candidates and token hints never reach the log).
            let spooled = match &self.audit_spool {
                Some(dir) => match serde_json::to_vec(&rec) {
                    Ok(line) => spool_append(dir, SPOOL_FILE, &line).await.map_err(|io| io.kind().to_string()),
                    Err(_) => Err("entry not serializable".to_string()),
                },
                None => Err("no audit spool configured".to_string()),
            };
            let s = audit_log_summary(&e);
            tracing::warn!(
                target: "pl_ai::audit",
                object_kind = %s.object_kind,
                object_id = ?s.object_id,
                action = s.action,
                channel = s.channel,
                fields = %s.fields,
                table_missing = last.as_ref().is_some_and(undefined_table),
                spooled = spooled.is_ok(),
                "ai audit (db write failed, logged without values)"
            );
            match spooled {
                Ok(()) => Ok(()),
                Err(why) => {
                    tracing::error!(target: "pl_ai::audit", object_kind = %s.object_kind, object_id = ?s.object_id, action = s.action, reason = %why,
                        "ai audit entry is lost: neither the database nor the spool took it");
                    Err(BackendError::Internal)
                }
            }
        })
    }

    fn token_scopes(&self, token_key: &str, user_id: Option<i64>) -> BoxFuture<'_, BResult<Option<Vec<String>>>> {
        let token_key = token_key.to_string();
        Box::pin(async move {
            let r = sqlx::query(
                "SELECT scopes FROM paperrust_ai_mcp_scope                  WHERE token_key = $1 OR (token_key IS NULL AND user_id = $2)                  ORDER BY (token_key IS NOT NULL) DESC LIMIT 1",
            )
            .bind(&token_key)
            .bind(user_id.and_then(|u| i32::try_from(u).ok()))
            .fetch_optional(&self.pool)
            .await;
            match r {
                Ok(Some(row)) => {
                    let s: String = row.try_get("scopes").map_err(|_| BackendError::Internal)?;
                    Ok(Some(split_scopes(&s)))
                }
                Ok(None) => Ok(None),
                // PR-251: without the scope table the restrictions of a token are unknown, not
                // absent. Answering "no entry" here would give a read-only token every enabled
                // group (after an incomplete restore or before migration 0002), so this fails closed.
                Err(e) if undefined_table(&e) => {
                    tracing::error!(target: "pl_ai", "mcp scope table paperrust_ai_mcp_scope is missing (migration 0002_paperrust_ai_mcp_scope not applied); MCP requests are refused until it exists");
                    Err(scope_storage_missing())
                }
                Err(e) => {
                    // fail-closed: error → tool call fails
                    tracing::error!(target: "pl_ai", error = %e, "mcp scope query failed");
                    Err(BackendError::Internal)
                }
            }
        })
    }
}

/// What may be logged about an audit entry whose DB write failed: object, action, channel and the
/// names of the changed fields (from `before` and `after`) – never values.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditLogSummary {
    pub object_kind: String,
    pub object_id: Option<i64>,
    pub action: &'static str,
    pub channel: &'static str,
    /// Comma-separated, sorted, deduplicated field names (`title`, `custom_fields.<id>`, …).
    pub fields: String,
}

pub fn audit_log_summary(e: &AuditEntry) -> AuditLogSummary {
    let mut names: Vec<String> = [&e.before, &e.after].into_iter().flatten().flat_map(crate::server::review::audit_field_names).collect();
    names.sort();
    names.dedup();
    AuditLogSummary {
        // object_kind is a fixed type name ("document", "tag", …); cap it defensively anyway
        object_kind: e.object_kind.chars().take(32).collect(),
        object_id: e.object_id,
        action: e.action,
        channel: e.channel,
        fields: names.join(","),
    }
}

/// Answer of [`SideStore::token_scopes`] when the scope table does not exist: an error the MCP
/// service passes on (never `Ok(None)`, which means "this token has no restriction").
pub fn scope_storage_missing() -> BackendError {
    BackendError::Invalid("MCP token scopes are not available on this server (storage not installed); ask an administrator".into())
}

fn split_scopes(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect()
}

/// Scope upsert per token. Shared with `server::mcp_admin` (same text -> same bind types,
/// sqlx statement cache, FINDINGS B3): `$1` &str, `$2` &str, `$3` Option<&str>, `$4` Option<i32>.
pub(crate) const UPSERT_SCOPE_TOKEN_SQL: &str = "INSERT INTO paperrust_ai_mcp_scope (token_key, scopes, label, created_by_id)      VALUES ($1, $2, $3, $4)      ON CONFLICT (token_key) WHERE token_key IS NOT NULL DO UPDATE SET scopes = excluded.scopes, label = excluded.label      RETURNING id";

/// Scope upsert per user (`$1` Option<i32>, rest as [`UPSERT_SCOPE_TOKEN_SQL`]).
pub(crate) const UPSERT_SCOPE_USER_SQL: &str = "INSERT INTO paperrust_ai_mcp_scope (user_id, scopes, label, created_by_id)      VALUES ($1, $2, $3, $4)      ON CONFLICT (user_id) WHERE token_key IS NULL DO UPDATE SET scopes = excluded.scopes, label = excluded.label      RETURNING id";

/// Scope delete (`$1` i64). Shared with `server::mcp_admin`.
pub(crate) const DELETE_SCOPE_SQL: &str = "DELETE FROM paperrust_ai_mcp_scope WHERE id = $1";

/// A scope entry (managed via `/api/x-ai/mcp-scopes/`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ScopeRow {
    pub id: i64,
    /// First 8 characters of the token hash (recognition, not a secret).
    pub token_key_prefix: Option<String>,
    pub user_id: Option<i64>,
    pub scopes: Vec<String>,
    pub label: Option<String>,
    pub created: String,
}

impl PgSideStore {
    /// All scope entries.
    pub async fn list_scopes(&self) -> Result<Vec<ScopeRow>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT id, token_key, user_id, scopes, label, to_char(created AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS c              FROM paperrust_ai_mcp_scope ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ScopeRow {
                id: r.try_get("id").unwrap_or_default(),
                token_key_prefix: r.try_get::<Option<String>, _>("token_key").ok().flatten().map(|k| k.chars().take(8).collect()),
                user_id: r.try_get::<Option<i32>, _>("user_id").ok().flatten().map(i64::from),
                scopes: split_scopes(&r.try_get::<String, _>("scopes").unwrap_or_default()),
                label: r.try_get("label").ok().flatten(),
                created: r.try_get("c").unwrap_or_default(),
            })
            .collect())
    }

    /// Creates an entry or replaces it (per token or per user). `scopes` must have been validated.
    pub async fn upsert_scope(
        &self,
        token_key: Option<&str>,
        user_id: Option<i64>,
        scopes: &[&str],
        label: Option<&str>,
        by: Option<i64>,
    ) -> Result<i64, sqlx::Error> {
        let list = scopes.join(",");
        let by = by.and_then(|b| i32::try_from(b).ok());
        let row = match token_key {
            Some(k) => sqlx::query(UPSERT_SCOPE_TOKEN_SQL).bind(k).bind(&list).bind(label).bind(by).fetch_one(&self.pool).await?,
            None => {
                sqlx::query(UPSERT_SCOPE_USER_SQL)
                    .bind(user_id.and_then(|u| i32::try_from(u).ok()))
                    .bind(&list)
                    .bind(label)
                    .bind(by)
                    .fetch_one(&self.pool)
                    .await?
            }
        };
        row.try_get("id")
    }

    /// Removes an entry; `false` = not present.
    pub async fn delete_scope(&self, id: i64) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(DELETE_SCOPE_SQL).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Checks whether the audit table has an entry (tests/diagnostics): count per action.
    pub async fn audit_count(&self, action: &str, actor_id: Option<i64>) -> Result<i64, sqlx::Error> {
        let r = sqlx::query("SELECT count(*)::bigint AS n FROM paperrust_ai_audit WHERE action = $1 AND actor_id IS NOT DISTINCT FROM $2 AND channel = 'mcp'")
            .bind(action)
            .bind(actor_id.and_then(|u| i32::try_from(u).ok()))
            .fetch_one(&self.pool)
            .await?;
        r.try_get("n")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tracing::field::{Field, Visit};

    use super::*;

    fn entry() -> AuditEntry {
        AuditEntry {
            actor_id: Some(3),
            channel: "mcp",
            token_hint: Some("tok-SECRET-HINT".into()),
            run_id: None,
            action: "update_document",
            object_kind: "document".into(),
            object_id: Some(42),
            forced: false,
            reason: Some("reason SECRET-REASON".into()),
            candidates: Some(json!([{"name": "SECRET-CANDIDATE"}])),
            before: Some(json!({"title": "SECRET-OLD-TITLE", "custom_fields": {"7": "SECRET-IBAN"}})),
            after: Some(json!({"title": "SECRET-NEW-TITLE", "tags": [1, 2]})),
            confidence: Some(0.9),
        }
    }

    #[test]
    fn summary_has_names_only() {
        let s = audit_log_summary(&entry());
        assert_eq!(s.object_id, Some(42));
        assert_eq!(s.action, "update_document");
        assert_eq!(s.fields, "custom_fields.7,tags,title");
        assert!(!format!("{s:?}").contains("SECRET"), "{s:?}");
    }

    /// Minimal subscriber that records every event field as `name=value`.
    struct Capture(Arc<Mutex<Vec<String>>>);

    struct Rec<'a>(&'a mut Vec<String>);
    impl Visit for Rec<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().target() == "pl_ai::audit"
                && let Ok(mut v) = self.0.lock()
            {
                event.record(&mut Rec(&mut v));
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The tests below hit the same log call sites. tracing caches per call site whether anyone
    /// listens, decided by the thread that reaches it first; they run one after the other so the
    /// capturing test is not switched off by a parallel one.
    static AUDIT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn dead_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(300))
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool")
    }

    struct TmpDir(PathBuf);
    impl TmpDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("pl-ai-audit-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            Self(p)
        }
    }
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// PR-253: a change whose audit row cannot be written leaves a complete, replayable record;
    /// while the database stays down the record stays in the spool (nothing is dropped).
    #[tokio::test]
    async fn failed_db_write_is_spooled_completely() {
        let _serial = AUDIT_TESTS.lock().await;
        let dir = TmpDir::new("spool");
        let store = PgSideStore::new(dead_pool()).with_audit_spool(&dir.0);
        assert!(store.audit(entry()).await.is_ok(), "spooled entry counts as recorded");
        let text = std::fs::read_to_string(dir.0.join(SPOOL_FILE)).expect("spool file");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let rec: SpooledAudit = serde_json::from_str(lines[0]).expect("spool line");
        assert_eq!((rec.action.as_str(), rec.channel.as_str(), rec.object_id, rec.actor_id), ("update_document", "mcp", Some(42), Some(3)));
        assert_eq!(rec.before, entry().before);
        assert_eq!(rec.after, entry().after);
        assert_eq!(rec.reason, entry().reason);
        assert_eq!(rec.candidates, entry().candidates);
        assert!((chrono::Utc::now() - rec.at).num_seconds() < 60);
        // database still down: the replay writes nothing and keeps the entry, no replay file is left
        assert_eq!(store.replay_audit_spool().await, Ok(0));
        let again = std::fs::read_to_string(dir.0.join(SPOOL_FILE)).expect("spool file kept");
        assert_eq!(again.lines().count(), 1);
        assert_eq!(serde_json::from_str::<SpooledAudit>(again.lines().next().unwrap()).unwrap(), rec);
        let leftovers = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(REPLAY_SUFFIX))
            .count();
        assert_eq!(leftovers, 0);
        // an unreadable line is set aside instead of blocking the replay
        std::fs::write(dir.0.join(SPOOL_FILE), "not json\n").unwrap();
        assert_eq!(store.replay_audit_spool().await, Ok(0));
        assert!(std::fs::read_to_string(dir.0.join(REJECTED_FILE)).unwrap().contains("not json"));
        assert!(!dir.0.join(SPOOL_FILE).exists());
    }

    /// PR-253: without any durable place the caller learns that the audit record is missing.
    #[tokio::test]
    async fn failed_db_write_without_spool_is_an_error() {
        let _serial = AUDIT_TESTS.lock().await;
        let store = PgSideStore::new(dead_pool());
        assert_eq!(store.audit(entry()).await, Err(BackendError::Internal));
        assert_eq!(store.replay_audit_spool().await, Ok(0));
    }

    /// PR-251: a missing scope table is an error, never "no restriction"; other failures too.
    #[tokio::test]
    async fn scope_lookup_fails_closed() {
        assert!(matches!(scope_storage_missing(), BackendError::Invalid(_)));
        let store = PgSideStore::new(dead_pool());
        assert!(store.token_scopes(&"a".repeat(64), Some(1)).await.is_err());
    }

    /// DB write fails (nothing listens on port 1) → the fallback log line carries document id,
    /// action and field names, but none of the values.
    #[tokio::test]
    async fn failed_db_write_logs_no_values() {
        let _serial = AUDIT_TESTS.lock().await;
        let dir = TmpDir::new("log");
        let store = PgSideStore::new(dead_pool()).with_audit_spool(&dir.0);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let _guard = tracing::subscriber::set_default(Capture(lines.clone()));
        tracing::callsite::rebuild_interest_cache();
        assert!(store.audit(entry()).await.is_ok());
        let got = lines.lock().expect("lock").join(" ");
        assert!(got.contains("object_id=Some(42)"), "{got}");
        assert!(got.contains("action=\"update_document\""), "{got}");
        assert!(got.contains("custom_fields.7,tags,title"), "{got}");
        assert!(!got.contains("SECRET"), "values leaked into the log: {got}");
    }
}
