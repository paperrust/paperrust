//! The guard: watches `MEDIA_ROOT/documents/` and evaluates every change against the catalogue
//! (database). PaperRust itself changes files only in such a way that file and database afterwards
//! match (new version, renaming via storage path, deleting from the trash). What
//! does **not** match the database after a waiting time ([`GuardConfig::grace_secs`]) is a finding.
//!
//! Sources of changes:
//! 1. file system events (`notify`: inotify, ReadDirectoryChangesW, kqueue), where available;
//! 2. regular review (size + modification time, without content) against the last state;
//! 3. rotating sampling: fully hash a few documents per round.
//!
//! If the findings reach the threshold within the time window, [`Reporter::trigger`] reports the attack
//! (read-only mode, alarm). Afterwards further findings are assigned to the open event.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use sha2::Digest;
use tokio::sync::{mpsc, watch};

use crate::config::GuardConfig;
use crate::detect::{self, Area, ContentVerdict, NameVerdict};

/// Reason for a finding (stored as `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// File belongs to a document, content does not match the stored checksum.
    Modified,
    /// Content looks encrypted (header missing, high entropy).
    Encrypted,
    /// Name of a ransom note.
    RansomNote,
    /// Extension of known ransomware programs (`.locked`, `.encrypted`, …).
    SuspiciousExtension,
    /// File of a document is missing.
    Deleted,
    /// Extension that PaperRust never creates in this folder.
    UnknownExtension,
    /// Header does not match the extension (without high entropy).
    BadMagic,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Modified => "modified",
            Reason::Encrypted => "encrypted",
            Reason::RansomNote => "ransom_note",
            Reason::SuspiciousExtension => "suspicious_extension",
            Reason::Deleted => "deleted",
            Reason::UnknownExtension => "unknown_extension",
            Reason::BadMagic => "bad_magic",
        }
    }
}

/// A finding (one file).
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    /// path relative to `MEDIA_ROOT` with `/`.
    pub path: String,
    pub reason: Reason,
    pub detail: String,
}

/// What the database expects for a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Expected {
    pub doc_id: i64,
    /// SHA-256 (hex) for originals/archives, `None` for thumbnails.
    pub checksum: Option<String>,
}

/// A document for the sampling.
#[derive(Debug, Clone)]
pub struct SampleDoc {
    pub id: i64,
    /// (path relative to `MEDIA_ROOT`, checksum)
    pub files: Vec<(String, String)>,
}

/// Catalogue = view of the database (tests: in memory).
pub trait Catalog: Send + Sync + 'static {
    /// Expectation for a file (`rel_in_area` relative to the area).
    fn lookup<'a>(&'a self, area: Area, rel_in_area: &'a str) -> BoxFuture<'a, Result<Option<Expected>, String>>;
    /// Documents with `id > after` (ascending, at most `n`).
    fn sample(&self, after: i64, n: i64) -> BoxFuture<'_, Result<Vec<SampleDoc>, String>>;
}

/// Receiver of the findings (server: database + alarm; tests: in memory).
pub trait Reporter: Send + Sync + 'static {
    fn finding<'a>(&'a self, f: &'a Finding) -> BoxFuture<'a, Result<(), String>>;
    /// Threshold reached: create event, read-only mode, alarm. `files` = number of findings in the window.
    fn trigger(&self, files: usize, window_minutes: i64) -> BoxFuture<'_, Result<(), String>>;
    /// Has an attack already been reported (read-only mode active)?
    fn is_triggered(&self) -> bool;
}

/// State of the last review: hash(path) → hash(size, modification time). ~20 bytes per file.
#[derive(Default)]
pub struct Snapshot {
    map: HashMap<u64, u64>,
}

fn h64(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Result of a review.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub files: usize,
    /// new or changed files (relative to `MEDIA_ROOT`)
    pub changed: Vec<String>,
    /// number of vanished files (names are not stored, see contract). After an incomplete
    /// review this also counts files in the folders that could not be read.
    pub removed: usize,
    /// folders and entries that could not be read (`path: error`). Not empty = the review is
    /// incomplete: the previous state was kept for everything that was not seen.
    pub unreadable: Vec<String>,
}

/// Path relative to `root` with `/`.
pub fn rel_path(root: &Path, p: &Path) -> Option<String> {
    let r = p.strip_prefix(root).ok()?;
    let mut s = String::new();
    for c in r.components() {
        if !s.is_empty() {
            s.push('/');
        }
        s.push_str(&c.as_os_str().to_string_lossy());
    }
    (!s.is_empty()).then_some(s)
}

/// Collects the files below `dir`. What cannot be read is named in `unreadable` instead of
/// being skipped silently; only entries that vanish during the walk (a delete racing with
/// it) are left out without a note. `top`: the start folder itself must exist.
fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64, i128)>, unreadable: &mut Vec<String>, top: bool) {
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if !top && gone(&e) => return,
        Err(e) => {
            unreadable.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    for e in rd {
        let e = match e {
            Ok(e) => e,
            Err(err) => {
                unreadable.push(format!("{}: {err}", dir.display()));
                continue;
            }
        };
        let p = e.path();
        let ft = match e.file_type() {
            Ok(ft) => ft,
            Err(err) if gone(&err) => continue,
            Err(err) => {
                unreadable.push(format!("{}: {err}", p.display()));
                continue;
            }
        };
        if ft.is_dir() {
            walk(&p, root, out, unreadable, false);
        } else if ft.is_file() {
            let m = match e.metadata() {
                Ok(m) => m,
                Err(err) if gone(&err) => continue,
                Err(err) => {
                    unreadable.push(format!("{}: {err}", p.display()));
                    continue;
                }
            };
            let mt =
                m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i128).unwrap_or(0);
            if let Some(rel) = rel_path(root, &p) {
                out.push((rel, m.len(), mt));
            }
        }
    }
}

impl Snapshot {
    /// Review `MEDIA_ROOT/documents` and compare with the last state. The first time
    /// (`baseline`) there are no changes.
    ///
    /// If parts of the folder cannot be read ([`ScanResult::unreadable`]) the review is
    /// incomplete: what was seen is updated, but nothing is forgotten, so the last complete
    /// state stays the reference for everything that was not seen.
    pub fn scan(&mut self, media_root: &Path, baseline: bool) -> ScanResult {
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        let docs = media_root.join("documents");
        // no documents folder and nothing known yet (fresh installation): nothing to review
        let nothing_yet =
            self.map.is_empty() && matches!(std::fs::symlink_metadata(&docs), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        if !nothing_yet {
            walk(&docs, media_root, &mut files, &mut unreadable, true);
        }
        let mut next = HashMap::with_capacity(files.len());
        let mut res = ScanResult { files: files.len(), ..Default::default() };
        let mut matched = 0usize;
        for (rel, size, mt) in files {
            let k = h64(&rel);
            let fp = h64((size, mt));
            match self.map.get(&k) {
                Some(old) => {
                    matched += 1;
                    if *old != fp && !baseline {
                        res.changed.push(rel);
                    }
                }
                None if !baseline => res.changed.push(rel),
                None => {}
            }
            next.insert(k, fp);
        }
        res.removed = self.map.len().saturating_sub(matched);
        if unreadable.is_empty() {
            self.map = next;
        } else {
            self.map.extend(next);
        }
        res.unreadable = unreadable;
        res
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// SHA-256 (hex) of a file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn verdict_finding(path: &str, v: &ContentVerdict) -> Option<Finding> {
    match v {
        ContentVerdict::Ok => None,
        ContentVerdict::Encrypted { entropy } => Some(Finding {
            path: path.into(),
            reason: Reason::Encrypted,
            detail: format!("content looks encrypted (entropy {entropy:.2} bit/byte)"),
        }),
        ContentVerdict::BadMagic { expected, entropy } => Some(Finding {
            path: path.into(),
            reason: Reason::BadMagic,
            detail: format!("header is not {expected} (entropy {entropy:.2} bit/byte)"),
        }),
    }
}

/// Evaluate a file (without waiting time). At most one finding per file.
///
/// A file the database expects that cannot be read is a finding (`modified`, "could not be
/// read"): ransomware may hold or lock files, and "no finding" would hide that. If it vanished
/// between the existence check and reading (`NotFound`), `Err` is returned so the caller keeps
/// the path pending and evaluates it again (then as `deleted` if it stays gone).
pub async fn evaluate(media_root: &Path, cfg: &GuardConfig, catalog: &dyn Catalog, rel: &str) -> Result<Option<Finding>, String> {
    if detect::is_system_file(rel) {
        return Ok(None);
    }
    let (area, inner) = detect::area(rel);
    if area == Area::Other {
        return Ok(None);
    }
    let abs = media_root.join(rel);
    let meta = std::fs::symlink_metadata(&abs).ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        return Ok(None);
    }
    let exists = meta.as_ref().is_some_and(|m| m.is_file());
    let name_finding = if exists {
        match detect::check_name(area, inner, &cfg.extra_extensions) {
            NameVerdict::Ok => None,
            NameVerdict::RansomNote => {
                Some(Finding { path: rel.into(), reason: Reason::RansomNote, detail: "file name of a ransom note".into() })
            }
            NameVerdict::SuspiciousExtension(e) => {
                Some(Finding { path: rel.into(), reason: Reason::SuspiciousExtension, detail: format!("extension .{e}") })
            }
            NameVerdict::UnknownExtension(e) => Some(Finding {
                path: rel.into(),
                reason: Reason::UnknownExtension,
                detail: if e.is_empty() { "file without extension".into() } else { format!("extension .{e} is never written here") },
            }),
        }
    } else {
        None
    };
    let expected = catalog.lookup(area, inner).await?;
    let content = |want_hash: bool| {
        let abs = abs.clone();
        let inner = inner.to_string();
        async move {
            tokio::task::spawn_blocking(move || -> std::io::Result<(ContentVerdict, Option<String>)> {
                let head = detect::read_head(&abs)?;
                let v = detect::check_content(&inner, &head);
                let sha = if want_hash { Some(sha256_file(&abs)?) } else { None };
                Ok((v, sha))
            })
            .await
            .map_err(std::io::Error::other)?
        }
    };
    let unreadable = |doc_id: i64, e: std::io::Error| -> Result<Option<Finding>, String> {
        if e.kind() == std::io::ErrorKind::NotFound {
            // just renamed/deleted: the caller evaluates it again
            return Err(format!("{rel}: vanished while reading ({e})"));
        }
        Ok(Some(Finding { path: rel.into(), reason: Reason::Modified, detail: format!("document {doc_id}: file could not be read ({e})") }))
    };
    let found = match (expected, exists) {
        (Some(exp), true) => match &exp.checksum {
            Some(want) => match content(true).await {
                Ok((v, Some(sha))) if !sha.eq_ignore_ascii_case(want) => {
                    let extra = match v {
                        ContentVerdict::Encrypted { entropy } => format!("; content looks encrypted (entropy {entropy:.2} bit/byte)"),
                        ContentVerdict::BadMagic { expected, .. } => format!("; header is not {expected}"),
                        ContentVerdict::Ok => String::new(),
                    };
                    let reason = if matches!(v, ContentVerdict::Encrypted { .. }) { Reason::Encrypted } else { Reason::Modified };
                    Some(Finding {
                        path: rel.into(),
                        reason,
                        detail: format!("document {}: checksum differs from the database{extra}", exp.doc_id),
                    })
                }
                Ok(_) => None,
                Err(e) => return unreadable(exp.doc_id, e),
            },
            None => match content(false).await {
                Ok((v, _)) => verdict_finding(rel, &v),
                Err(e) => return unreadable(exp.doc_id, e),
            },
        },
        (Some(exp), false) => {
            Some(Finding { path: rel.into(), reason: Reason::Deleted, detail: format!("file of document {} is missing", exp.doc_id) })
        }
        (None, true) => {
            let c = content(false).await.ok().and_then(|(v, _)| verdict_finding(rel, &v));
            match (name_finding, c) {
                (Some(n), Some(c)) if n.reason == Reason::UnknownExtension && c.reason == Reason::Encrypted => Some(c),
                (Some(n), _) => Some(n),
                (None, c) => c,
            }
        }
        (None, false) => None,
    };
    Ok(found)
}

/// A stored finding is not reported again for this long.
const REPORT_SUPPRESS: Duration = Duration::from_secs(24 * 3600);
/// A finding whose storing failed is reported (and stored) again after this time.
const REPORT_RETRY: Duration = Duration::from_secs(300);
/// Failed evaluations of one pending path before it is dropped (with an error log).
const MAX_EVAL_ATTEMPTS: u32 = 10;
/// Minimum delay before a failed evaluation is retried.
const RETRY_MIN_SECS: u64 = 5;
/// Findings waiting to be stored again after a failed store (beyond that they are only logged).
const MAX_UNSAVED: usize = 10_000;
/// Documents per catalogue query when looking for vanished files.
const MISSING_CHECK_PAGE: i64 = 500;

/// Guard with state (waiting list, time window, review, sampling).
pub struct Engine {
    pub media_root: PathBuf,
    pub cfg: GuardConfig,
    catalog: Arc<dyn Catalog>,
    reporter: Arc<dyn Reporter>,
    pending: HashMap<String, Instant>,
    window: VecDeque<Instant>,
    /// (path, reason) → suppressed until; do not report the same file continuously. Set to
    /// 24 h only after the finding was stored; a failed store suppresses it only briefly.
    reported: HashMap<(String, Reason), Instant>,
    /// failed evaluations per pending path (retried up to `MAX_EVAL_ATTEMPTS`)
    attempts: HashMap<String, u32>,
    /// findings whose storing failed, with the time of the next attempt. They are stored
    /// later even if the file never changes again.
    unsaved: HashMap<(String, Reason), (Finding, Instant)>,
    /// files vanished (or the review was incomplete) and the catalogue has not been checked
    /// for missing files since
    missing_check_due: bool,
    /// the threshold was reached but switching to read-only mode failed: the number of files
    /// of that attempt. Tried again with every step until it succeeds ([`Engine::retry_alarm`]).
    alarm_due: Option<usize>,
    snapshot: Snapshot,
    scanned_once: bool,
    sample_cursor: i64,
}

/// Statistics of a processing step.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub evaluated: usize,
    /// findings that were stored (a finding whose storing failed counts when it is stored later)
    pub findings: usize,
    pub triggered: bool,
}

impl Engine {
    pub fn new(media_root: PathBuf, cfg: GuardConfig, catalog: Arc<dyn Catalog>, reporter: Arc<dyn Reporter>) -> Self {
        Self {
            media_root,
            cfg,
            catalog,
            reporter,
            pending: HashMap::new(),
            window: VecDeque::new(),
            reported: HashMap::new(),
            attempts: HashMap::new(),
            unsaved: HashMap::new(),
            missing_check_due: false,
            alarm_due: None,
            snapshot: Snapshot::default(),
            scanned_once: false,
            sample_cursor: 0,
        }
    }

    /// Note a change; it is evaluated after the waiting time (a repeated change postpones it).
    pub fn note_change(&mut self, rel: String, now: Instant) {
        if detect::is_system_file(&rel) || detect::area(&rel).0 == Area::Other {
            return;
        }
        self.pending.insert(rel, now + Duration::from_secs(self.cfg.grace_secs));
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Findings that are detected but not stored yet.
    pub fn unsaved(&self) -> usize {
        self.unsaved.len()
    }

    /// Store findings whose storing failed earlier. Returns how many are stored now.
    async fn retry_unsaved(&mut self, now: Instant) -> usize {
        let due: Vec<(String, Reason)> = self.unsaved.iter().filter(|(_, (_, at))| *at <= now).map(|(k, _)| k.clone()).collect();
        let mut stored = 0;
        for (i, key) in due.iter().enumerate() {
            let Some((f, _)) = self.unsaved.get(key).cloned() else { continue };
            match self.reporter.finding(&f).await {
                Ok(()) => {
                    self.unsaved.remove(key);
                    self.reported.insert(key.clone(), now + REPORT_SUPPRESS);
                    stored += 1;
                }
                Err(e) => {
                    tracing::warn!(target: "paperless.guard", error = %e, waiting = self.unsaved.len(), "guard finding still cannot be stored, retrying later");
                    // the store is unavailable: postpone this one and the rest of the batch
                    for k in &due[i..] {
                        if let Some(v) = self.unsaved.get_mut(k) {
                            v.1 = now + REPORT_RETRY;
                        }
                        self.reported.insert(k.clone(), now + REPORT_RETRY);
                    }
                    break;
                }
            }
        }
        stored
    }

    /// Raise an alarm whose switch to read-only mode failed before. The threshold was reached,
    /// so the alarm is owed whether or not another finding arrives: before, a failed switch was
    /// only tried again by the next new finding, and never if the changes had already stopped
    /// (Lean proof Guard.lean, finding G1). Returns `true` when read-only mode is switched on now.
    async fn retry_alarm(&mut self) -> bool {
        let Some(files) = self.alarm_due else { return false };
        if self.reporter.is_triggered() {
            self.alarm_due = None;
            return false;
        }
        match self.reporter.trigger(files, self.cfg.window_minutes).await {
            Ok(()) => {
                self.alarm_due = None;
                true
            }
            Err(e) => {
                tracing::error!(target: "paperless.guard", error = %e, "still could not switch to read-only mode, retrying");
                false
            }
        }
    }

    /// Alarm that is owed but not raised yet (see [`Engine::retry_alarm`]).
    pub fn alarm_due(&self) -> bool {
        self.alarm_due.is_some()
    }

    /// Evaluate due changes (and store findings that could not be stored before).
    pub async fn process_due(&mut self, now: Instant) -> Step {
        let due: Vec<String> = self.pending.iter().filter(|(_, t)| **t <= now).map(|(p, _)| p.clone()).collect();
        let triggered = self.retry_alarm().await;
        let mut step = Step { findings: self.retry_unsaved(now).await, triggered, ..Default::default() };
        for rel in due {
            self.pending.remove(&rel);
            step.evaluated += 1;
            match evaluate(&self.media_root, &self.cfg, self.catalog.as_ref(), &rel).await {
                Ok(Some(f)) => {
                    self.attempts.remove(&rel);
                    let s = self.record(f, now).await;
                    step.findings += s.findings;
                    step.triggered |= s.triggered;
                }
                Ok(None) => {
                    self.attempts.remove(&rel);
                }
                Err(e) => {
                    // keep the path pending (database briefly unavailable, file vanished while
                    // reading …) instead of silently dropping it
                    let n = self.attempts.entry(rel.clone()).or_insert(0);
                    *n += 1;
                    if *n >= MAX_EVAL_ATTEMPTS {
                        self.attempts.remove(&rel);
                        tracing::error!(target: "paperless.guard", path = %rel, error = %e, "could not evaluate change, giving up");
                    } else {
                        tracing::warn!(target: "paperless.guard", path = %rel, error = %e, "could not evaluate change, retrying");
                        if !self.pending.contains_key(&rel) {
                            self.pending.insert(rel, now + Duration::from_secs(self.cfg.grace_secs.max(RETRY_MIN_SECS)));
                        }
                    }
                }
            }
        }
        step
    }

    /// Report a finding, maintain the time window, trigger the alarm if needed.
    pub async fn record(&mut self, f: Finding, now: Instant) -> Step {
        let key = (f.path.clone(), f.reason);
        if self.reported.get(&key).is_some_and(|until| *until > now) {
            return Step::default();
        }
        if self.reported.len() > 200_000 {
            // keep only what was reported within the last hour
            let recent = now + REPORT_SUPPRESS - Duration::from_secs(3600);
            self.reported.retain(|_, until| *until > recent);
        }
        tracing::warn!(target: "paperless.guard", path = %f.path, reason = f.reason.as_str(), detail = %f.detail, "suspicious change in media folder");
        // suppress repeats for 24 h only once the finding is stored; otherwise it is kept and
        // stored again later ([`Engine::retry_unsaved`]), whether or not the file changes again
        let known = self.unsaved.contains_key(&key);
        let stored = match self.reporter.finding(&f).await {
            Ok(()) => {
                self.unsaved.remove(&key);
                self.reported.insert(key, now + REPORT_SUPPRESS);
                true
            }
            Err(e) => {
                tracing::error!(target: "paperless.guard", error = %e, "could not store guard finding, will retry");
                self.reported.insert(key.clone(), now + REPORT_RETRY);
                if known || self.unsaved.len() < MAX_UNSAVED {
                    self.unsaved.insert(key, (f, now + REPORT_RETRY));
                } else {
                    tracing::error!(target: "paperless.guard", "too many guard findings waiting to be stored; this one is only in the log");
                }
                false
            }
        };
        let window = Duration::from_secs((self.cfg.window_minutes.max(1) as u64).saturating_mul(60));
        // the alarm window counts each detected finding once, stored or not: a database
        // outage must not delay the alarm
        if !known {
            self.window.push_back(now);
        }
        while self.window.front().is_some_and(|t| now.duration_since(*t) > window) {
            self.window.pop_front();
        }
        let mut step = Step { evaluated: 0, findings: usize::from(stored), triggered: false };
        if !self.reporter.is_triggered() && self.window.len() as i64 >= self.cfg.threshold {
            match self.reporter.trigger(self.window.len(), self.cfg.window_minutes).await {
                Ok(()) => {
                    self.alarm_due = None;
                    step.triggered = true;
                }
                Err(e) => {
                    tracing::error!(target: "paperless.guard", error = %e, "could not switch to read-only mode, will retry");
                    self.alarm_due = Some(self.window.len());
                }
            }
        }
        step
    }

    /// Review (size/modification time); changes go onto the waiting list.
    pub async fn scan(&mut self, now: Instant) -> ScanResult {
        let root = self.media_root.clone();
        let baseline = !self.scanned_once;
        let mut snap = std::mem::take(&mut self.snapshot);
        let (snap, res) = match tokio::task::spawn_blocking(move || {
            let r = snap.scan(&root, baseline);
            (snap, r)
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(target: "paperless.guard", error = %e, "media scan failed");
                return ScanResult::default();
            }
        };
        self.snapshot = snap;
        self.scanned_once = true;
        for rel in &res.changed {
            self.note_change(rel.clone(), now);
        }
        if res.removed > 0 {
            tracing::info!(target: "paperless.guard", removed = res.removed, "files removed since the last media scan");
        }
        if !res.unreadable.is_empty() {
            tracing::error!(
                target: "paperless.guard",
                count = res.unreadable.len(),
                first = %res.unreadable.iter().take(5).cloned().collect::<Vec<_>>().join("; "),
                "media scan incomplete: parts of the media folder could not be read; the last complete state was kept for them"
            );
        }
        // vanished files have no name in the review: ask the catalogue which files it expects
        if res.removed > 0 || !res.unreadable.is_empty() {
            self.missing_check_due = true;
        }
        if self.missing_check_due {
            match self.note_missing(now).await {
                Ok(n) => {
                    self.missing_check_due = false;
                    if n > 0 {
                        tracing::warn!(target: "paperless.guard", missing = n, "files of documents are missing in the media folder");
                    }
                }
                // stays due: checked again with the next review
                Err(e) => tracing::warn!(target: "paperless.guard", error = %e, "could not check the catalogue for missing files"),
            }
        }
        res
    }

    /// Go through all documents of the catalogue and put every expected file that does not
    /// exist onto the waiting list (evaluated after the waiting time like any change: a file
    /// that PaperRust removed itself is then no longer expected). Returns their number.
    async fn note_missing(&mut self, now: Instant) -> Result<usize, String> {
        let mut after = 0i64;
        let mut noted = 0;
        loop {
            let docs = self.catalog.sample(after, MISSING_CHECK_PAGE).await?;
            let Some(last) = docs.iter().map(|d| d.id).max() else { break };
            let rels: Vec<String> = docs.into_iter().flat_map(|d| d.files.into_iter().map(|(rel, _)| rel)).collect();
            let root = self.media_root.clone();
            let missing = tokio::task::spawn_blocking(move || {
                rels.into_iter()
                    .filter(|rel| matches!(std::fs::symlink_metadata(root.join(rel)), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(|e| e.to_string())?;
            for rel in missing {
                if !self.pending.contains_key(&rel) {
                    self.note_change(rel, now);
                    noted += 1;
                }
            }
            if last <= after {
                break;
            }
            after = last;
        }
        Ok(noted)
    }

    /// Sampling: fully hash `sample_files` documents (rotating over all IDs).
    pub async fn sample(&mut self, now: Instant) -> Step {
        let mut step = Step::default();
        if self.cfg.sample_files <= 0 {
            return step;
        }
        let docs = match self.catalog.sample(self.sample_cursor, self.cfg.sample_files).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(target: "paperless.guard", error = %e, "guard sample query failed");
                return step;
            }
        };
        if docs.is_empty() {
            self.sample_cursor = 0;
            return step;
        }
        for d in docs {
            self.sample_cursor = self.sample_cursor.max(d.id);
            for (rel, want) in d.files {
                let abs = self.media_root.join(&rel);
                let sha = tokio::task::spawn_blocking(move || sha256_file(&abs)).await;
                let bad = match sha {
                    Ok(Ok(s)) => !s.eq_ignore_ascii_case(&want),
                    // missing or unreadable: evaluate() decides (deleted / could not be read)
                    Ok(Err(_)) => true,
                    Err(_) => false,
                };
                if bad {
                    step.evaluated += 1;
                    // check again via the database (document might just be being reprocessed)
                    if let Ok(Some(f)) = evaluate(&self.media_root, &self.cfg, self.catalog.as_ref(), &rel).await {
                        let s = self.record(f, now).await;
                        step.findings += s.findings;
                        step.triggered |= s.triggered;
                    }
                }
            }
        }
        step
    }

    /// Main loop until the stop signal.
    pub async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let (tx, mut rx) = mpsc::channel::<PathBuf>(65536);
        let overflow = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _watcher = if self.cfg.watch { start_watcher(&self.media_root, tx, overflow.clone()) } else { None };
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let scan_every = (self.cfg.scan_interval_secs > 0).then(|| Duration::from_secs(self.cfg.scan_interval_secs));
        // first review (initial state) shortly after the start
        let mut next_scan = Instant::now() + Duration::from_secs(5);
        tracing::info!(
            target: "paperless.guard",
            media = %self.media_root.display(),
            watch = _watcher.is_some(),
            scan_interval_secs = self.cfg.scan_interval_secs,
            threshold = self.cfg.threshold,
            window_minutes = self.cfg.window_minutes,
            "ransomware guard started"
        );
        loop {
            tokio::select! {
                _ = stop.changed() => if *stop.borrow() { break },
                Some(p) = rx.recv() => {
                    if let Some(rel) = rel_path(&self.media_root, &p) {
                        self.note_change(rel, Instant::now());
                    }
                }
                _ = tick.tick() => {
                    let now = Instant::now();
                    let forced = overflow.swap(false, std::sync::atomic::Ordering::Relaxed);
                    if forced {
                        tracing::warn!(target: "paperless.guard", "too many file events, scanning the media folder");
                    }
                    // first review = initial state, even without regular review (for the sampling)
                    let due = now >= next_scan && (scan_every.is_some() || !self.scanned_once);
                    if forced || due {
                        self.scan(now).await;
                        self.sample(now).await;
                        next_scan = now + scan_every.unwrap_or(Duration::from_secs(900));
                    }
                    self.process_due(now).await;
                }
            }
        }
        tracing::info!(target: "paperless.guard", "ransomware guard stopped");
    }
}

/// File system events; `None` if unavailable (then only review + sampling).
fn start_watcher(
    media_root: &Path,
    tx: mpsc::Sender<PathBuf>,
    overflow: Arc<std::sync::atomic::AtomicBool>,
) -> Option<notify::RecommendedWatcher> {
    use notify::{RecursiveMode, Watcher};
    let dir = media_root.join("documents");
    let dir = if dir.is_dir() { dir } else { media_root.to_path_buf() };
    let handler = move |res: notify::Result<notify::Event>| match res {
        Ok(ev) => {
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            if ev.need_rescan() {
                overflow.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            for p in ev.paths {
                if tx.try_send(p).is_err() {
                    overflow.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        Err(_) => overflow.store(true, std::sync::atomic::Ordering::Relaxed),
    };
    let mut w = match notify::recommended_watcher(handler) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(target: "paperless.guard", error = %e, "file system events unavailable; relying on periodic scans");
            return None;
        }
    };
    if let Err(e) = w.watch(&dir, RecursiveMode::Recursive) {
        tracing::warn!(target: "paperless.guard", dir = %dir.display(), error = %e, "cannot watch media folder; relying on periodic scans");
        return None;
    }
    Some(w)
}

// ------------------------------------------------------------------- Test implementations

/// Catalogue in memory (tests, simulation): path in the area → expectation.
#[derive(Default)]
pub struct MemoryCatalog {
    pub originals: std::sync::Mutex<HashMap<String, Expected>>,
    pub archive: std::sync::Mutex<HashMap<String, Expected>>,
    pub thumbnails: std::sync::Mutex<HashMap<String, Expected>>,
}

impl Catalog for MemoryCatalog {
    fn lookup<'a>(&'a self, area: Area, rel: &'a str) -> BoxFuture<'a, Result<Option<Expected>, String>> {
        let m = match area {
            Area::Originals => &self.originals,
            Area::Archive => &self.archive,
            Area::Thumbnails => &self.thumbnails,
            Area::Other => return Box::pin(async { Ok(None) }),
        };
        let v = m.lock().map_err(|e| e.to_string()).map(|g| g.get(rel).cloned());
        Box::pin(async move { v })
    }
    fn sample(&self, after: i64, n: i64) -> BoxFuture<'_, Result<Vec<SampleDoc>, String>> {
        let mut by_id: std::collections::BTreeMap<i64, Vec<(String, String)>> = Default::default();
        for (prefix, m) in [("documents/originals/", &self.originals), ("documents/archive/", &self.archive)] {
            if let Ok(g) = m.lock() {
                for (rel, e) in g.iter() {
                    if let Some(c) = &e.checksum {
                        by_id.entry(e.doc_id).or_default().push((format!("{prefix}{rel}"), c.clone()));
                    }
                }
            }
        }
        let v: Vec<SampleDoc> =
            by_id.into_iter().filter(|(id, _)| *id > after).take(n.max(0) as usize).map(|(id, files)| SampleDoc { id, files }).collect();
        Box::pin(async move { Ok(v) })
    }
}

/// Receiver in memory (tests, simulation).
#[derive(Default)]
pub struct MemoryReporter {
    pub findings: std::sync::Mutex<Vec<Finding>>,
    pub triggered: std::sync::atomic::AtomicBool,
    pub trigger_count: std::sync::atomic::AtomicUsize,
}

impl Reporter for MemoryReporter {
    fn finding<'a>(&'a self, f: &'a Finding) -> BoxFuture<'a, Result<(), String>> {
        if let Ok(mut g) = self.findings.lock() {
            g.push(f.clone());
        }
        Box::pin(async { Ok(()) })
    }
    fn trigger(&self, _files: usize, _window: i64) -> BoxFuture<'_, Result<(), String>> {
        self.triggered.store(true, std::sync::atomic::Ordering::SeqCst);
        self.trigger_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn is_triggered(&self) -> bool {
        self.triggered.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_diff() {
        let t = tempfile::tempdir().unwrap();
        let o = t.path().join("documents/originals");
        std::fs::create_dir_all(&o).unwrap();
        std::fs::write(o.join("a.pdf"), b"%PDF-1").unwrap();
        std::fs::write(o.join("b.pdf"), b"%PDF-2").unwrap();
        let mut s = Snapshot::default();
        let r = s.scan(t.path(), true);
        assert_eq!((r.files, r.changed.len(), r.removed), (2, 0, 0));
        std::fs::write(o.join("a.pdf"), b"%PDF-1 changed").unwrap();
        std::fs::remove_file(o.join("b.pdf")).unwrap();
        std::fs::write(o.join("c.pdf.locked"), b"x").unwrap();
        let mut r = s.scan(t.path(), false);
        r.changed.sort();
        assert_eq!(r.changed, vec!["documents/originals/a.pdf", "documents/originals/c.pdf.locked"]);
        assert_eq!(r.removed, 1);
    }

    fn cfg() -> GuardConfig {
        GuardConfig { grace_secs: 0, ..GuardConfig::from_lookup(|_| None) }
    }

    /// Reporter whose first `fail` stores fail.
    #[derive(Default)]
    struct FlakyReporter {
        fail: std::sync::atomic::AtomicUsize,
        stored: std::sync::Mutex<Vec<Finding>>,
    }

    impl Reporter for FlakyReporter {
        fn finding<'a>(&'a self, f: &'a Finding) -> BoxFuture<'a, Result<(), String>> {
            let failing = self
                .fail
                .try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            if !failing && let Ok(mut g) = self.stored.lock() {
                g.push(f.clone());
            }
            Box::pin(async move { if failing { Err("database unavailable".to_string()) } else { Ok(()) } })
        }
        fn trigger(&self, _files: usize, _window: i64) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn is_triggered(&self) -> bool {
            false
        }
    }

    /// Reporter whose first `fail` switches to read-only mode fail.
    #[derive(Default)]
    struct AlarmReporter {
        fail: std::sync::atomic::AtomicUsize,
        calls: std::sync::atomic::AtomicUsize,
        on: std::sync::atomic::AtomicBool,
    }

    impl Reporter for AlarmReporter {
        fn finding<'a>(&'a self, _f: &'a Finding) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn trigger(&self, _files: usize, _window: i64) -> BoxFuture<'_, Result<(), String>> {
            use std::sync::atomic::Ordering::SeqCst;
            self.calls.fetch_add(1, SeqCst);
            let failing = self.fail.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
            if !failing {
                self.on.store(true, SeqCst);
            }
            Box::pin(async move { if failing { Err("database unavailable".to_string()) } else { Ok(()) } })
        }
        fn is_triggered(&self) -> bool {
            self.on.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// Lean proof Guard.lean, finding G1: the threshold is reached but switching to read-only
    /// mode fails; no further finding arrives. The alarm is raised by the next step anyway.
    #[tokio::test]
    async fn failed_alarm_is_retried_without_a_new_finding() {
        use std::sync::atomic::Ordering::SeqCst;
        let rep = Arc::new(AlarmReporter::default());
        rep.fail.store(1, SeqCst);
        let mut e = Engine::new(PathBuf::from("."), GuardConfig { threshold: 2, ..cfg() }, Arc::new(MemoryCatalog::default()), rep.clone());
        let f = |p: &str| Finding { path: p.into(), reason: Reason::Modified, detail: "x".into() };
        let t0 = Instant::now();
        assert!(!e.record(f("documents/originals/a.pdf"), t0).await.triggered);
        // threshold reached, the switch fails
        assert!(!e.record(f("documents/originals/b.pdf"), t0).await.triggered);
        assert!(e.alarm_due() && !rep.is_triggered());
        // nothing new happens: the next step raises the alarm
        let s = e.process_due(t0 + Duration::from_secs(2)).await;
        assert!(s.triggered && rep.is_triggered() && !e.alarm_due());
        // exactly once
        assert!(!e.process_due(t0 + Duration::from_secs(4)).await.triggered);
        assert_eq!(rep.calls.load(SeqCst), 2);
    }

    /// Regression: the finding was marked as reported before it was stored; after a failed
    /// store it stayed suppressed for 24 h. Now only a stored finding is suppressed that long.
    #[tokio::test]
    async fn failed_store_does_not_suppress_the_finding_for_a_day() {
        let rep = Arc::new(FlakyReporter::default());
        rep.fail.store(1, std::sync::atomic::Ordering::SeqCst);
        let mut e = Engine::new(PathBuf::from("."), cfg(), Arc::new(MemoryCatalog::default()), rep.clone());
        let f = Finding { path: "documents/originals/a.pdf".into(), reason: Reason::Modified, detail: "x".into() };
        let t0 = Instant::now();
        e.record(f.clone(), t0).await;
        assert!(rep.stored.lock().unwrap().is_empty());
        // retried after the short delay, then stored
        e.record(f.clone(), t0 + Duration::from_secs(301)).await;
        assert_eq!(rep.stored.lock().unwrap().len(), 1);
        // stored: suppressed now
        let s = e.record(f.clone(), t0 + Duration::from_secs(3600)).await;
        assert_eq!(s.findings, 0);
        assert_eq!(rep.stored.lock().unwrap().len(), 1);
    }

    /// PR-282: a finding whose storing failed is stored later by itself, although the file
    /// does not change again; it is counted when it is stored, and only once in the window.
    #[tokio::test]
    async fn failed_store_is_retried_without_a_new_change() {
        let rep = Arc::new(FlakyReporter::default());
        rep.fail.store(2, std::sync::atomic::Ordering::SeqCst);
        let mut e = Engine::new(PathBuf::from("."), cfg(), Arc::new(MemoryCatalog::default()), rep.clone());
        let f = Finding { path: "documents/originals/a.pdf".into(), reason: Reason::Deleted, detail: "x".into() };
        let t0 = Instant::now();
        let s = e.record(f, t0).await;
        assert_eq!((s.findings, e.unsaved(), e.window.len()), (0, 1, 1));
        // not due yet
        assert_eq!(e.process_due(t0 + Duration::from_secs(10)).await.findings, 0);
        // due, the store still fails: kept
        assert_eq!(e.process_due(t0 + REPORT_RETRY).await.findings, 0);
        assert_eq!(e.unsaved(), 1);
        // due again, stored now
        let s = e.process_due(t0 + REPORT_RETRY * 2).await;
        assert_eq!((s.findings, e.unsaved(), e.window.len()), (1, 0, 1));
        assert_eq!(rep.stored.lock().unwrap().len(), 1);
        // and suppressed like any stored finding
        assert_eq!(e.process_due(t0 + REPORT_RETRY * 3).await.findings, 0);
        assert_eq!(rep.stored.lock().unwrap().len(), 1);
    }

    /// PR-162: files that vanished without a file system event are found by the review via
    /// the catalogue and reported by name.
    #[tokio::test]
    async fn scan_reports_vanished_catalogued_files() {
        let t = tempfile::tempdir().unwrap();
        let o = t.path().join("documents/originals");
        std::fs::create_dir_all(&o).unwrap();
        let cat = Arc::new(MemoryCatalog::default());
        for (i, name) in ["a.pdf", "b.pdf", "c.pdf"].iter().enumerate() {
            std::fs::write(o.join(name), format!("%PDF-1.7 {name}")).unwrap();
            let sum = sha256_file(&o.join(name)).unwrap();
            cat.originals.lock().unwrap().insert(name.to_string(), Expected { doc_id: i as i64 + 1, checksum: Some(sum) });
        }
        let rep = Arc::new(MemoryReporter::default());
        let mut e = Engine::new(t.path().to_path_buf(), cfg(), cat.clone(), rep.clone());
        let now = Instant::now();
        e.scan(now).await;
        assert_eq!(e.pending(), 0);
        std::fs::remove_file(o.join("b.pdf")).unwrap();
        // removed by PaperRust itself (trash emptied): no longer in the catalogue
        std::fs::remove_file(o.join("c.pdf")).unwrap();
        cat.originals.lock().unwrap().remove("c.pdf");
        let r = e.scan(now).await;
        assert_eq!((r.removed, e.pending()), (2, 1));
        let s = e.process_due(now).await;
        assert_eq!(s.findings, 1);
        let g = rep.findings.lock().unwrap();
        assert_eq!((g[0].path.as_str(), g[0].reason), ("documents/originals/b.pdf", Reason::Deleted));
    }

    /// PR-162: an incomplete review names what it could not read and keeps the last state
    /// for it instead of replacing the state by the smaller one.
    #[test]
    fn incomplete_scan_keeps_the_previous_state() {
        let t = tempfile::tempdir().unwrap();
        let o = t.path().join("documents/originals");
        std::fs::create_dir_all(&o).unwrap();
        std::fs::write(o.join("a.pdf"), b"%PDF-1").unwrap();
        std::fs::write(o.join("b.pdf"), b"%PDF-2").unwrap();
        let mut s = Snapshot::default();
        assert_eq!(s.scan(t.path(), true).files, 2);
        // the documents folder is gone (not mounted): incomplete, nothing forgotten
        let moved = t.path().join("away");
        std::fs::rename(t.path().join("documents"), &moved).unwrap();
        let r = s.scan(t.path(), false);
        assert_eq!((r.files, r.removed, r.unreadable.len(), s.len()), (0, 2, 1, 2));
        // back again: complete, no changes, nothing reported as new
        std::fs::rename(&moved, t.path().join("documents")).unwrap();
        let r = s.scan(t.path(), false);
        assert_eq!((r.files, r.changed.len(), r.removed, r.unreadable.len()), (2, 0, 0, 0));
        // a fresh installation without the folder is not an error
        let empty = tempfile::tempdir().unwrap();
        let r = Snapshot::default().scan(empty.path(), true);
        assert_eq!((r.files, r.unreadable.len()), (0, 0));
    }

    /// Hold a file so that reading it fails (Windows: no sharing; Unix: no permissions).
    /// Returns `None` if that is not possible here (e.g. running as root).
    fn lock_file(p: &Path) -> Option<Box<dyn std::any::Any>> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let f = std::fs::OpenOptions::new().read(true).share_mode(0).open(p).ok()?;
            Some(Box::new(f))
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).ok()?;
            if std::fs::File::open(p).is_ok() {
                return None;
            }
            Some(Box::new(()))
        }
    }

    /// Regression: a read error on a file the database expects was "no finding" and the path
    /// had already left the waiting list.
    #[tokio::test]
    async fn unreadable_expected_file_is_a_finding() {
        let t = tempfile::tempdir().unwrap();
        let o = t.path().join("documents/originals");
        std::fs::create_dir_all(&o).unwrap();
        std::fs::write(o.join("a.pdf"), b"%PDF-1.7 test").unwrap();
        let cat = Arc::new(MemoryCatalog::default());
        cat.originals.lock().unwrap().insert("a.pdf".into(), Expected { doc_id: 7, checksum: Some("00".repeat(32)) });
        let rep = Arc::new(MemoryReporter::default());
        let mut e = Engine::new(t.path().to_path_buf(), cfg(), cat, rep.clone());
        let Some(guard) = lock_file(&o.join("a.pdf")) else {
            eprintln!("cannot make the file unreadable here; test skipped");
            return;
        };
        let now = Instant::now();
        e.note_change("documents/originals/a.pdf".into(), now);
        let s = e.process_due(now).await;
        drop(guard);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(o.join("a.pdf"), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(s.findings, 1);
        let g = rep.findings.lock().unwrap();
        assert_eq!(g[0].reason, Reason::Modified);
        assert!(g[0].detail.contains("could not be read"), "{}", g[0].detail);
    }

    /// Catalog that fails a number of times (database briefly unavailable).
    struct FailingCatalog(std::sync::atomic::AtomicUsize);

    impl Catalog for FailingCatalog {
        fn lookup<'a>(&'a self, _area: Area, _rel: &'a str) -> BoxFuture<'a, Result<Option<Expected>, String>> {
            let fail =
                self.0.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
            Box::pin(async move { if fail { Err("db down".to_string()) } else { Ok(Some(Expected { doc_id: 3, checksum: None })) } })
        }
        fn sample(&self, _after: i64, _n: i64) -> BoxFuture<'_, Result<Vec<SampleDoc>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A failed evaluation keeps the path pending; the retry then finds the missing file.
    #[tokio::test]
    async fn failed_evaluation_stays_pending() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("documents/originals")).unwrap();
        let rep = Arc::new(MemoryReporter::default());
        let mut e = Engine::new(t.path().to_path_buf(), cfg(), Arc::new(FailingCatalog(1.into())), rep.clone());
        let now = Instant::now();
        e.note_change("documents/originals/gone.pdf".into(), now);
        let s = e.process_due(now).await;
        assert_eq!((s.findings, e.pending()), (0, 1));
        let s = e.process_due(now + Duration::from_secs(RETRY_MIN_SECS)).await;
        assert_eq!((s.findings, e.pending()), (1, 0));
        assert_eq!(rep.findings.lock().unwrap()[0].reason, Reason::Deleted);
    }

    #[test]
    fn rel_paths() {
        let root = Path::new("/m");
        assert_eq!(rel_path(root, Path::new("/m/documents/originals/x.pdf")).as_deref(), Some("documents/originals/x.pdf"));
        assert_eq!(rel_path(root, Path::new("/other/x")), None);
    }
}
