//! `document_exporter`.
//!
//! upstream: src/documents/management/commands/document_exporter.py (options, `dump`,
//! `generate_base_name`, `generate_document_targets`, `copy_document_files`,
//! `_write_split_manifest`, `_encrypt_record_inline`), src/documents/export/sinks.py
//! (`DirectoryExportSink`, `ZipExportSink`, `StreamingManifestWriter`, `_dumps`),
//! src/documents/export/compression.py, src/documents/models.py (`get_public_filename`) – v3.4.2.
//! Note `format` (paperless-ngx 3.5): only non-plain values are written, see [`super::noteformat`].

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sqlx::{Connection, PgConnection};

use super::descriptor::{self, Model};
use super::fernet::{self, Fernet};
use super::medialock::MediaLock;
use super::pypath;
use super::value::column_json;
use super::zip::{Method, ZipWriter};
use super::*;
use crate::args::{self, flag, value};
use crate::ctx::Ctx;
use crate::pyjson;
use crate::{CliError, CliResult};

const THUMBNAIL_SUFFIX: &str = "-thumbnail.webp";
const ARCHIVE_SUFFIX: &str = "-archive.pdf";
/// `Document.MAX_PUBLIC_FILENAME_BYTES - max(len(THUMBNAIL_SUFFIX), len(ARCHIVE_SUFFIX))`
const MAX_BASE_NAME_BYTES: usize = 255 - 15;

const OPTS: &[args::Opt] = &[
    args::PROGRESS,
    flag(&["-c", "--compare-checksums"], "compare_checksums"),
    flag(&["-cj", "--compare-json"], "compare_json"),
    flag(&["-d", "--delete"], "delete"),
    flag(&["-f", "--use-filename-format"], "use_filename_format"),
    flag(&["-na", "--no-archive"], "no_archive"),
    flag(&["-nt", "--no-thumbnail"], "no_thumbnail"),
    flag(&["-p", "--use-folder-prefix"], "use_folder_prefix"),
    flag(&["-sm", "--split-manifest"], "split_manifest"),
    flag(&["-z", "--zip"], "zip"),
    value(&["-zn", "--zip-name"], "zip_name"),
    value(&["--zip-compression"], "zip_compression"),
    value(&["--zip-compression-level"], "zip_compression_level"),
    flag(&["--data-only"], "data_only"),
    value(&["--passphrase"], "passphrase"),
    value(&["--batch-size"], "batch_size"),
];

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    pub target: PathBuf,
    pub compare_checksums: bool,
    pub compare_json: bool,
    pub delete: bool,
    pub use_filename_format: bool,
    pub no_archive: bool,
    pub no_thumbnail: bool,
    pub use_folder_prefix: bool,
    pub split_manifest: bool,
    pub zip: bool,
    pub zip_name: String,
    pub zip_compression: Option<String>,
    pub zip_compression_level: Option<i64>,
    pub data_only: bool,
    pub passphrase: Option<String>,
    pub batch_size: i64,
}

pub async fn command(argv: Vec<String>) -> CliResult {
    let a = args::parse(&argv, OPTS, 1)?;
    let Some(target) = a.positionals.first() else {
        return Err(CliError::Usage("the following arguments are required: target".into()));
    };
    let c = Ctx::connect().await?;
    let choices = ["stored", "deflated", "bzip2", "lzma", "zstd"];
    if let Some(z) = a.value("zip_compression")
        && !choices.contains(&z)
    {
        return Err(CliError::Usage(format!(
            "argument --zip-compression: invalid choice: '{z}' (choose from 'stored', 'deflated', 'bzip2', 'lzma', 'zstd')"
        )));
    }
    let today = chrono::Utc::now().with_timezone(&c.cfg.tz).date_naive();
    let opts = ExportOptions {
        target: PathBuf::from(target),
        compare_checksums: a.flag("compare_checksums"),
        compare_json: a.flag("compare_json"),
        delete: a.flag("delete"),
        use_filename_format: a.flag("use_filename_format"),
        no_archive: a.flag("no_archive"),
        no_thumbnail: a.flag("no_thumbnail"),
        use_folder_prefix: a.flag("use_folder_prefix"),
        split_manifest: a.flag("split_manifest"),
        zip: a.flag("zip"),
        zip_name: a.value("zip_name").map(str::to_string).unwrap_or_else(|| format!("export-{}", today.format("%Y-%m-%d"))),
        zip_compression: a.value("zip_compression").map(str::to_string),
        zip_compression_level: a.int("zip_compression_level")?,
        data_only: a.flag("data_only"),
        passphrase: a.value("passphrase").map(str::to_string),
        batch_size: a.int("batch_size")?.unwrap_or(500),
    };
    // tests/chaos C3: report write errors (disk full, no write permission) with target and hint instead of
    // just "I/O error: Permission denied".
    export(&c, &opts).await.map_err(|e| match e {
        CliError::Other(m) if m.starts_with("I/O error: ") => CliError::Command(format!(
            "Writing the export to {} failed: {} (disk full or no write permission?)",
            opts.target.display(),
            &m["I/O error: ".len()..]
        )),
        e => e,
    })
}

// ------------------------------------------------------------------ Sinks

enum Sink {
    Dir(DirSink),
    Zip(ZipSink),
}

struct DirSink {
    target: PathBuf,
    compare_checksums: bool,
    compare_json: bool,
    delete: bool,
    snapshot: HashSet<PathBuf>,
    /// Final paths whose new content waits next to them under [`staged_path`] (PR-312).
    staged: Vec<PathBuf>,
}

/// Suffix of a file that is staged for publication (PR-312).
pub(crate) const STAGED_SUFFIX: &str = ".paperrust-staged";
/// Journal of a publication in progress: JSON list of the archive names to move into place.
pub(crate) const JOURNAL_NAME: &str = ".paperrust-export-journal.json";

/// `<path>.paperrust-staged`
fn staged_path(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_owned();
    os.push(STAGED_SUFFIX);
    PathBuf::from(os)
}

fn is_staged(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(STAGED_SUFFIX))
}

/// Path below `root` as an archive name (`/` separated).
fn rel_arc(root: &Path, p: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = p.strip_prefix(root).ok()?.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

/// Archive name → target path; `..`, `\`, drives rejected (review C-N4).
fn arc_path(root: &Path, arcname: &str) -> CliResult<PathBuf> {
    super::safepath::arc_target(root, arcname)
}

fn walk_files(dir: &Path, out: &mut HashSet<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk_files(&p, out),
            Ok(t) if t.is_file() => {
                out.insert(p);
            }
            _ => {}
        }
    }
}

fn sha256_file(p: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    let mut f = std::fs::File::open(p)?;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(fernet::hex_encode(&h.finalize()))
}

/// New file at `path`, never an existing one and never through a link (`create_new`); `private`:
/// readable for the own account only (spool files in `SCRATCH_DIR`, PR-425).
fn create_exclusive(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    if private { super::private::create_file(path) } else { std::fs::OpenOptions::new().write(true).create_new(true).open(path) }
}

/// `shutil.copy` + `copy_basic_file_stats` into a file that this call creates (PR-322: an
/// existing name – also a link planted there – is an error, nothing is written through it).
/// A failed copy removes its fragment.
fn copy_exclusive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut input = std::fs::File::open(src)?;
    let meta = input.metadata()?;
    let mut out = create_exclusive(dst, false)?;
    if let Err(e) = std::io::copy(&mut input, &mut out) {
        drop(out);
        let _ = std::fs::remove_file(dst);
        return Err(e);
    }
    let mut times = std::fs::FileTimes::new();
    if let Ok(m) = meta.modified() {
        times = times.set_modified(m);
    }
    if let Ok(a) = meta.accessed() {
        times = times.set_accessed(a);
    }
    let _ = out.set_times(times);
    Ok(())
}

/// Byte comparison of two files with a fixed buffer (PR-428: `--compare-json` no longer loads the
/// old and the new manifest into memory).
fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut fa = std::fs::File::open(a)?;
    let mut fb = std::fs::File::open(b)?;
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let mut ba = vec![0u8; 1 << 16];
    let mut bb = vec![0u8; 1 << 16];
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            // same length: `b` is at its end too
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// Moves the staged files of `rels` into place. A missing staged file was already moved.
fn roll_forward(dir: &Path, rels: &[String]) -> CliResult {
    for rel in rels {
        let fin = super::safepath::arc_target_nolink(dir, rel)?;
        let st = staged_path(&fin);
        match std::fs::symlink_metadata(&st) {
            Ok(_) => std::fs::rename(&st, &fin)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Completes the publication of an export run that was interrupted between its first and its last
/// rename (PR-312). The journal is only written once every new file is complete under its staged
/// name, so finishing the renames yields the complete new generation. Without a journal the
/// directory holds the previous generation untouched. Returns whether something was completed.
pub(crate) fn recover_publication(dir: &Path) -> CliResult<bool> {
    let journal = dir.join(JOURNAL_NAME);
    match std::fs::symlink_metadata(&journal) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.file_type().is_file() => {
            return Err(CliError::Command(format!("{} is not a regular file", journal.display())));
        }
        Ok(_) => {}
    }
    let interrupted = |why: String| {
        CliError::Command(format!(
            "The export in {} was interrupted while it was being published and could not be completed: {why}",
            dir.display()
        ))
    };
    let rels: Vec<String> =
        serde_json::from_slice(&std::fs::read(&journal)?).map_err(|e| interrupted(format!("unreadable journal ({e})")))?;
    roll_forward(dir, &rels).map_err(|e| interrupted(e.to_string()))?;
    std::fs::remove_file(&journal).map_err(|e| interrupted(e.to_string()))?;
    Ok(true)
}

/// Canonical form also for paths that do not exist (yet): the deepest existing ancestor is
/// resolved, the rest appended.
fn real_path(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.clone();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            out.extend(rest.iter().rev());
            return out;
        }
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                cur = parent;
            }
            _ => return abs,
        }
    }
}

/// PR-323: the directory in `dirs` that a cleaning export into `target` would hit. `(dir, inside)`:
/// always a conflict when `target` is `dir` or contains it; with `inside` also when `target` lies
/// in `dir`.
fn delete_conflict(target: &Path, dirs: &[(&Path, bool)]) -> Option<PathBuf> {
    let t = real_path(target);
    dirs.iter()
        .find(|(d, inside)| {
            let d = real_path(d);
            t == d || d.starts_with(&t) || (*inside && t.starts_with(&d))
        })
        .map(|(d, _)| d.to_path_buf())
}

/// The PaperRust directories whose content `--delete` must never remove (PR-323).
fn protected_dirs(cfg: &pl_core::config::Config) -> Vec<(&Path, bool)> {
    let mut v: Vec<(&Path, bool)> = vec![
        (cfg.originals_dir.as_path(), true),
        (cfg.archive_dir.as_path(), true),
        (cfg.thumbnail_dir.as_path(), true),
        (cfg.share_link_bundle_dir.as_path(), true),
        (cfg.consumption_dir.as_path(), true),
        (cfg.index_dir.as_path(), true),
        // an export folder inside MEDIA_ROOT or DATA_DIR is fine, as long as it is not one of the above
        (cfg.media_root.as_path(), false),
        (cfg.data_dir.as_path(), false),
    ];
    if let Some(t) = &cfg.empty_trash_dir {
        v.push((t.as_path(), true));
    }
    v
}

impl DirSink {
    fn new(target: &Path, compare_checksums: bool, compare_json: bool, delete: bool) -> DirSink {
        DirSink { target: target.to_path_buf(), compare_checksums, compare_json, delete, snapshot: HashSet::new(), staged: Vec::new() }
    }

    fn open(&mut self) -> CliResult {
        if recover_publication(&self.target)? {
            println!("Completed the interrupted publication of the previous export run");
        }
        let mut s = HashSet::new();
        walk_files(&self.target, &mut s);
        // staged files without a journal belong to a run that ended before its publication:
        // nothing refers to them
        s.retain(|p| {
            if is_staged(p) {
                let _ = std::fs::remove_file(p);
                false
            } else {
                true
            }
        });
        self.snapshot = s;
        Ok(())
    }

    /// Target of an archive name; existing links on the way are refused (PR-322).
    fn resolve(&self, arcname: &str) -> CliResult<PathBuf> {
        super::safepath::arc_target_nolink(&self.target, arcname)
    }

    /// Free staged name for `target` (parent folders created, a stale staged file removed).
    fn stage_slot(&self, target: &Path) -> CliResult<PathBuf> {
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p)?;
        }
        let st = staged_path(target);
        match std::fs::remove_file(&st) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        Ok(st)
    }

    /// PR-312: a file of the previous export generation is never overwritten in place. Changed
    /// content is staged next to it and moved into place by [`DirSink::publish`]; a file that does
    /// not exist yet belongs to no generation and is written directly.
    fn add_file(&mut self, source: &Path, arcname: &str, checksum: Option<&str>) -> CliResult {
        let target = self.resolve(arcname)?;
        self.snapshot.remove(&target);
        if std::fs::symlink_metadata(&target).is_ok() {
            let ss = std::fs::metadata(source)?;
            let ts = std::fs::metadata(&target)?;
            let perform_copy = if self.compare_checksums
                && let Some(c) = checksum
            {
                sha256_file(&target)? != c
            } else {
                ss.modified().ok() != ts.modified().ok() || ss.len() != ts.len()
            };
            if perform_copy {
                let st = self.stage_slot(&target)?;
                copy_exclusive(source, &st)?;
                self.staged.push(target);
            }
        } else {
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            copy_exclusive(source, &target)?;
        }
        Ok(())
    }

    /// JSON files (metadata, split manifests) are always staged: they describe the new generation
    /// and must appear together with the main manifest.
    fn add_json(&mut self, content: &str, arcname: &str) -> CliResult {
        let target = self.resolve(arcname)?;
        if self.snapshot.remove(&target) && self.compare_json && std::fs::read(&target).map(|b| b == content.as_bytes()).unwrap_or(false) {
            return Ok(());
        }
        let st = self.stage_slot(&target)?;
        let mut f = create_exclusive(&st, false)?;
        f.write_all(content.as_bytes())?;
        self.staged.push(target);
        Ok(())
    }

    /// Staged name for content that is written as a stream (main manifest, extras).
    fn stream_slot(&self, arcname: &str) -> CliResult<PathBuf> {
        let target = self.resolve(arcname)?;
        self.stage_slot(&target)
    }

    /// Takes over a finished stream file from [`DirSink::stream_slot`].
    fn commit_stream(&mut self, arcname: &str) -> CliResult {
        let target = self.resolve(arcname)?;
        let st = staged_path(&target);
        if self.snapshot.remove(&target) && self.compare_json && files_equal(&st, &target)? {
            // unchanged: keep the existing file with its timestamp
            std::fs::remove_file(&st)?;
            return Ok(());
        }
        self.staged.push(target);
        Ok(())
    }

    /// Moves everything staged into place (PR-312). The journal is written and flushed first; from
    /// then on an interruption is completed by the next export or import
    /// ([`recover_publication`]). Before the journal exists nothing of the previous generation was
    /// touched.
    fn publish(&mut self) -> CliResult {
        if self.staged.is_empty() {
            return Ok(());
        }
        let mut rels = Vec::with_capacity(self.staged.len());
        for p in &self.staged {
            rels.push(rel_arc(&self.target, p).ok_or_else(|| CliError::Other(format!("export path is not valid UTF-8: {}", p.display())))?);
        }
        let journal = self.resolve(JOURNAL_NAME)?;
        let tmp = self.stage_slot(&journal)?;
        {
            let mut f = create_exclusive(&tmp, false)?;
            f.write_all(&serde_json::to_vec(&rels).map_err(std::io::Error::other)?)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &journal)?;
        roll_forward(&self.target, &rels)?;
        std::fs::remove_file(&journal)?;
        self.staged.clear();
        Ok(())
    }

    fn finalize(&mut self) -> CliResult {
        self.publish()?;
        if self.delete {
            for f in self.snapshot.drain() {
                if !f.starts_with(&self.target) {
                    continue;
                }
                std::fs::remove_file(&f)?;
                if let Some(parent) = f.parent() {
                    pl_templating::delete_empty_directories(parent, &self.target);
                }
            }
        }
        Ok(())
    }

    /// A failed run leaves the previous generation as it was: its staged files are removed.
    /// Not once the publication has started (journal present) – then they are still needed.
    fn abort(&mut self) {
        self.staged.clear();
        if std::fs::symlink_metadata(self.target.join(JOURNAL_NAME)).is_ok() {
            return;
        }
        let mut s = HashSet::new();
        walk_files(&self.target, &mut s);
        for p in s.iter().filter(|p| is_staged(p)) {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct ZipSink {
    target: PathBuf,
    zip_path: PathBuf,
    tmp_path: PathBuf,
    delete: bool,
    zip: Option<ZipWriter>,
    dirs: HashSet<String>,
    pending_manifest: Option<(PathBuf, String)>,
    /// Spool files in `SCRATCH_DIR` (manifest, extras) to remove at the end, also after an error.
    spools: Vec<PathBuf>,
}

impl ZipSink {
    /// Opens the archive under a temp name unique to this run (`<name>.zip.<uuid>.tmp`,
    /// `create_new`): a second export into the same target must not truncate this run's file
    /// (review finding 1; upstream uses the fixed name `<name>.zip.tmp`).
    fn create(target: &Path, zip_path: PathBuf, method: Method, level: Option<i32>, tz: chrono_tz::Tz, delete: bool) -> CliResult<ZipSink> {
        let tmp_path = zip_path.with_file_name(format!(
            "{}.{}.tmp",
            zip_path.file_name().and_then(|s| s.to_str()).unwrap_or("export.zip"),
            uuid::Uuid::new_v4().simple()
        ));
        let zw = ZipWriter::create_new(&tmp_path, method, level, tz)?;
        Ok(ZipSink {
            target: target.to_path_buf(),
            zip_path,
            tmp_path,
            delete,
            zip: Some(zw),
            dirs: HashSet::new(),
            pending_manifest: None,
            spools: Vec::new(),
        })
    }

    fn ensure_dirs(&mut self, arcname: &str) -> CliResult {
        // same naming rules as for the directory export (review C-N4)
        arc_path(&self.target, arcname)?;
        let parts: Vec<&str> = arcname.split('/').collect();
        let mut dir_arc = String::new();
        for part in &parts[..parts.len().saturating_sub(1)] {
            dir_arc.push_str(part);
            dir_arc.push('/');
            if self.dirs.insert(dir_arc.clone())
                && let Some(z) = self.zip.as_mut()
            {
                z.mkdir(&dir_arc)?;
            }
        }
        Ok(())
    }

    fn add_file(&mut self, source: &Path, arcname: &str) -> CliResult {
        self.ensure_dirs(arcname)?;
        if let Some(z) = self.zip.as_mut() {
            z.write_file(source, arcname)?;
        }
        Ok(())
    }

    fn add_json(&mut self, content: &str, arcname: &str) -> CliResult {
        self.ensure_dirs(arcname)?;
        if let Some(z) = self.zip.as_mut() {
            z.write_bytes(arcname, content.as_bytes())?;
        }
        Ok(())
    }

    fn finalize(&mut self) -> CliResult {
        if let Some((tmp, arc)) = self.pending_manifest.take() {
            self.ensure_dirs(&arc)?;
            if let Some(z) = self.zip.as_mut() {
                z.write_file(&tmp, &arc)?;
            }
            let _ = std::fs::remove_file(&tmp);
        }
        if let Some(z) = self.zip.take() {
            z.finish()?;
        }
        for sp in self.spools.drain(..) {
            let _ = std::fs::remove_file(sp);
        }
        // Rename first, delete afterwards (review finding 2; upstream wipes before the rename): if
        // the rename fails, older exports in the target are still there.
        std::fs::rename(&self.tmp_path, &self.zip_path)?;
        if self.delete {
            for e in std::fs::read_dir(&self.target)?.flatten() {
                let p = e.path();
                if p == self.zip_path {
                    continue;
                }
                if p.is_dir() {
                    std::fs::remove_dir_all(&p)?;
                } else {
                    std::fs::remove_file(&p)?;
                }
            }
        }
        Ok(())
    }

    fn abort(&mut self) {
        self.zip.take();
        let _ = std::fs::remove_file(&self.tmp_path);
        if let Some((tmp, _)) = self.pending_manifest.take() {
            let _ = std::fs::remove_file(tmp);
        }
        for sp in self.spools.drain(..) {
            let _ = std::fs::remove_file(sp);
        }
    }

    /// New spool file name in `SCRATCH_DIR`; the file itself is created owner-only (PR-425).
    fn spool(&mut self, scratch: &Path, what: &str) -> CliResult<PathBuf> {
        std::fs::create_dir_all(scratch)?;
        let tmp = scratch.join(format!("export-{what}-{}.json", uuid::Uuid::new_v4().simple()));
        self.spools.push(tmp.clone());
        Ok(tmp)
    }
}

impl Sink {
    fn add_file(&mut self, source: &Path, arcname: &str, checksum: Option<&str>) -> CliResult {
        match self {
            Sink::Dir(d) => d.add_file(source, arcname, checksum),
            Sink::Zip(z) => z.add_file(source, arcname),
        }
    }

    fn add_json(&mut self, content: &str, arcname: &str) -> CliResult {
        match self {
            Sink::Dir(d) => d.add_json(content, arcname),
            Sink::Zip(z) => z.add_json(content, arcname),
        }
    }
}

/// A media file about to be exported: refused when the existing file lies outside `root` once
/// links are resolved (audit PR-123; a media root linked as a whole keeps working). A missing file
/// is reported by the copy as before.
fn media_source(root: &Path, path: PathBuf) -> CliResult<PathBuf> {
    if pl_core::safepath::readable_within(root, &path) {
        Ok(path)
    } else {
        Err(CliError::Command(format!(
            "Refusing to export {}: it leaves the media directory {} through a link.",
            path.display(),
            root.display()
        )))
    }
}

/// `StreamingManifestWriter` onto a file.
struct ManifestWriter {
    out: std::io::BufWriter<std::fs::File>,
    first: bool,
}

impl ManifestWriter {
    fn new(path: &Path, private: bool) -> CliResult<Self> {
        let mut out = std::io::BufWriter::new(create_exclusive(path, private)?);
        out.write_all(b"[")?;
        Ok(ManifestWriter { out, first: true })
    }

    fn write_record(&mut self, record: &Value) -> CliResult {
        if !self.first {
            self.out.write_all(b",\n")?;
        }
        self.first = false;
        self.out.write_all(pyjson::dumps(record, Some(2)).as_bytes())?;
        Ok(())
    }

    fn close(mut self) -> CliResult {
        self.out.write_all(b"\n]")?;
        self.out.flush()?;
        Ok(())
    }
}

// ------------------------------------------------------------------ Serialization

/// SQL literal for cursor queries (parameters are only user names/integers).
fn literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        other => format!("'{}'", other.to_string().replace('\'', "''")),
    }
}

pub fn inline_params(sql: &str, params: &[Value]) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        match after[..digits].parse::<usize>().ok().filter(|n| *n >= 1).and_then(|n| params.get(n - 1)) {
            Some(p) => out.push_str(&literal(p)),
            None => {
                out.push('$');
                out.push_str(&after[..digits]);
            }
        }
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// Row → `{"model", "pk", "fields"}` (serializer "python"), incl. m2m lists.
pub async fn build_record(conn: &mut PgConnection, model: &Model, row: &sqlx::postgres::PgRow) -> CliResult<Map<String, Value>> {
    let mut fields = Map::new();
    let mut pk = Value::Null;
    for (i, f) in model.fields.iter().enumerate() {
        if !f.serialize && !f.primary_key {
            continue;
        }
        let v = column_json(row, i)?;
        if f.primary_key {
            pk = v.clone();
        }
        if f.serialize {
            fields.insert(f.name.clone(), v);
        }
    }
    for m in &model.m2m {
        if !m.serialize || !m.auto_created {
            continue;
        }
        let q = sqlx::query(sqlx::AssertSqlSafe(&*m.related_sql));
        let q = match &pk {
            Value::Number(n) => q.bind(n.as_i64().unwrap_or_default()),
            other => q.bind(other.as_str().unwrap_or_default().to_string()),
        };
        let mut list = Vec::new();
        for r in q.fetch_all(&mut *conn).await? {
            list.push(column_json(&r, 0)?);
        }
        fields.insert(m.name.clone(), Value::Array(list));
    }
    let mut rec = Map::new();
    rec.insert("model".into(), Value::String(model.label.clone()));
    rec.insert("pk".into(), pk);
    rec.insert("fields".into(), Value::Object(fields));
    Ok(rec)
}

struct Crypt {
    fernet: Fernet,
    salt: String,
    iterations: u32,
    key_size: usize,
    algorithm: String,
}

fn encrypt_inline(crypt: Option<&Crypt>, rec: &mut Map<String, Value>) {
    let Some(c) = crypt else { return };
    let d = descriptor::get();
    let label = rec.get("model").and_then(Value::as_str).unwrap_or_default().to_string();
    let Some(cf) = d.crypt_fields.iter().find(|c| c.model_name == label) else { return };
    let Some(fields) = rec.get_mut("fields").and_then(Value::as_object_mut) else { return };
    for f in &cf.fields {
        if let Some(Value::String(s)) = fields.get(f)
            && !s.is_empty()
        {
            let enc = c.fernet.encrypt_string(s);
            fields.insert(f.clone(), Value::String(enc));
        }
    }
}

/// All records of a query (server-side cursor, `batch_size` per FETCH).
async fn for_each_record<F>(conn: &mut PgConnection, model: &Model, sql: &str, params: &[Value], batch: i64, mut f: F) -> CliResult
where
    F: FnMut(Map<String, Value>) -> CliResult,
{
    let mut full = inline_params(sql, params);
    // guardian models have no Meta.ordering: upstream returns the physical order of the
    // table (for an unchanged table = id order). Since data model stage 4 they are views
    // over paperrust_object_grant whose plan order means nothing → explicitly by id.
    if let Some(t) = ["guardian_userobjectpermission", "guardian_groupobjectpermission"].iter().find(|t| model.table == **t)
        && !full.contains("ORDER BY")
    {
        full.push_str(&format!(" ORDER BY \"{t}\".\"id\""));
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(&*format!("DECLARE pl_cli_export NO SCROLL CURSOR FOR {full}"))).execute(&mut *conn).await?;
    loop {
        // simple protocol (text format): FETCH over the extended protocol returns no
        // row description on Describe, sqlx would expect binary values
        let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(&*format!("FETCH {batch} FROM pl_cli_export"))).fetch_all(&mut *conn).await?;
        if rows.is_empty() {
            break;
        }
        let mut records = Vec::with_capacity(rows.len());
        for r in &rows {
            records.push(build_record(conn, model, r).await?);
        }
        for r in records {
            f(r)?;
        }
    }
    sqlx::raw_sql("CLOSE pl_cli_export").execute(&mut *conn).await?;
    Ok(())
}

// ------------------------------------------------------------------ File names

/// Fields of a document for names/files.
#[derive(Debug, Clone)]
struct DocInfo {
    row: pl_consumer::db::DocRow,
    root: Option<pl_consumer::db::DocRow>,
    root_correspondent: Option<String>,
}

fn sanitize240(s: &str) -> String {
    pl_files::naming::sanitize_filename(s, "-", MAX_BASE_NAME_BYTES)
}

/// `Document.get_public_filename(counter=…, max_bytes=MAX_BASE_NAME_BYTES)`.
fn public_filename(info: &DocInfo, file_type: &str, counter: u32) -> String {
    let ctxdoc = info.root.as_ref().unwrap_or(&info.row);
    let s = pl_files::naming::document_str(ctxdoc.created, info.root_correspondent.as_deref(), &ctxdoc.title);
    let tail = if counter != 0 { format!("_{counter:02}{file_type}") } else { file_type.to_string() };
    let head_bytes = MAX_BASE_NAME_BYTES.saturating_sub(tail.len());
    let head = pl_files::naming::truncate_utf8(&s, head_bytes);
    sanitize240(&format!("{head}{tail}"))
}

/// `generate_document_targets`: archive names of the original, the thumbnail (if exported) and
/// the archive version (if exported) of a document with base name `base`.
fn document_arcs(base: &str, folder_prefix: bool, thumbnail: bool, archive: bool) -> [Option<String>; 3] {
    let derived = |suffix: &str, folder: &str| {
        let t = pypath::join(pypath::parent(base), &format!("{}{suffix}", pypath::stem(base)));
        if folder_prefix { format!("{folder}/{t}") } else { t }
    };
    let original = if folder_prefix { format!("originals/{base}") } else { base.to_string() };
    [Some(original), thumbnail.then(|| derived(THUMBNAIL_SUFFIX, "thumbnails")), archive.then(|| derived(ARCHIVE_SUFFIX, "archive"))]
}

/// Takes the names of one document if neither its stem (`unique`, upstream) nor any of its archive
/// names is taken yet; otherwise changes nothing and the caller tries the next counter.
fn claim_names(exported: &mut HashSet<String>, arc_names: &mut HashSet<String>, unique: String, arcs: &[Option<String>; 3]) -> bool {
    if exported.contains(&unique) || arcs.iter().flatten().any(|a| arc_names.contains(a)) {
        return false;
    }
    exported.insert(unique);
    arc_names.extend(arcs.iter().flatten().cloned());
    true
}

pub async fn export(c: &Ctx, o: &ExportOptions) -> CliResult {
    let d = descriptor::get();
    if o.zip && (o.compare_checksums || o.compare_json) {
        return Err(CliError::Command("--compare-checksums and --compare-json have no effect when used with --zip".into()));
    }
    let target = std::path::absolute(&o.target).unwrap_or_else(|_| o.target.clone());
    if !target.exists() {
        return Err(CliError::Command("That path doesn't exist".into()));
    }
    if !target.is_dir() {
        return Err(CliError::Command("That path isn't a directory".into()));
    }
    if std::fs::metadata(&target).map(|m| m.permissions().readonly()).unwrap_or(true) {
        return Err(CliError::Command("That path doesn't appear to be writable".into()));
    }
    if !o.zip && (o.zip_compression.is_some() || o.zip_compression_level.is_some()) {
        return Err(CliError::Command("--zip-compression and --zip-compression-level require --zip".into()));
    }
    // PR-323: `--delete` removes what the export did not write. Never into a directory PaperRust
    // itself works in – checked before anything is written.
    if o.delete
        && let Some(dir) = delete_conflict(&target, &protected_dirs(&c.cfg))
    {
        return Err(CliError::Command(format!(
            "Refusing to export with --delete to {}: it overlaps the PaperRust directory {}, whose files would be deleted. \
             Choose a separate export folder.",
            target.display(),
            dir.display()
        )));
    }
    let method_name = o.zip_compression.clone().unwrap_or_else(|| "deflated".into());
    // B6: all methods of `COMPRESSION_CHOICES` available (upstream: bzip2/lzma depending on
    // Python modules, zstd only from Python 3.14 – PaperRust can always do all).
    let method = match method_name.as_str() {
        "stored" => Method::Stored,
        "bzip2" => Method::Bzip2,
        "lzma" => Method::Lzma,
        "zstd" => Method::Zstd,
        _ => Method::Deflated,
    };
    if o.zip
        && let Some(level) = o.zip_compression_level
    {
        let bounds = match method_name.as_str() {
            "deflated" => Some((0, 9)),
            "bzip2" => Some((1, 9)),
            "zstd" => Some((-22, 22)),
            _ => None,
        };
        match bounds {
            None => return Err(CliError::Command(format!("--zip-compression-level has no effect for '{method_name}'"))),
            Some((lo, hi)) if !(lo..=hi).contains(&level) => {
                return Err(CliError::Command(format!("--zip-compression-level for '{method_name}' must be between {lo} and {hi}")));
            }
            _ => {}
        }
    }
    // MEDIA_LOCK before the sink opens anything in the target (upstream `with FileLock(...), sink:`;
    // review finding 1: opening the ZIP before the lock let a second export touch the first one's file)
    let _lock = MediaLock::acquire(&c.cfg.media_lock).await?;
    let mut sink = if o.zip {
        // (target / zip_name).with_suffix(".zip")
        // PaperRust: only a file name, no path (review C-N3)
        let zn = o.zip_name.as_str();
        if !zip_name_ok(zn) {
            return Err(CliError::Command(format!("--zip-name must be a plain file name without directories: {zn}")));
        }
        if o.delete {
            eprintln!("Warning: --delete with --zip removes every other file and folder in {}", target.display());
        }
        let zip_path = target.join(format!("{}.zip", pypath::without_suffix(zn)));
        std::fs::create_dir_all(&c.cfg.scratch_dir)?;
        // bounds checked above (LEVEL_BOUNDS)
        let level = o.zip_compression_level.and_then(|l| i32::try_from(l).ok());
        Sink::Zip(ZipSink::create(&target, zip_path, method, level, c.cfg.tz, o.delete)?)
    } else {
        let mut ds = DirSink::new(&target, o.compare_checksums, o.compare_json, o.delete);
        ds.open()?;
        Sink::Dir(ds)
    };

    let result = dump(c, o, d, &mut sink).await;
    match (&mut sink, result) {
        (Sink::Zip(z), Err(e)) => {
            z.abort();
            Err(e)
        }
        (Sink::Dir(ds), Err(e)) => {
            ds.abort();
            Err(e)
        }
        (Sink::Zip(z), Ok(())) => z.finalize(),
        (Sink::Dir(ds), Ok(())) => ds.finalize(),
    }
}

async fn dump(c: &Ctx, o: &ExportOptions, d: &descriptor::Descriptor, sink: &mut Sink) -> CliResult {
    let mut conn = c.pool.acquire().await?;
    let crypt = match &o.passphrase {
        Some(p) => {
            let salt: [u8; 16] = rand::random();
            let salt = fernet::hex_encode(&salt[..d.crypt_defaults.salt_size.min(16)]);
            let f = fernet::derive(p, &salt, d.crypt_defaults.iterations, d.crypt_defaults.key_size).map_err(CliError::Other)?;
            Some(Crypt {
                fernet: f,
                salt,
                iterations: d.crypt_defaults.iterations,
                key_size: d.crypt_defaults.key_size,
                algorithm: d.crypt_defaults.algorithm.clone(),
            })
        }
        None => {
            let mails: i64 = sqlx::query_scalar("SELECT count(*) FROM paperless_mail_mailaccount").fetch_one(&mut *conn).await?;
            let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM socialaccount_socialtoken").fetch_one(&mut *conn).await?;
            if mails > 0 || tokens > 0 {
                println!("No passphrase was given, sensitive fields will be in plaintext");
            }
            None
        }
    };

    // Streams (main manifest, PaperRust extras): folder → staged next to the target and published
    // with everything else at the end (PR-312); ZIP → owner-only spool files in SCRATCH_DIR (PR-425).
    let (manifest_tmp, extras_tmp, private) = match sink {
        Sink::Dir(ds) => (ds.stream_slot("manifest.json")?, ds.stream_slot(super::extras::FILE_NAME)?, false),
        Sink::Zip(z) => (z.spool(&c.cfg.scratch_dir, "manifest")?, z.spool(&c.cfg.scratch_dir, "extras")?, true),
    };
    let mut writer = ManifestWriter::new(&manifest_tmp, private)?;
    let split_names = dump_records(c, o, d, sink, &mut conn, &mut writer, crypt.as_ref(), &extras_tmp, private).await?;
    writer.close()?;
    match sink {
        Sink::Dir(ds) => ds.commit_stream("manifest.json")?,
        Sink::Zip(z) => z.pending_manifest = Some((manifest_tmp, "manifest.json".into())),
    }
    let mut metadata = Map::new();
    metadata.insert("version".into(), Value::String(d.version.clone()));
    if let Some(cr) = &crypt {
        let mut m = Map::new();
        m.insert(EXPORTER_CRYPTO_ALGO_NAME.into(), Value::String(cr.algorithm.clone()));
        m.insert(EXPORTER_CRYPTO_KEY_ITERATIONS_NAME.into(), Value::from(cr.iterations));
        m.insert(EXPORTER_CRYPTO_KEY_SIZE_NAME.into(), Value::from(cr.key_size));
        m.insert(EXPORTER_CRYPTO_SALT_NAME.into(), Value::String(cr.salt.clone()));
        metadata.insert(EXPORTER_CRYPTO_SETTINGS_NAME.into(), Value::Object(m));
    }
    if o.split_manifest {
        // PR-417: the parts of a split export are named, so that a missing one is noticed on import
        // (paperless-ngx ignores the key)
        metadata.insert(EXPORTER_SPLIT_MANIFESTS_NAME.into(), Value::Array(split_names.into_iter().map(Value::String).collect()));
    }
    sink.add_json(&pyjson::dumps(&Value::Object(metadata), Some(2)), "metadata.json")?;
    // PaperRust extensions (else branches, AI conditions, history, settings …) in a separate
    // file that paperless-ngx ignores (tests/chaos C6, finding C6-1).
    // It was written by `dump_records` in the transaction of the main manifest (PR-324).
    match sink {
        Sink::Dir(ds) => ds.commit_stream(super::extras::FILE_NAME)?,
        Sink::Zip(z) => z.add_file(&extras_tmp, super::extras::FILE_NAME)?,
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn dump_records(
    c: &Ctx,
    o: &ExportOptions,
    d: &descriptor::Descriptor,
    sink: &mut Sink,
    conn: &mut PgConnection,
    writer: &mut ManifestWriter,
    crypt: Option<&Crypt>,
    extras_out: &Path,
    extras_private: bool,
) -> CliResult<Vec<String>> {
    let batch = o.batch_size.max(1);
    let mut split_names: Vec<String> = Vec::new();
    let mut tx = conn.begin().await?;
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL TimeZone = 'UTC'; SET LOCAL DateStyle = 'ISO, MDY'; SET LOCAL extra_float_digits = 1")
        .execute(&mut *tx)
        .await?;
    let mut documents: Vec<Map<String, Value>> = Vec::new();
    let mut bundles: Vec<Map<String, Value>> = Vec::new();
    // Tags without stored treenode fields (pl_objects.0001_paperrust_tag_adjacency): compute values for
    // the v3.4.2 manifest from the adjacency list (export::tagtree).
    let tag_tree = if super::tagtree::has_columns(&mut tx).await? { None } else { Some(super::tagtree::computed(&mut tx).await?) };
    // documents_note.format (paperless-ngx 3.5 / PaperRust): note model with the extra field
    let note_model = if super::noteformat::has_column(&mut tx).await? { super::noteformat::model(d) } else { None };
    let mut markdown_notes: u64 = 0;
    for key in &d.keys {
        if key.audit_only && !c.cfg.audit_log_enabled {
            continue;
        }
        let Some(model) = d.models.get(&key.model) else {
            return Err(CliError::Other(format!("descriptor: unknown model {}", key.model)));
        };
        match key.key.as_str() {
            "documents" => {
                for_each_record(&mut tx, model, &key.sql, &key.params, batch, |mut r| {
                    encrypt_inline(crypt, &mut r);
                    documents.push(r);
                    Ok(())
                })
                .await?
            }
            "share_link_bundles" => {
                for_each_record(&mut tx, model, &key.sql, &key.params, batch, |mut r| {
                    encrypt_inline(crypt, &mut r);
                    bundles.push(r);
                    Ok(())
                })
                .await?
            }
            "notes" | "custom_field_instances" | "document_barcodes" if o.split_manifest => {}
            "notes" if note_model.is_some() => {
                let Some(m) = note_model.as_ref() else { continue };
                let sql = super::noteformat::sql(&key.sql);
                for_each_record(&mut tx, m, &sql, &key.params, batch, |mut r| {
                    if super::noteformat::strip_plain(&mut r) {
                        markdown_notes += 1;
                    }
                    encrypt_inline(crypt, &mut r);
                    writer.write_record(&Value::Object(r))
                })
                .await?
            }
            _ if key.model == super::tagtree::TAG_MODEL && tag_tree.is_some() => {
                let tree = tag_tree.as_ref();
                let sql = super::tagtree::placeholder_sql(&key.sql);
                for_each_record(&mut tx, model, &sql, &key.params, batch, |mut r| {
                    if let Some(t) = tree {
                        super::tagtree::fill(&mut r, t);
                    }
                    encrypt_inline(crypt, &mut r);
                    writer.write_record(&Value::Object(r))
                })
                .await?
            }
            _ => {
                for_each_record(&mut tx, model, &key.sql, &key.params, batch, |mut r| {
                    encrypt_inline(crypt, &mut r);
                    writer.write_record(&Value::Object(r))
                })
                .await?
            }
        }
    }

    // Files per document
    let app_cfg = pl_files::db::app_config(&c.pool).await?;
    let remote_tiff = pl_files::db::remote_ocr_active(app_cfg.as_ref(), &c.cfg);
    let topts = c.templating_options();
    let mut exported: HashSet<String> = HashSet::new();
    // every archive name handed out so far (originals, thumbnails, archive versions)
    let mut arc_names: HashSet<String> = HashSet::new();
    let mut corr_cache: HashMap<i64, Option<String>> = HashMap::new();
    for mut rec in documents {
        let pk = rec.get("pk").and_then(Value::as_i64).unwrap_or_default();
        let Some(row) = pl_consumer::db::load_document(&mut tx, pk).await? else {
            return Err(CliError::Command(format!("Document export ordering mismatch: document pk={pk} vanished")));
        };
        let root = match row.root_document_id {
            Some(r) => pl_consumer::db::load_document(&mut tx, r).await?,
            None => None,
        };
        let ctxdoc = root.as_ref().unwrap_or(&row);
        let root_correspondent = match ctxdoc.correspondent_id {
            Some(cid) => {
                if let Some(n) = corr_cache.get(&cid) {
                    n.clone()
                } else {
                    let n = pl_consumer::db::object_name(&mut tx, "documents_correspondent", cid).await?;
                    corr_cache.insert(cid, n.clone());
                    n
                }
            }
            None => None,
        };
        let info = DocInfo { row: row.clone(), root, root_correspondent };
        let file_type = pl_files::naming::default_file_extension(&row.mime_type, remote_tiff && row.mime_type == "image/tiff");

        // generate_base_name
        let mut counter: u32 = 0;
        let (base_name, arcs) = loop {
            let base = if o.use_filename_format {
                let ctx = pl_consumer::templating::document_context(&mut tx, &row).await?;
                let gopt = pl_templating::GenerateOptions { counter, archive_filename: false, use_format: true };
                pl_templating::generate_filename(&ctx, gopt, &topts).map_err(|e| CliError::Other(format!("filename template: {e}")))?
            } else {
                public_filename(&info, file_type, counter)
            };
            let base = pypath::posix(&base);
            let unique = pypath::without_suffix(&base);
            // generate_document_targets for this candidate. Besides the stem (upstream), none of
            // the three names may already be in use: without the folder prefix the original of a
            // document titled "x-archive" would otherwise share "x-archive.pdf" with the archive
            // version of a document titled "x" and overwrite it (proof Cli.lean, finding CLI-2).
            let arcs = document_arcs(&base, o.use_folder_prefix, !o.no_thumbnail, !o.no_archive && row.archive_filename.is_some());
            if claim_names(&mut exported, &mut arc_names, unique, &arcs) {
                break (base, arcs);
            }
            counter += 1;
        };
        let [Some(original_arc), thumbnail_arc, archive_arc] = arcs else {
            return Err(CliError::Other("export name without an original".into()));
        };
        rec.insert(EXPORTER_FILE_NAME.into(), Value::String(original_arc.clone()));
        if let Some(t) = &thumbnail_arc {
            rec.insert(EXPORTER_THUMBNAIL_NAME.into(), Value::String(t.clone()));
        }
        if let Some(t) = &archive_arc {
            rec.insert(EXPORTER_ARCHIVE_NAME.into(), Value::String(t.clone()));
        }

        if !o.data_only {
            let fname = match row.filename.as_deref() {
                Some(f) if !f.is_empty() => f.to_string(),
                _ => format!("{:07}{file_type}", row.id),
            };
            // audit PR-123: a file that leaves its media directory through a link is never exported
            sink.add_file(&media_source(&c.cfg.originals_dir, c.source_path(&fname))?, &original_arc, Some(&row.checksum))?;
            if let Some(t) = &thumbnail_arc {
                sink.add_file(&media_source(&c.cfg.thumbnail_dir, c.thumbnail_path(row.id))?, t, None)?;
            }
            if let (Some(t), Some(af)) = (&archive_arc, row.archive_filename.as_deref()) {
                sink.add_file(&media_source(&c.cfg.archive_dir, c.archive_path(af))?, t, row.archive_checksum.as_deref())?;
            }
        }

        if o.split_manifest {
            let mut content = vec![Value::Object(rec)];
            for name in ["notes", "custom_field_instances", "document_barcodes"] {
                let Some(sq) = d.split.get(name) else { continue };
                let notes = if name == "notes" { note_model.as_ref() } else { None };
                let Some(model) = notes.or_else(|| d.models.get(&sq.model)) else { continue };
                let sql = if notes.is_some() { super::noteformat::sql(&sq.sql) } else { sq.sql.clone() };
                // text format like with the cursor (NUMERIC of the computed column value_monetary_amount)
                let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(&*inline_params(&sql, &[Value::from(pk)]))).fetch_all(&mut *tx).await?;
                for r in &rows {
                    let mut rec = build_record(&mut tx, model, r).await?;
                    if notes.is_some() && super::noteformat::strip_plain(&mut rec) {
                        markdown_notes += 1;
                    }
                    content.push(Value::Object(rec));
                }
            }
            let mut manifest_name = pypath::join(pypath::parent(&base_name), &format!("{}-manifest.json", pypath::stem(&base_name)));
            if o.use_folder_prefix {
                manifest_name = format!("json/{manifest_name}");
            }
            sink.add_json(&pyjson::dumps(&Value::Array(content), Some(2)), &manifest_name)?;
            split_names.push(manifest_name);
        } else {
            writer.write_record(&Value::Object(rec))?;
        }
    }

    // Share link bundles
    for mut b in bundles {
        let file_path = b.get("fields").and_then(|f| f.get("file_path")).and_then(Value::as_str).map(str::to_string);
        let arc = match file_path.filter(|s| !s.is_empty()) {
            Some(fp) => {
                let stored = Path::new(&fp);
                let portable = if stored.is_absolute() { pypath::name(&fp.replace('\\', "/")).to_string() } else { pypath::posix(&fp) };
                if let Some(f) = b.get_mut("fields").and_then(Value::as_object_mut) {
                    f.insert("file_path".into(), Value::String(portable.clone()));
                }
                let arc = format!("share_link_bundles/{portable}");
                b.insert(EXPORTER_SHARE_LINK_BUNDLE_NAME.into(), Value::String(arc.clone()));
                Some((arc, fp))
            }
            None => None,
        };
        if !o.data_only
            && let Some((arc, fp)) = &arc
        {
            // `bundle.absolute_file_path` (relative_to after resolve, review M5)
            let Some(src) = super::importer::bundle_target(&c.cfg.share_link_bundle_dir, fp) else {
                return Err(CliError::Other(format!("Share link bundle {} has no file path", b.get("pk").cloned().unwrap_or(Value::Null))));
            };
            sink.add_file(&src, arc, None)?;
        }
        writer.write_record(&Value::Object(b))?;
    }
    // PaperRust extensions from the same snapshot as the records above (PR-324), as a stream
    // (PR-444): roles, folders, document → folder … always fit the exported documents and users.
    {
        let mut out = std::io::BufWriter::new(create_exclusive(extras_out, extras_private)?);
        super::extras::dump_to(&mut tx, &mut out).await?;
        out.flush()?;
    }
    tx.rollback().await?;
    if markdown_notes > 0 {
        println!(
            "{markdown_notes} note(s) use Markdown and are exported with \"format\": \"markdown\";              paperless-ngx before 3.5 cannot import this export"
        );
    }
    Ok(split_names)
}

/// `--zip-name`: plain file name (review C-N3).
fn zip_name_ok(zn: &str) -> bool {
    !(zn.is_empty() || zn.contains(['/', '\\', '\0']) || zn == "." || zn == ".." || (zn.len() >= 2 && zn.as_bytes()[1] == b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_name_must_be_plain() {
        assert!(zip_name_ok("export-2026-11-08"));
        assert!(zip_name_ok("exp-test.v2"));
        for bad in ["../x", "sub/x", "..\\x", "C:x", "..", "", "/tmp/x"] {
            assert!(!zip_name_ok(bad), "{bad}");
        }
    }

    #[test]
    fn dir_sink_refuses_dotdot_arcname() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("out");
        std::fs::create_dir_all(&target).unwrap();
        let src = d.path().join("src.pdf");
        std::fs::write(&src, b"%PDF").unwrap();
        let mut ds = DirSink::new(&target, false, false, false);
        assert!(ds.add_file(&src, "originals/../../escape.pdf", None).is_err());
        assert!(ds.add_json("[]", "../manifest.json").is_err());
        assert!(!d.path().join("escape.pdf").exists() && !d.path().join("manifest.json").exists());
        ds.add_file(&src, "originals/ok.pdf", None).unwrap();
        assert!(target.join("originals").join("ok.pdf").exists());
    }

    fn zip_entries(p: &Path) -> Vec<String> {
        let mut r = super::super::zip::ZipReader::open(p).unwrap();
        let out = tempfile::tempdir().unwrap();
        r.extract_all(out.path()).unwrap();
        r.entries.iter().map(|e| e.name.clone()).collect()
    }

    /// Review finding 1: two ZIP exports into the same target must not share one temp file
    /// (opening truncated the other run's file). Each run finishes with a valid archive.
    #[test]
    fn concurrent_zip_sinks_use_separate_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().to_path_buf();
        let zip_path = target.join("export.zip");
        let big = "x".repeat(200_000);
        let mut a = ZipSink::create(&target, zip_path.clone(), Method::Stored, None, chrono_tz::UTC, false).unwrap();
        a.add_json(&big, "a/first.json").unwrap();
        let mut b = ZipSink::create(&target, zip_path.clone(), Method::Stored, None, chrono_tz::UTC, false).unwrap();
        assert_ne!(a.tmp_path, b.tmp_path, "each run needs its own temp file");
        b.add_json(&big, "b/second.json").unwrap();
        a.add_json("[]", "a/more.json").unwrap();
        a.finalize().unwrap();
        assert_eq!(zip_entries(&zip_path), vec!["a/", "a/first.json", "a/more.json"]);
        b.finalize().unwrap();
        assert_eq!(zip_entries(&zip_path), vec!["b/", "b/second.json"]);
        let left: Vec<_> = std::fs::read_dir(&target).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("export.zip")], "no temp files left behind");
    }

    /// Review finding 2: with `--delete`, older exports must survive when the finished ZIP cannot
    /// be moved to its final name.
    #[test]
    fn zip_delete_keeps_old_exports_when_final_rename_fails() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().to_path_buf();
        std::fs::write(target.join("export-old.zip"), b"older backup").unwrap();
        // the final name is occupied by a non-empty folder: the rename must fail
        let zip_path = target.join("export.zip");
        std::fs::create_dir_all(zip_path.join("blocker")).unwrap();
        std::fs::write(zip_path.join("blocker").join("f"), b"x").unwrap();
        let mut s = ZipSink::create(&target, zip_path.clone(), Method::Deflated, None, chrono_tz::UTC, true).unwrap();
        s.add_json("[]", "manifest.json").unwrap();
        assert!(s.finalize().is_err());
        assert_eq!(std::fs::read(target.join("export-old.zip")).unwrap(), b"older backup", "old export deleted too early");
        // normal case: rename succeeds, then everything else is removed
        std::fs::remove_dir_all(&zip_path).unwrap();
        let mut s = ZipSink::create(&target, zip_path.clone(), Method::Deflated, None, chrono_tz::UTC, true).unwrap();
        s.add_json("[]", "manifest.json").unwrap();
        s.finalize().unwrap();
        let left: Vec<_> = std::fs::read_dir(&target).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("export.zip")]);
        assert_eq!(zip_entries(&zip_path), vec!["manifest.json"]);
    }

    /// Finding CLI-2 (Cli.lean): without the folder prefix the original of a document titled
    /// "x-archive" and the archive version of a document titled "x" used to get the same name.
    #[test]
    fn archive_names_never_collide() {
        let (mut ex, mut arcs) = (HashSet::new(), HashSet::new());
        let a = document_arcs("x.pdf", false, true, true);
        assert!(claim_names(&mut ex, &mut arcs, pypath::without_suffix("x.pdf"), &a));
        // the stem "x-archive" is new, but "x-archive.pdf" is already the archive of "x"
        let b0 = document_arcs("x-archive.pdf", false, true, true);
        assert_eq!(b0[0].as_deref(), Some("x-archive.pdf"));
        assert!(!claim_names(&mut ex, &mut arcs, pypath::without_suffix("x-archive.pdf"), &b0));
        // the next counter is free and is taken
        let b1 = document_arcs("x-archive_01.pdf", false, true, true);
        assert!(claim_names(&mut ex, &mut arcs, pypath::without_suffix("x-archive_01.pdf"), &b1));
        // thumbnail against original (".webp" document)
        let c = document_arcs("x-thumbnail.webp", false, true, false);
        assert!(!claim_names(&mut ex, &mut arcs, pypath::without_suffix("x-thumbnail.webp"), &c));
        // with the folder prefix the same titles do not collide (separate folders)
        let (mut ex, mut arcs) = (HashSet::new(), HashSet::new());
        assert!(claim_names(&mut ex, &mut arcs, "x".into(), &document_arcs("x.pdf", true, true, true)));
        assert!(claim_names(&mut ex, &mut arcs, "x-archive".into(), &document_arcs("x-archive.pdf", true, true, true)));
        assert_eq!(arcs.len(), 6);
    }

    #[test]
    fn inline_params_quotes() {
        assert_eq!(inline_params("x IN ($1, $2) AND y = $10", &[Value::from("a'b"), Value::from(2)]), "x IN ('a''b', 2) AND y = $10");
    }

    fn open_sink(target: &Path, compare_json: bool) -> DirSink {
        let mut ds = DirSink::new(target, false, compare_json, false);
        ds.open().unwrap();
        ds
    }

    fn write_generation(ds: &mut DirSink, src: &Path, tag: &str) {
        ds.add_file(src, "a.pdf", None).unwrap();
        ds.add_json(&format!("{{\"gen\": \"{tag}\"}}"), "metadata.json").unwrap();
        ds.add_json(&format!("[\"{tag}\"]"), "json/a-manifest.json").unwrap();
        let slot = ds.stream_slot("manifest.json").unwrap();
        std::fs::write(&slot, format!("[\"{tag}\"]")).unwrap();
        ds.commit_stream("manifest.json").unwrap();
    }

    fn staged_left(target: &Path) -> usize {
        let mut s = HashSet::new();
        walk_files(target, &mut s);
        s.iter().filter(|p| is_staged(p) || p.ends_with(JOURNAL_NAME)).count()
    }

    fn text(p: PathBuf) -> String {
        String::from_utf8(std::fs::read(p).unwrap()).unwrap()
    }

    /// PR-312: until the publication the previous export generation is complete and unchanged –
    /// media files, manifests and metadata. An aborted run leaves it exactly as it was.
    #[test]
    fn dir_export_keeps_previous_generation_until_publication() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("out");
        std::fs::create_dir_all(&target).unwrap();
        let src = d.path().join("src.pdf");
        std::fs::write(&src, b"v1").unwrap();
        let mut ds = open_sink(&target, false);
        write_generation(&mut ds, &src, "gen1");
        // nothing that describes the new generation is visible before the publication
        assert!(!target.join("manifest.json").exists() && !target.join("metadata.json").exists());
        ds.finalize().unwrap();
        assert_eq!(text(target.join("manifest.json")), "[\"gen1\"]");
        assert_eq!(staged_left(&target), 0);

        // second run with changed content fails before its publication
        std::fs::write(&src, b"v2 changed").unwrap();
        let mut ds = open_sink(&target, false);
        write_generation(&mut ds, &src, "gen2");
        let gen1 = |target: &Path| {
            assert_eq!(text(target.join("a.pdf")), "v1");
            assert_eq!(text(target.join("manifest.json")), "[\"gen1\"]");
            assert_eq!(text(target.join("metadata.json")), "{\"gen\": \"gen1\"}");
            assert_eq!(text(target.join("json").join("a-manifest.json")), "[\"gen1\"]");
        };
        gen1(&target);
        assert!(staged_left(&target) > 0);
        ds.abort();
        gen1(&target);
        assert_eq!(staged_left(&target), 0, "an aborted run leaves no staged files");

        // a crashed run (no abort): the next run discards its leftovers and publishes completely
        let mut crashed = open_sink(&target, false);
        write_generation(&mut crashed, &src, "crashed");
        drop(crashed);
        let mut ds = open_sink(&target, false);
        assert_eq!(staged_left(&target), 0);
        write_generation(&mut ds, &src, "gen2");
        ds.finalize().unwrap();
        assert_eq!(text(target.join("a.pdf")), "v2 changed");
        assert_eq!(text(target.join("manifest.json")), "[\"gen2\"]");
        assert_eq!(text(target.join("metadata.json")), "{\"gen\": \"gen2\"}");
        assert_eq!(staged_left(&target), 0);

        // --compare-json: unchanged content is not rewritten
        let mut ds = open_sink(&target, true);
        write_generation(&mut ds, &src, "gen2");
        assert!(ds.staged.is_empty(), "{:?}", ds.staged);
        ds.finalize().unwrap();
        assert_eq!(staged_left(&target), 0);
    }

    /// PR-312: a publication interrupted after its journal was written is completed (by the next
    /// export or by the import) – the result is the complete new generation, never a mix.
    #[test]
    fn interrupted_publication_is_rolled_forward() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().to_path_buf();
        std::fs::create_dir_all(target.join("json")).unwrap();
        // "a.pdf" was already moved when the run died; the manifests were not
        std::fs::write(target.join("a.pdf"), b"new").unwrap();
        std::fs::write(target.join("manifest.json"), b"old").unwrap();
        std::fs::write(staged_path(&target.join("manifest.json")), b"new").unwrap();
        std::fs::write(staged_path(&target.join("json").join("b-manifest.json")), b"new").unwrap();
        std::fs::write(target.join(JOURNAL_NAME), b"[\"a.pdf\", \"manifest.json\", \"json/b-manifest.json\"]").unwrap();
        assert!(recover_publication(&target).unwrap());
        for f in [target.join("a.pdf"), target.join("manifest.json"), target.join("json").join("b-manifest.json")] {
            assert_eq!(text(f), "new");
        }
        assert_eq!(staged_left(&target), 0);
        assert!(!recover_publication(&target).unwrap(), "nothing left to complete");
        // a journal that names a path outside the export is refused
        std::fs::write(target.join(JOURNAL_NAME), b"[\"../escape.json\"]").unwrap();
        assert!(recover_publication(&target).is_err());
    }

    /// PR-428: the comparison reads both files in pieces.
    #[test]
    fn files_equal_compares_in_pieces() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let mut data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &data).unwrap();
        std::fs::write(&b, &data).unwrap();
        assert!(files_equal(&a, &b).unwrap());
        *data.last_mut().unwrap() ^= 1;
        std::fs::write(&b, &data).unwrap();
        assert!(!files_equal(&a, &b).unwrap());
        data.pop();
        std::fs::write(&b, &data).unwrap();
        assert!(!files_equal(&a, &b).unwrap());
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        assert!(files_equal(&a, &b).unwrap());
    }

    /// PR-323: a cleaning export must not target a directory PaperRust works in.
    #[test]
    fn delete_conflict_detects_overlap() {
        let d = tempfile::tempdir().unwrap();
        let media = d.path().join("media");
        let originals = media.join("documents").join("originals");
        let archive = media.join("documents").join("archive");
        std::fs::create_dir_all(&originals).unwrap();
        std::fs::create_dir_all(d.path().join("export")).unwrap();
        std::fs::create_dir_all(media.join("export")).unwrap();
        // the archive folder does not exist yet
        let dirs: Vec<(&Path, bool)> = vec![(originals.as_path(), true), (archive.as_path(), true), (media.as_path(), false)];
        for bad in
            [originals.clone(), originals.join("2024"), archive.clone(), media.join("documents"), media.clone(), d.path().to_path_buf()]
        {
            assert!(delete_conflict(&bad, &dirs).is_some(), "{}", bad.display());
        }
        // spelled differently, same place
        assert!(delete_conflict(&media.join("export").join("..").join("documents").join("originals"), &dirs).is_some());
        for ok in [d.path().join("export"), media.join("export")] {
            assert!(delete_conflict(&ok, &dirs).is_none(), "{}", ok.display());
        }
    }

    /// PR-322: nothing is written through links that already exist in the export folder.
    #[cfg(unix)]
    #[test]
    fn dir_sink_refuses_existing_links() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("out");
        let outside = d.path().join("outside");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("victim.json"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, target.join("originals")).unwrap();
        std::os::unix::fs::symlink(outside.join("victim.json"), target.join("metadata.json")).unwrap();
        std::os::unix::fs::symlink(outside.join("victim.json"), staged_path(&target.join("manifest.json"))).unwrap();
        let src = d.path().join("src.pdf");
        std::fs::write(&src, b"%PDF").unwrap();
        let mut ds = open_sink(&target, false);
        assert!(ds.add_file(&src, "originals/a.pdf", None).is_err());
        assert!(ds.add_json("{}", "metadata.json").is_err());
        // a link planted at a staged name is replaced, not followed
        let slot = ds.stream_slot("manifest.json").unwrap();
        drop(create_exclusive(&slot, false).unwrap());
        assert_eq!(std::fs::read(outside.join("victim.json")).unwrap(), b"keep");
        assert!(!outside.join("a.pdf").exists());
    }
}
