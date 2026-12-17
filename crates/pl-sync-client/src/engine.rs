//! Reconciliation (docs/SYNC.md §4.5): initial sync, running feed with long poll, full sync via
//! `/sync/ids`, selection via `/sync/resolve`, contents via `/objects/batch`, files.
//!
//! Without a feed (server without the `sync` feature, `/sync/changes` → 501) the core works in
//! **query mode**: metadata via `ids` + `batch`, documents via `resolve` + `batch`, every
//! [`POLL_INTERVAL`] seconds. As soon as the server offers the feed, it switches to long poll.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, Notify, watch};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::files::FileCache;
use crate::remote::{ChangePage, PaperRustRemote, ServerInfo};
use crate::secret::{SecretStore, target_for};
use crate::selection::{Limits, Plan, SkippedEntry, Wants, plan};
use crate::store::{META_KINDS, Replica, SelectionItem, now};
use crate::tls::TlsOptions;

/// Page size of the feed.
pub const FEED_LIMIT: u32 = 1000;
/// Long-poll wait time (server limits to 30 s).
pub const LONG_POLL_SECS: u64 = 25;
/// Query interval without feed.
pub const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// `resolve` again at most this often (docs/SYNC.md §4.5).
pub const RESOLVE_THROTTLE: Duration = Duration::from_secs(30);
/// Full sync after 24 h at the latest.
pub const FULL_SYNC_EVERY: chrono::Duration = chrono::Duration::hours(24);
/// Documents no longer selected stay for 7 days.
pub const UNSELECTED_RETENTION: chrono::Duration = chrono::Duration::days(7);
/// Orphan sweep of the file cache at most this often (listing the cache folder costs time).
pub const ORPHAN_SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// Parallel file downloads.
pub const FILE_PARALLEL: usize = 4;
/// UUIDs per `objects/batch`.
pub const BATCH: usize = 500;

/// Profile of the client core.
#[derive(Debug, Clone)]
pub struct ProfileConfig {
    /// Profile ID (folder name, keychain entry `PaperRust/<id>`).
    pub profile_id: String,
    /// Server base URL (origin, possibly with a subpath).
    pub url: String,
    pub tls: TlsOptions,
    /// Profile folder; contains `replica.sqlite` and `files/`.
    pub dir: PathBuf,
    /// Device name for the device token.
    pub device_name: String,
    /// `paperrust` (API v2, full sync) | `ngx` (paperless-ngx via v1, restricted, SYNC.md §7)
    pub flavor: String,
}

impl ProfileConfig {
    pub fn is_ngx(&self) -> bool {
        self.flavor == "ngx"
    }
}

#[path = "engine_ngx.rs"]
mod ngx;

/// State for settings/banner (`/local/status`).
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Status {
    /// `idle` | `syncing` | `offline` | `auth_required` | `limit_exceeded` | `error` | `pin_mismatch`
    pub state: String,
    pub online: bool,
    /// `feed` (long poll) | `polling` (server without feed)
    pub mode: String,
    pub logged_in: bool,
    pub last_sync: Option<String>,
    pub last_error: Option<String>,
    pub documents: i64,
    pub phase: Option<String>,
    pub done: u64,
    pub total: u64,
    /// Token permanently in the keychain (otherwise only in memory).
    pub token_persistent: bool,
}

/// Result of a reconciliation (for tests/measurements).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncReport {
    pub full: bool,
    pub feed_changes: u64,
    pub objects_upserted: u64,
    pub objects_deleted: u64,
    pub documents_fetched: u64,
    /// Documents removed locally with all their files gone from disk.
    pub documents_removed: u64,
    /// Documents removed locally whose files could not (yet) be deleted (kept as `pending_delete`,
    /// retried by the housekeeping) – not counted in `documents_removed`.
    pub documents_pending_delete: u64,
    pub files_downloaded: u64,
    pub file_errors: u64,
    pub resolved: bool,
    /// Selection entries that the server cannot resolve (e.g. saved view with a full-text rule →
    /// 501), as `type key: reason`; they were skipped, the rest of the selection was synced.
    pub skipped_entries: Vec<String>,
}

struct Inner {
    cfg: ProfileConfig,
    replica: Replica,
    remote: PaperRustRemote,
    /// only for `flavor = ngx`
    ngx: Option<crate::remote::NgxRemote>,
    files: FileCache,
    secrets: Arc<dyn SecretStore>,
    status: watch::Sender<Status>,
    run_lock: Mutex<()>,
    resolve_dirty: AtomicBool,
    last_resolve: std::sync::Mutex<Option<Instant>>,
    has_feed: AtomicBool,
    /// the server refused something that was allowed before → full reconciliation in the next run
    force_full: AtomicBool,
    resolve_throttle: std::sync::Mutex<Duration>,
    /// paperless-ngx: interval of the fingerprint check (default 15 min)
    fingerprint_every: std::sync::Mutex<Duration>,
    /// last orphan sweep of the file cache + minimum interval
    last_sweep: std::sync::Mutex<Option<Instant>>,
    sweep_every: std::sync::Mutex<Duration>,
    wake: Notify,
}

impl Inner {
    fn source(&self) -> crate::files::Source<'_> {
        match &self.ngx {
            Some(n) => crate::files::Source::Ngx(n),
            None => crate::files::Source::PaperRust(&self.remote),
        }
    }
}

/// The client core of a profile.
#[derive(Clone)]
pub struct SyncClient {
    inner: Arc<Inner>,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

impl SyncClient {
    /// Open profile (create/migrate replica, load token from the keychain).
    pub async fn open(cfg: ProfileConfig, secrets: Arc<dyn SecretStore>) -> Result<SyncClient> {
        std::fs::create_dir_all(&cfg.dir)?;
        let replica = Replica::open(&cfg.dir.join("replica.sqlite")).await?;
        let remote = PaperRustRemote::new(&cfg.url, &cfg.tls)?;
        let ngx = if cfg.is_ngx() { Some(crate::remote::NgxRemote::new(&cfg.url, &cfg.tls)?) } else { None };
        replica.ensure_remote(remote.base().as_str(), if cfg.is_ngx() { "ngx" } else { "paperrust" }).await?;
        let limits = Self::limits_of(&replica).await?;
        let files = FileCache::new(cfg.dir.join("files"), cache_limit(limits));
        let (token, device) = split_secret(secrets.get(&target_for(&cfg.profile_id))?);
        // A revocation the server already confirmed (401) outlives the restart: the stored token
        // is not adopted and local data stays locked until a new login succeeds.
        let locked = replica.setting(AUTH_LOCKED).await?.is_some();
        let token = if locked { None } else { token };
        let logged_in = token.is_some();
        if let Some(n) = &ngx {
            n.set_token(token.clone());
        }
        remote.set_token(token);
        // Replica new (deleted/copied), token still in the keychain → take device UUID from there
        if let Some(d) = device
            && replica.remote().await?.and_then(|r| r.device_uuid).is_none()
        {
            replica.set_remote_field("device_uuid", Some(d.as_str())).await?;
        }
        let documents = replica.count_documents(true).await?;
        let last_sync = replica.remote().await?.and_then(|r| r.last_contact);
        let (tx, _) = watch::channel(Status {
            state: "idle".into(),
            mode: "feed".into(),
            online: logged_in,
            logged_in,
            documents,
            last_sync,
            token_persistent: secrets.persistent(),
            ..Default::default()
        });
        Ok(SyncClient {
            inner: Arc::new(Inner {
                cfg,
                replica,
                remote,
                ngx,
                files,
                secrets,
                status: tx,
                run_lock: Mutex::new(()),
                resolve_dirty: AtomicBool::new(true),
                last_resolve: std::sync::Mutex::new(None),
                has_feed: AtomicBool::new(true),
                force_full: AtomicBool::new(false),
                resolve_throttle: std::sync::Mutex::new(RESOLVE_THROTTLE),
                fingerprint_every: std::sync::Mutex::new(ngx::FINGERPRINT_EVERY),
                last_sweep: std::sync::Mutex::new(None),
                sweep_every: std::sync::Mutex::new(ORPHAN_SWEEP_EVERY),
                wake: Notify::new(),
            }),
        })
    }

    pub fn replica(&self) -> &Replica {
        &self.inner.replica
    }

    /// paperless-ngx profile (restricted sync via v1)?
    pub fn is_ngx(&self) -> bool {
        self.inner.ngx.is_some()
    }

    /// Raw forwarding to the server (gateway), with device or v1 token depending on the flavor.
    pub async fn raw(
        &self,
        method: &str,
        path_and_query: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
    ) -> Result<crate::remote::RawResponse> {
        match &self.inner.ngx {
            Some(n) => n.raw(method, path_and_query, headers, body).await,
            None => self.inner.remote.raw(method, path_and_query, headers, body).await,
        }
    }

    /// Base URL of the server (normalized, with `/` at the end).
    pub fn base_url(&self) -> &url::Url {
        self.inner.remote.base()
    }

    /// Credentials for `/ws/status/` on the server: only PaperRust (device token, `Bearer prt_…`);
    /// paperless-ngx accepts only the session cookie on the socket → `None`.
    pub(crate) fn ws_authorization(&self) -> Option<zeroize::Zeroizing<String>> {
        if self.is_ngx() { None } else { self.inner.remote.bearer() }
    }

    pub fn remote(&self) -> &PaperRustRemote {
        &self.inner.remote
    }

    pub fn files(&self) -> &FileCache {
        &self.inner.files
    }

    pub fn config(&self) -> &ProfileConfig {
        &self.inner.cfg
    }

    /// Minimum interval between two `resolve` runs (default [`RESOLVE_THROTTLE`]; tests 0).
    pub fn set_resolve_throttle(&self, d: Duration) {
        if let Ok(mut t) = self.inner.resolve_throttle.lock() {
            *t = d;
        }
    }

    /// Minimum interval between two orphan sweeps of the file cache (default
    /// [`ORPHAN_SWEEP_EVERY`]; tests 0).
    pub fn set_orphan_sweep_interval(&self, d: Duration) {
        if let Ok(mut t) = self.inner.sweep_every.lock() {
            *t = d;
        }
    }

    fn resolve_throttle(&self) -> Duration {
        self.inner.resolve_throttle.lock().map(|t| *t).unwrap_or(RESOLVE_THROTTLE)
    }

    /// Remaining time until `resolve` is allowed again, if one is pending.
    fn resolve_pending_in(&self) -> Option<Duration> {
        if !self.inner.resolve_dirty.load(Ordering::SeqCst) {
            return None;
        }
        let last = self.inner.last_resolve.lock().ok().and_then(|l| *l);
        Some(match last {
            Some(t) => self.resolve_throttle().saturating_sub(t.elapsed()),
            None => Duration::ZERO,
        })
    }

    pub fn status(&self) -> Status {
        self.inner.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.inner.status.subscribe()
    }

    /// Online request failed on the network (gateway) → show offline, background keeps checking.
    pub fn mark_offline(&self) {
        self.set_status(|s| {
            s.online = false;
            s.state = "offline".into();
        });
        self.wake();
    }

    /// Server reported 401 (token revoked) → log in again.
    pub fn mark_unauthenticated(&self) {
        self.set_status(|s| {
            s.logged_in = false;
            s.state = "auth_required".into();
        });
    }

    /// Like [`Self::mark_unauthenticated`], and remembers the confirmed revocation in the replica,
    /// so the profile stays locked after a restart without network. Only [`Self::login`] unlocks.
    pub async fn lock_session(&self) {
        self.mark_unauthenticated();
        if let Err(e) = self.inner.replica.set_setting(AUTH_LOCKED, &now()).await {
            tracing::warn!("could not record the revoked session: {e}");
        }
    }

    /// The server refused (403) a request for data that is mirrored locally: check the visibility
    /// completely in the next run (started right away).
    pub async fn note_denied(&self) {
        // nothing mirrored (any more) → nothing to check
        if self.inner.replica.count_documents(false).await.unwrap_or(1) == 0 {
            return;
        }
        self.inner.force_full.store(true, Ordering::SeqCst);
        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        self.wake();
    }

    fn set_status(&self, f: impl FnOnce(&mut Status)) {
        self.inner.status.send_modify(f);
    }

    /// Abort the running long poll/wait and reconcile immediately.
    pub fn wake(&self) {
        self.inner.wake.notify_waiters();
        self.inner.wake.notify_one();
    }

    // ------------------------------------------------------------------ limits/settings

    async fn limits_of(r: &Replica) -> Result<Limits> {
        let d = Limits::default();
        let get = |v: Option<String>, def: u64| v.and_then(|s| s.parse::<u64>().ok()).unwrap_or(def);
        Ok(Limits {
            max_bytes: get(r.setting("max_bytes").await?, d.max_bytes),
            max_documents: get(r.setting("max_documents").await?, d.max_documents),
        })
    }

    pub async fn limits(&self) -> Result<Limits> {
        Self::limits_of(&self.inner.replica).await
    }

    pub async fn set_limits(&self, l: Limits) -> Result<()> {
        self.inner.replica.set_setting("max_bytes", &l.max_bytes.to_string()).await?;
        self.inner.replica.set_setting("max_documents", &l.max_documents.to_string()).await?;
        self.inner.files.set_max_bytes(cache_limit(l));
        Ok(())
    }

    // ------------------------------------------------------------------ login

    /// Fetch a device token and store it in the keychain. The password stays only in `password`
    /// (overwritten when leaving).
    pub async fn login(&self, username: &str, password: Zeroizing<String>, code: Option<&str>) -> Result<()> {
        if self.inner.ngx.is_some() {
            return self.login_ngx(username, password, code).await;
        }
        let grant = self.inner.remote.create_device(username, &password, code, &self.inner.cfg.device_name).await;
        drop(password);
        let grant = grant?;
        // stable identity of the account on this server (a user name can be given to someone else)
        let me = self.inner.remote.me_as(grant.token.as_str()).await?;
        let identity = account_identity(&me)?;
        // another account than the replica's owner → purge before anything is unlocked
        self.switch_owner(username, &identity).await?;
        // Keychain: token + device UUID (for revocation even without a replica)
        let secret = Zeroizing::new(format!("{}\n{}", grant.token.as_str(), grant.device_uuid));
        self.inner.secrets.set(&target_for(&self.inner.cfg.profile_id), &secret)?;
        self.inner.remote.set_token(Some(grant.token.clone()));
        let r = &self.inner.replica;
        r.set_remote_field("user_name", Some(username)).await?;
        r.set_remote_field("device_uuid", Some(&grant.device_uuid)).await?;
        r.set_setting(OWNER_IDENTITY, &identity).await?;
        r.clear_setting(AUTH_LOCKED).await?;
        self.set_status(|s| {
            s.logged_in = true;
            if s.state == "auth_required" {
                s.state = "idle".into();
            }
        });
        self.wake();
        Ok(())
    }

    /// Log out: revoke the device on the server (if reachable), delete the keychain entry; with
    /// `wipe` additionally remove replica and file cache (remove profile).
    pub async fn logout(&self, wipe: bool) -> Result<bool> {
        let mut revoked = false;
        if let Some(n) = &self.inner.ngx {
            // paperless-ngx: one token per user, not revocable per device (SYNC.md §7)
            n.set_token(None);
        }
        if let Some(dev) = self.inner.replica.remote().await?.and_then(|r| r.device_uuid)
            && self.inner.ngx.is_none()
            && self.inner.remote.has_token()
        {
            revoked = self.inner.remote.revoke_device(&dev).await.is_ok();
        }
        self.inner.secrets.delete(&target_for(&self.inner.cfg.profile_id))?;
        self.inner.remote.set_token(None);
        self.inner.replica.set_remote_field("device_uuid", None).await?;
        if wipe {
            self.wipe_data().await?;
        }
        self.set_status(|s| {
            s.logged_in = false;
            s.state = "auth_required".into();
        });
        Ok(revoked)
    }

    /// Login as `username` with the server-side account `identity`: if the replica belongs to
    /// another account (other name, other identity, or an older replica without a recorded identity),
    /// discard its documents, files, selection and response cache **before** local access is
    /// unlocked. Runs under the reconciliation lock (a running long poll is woken up first).
    pub(crate) async fn switch_owner(&self, username: &str, identity: &str) -> Result<()> {
        let prev = self.inner.replica.remote().await?.and_then(|r| r.user_name);
        let prev_identity = self.inner.replica.setting(OWNER_IDENTITY).await?;
        if prev.as_deref() == Some(username) && prev_identity.as_deref() == Some(identity) {
            return Ok(());
        }
        self.set_status(|s| s.logged_in = false);
        self.wake();
        let _g = self.inner.run_lock.lock().await;
        if prev.is_some() {
            tracing::info!("another account logs in on this profile; discarding the local data of the previous one");
        }
        self.inner.replica.purge_account_data().await?;
        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        if let Ok(mut l) = self.inner.last_resolve.lock() {
            *l = None;
        }
        let root = self.inner.files.root().to_path_buf();
        if root.is_dir()
            && let Err(e) = tokio::fs::remove_dir_all(&root).await
        {
            // rows are gone, so nothing is served from these files; the orphan sweep removes them
            tracing::warn!("could not remove the file cache of the previous account: {e}");
            if let Ok(mut l) = self.inner.last_sweep.lock() {
                *l = None;
            }
        }
        self.set_status(|s| s.documents = 0);
        Ok(())
    }

    async fn wipe_data(&self) -> Result<()> {
        self.inner.replica.reset_data().await?;
        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        if let Ok(mut l) = self.inner.last_resolve.lock() {
            *l = None;
        }
        let root = self.inner.files.root().to_path_buf();
        if root.is_dir() {
            tokio::fs::remove_dir_all(&root).await?;
        }
        self.set_status(|s| s.documents = 0);
        Ok(())
    }

    // ------------------------------------------------------------------ selection

    /// Resolve the selection and check it against the limits (without adopting).
    pub async fn preview_selection(&self, items: &[SelectionItem]) -> Result<Plan> {
        if self.inner.ngx.is_some() {
            return self.preview_selection_ngx(items).await;
        }
        for it in items {
            if !matches!(it.kind.as_str(), "document" | "tag" | "saved_view") {
                return Err(Error::Invalid(format!("selection type {}", it.kind)));
            }
            if !matches!(it.files.as_str(), "preferred" | "original" | "both" | "none") {
                return Err(Error::Invalid(format!("files mode {}", it.files)));
            }
        }
        let mut as_of = None;
        // Resolve individual documents together (one request per ≤ 5,000), tags/views individually
        let doc_keys: Vec<String> = items.iter().filter(|i| i.kind == "document").map(|i| i.key.clone()).collect();
        let mut by_uuid: HashMap<String, crate::remote::ResolvedDoc> = HashMap::new();
        let mut skipped = Vec::new();
        for chunk in doc_keys.chunks(5_000).map(<[String]>::to_vec).collect::<Vec<_>>() {
            let r = self.inner.remote.resolve(&chunk, &[], &[], Some("any")).await?;
            as_of = as_of.max(r.as_of_seq);
            by_uuid.extend(r.documents.into_iter().map(|d| (d.uuid.clone(), d)));
        }
        let mut resolved = Vec::new();
        for it in items.iter().cloned() {
            let docs = match it.kind.as_str() {
                "document" => by_uuid.get(&it.key).cloned().into_iter().collect(),
                kind => {
                    let one = vec![it.key.clone()];
                    let (tags, views): (&[String], &[String]) = if kind == "tag" { (&one, &[]) } else { (&[], &one) };
                    match self.inner.remote.resolve(&[], tags, views, Some("any")).await {
                        // Defensive: the server answers 501 when only unsupported views are
                        // requested, but if it reports this view in `skipped_saved_views`
                        // instead, treat it the same way.
                        Ok(r) if kind == "saved_view" && r.skipped_saved_views.iter().any(|v| v.eq_ignore_ascii_case(&it.key)) => {
                            as_of = as_of.max(r.as_of_seq);
                            let message = "Saved view cannot be resolved on the server (skipped_saved_views).".to_string();
                            tracing::warn!(view = it.key.as_str(), "selection: saved view cannot be resolved, skipped: {message}");
                            skipped.push(SkippedEntry { item: it, reason: message });
                            continue;
                        }
                        Ok(r) => {
                            as_of = as_of.max(r.as_of_seq);
                            if !r.skipped_saved_views.is_empty() {
                                tracing::warn!(skipped = ?r.skipped_saved_views, "selection: server skipped saved views");
                            }
                            r.documents
                        }
                        // The server cannot evaluate this saved view (full-text rule, unknown rule
                        // type): skip only this entry and report it, keep the rest of the selection.
                        Err(Error::Api { status: 501, message, .. }) if kind == "saved_view" => {
                            tracing::warn!(view = it.key.as_str(), "selection: saved view cannot be resolved, skipped: {message}");
                            skipped.push(SkippedEntry { item: it, reason: message });
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
            };
            resolved.push((it, docs));
        }
        let mut p = plan(resolved, self.limits().await?, as_of);
        p.skipped = skipped;
        Ok(p)
    }

    /// Adopt the selection; over the limit → [`Error::LimitExceeded`] (nothing changed).
    pub async fn apply_selection(&self, items: &[SelectionItem]) -> Result<Plan> {
        let p = self.preview_selection(items).await?;
        if !p.within_limits {
            return Err(Error::LimitExceeded(p.message.clone().unwrap_or_default()));
        }
        self.inner.replica.set_selection(items).await?;
        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        if let Ok(mut l) = self.inner.last_resolve.lock() {
            *l = None;
        }
        self.wake();
        Ok(p)
    }

    // ------------------------------------------------------------------ reconciliation

    /// Check the server; foreign `server_uuid` → reset the replica.
    async fn check_server(&self) -> Result<ServerInfo> {
        let info = self.inner.remote.server().await?;
        if info.product != "paperrust" || info.api != 2 {
            return Err(Error::Protocol(format!("not a PaperRust v2 server ({} api {})", info.product, info.api)));
        }
        let has_feed = info.has("sync") && info.server_uuid.is_some();
        self.inner.has_feed.store(has_feed, Ordering::SeqCst);
        let r = &self.inner.replica;
        let row = r.remote().await?.unwrap_or_default();
        if let Some(new) = &info.server_uuid {
            match &row.server_uuid {
                Some(old) if old != new => {
                    tracing::warn!("server identity changed; resetting the local replica");
                    self.wipe_data().await?;
                    r.set_remote_field("server_uuid", Some(new)).await?;
                }
                None => r.set_remote_field("server_uuid", Some(new)).await?,
                _ => {}
            }
        }
        Ok(info)
    }

    /// One complete reconciliation run (without long poll). Serialized via a lock.
    ///
    /// Returned as a boxed `Send` future (otherwise `tokio::spawn(run)` fails with
    /// rust-lang/rust#102211 – "Send is not general enough").
    pub fn sync_once(&self) -> BoxFuture<'_, Result<SyncReport>> {
        Box::pin(async move {
            let _g = self.inner.run_lock.lock().await;
            self.set_status(|s| {
                s.state = "syncing".into();
                s.phase = Some("server".into());
            });
            let res = self.sync_inner().await;
            self.after_run(outcome(&res)).await;
            res
        })
    }

    fn after_run(&self, outcome: Option<Outcome>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let docs = self.inner.replica.count_documents(true).await.unwrap_or(0);
            let ts = now();
            if outcome.is_none() {
                let _ = self.inner.replica.set_remote_field("last_contact", Some(ts.as_str())).await;
            }
            // 401 for a token that was sent: the revocation is confirmed → stays locked after a restart
            if outcome.as_ref().is_some_and(|o| o.unauthenticated) && self.inner.remote.has_token() {
                let _ = self.inner.replica.set_setting(AUTH_LOCKED, &ts).await;
            }
            let feed = self.inner.has_feed.load(Ordering::SeqCst);
            self.set_status(move |s| {
                s.documents = docs;
                s.phase = None;
                s.mode = if feed { "feed".into() } else { "polling".into() };
                match outcome {
                    None => {
                        s.state = "idle".into();
                        s.online = true;
                        s.last_sync = Some(ts);
                        s.last_error = None;
                    }
                    Some(o) => {
                        s.state = o.state.into();
                        s.online = o.online;
                        if o.unauthenticated {
                            s.logged_in = false;
                        }
                        s.last_error = Some(o.message);
                    }
                }
            });
        })
    }

    async fn sync_inner(&self) -> Result<SyncReport> {
        if !self.inner.remote.has_token() {
            return Err(Error::Unauthenticated);
        }
        if self.inner.ngx.is_some() {
            return self.sync_ngx().await;
        }
        let info = sendable(self.check_server()).await?;
        let r = &self.inner.replica;
        let mut rep = SyncReport::default();
        let row = sendable(r.remote()).await?.unwrap_or_default();
        let feed = self.inner.has_feed.load(Ordering::SeqCst);

        if sendable(r.remote_text("me_json")).await?.is_none() || row.cursor.is_none() {
            sendable(self.refresh_profile_data()).await;
        }
        // Replica of an older client version without a recorded account identity: the session that
        // filled it is still valid (same token), so its identity is the owner's.
        if sendable(r.setting(OWNER_IDENTITY)).await?.is_none()
            && let Ok(me) = self.inner.remote.me().await
            && let Ok(id) = account_identity(&me)
        {
            sendable(r.set_setting(OWNER_IDENTITY, &id)).await?;
        }

        let full_due = row
            .last_full_sync
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .is_none_or(|t| chrono::Utc::now().signed_duration_since(t.with_timezone(&chrono::Utc)) > FULL_SYNC_EVERY);
        let full_due = self.inner.force_full.swap(false, Ordering::SeqCst) || full_due;
        let epoch_changed = matches!((row.perm_epoch, info.perm_epoch), (Some(a), Some(b)) if a != b);

        let mut feed = feed;
        if feed {
            match sendable(self.sync_feed(row.cursor.clone(), info.min_cursor.clone(), full_due, epoch_changed, info.perm_epoch, &mut rep))
                .await
            {
                // The server announces the feed but does not serve it (change capture switched off
                // or not installed): its log is frozen, so an empty page proves nothing. Check the
                // visibility completely instead (query mode) until the feed is back.
                Err(e) if feed_unavailable(&e) => {
                    tracing::warn!("change feed not available on the server; using full reconciliation: {e}");
                    self.inner.has_feed.store(false, Ordering::SeqCst);
                    feed = false;
                }
                other => other?,
            }
        }
        if !feed {
            // Query mode: metadata completely via ids + batch
            sendable(self.full_reconcile(&mut rep)).await?;
            self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        }

        if self.take_resolve_due() {
            sendable(self.resolve_and_fetch(&mut rep)).await?;
        } else {
            sendable(self.fetch_stale_details(&mut rep)).await?;
        }
        sendable(self.housekeeping()).await?;
        Ok(rep)
    }

    /// Feed mode of one run: initial metadata or the feed from the stored cursor, plus the full
    /// reconciliation when it is due.
    async fn sync_feed(
        &self,
        cursor: Option<String>,
        floor: Option<String>,
        full_due: bool,
        epoch_changed: bool,
        server_epoch: Option<i64>,
        rep: &mut SyncReport,
    ) -> Result<()> {
        let r = &self.inner.replica;
        let had_cursor = cursor.is_some();
        match cursor {
            None => {
                self.initial_metadata(floor.as_deref(), rep).await?;
            }
            Some(c) => match self.follow_feed(Some(c), 0, rep).await {
                Err(Error::CursorExpired) => {
                    r.set_remote_field("cursor", None).await?;
                    // `true` = the bootstrap already ran the full reconciliation
                    if !self.initial_metadata(floor.as_deref(), rep).await? {
                        self.full_reconcile(rep).await?;
                    }
                }
                other => other?,
            },
        }
        if epoch_changed {
            // permissions changed: stored v1 answers may show more than is allowed now
            r.cache_clear().await?;
        }
        if (full_due && had_cursor) || epoch_changed {
            self.full_reconcile(rep).await?;
        }
        r.set_perm_epoch(server_epoch).await?;
        Ok(())
    }

    async fn refresh_profile_data(&self) {
        let r = &self.inner.replica;
        if let Ok(me) = self.inner.remote.me().await {
            let _ = r.set_remote_field("me_json", Some(&me.to_string())).await;
        }
        if let Ok(ui) = self.inner.remote.ui_settings().await {
            let _ = r.set_remote_field("ui_settings", Some(&ui.to_string())).await;
        }
    }

    fn take_resolve_due(&self) -> bool {
        if !self.inner.resolve_dirty.load(Ordering::SeqCst) {
            return false;
        }
        let mut last = match self.inner.last_resolve.lock() {
            Ok(l) => l,
            Err(_) => return true,
        };
        let throttle = self.resolve_throttle();
        if last.is_some_and(|t| t.elapsed() < throttle) {
            return false;
        }
        *last = Some(Instant::now());
        self.inner.resolve_dirty.store(false, Ordering::SeqCst);
        true
    }

    /// Initial sync of the metadata: feed without cursor, metadata kinds only.
    ///
    /// `floor` = the server's `min_cursor`. The log holds one entry per object, so entries older
    /// than the last removed tombstone lie below `min_cursor`. A bootstrap that needs more than one
    /// page there gets a continuation cursor below `min_cursor`, which the server refuses (`410`) –
    /// every time. In that case the feed is read again from `floor` (always accepted) and
    /// everything below it comes from the full reconciliation, which runs **before** the cursor is
    /// stored: an interrupted run starts over instead of keeping a cursor with missing objects.
    /// Returns `true` if the full reconciliation ran here.
    async fn initial_metadata(&self, floor: Option<&str>, rep: &mut SyncReport) -> Result<bool> {
        rep.full = true;
        self.set_status(|s| s.phase = Some("metadata".into()));
        let mut cursor: Option<String> = None;
        let mut restarted = false;
        loop {
            let page = match self.inner.remote.changes(cursor.as_deref(), FEED_LIMIT, Some(&META_KINDS), 0).await {
                Err(Error::CursorExpired) => match bootstrap_restart(cursor.is_some(), restarted, floor) {
                    Some(from) => {
                        tracing::info!(
                            "bootstrap cursor below the server's min_cursor; reading the feed from min_cursor and reconciling in full"
                        );
                        cursor = Some(from);
                        restarted = true;
                        continue;
                    }
                    None => return Err(Error::CursorExpired),
                },
                other => other?,
            };
            let more = page.has_more;
            cursor = Some(page.next_cursor.clone());
            self.apply_page(page, rep).await?;
            if !more {
                break;
            }
        }
        if restarted {
            self.full_reconcile(rep).await?;
        }
        let r = &self.inner.replica;
        r.set_remote_field("cursor", cursor.as_deref()).await?;
        r.set_remote_field("last_full_sync", Some(&now())).await?;
        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
        Ok(restarted)
    }

    /// Read the feed from `cursor` until `has_more = false` (first request with `wait`).
    async fn follow_feed(&self, mut cursor: Option<String>, wait: u64, rep: &mut SyncReport) -> Result<()> {
        let mut first = true;
        loop {
            let page = self.inner.remote.changes(cursor.as_deref(), FEED_LIMIT, None, if first { wait } else { 0 }).await?;
            first = false;
            let more = page.has_more;
            let next = page.next_cursor.clone();
            if let Some(e) = page.perm_epoch {
                let old = self.inner.replica.remote().await?.and_then(|r| r.perm_epoch);
                if old.is_some_and(|o| o != e) {
                    self.inner.replica.cache_clear().await?;
                    self.full_reconcile(rep).await?;
                    self.inner.replica.set_perm_epoch(Some(e)).await?;
                }
            }
            self.apply_page(page, rep).await?;
            self.inner.replica.set_remote_field("cursor", Some(&next)).await?;
            cursor = Some(next);
            if !more {
                return Ok(());
            }
        }
    }

    /// Apply a feed page.
    async fn apply_page(&self, page: ChangePage, rep: &mut SyncReport) -> Result<()> {
        let r = &self.inner.replica;
        let selection = r.selection().await?;
        let dynamic = selection.iter().any(|s| s.kind != "document");
        let selected_docs: HashSet<String> = selection.iter().filter(|s| s.kind == "document").map(|s| s.key.clone()).collect();
        let mut by_kind: HashMap<String, Vec<Value>> = HashMap::new();
        for ch in page.changes {
            rep.feed_changes += 1;
            match (ch.kind.as_str(), ch.op.as_str()) {
                ("document", "delete") => {
                    if self.inner.files.purge_document(r, &ch.uuid).await? {
                        rep.documents_removed += 1;
                    } else {
                        rep.documents_pending_delete += 1;
                    }
                }
                ("document", _) => {
                    let local = r.document_state(&ch.uuid).await?;
                    match (local, ch.object) {
                        (Some((rev, sel, _)), Some(obj)) if Some(rev) != ch.rev => {
                            r.upsert_documents(&[obj], false, sel).await?;
                        }
                        (None, _) if dynamic || selected_docs.contains(&ch.uuid) => {
                            self.inner.resolve_dirty.store(true, Ordering::SeqCst);
                        }
                        _ => {}
                    }
                    if dynamic {
                        // A tag change can bring a document into or out of the selection
                        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
                    }
                }
                (kind, "delete") => {
                    if r.delete_object(kind, &ch.uuid).await? {
                        rep.objects_deleted += 1;
                    }
                    if dynamic && matches!(kind, "tag" | "saved_view") {
                        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
                    }
                }
                (kind, _) => {
                    if let Some(obj) = ch.object {
                        by_kind.entry(kind.to_string()).or_default().push(obj);
                    }
                    if dynamic && matches!(kind, "tag" | "saved_view") {
                        self.inner.resolve_dirty.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        for (kind, objs) in by_kind {
            rep.objects_upserted += objs.len() as u64;
            r.upsert_objects(&kind, &objs).await?;
        }
        Ok(())
    }

    /// Full sync via `/sync/ids` (deletions/revocation, missing/differing metadata).
    async fn full_reconcile(&self, rep: &mut SyncReport) -> Result<()> {
        rep.full = true;
        self.set_status(|s| s.phase = Some("reconcile".into()));
        let r = &self.inner.replica;
        for kind in META_KINDS {
            let ids = match self.inner.remote.ids(kind).await {
                Ok(i) => i,
                // Kind not readable for this user (e.g. users without auth.view_user): nothing of
                // it stays local, neither objects (below) nor stored v1 answers
                Err(Error::Api { status: 403 | 404, .. }) => {
                    if let Some(p) = v1_prefix(kind) {
                        r.cache_delete_prefix(&p).await?;
                    }
                    crate::remote::Ids { items: vec![], as_of_seq: None }
                }
                Err(e) => return Err(e),
            };
            let remote: HashMap<String, i64> = ids.items.into_iter().collect();
            let local: HashMap<String, i64> = r.object_revs(kind).await?.into_iter().collect();
            // first collect, then delete (no iterator with a closure across `await`, rust#102211)
            let gone: Vec<String> = local.keys().filter(|k| !remote.contains_key(*k)).cloned().collect();
            for k in gone {
                r.delete_object(kind, &k).await?;
                rep.objects_deleted += 1;
            }
            let fetch: Vec<String> = remote.iter().filter(|(k, rev)| local.get(*k) != Some(rev)).map(|(k, _)| k.clone()).collect();
            for chunk in owned_chunks(&fetch) {
                let b = self.inner.remote.batch(kind, &chunk, &[]).await?;
                rep.objects_upserted += b.items.len() as u64;
                r.upsert_objects(kind, &b.items).await?;
            }
        }
        let ids = match self.inner.remote.ids("document").await {
            Ok(i) => i,
            // The server confirms that this account may not read documents (any more): nothing is
            // visible, so every local document goes. Network errors still abort the run above.
            Err(Error::Api { status: 403, .. }) => {
                tracing::warn!("the server denies reading documents; removing the local documents");
                crate::remote::Ids { items: vec![], as_of_seq: None }
            }
            Err(e) => return Err(e),
        };
        let remote: HashMap<String, i64> = ids.items.into_iter().collect();
        for (key, rev, _sel, _) in r.document_states().await? {
            match remote.get(&key) {
                None => {
                    if self.inner.files.purge_document(r, &key).await? {
                        rep.documents_removed += 1;
                    } else {
                        rep.documents_pending_delete += 1;
                    }
                }
                Some(rv) if *rv != rev => self.inner.resolve_dirty.store(true, Ordering::SeqCst),
                _ => {}
            }
        }
        r.set_remote_field("last_full_sync", Some(&now())).await?;
        Ok(())
    }

    /// Resolve selection, fetch contents, remove deselected, load files.
    async fn resolve_and_fetch(&self, rep: &mut SyncReport) -> Result<()> {
        rep.resolved = true;
        self.set_status(|s| s.phase = Some("resolve".into()));
        let r = &self.inner.replica;
        let items = r.selection().await?;
        let p = match self.preview_selection(&items).await {
            // resolve refused: if the document list is refused as well, the account lost the right
            // to read documents → remove them instead of failing at the same place every run
            Err(Error::Api { status: 403, .. })
                if matches!(self.inner.remote.ids("document").await, Err(Error::Api { status: 403, .. })) =>
            {
                tracing::warn!("the server denies reading documents; removing the local documents");
                return self.purge_all_documents(rep).await;
            }
            other => other?,
        };
        if !p.within_limits {
            return Err(Error::LimitExceeded(p.message.unwrap_or_default()));
        }
        rep.skipped_entries = p.skipped.iter().map(SkippedEntry::describe).collect();
        // deselected
        let at = now();
        let states = r.document_states().await?;
        let gone: Vec<String> = states.iter().filter(|(k, _, sel, _)| *sel && !p.docs.contains_key(k)).map(|(k, ..)| k.clone()).collect();
        for key in gone {
            r.mark_unselected(&key, &at).await?;
            self.inner.files.remove_doc(r, &key).await?;
        }
        // Fetch contents: new, different rev, without details or selected again
        let local: HashMap<String, (i64, bool, bool)> = states.into_iter().map(|(k, rev, sel, det)| (k, (rev, sel, det))).collect();
        let need: Vec<String> = p
            .docs
            .iter()
            .filter(|(k, d)| match local.get(k.as_str()) {
                Some((rev, sel, det)) => *rev != d.rev || !*sel || !*det,
                None => true,
            })
            .map(|(k, _)| k.clone())
            .collect();
        self.fetch_details(&need, rep).await?;
        // Dateien
        self.fetch_files(&p, rep).await?;
        Ok(())
    }

    /// Remove every local document with its files (confirmed loss of the right to read documents).
    pub(crate) async fn purge_all_documents(&self, rep: &mut SyncReport) -> Result<()> {
        let r = &self.inner.replica;
        for (key, ..) in r.document_states().await? {
            if self.inner.files.purge_document(r, &key).await? {
                rep.documents_removed += 1;
            } else {
                rep.documents_pending_delete += 1;
            }
        }
        Ok(())
    }

    /// Fetch documents with `content`/`notes` (in blocks of 500).
    async fn fetch_details(&self, keys: &[String], rep: &mut SyncReport) -> Result<()> {
        let total = keys.len() as u64;
        self.set_status(|s| {
            s.phase = Some("documents".into());
            s.done = 0;
            s.total = total;
        });
        let r = &self.inner.replica;
        let mut done = 0;
        for chunk in owned_chunks(keys) {
            let b = self.inner.remote.batch("document", &chunk, &["content", "notes"]).await?;
            r.upsert_documents(&b.items, true, true).await?;
            rep.documents_fetched += b.items.len() as u64;
            for m in b.missing {
                if !self.inner.files.purge_document(r, &m).await? {
                    rep.documents_pending_delete += 1;
                }
            }
            done += chunk.len() as u64;
            self.set_status(|s| s.done = done);
        }
        Ok(())
    }

    /// Selected documents whose content is outdated (feed update without details).
    async fn fetch_stale_details(&self, rep: &mut SyncReport) -> Result<()> {
        let stale: Vec<String> =
            self.inner.replica.document_states().await?.into_iter().filter(|(_, _, sel, det)| *sel && !*det).map(|(k, ..)| k).collect();
        if stale.is_empty() {
            return Ok(());
        }
        self.fetch_details(&stale, rep).await?;
        // Files possibly changed (new checksum) → reload for these documents
        let items = self.inner.replica.selection().await?;
        if items.iter().all(|i| i.files == "none") {
            return Ok(());
        }
        let mut jobs = Vec::new();
        for k in stale {
            if let Some(doc) = self.inner.replica.document_json(&k).await? {
                let has_archive = !doc["files"]["archive"].is_null();
                // per document, never the union over the whole selection: a metadata-only entry
                // must not pull in files because another entry wants them
                let cached: Vec<String> =
                    self.inner.replica.files_of(&k).await?.into_iter().map(|f| f.variant).filter(|v| v != "thumb").collect();
                for v in stale_variants(&items, &doc, has_archive, &cached) {
                    jobs.push((doc.clone(), v));
                }
                jobs.push((doc, "thumb".to_string()));
            }
        }
        self.run_file_jobs(jobs, rep).await
    }

    async fn fetch_files(&self, p: &Plan, rep: &mut SyncReport) -> Result<()> {
        let mut jobs = Vec::new();
        let planned: Vec<(String, Wants)> = p.docs.iter().map(|(k, d)| (k.clone(), d.wants)).collect();
        for (key, wants) in planned {
            let key = key.as_str();
            let Some(doc) = self.inner.replica.document_json(key).await? else { continue };
            let has_archive = !doc["files"]["archive"].is_null();
            let variants = wants.variants(has_archive);
            // delete variants no longer wanted
            for f in self.inner.replica.files_of(key).await? {
                if f.variant != "thumb" && !variants.contains(&f.variant.as_str()) {
                    self.inner.files.drop_file(&self.inner.replica, &f).await?;
                }
            }
            for v in variants {
                jobs.push((doc.clone(), v.to_string()));
            }
            jobs.push((doc, "thumb".to_string()));
        }
        self.run_file_jobs(jobs, rep).await
    }

    async fn run_file_jobs(&self, jobs: Vec<(Value, String)>, rep: &mut SyncReport) -> Result<()> {
        let total = jobs.len() as u64;
        self.set_status(|s| {
            s.phase = Some("files".into());
            s.done = 0;
            s.total = total;
        });
        // one Arc per future (no borrowed data in closure futures, rust#102211)
        let inner = self.inner.clone();
        let mut stream = futures::stream::iter(jobs.into_iter().map(move |(doc, v): (Value, String)| {
            let inner = inner.clone();
            let fut: BoxFuture<'static, (Option<String>, String, Result<crate::files::Fetched>)> = Box::pin(async move {
                let res = inner.files.fetch(&inner.replica, inner.source(), &doc, &v, true).await;
                (s(&doc, "uuid"), v, res)
            });
            fut
        }))
        .buffer_unordered(FILE_PARALLEL);
        let mut done = 0u64;
        let mut fatal = None;
        while let Some((key, v, res)) = stream.next().await {
            done += 1;
            match res {
                Ok(crate::files::Fetched::Unchanged | crate::files::Fetched::Removed) => {}
                Ok(_) => rep.files_downloaded += 1,
                // Network gone → abort the run (resume next time)
                Err(e @ (Error::Offline(_) | Error::Unauthenticated | Error::PinMismatch)) => {
                    fatal.get_or_insert(e);
                }
                Err(Error::Api { status: 404, .. }) => {
                    // e.g. thumbnail missing on the server – not an error of the reconciliation
                }
                Err(e) => {
                    rep.file_errors += 1;
                    tracing::warn!(doc = key.as_deref().unwrap_or(""), variant = v.as_str(), "file download failed: {e}");
                }
            }
            if done.is_multiple_of(16) || done == total {
                self.set_status(|s| s.done = done);
            }
        }
        match fatal {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Retention of deselected documents (files first, then rows), retry of pending file
    /// deletions, orphan sweep of the cache folder (throttled, [`ORPHAN_SWEEP_EVERY`]).
    async fn housekeeping(&self) -> Result<()> {
        let r = &self.inner.replica;
        let before = (chrono::Utc::now() - UNSELECTED_RETENTION).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        for k in r.unselected_before(&before).await? {
            self.inner.files.purge_document(r, &k).await?;
        }
        let left = self.inner.files.retry_pending(r).await?;
        if left > 0 {
            tracing::warn!(files = left, "cache files still waiting for deletion");
        }
        if self.take_sweep_due() {
            let n = self.inner.files.sweep_orphans(r).await?;
            if n > 0 {
                tracing::info!(files = n, "removed orphan cache files");
            }
        }
        Ok(())
    }

    fn take_sweep_due(&self) -> bool {
        let every = self.inner.sweep_every.lock().map(|t| *t).unwrap_or(ORPHAN_SWEEP_EVERY);
        let Ok(mut last) = self.inner.last_sweep.lock() else { return true };
        if last.is_some_and(|t| t.elapsed() < every) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    // ------------------------------------------------------------------ continuous operation

    /// Loop until `shutdown` becomes true: reconciliation, then long poll (or query mode), on
    /// network errors retry with backoff (2 s … 2 min), on 401 wait for [`Self::login`].
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut backoff = Duration::from_secs(2);
        loop {
            if *shutdown.borrow() {
                return;
            }
            let res = self.sync_once().await;
            let pause = match &res {
                Ok(_) => {
                    backoff = Duration::from_secs(2);
                    if self.inner.has_feed.load(Ordering::SeqCst) {
                        // Long poll until something happens
                        match self.long_poll().await {
                            Ok(()) => Duration::ZERO,
                            Err(_) => backoff,
                        }
                    } else {
                        POLL_INTERVAL
                    }
                }
                Err(Error::Unauthenticated) | Err(Error::PinMismatch) => Duration::from_secs(3600),
                Err(_) => {
                    let b = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(120));
                    b
                }
            };
            if pause.is_zero() {
                continue;
            }
            let inner = self.inner.clone();
            let notified = inner.wake.notified();
            tokio::pin!(notified);
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = &mut notified => {}
                _ = shutdown.changed() => {}
            }
        }
    }

    /// One long-poll pass (applying the changes).
    fn long_poll(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.long_poll_inner())
    }

    async fn long_poll_inner(&self) -> Result<()> {
        let _g = self.inner.run_lock.lock().await;
        let cursor = self.inner.replica.remote().await?.and_then(|r| r.cursor);
        let Some(cursor) = cursor else { return Ok(()) };
        let mut rep = SyncReport::default();
        // pending (throttled) resolve → do not wait longer than necessary
        let wait = match self.resolve_pending_in() {
            Some(d) => d.as_secs().clamp(1, LONG_POLL_SECS),
            None => LONG_POLL_SECS,
        };
        // wake() aborts the wait (aborting in the middle of a page is harmless: the cursor
        // is only set after applying, applying is idempotent)
        let inner = self.inner.clone();
        let notified = inner.wake.notified();
        tokio::pin!(notified);
        let res = tokio::select! {
            r = self.follow_feed(Some(cursor), wait, &mut rep) => r,
            _ = &mut notified => Ok(()),
        };
        // feed switched off on the server: the next run falls back to the full reconciliation
        if res.as_ref().is_err_and(feed_unavailable) {
            self.inner.has_feed.store(false, Ordering::SeqCst);
            return Ok(());
        }
        if let Err(e) = &res {
            self.after_run(Some(Outcome::of(e))).await;
        }
        res
    }
}

/// Setting: the server confirmed that the session is revoked (value = time).
const AUTH_LOCKED: &str = "auth_locked";
/// Setting: stable server-side identity (user UUID) of the account the replica belongs to.
pub(crate) const OWNER_IDENTITY: &str = "owner_identity";

/// Stable identity of the logged-in account from `/me` (`uuid`).
pub(crate) fn account_identity(me: &Value) -> Result<String> {
    me["uuid"]
        .as_str()
        .filter(|u| !u.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| Error::Protocol("account identity missing".into()))
}

/// Where the bootstrap continues after the server answered `410` to one of its requests.
///
/// Only a **continuation** cursor of the bootstrap is replaced, once, by the server's
/// `min_cursor` (`floor`); the caller then runs the full reconciliation. The first request carries
/// no cursor and cannot expire; a second `410` (retention ran in between) or a server that
/// announces no `min_cursor` ends the run with the error, the next run starts over.
fn bootstrap_restart(continuation: bool, restarted: bool, floor: Option<&str>) -> Option<String> {
    if continuation && !restarted { floor.map(str::to_string) } else { None }
}

/// The server has no usable change feed: `501` (no feed attached) or `503 not_installed` (change
/// capture not installed or switched off).
fn feed_unavailable(e: &Error) -> bool {
    match e {
        Error::Api { status: 501, .. } => true,
        Error::Api { status: 503, code, .. } => code == "not_installed",
        _ => false,
    }
}

/// v1 path prefix of a metadata kind in the response cache (`/api/tags/`).
pub(crate) fn v1_prefix(kind: &str) -> Option<String> {
    pl_domain::Kind::parse(kind).map(|k| format!("/api/{}/", k.plural()))
}

/// File variants to reload for one changed document: from the selection entries that are known to
/// apply to it (the document itself, its tags). Saved views cannot be evaluated locally – with one in
/// the selection the variants already cached for this document are kept (the next `resolve` decides
/// anew), so nothing is added that the document's own entries did not ask for.
fn stale_variants(items: &[SelectionItem], doc: &Value, has_archive: bool, cached: &[String]) -> Vec<String> {
    let key = doc["uuid"].as_str().unwrap_or("");
    let tags: Vec<&str> = doc["tags"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let wants = items
        .iter()
        .filter(|i| match i.kind.as_str() {
            "document" => i.key == key,
            "tag" => tags.contains(&i.key.as_str()),
            _ => false,
        })
        .fold(Wants::default(), |w, i| w.union(Wants::from_mode(&i.files)));
    let mut out: Vec<String> = wants.variants(has_archive).into_iter().map(str::to_string).collect();
    if items.iter().any(|i| i.kind == "saved_view") {
        for v in cached {
            if (v != "archive" || has_archive) && !out.contains(v) {
                out.push(v.clone());
            }
        }
    }
    out
}

/// Keychain value `token + newline + device_uuid` → (token, device UUID).
fn split_secret(s: Option<Zeroizing<String>>) -> (Option<Zeroizing<String>>, Option<String>) {
    let Some(s) = s else { return (None, None) };
    match s.split_once('\n') {
        Some((t, d)) => (Some(Zeroizing::new(t.trim().to_string())), Some(d.trim().to_string()).filter(|d| !d.is_empty())),
        None => (Some(Zeroizing::new(s.trim().to_string())), None),
    }
}

/// Blocks as separate vectors (no borrowed slices across `await`, rust#102211).
fn owned_chunks(v: &[String]) -> Vec<Vec<String>> {
    v.chunks(BATCH).map(<[String]>::to_vec).collect()
}

fn sendable<'a, T>(f: impl std::future::Future<Output = T> + Send + 'a) -> BoxFuture<'a, T> {
    Box::pin(f)
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Result of a run for the status (own values, no references across `await`).
struct Outcome {
    state: &'static str,
    online: bool,
    unauthenticated: bool,
    message: String,
}

impl Outcome {
    fn of(e: &Error) -> Outcome {
        Outcome {
            state: match e {
                Error::Offline(_) => "offline",
                Error::Unauthenticated => "auth_required",
                Error::LimitExceeded(_) => "limit_exceeded",
                Error::PinMismatch => "pin_mismatch",
                _ => "error",
            },
            online: !matches!(e, Error::Offline(_) | Error::PinMismatch | Error::Tls(_)),
            unauthenticated: matches!(e, Error::Unauthenticated),
            message: e.to_string(),
        }
    }
}

fn outcome(res: &Result<SyncReport>) -> Option<Outcome> {
    res.as_ref().err().map(Outcome::of)
}

/// Cache limit = selection limit + room for thumbnails/opened files.
pub fn cache_limit(l: Limits) -> u64 {
    l.max_bytes.saturating_add(256 * 1024 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(kind: &str, key: &str, files: &str) -> SelectionItem {
        SelectionItem { kind: kind.into(), key: key.into(), files: files.into() }
    }

    /// PR-338: the incremental reload takes the file wishes of the entries that apply to the
    /// document, not the union over the whole selection.
    #[test]
    fn stale_variants_are_per_document() {
        let items = [item("tag", "t-meta", "none"), item("tag", "t-files", "both"), item("document", "d3", "original")];
        let meta_only = json!({"uuid": "d1", "tags": ["t-meta"]});
        let with_files = json!({"uuid": "d2", "tags": ["t-meta", "t-files"]});
        let direct = json!({"uuid": "d3", "tags": []});
        assert!(stale_variants(&items, &meta_only, true, &[]).is_empty(), "metadata-only entry loads no files");
        assert_eq!(stale_variants(&items, &with_files, true, &[]), vec!["original", "archive"]);
        assert_eq!(stale_variants(&items, &with_files, false, &[]), vec!["original"]);
        assert_eq!(stale_variants(&items, &direct, true, &[]), vec!["original"]);
        // saved views cannot be evaluated locally: keep what is cached, add nothing else
        let with_view = [item("tag", "t-meta", "none"), item("saved_view", "v1", "both")];
        assert!(stale_variants(&with_view, &meta_only, true, &[]).is_empty());
        assert_eq!(stale_variants(&with_view, &meta_only, true, &["archive".to_string()]), vec!["archive"]);
        assert!(stale_variants(&with_view, &meta_only, false, &["archive".to_string()]).is_empty(), "archive gone on the server");
    }

    /// Lean finding SC-1: a bootstrap page cursor below `min_cursor` is answered with `410`; the
    /// bootstrap then continues once from `min_cursor` instead of failing on every run.
    #[test]
    fn bootstrap_restarts_once_from_min_cursor() {
        assert_eq!(bootstrap_restart(true, false, Some("c2.abc.40")), Some("c2.abc.40".to_string()));
        assert_eq!(bootstrap_restart(true, true, Some("c2.abc.40")), None, "a second 410 ends the run");
        assert_eq!(bootstrap_restart(false, false, Some("c2.abc.40")), None, "a request without cursor cannot expire");
        assert_eq!(bootstrap_restart(true, false, None), None, "server without min_cursor");
    }

    #[test]
    fn feed_unavailable_codes() {
        let api = |status, code: &str| Error::Api { status, code: code.into(), message: String::new() };
        assert!(feed_unavailable(&api(501, "not_implemented")));
        assert!(feed_unavailable(&api(503, "not_installed")));
        assert!(!feed_unavailable(&api(503, "offline")));
        assert!(!feed_unavailable(&api(403, "permission_denied")));
        assert!(!feed_unavailable(&Error::Offline("x".into())));
        assert_eq!(v1_prefix("document_type").as_deref(), Some("/api/document_types/"));
        assert!(account_identity(&json!({"uuid": ""})).is_err());
    }
}
