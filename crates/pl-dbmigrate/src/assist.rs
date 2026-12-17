//! Helpers for the switchover wizard: free space, folder size, backup with `pg_dump`,
//! copying with progress.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Total size of all files under `p` (symlinks not followed). File → its size.
pub fn dir_size(p: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::symlink_metadata(p) else { return (0, 0) };
    if meta.is_file() {
        return (meta.len(), 1);
    }
    let (mut bytes, mut files) = (0, 0);
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => {
                    bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                    files += 1;
                }
                _ => {}
            }
        }
    }
    (bytes, files)
}

/// Free space (bytes) on the drive of `p`; `p` need not exist yet (the nearest
/// existing parent folder counts).
pub fn free_space(p: &Path) -> Option<u64> {
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c.exists() {
            return free_space_at(c);
        }
        cur = c.parent();
    }
    free_space_at(Path::new("."))
}

#[cfg(unix)]
fn free_space_at(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: A zeroed struct is a valid output parameter for statvfs.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid, NUL-terminated path; s is a valid pointer.
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut s) };
    #[allow(clippy::unnecessary_cast)]
    (rc == 0).then(|| s.f_frsize as u64 * s.f_bavail as u64)
}

#[cfg(windows)]
fn free_space_at(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: NUL-terminated string and valid output pointers.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some(avail)
}

#[cfg(not(any(unix, windows)))]
fn free_space_at(_: &Path) -> Option<u64> {
    None
}

pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} kB", b / 1e3)
    }
}

/// Absolute, normalized form of `p` that also works for paths that do not exist yet: the
/// nearest existing ancestor is canonicalized, the rest is appended with `.`/`..` resolved.
fn resolve_path(p: &Path) -> PathBuf {
    use std::path::Component;
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    // lexical normalization first (`.`/`..`), then canonicalize the nearest existing ancestor
    let mut norm = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                norm.pop();
            }
            Component::CurDir => {}
            other => norm.push(other.as_os_str()),
        }
    }
    let mut base = norm.as_path();
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(mut c) = std::fs::canonicalize(base) {
            for name in rest.iter().rev() {
                c.push(name);
            }
            return c;
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return norm,
        }
    }
}

/// A folder that files are looked up in by a relative path taken from untrusted data (database
/// rows, export manifest). Audit PR-023: such a path must never lead outside the folder.
#[derive(Debug, Clone)]
pub struct Root {
    pub dir: PathBuf,
    canon: Option<PathBuf>,
}

/// Result of [`Root::locate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    /// regular file below the root (canonical path)
    File(PathBuf),
    Missing,
    /// absolute path, `..`, drive prefix or a link that leads out of the root: never read
    Outside,
}

impl Root {
    pub fn new(dir: &Path) -> Root {
        Root { dir: dir.to_path_buf(), canon: std::fs::canonicalize(dir).ok() }
    }

    /// Resolve `rel` below the root. Only plain name components are accepted; the resolved file
    /// (links followed) must still lie below the resolved root and be a regular file.
    pub fn locate(&self, rel: &str) -> Located {
        use std::path::Component;
        let rel = rel.replace('\\', "/");
        let mut clean = PathBuf::new();
        for c in Path::new(&rel).components() {
            match c {
                Component::Normal(n) => clean.push(n),
                Component::CurDir => {}
                _ => return Located::Outside,
            }
        }
        if clean.as_os_str().is_empty() {
            return Located::Missing;
        }
        let Some(root) = &self.canon else { return Located::Missing };
        match std::fs::canonicalize(root.join(&clean)) {
            Ok(c) if !c.starts_with(root) => Located::Outside,
            Ok(c) if c.is_file() => Located::File(c),
            _ => Located::Missing,
        }
    }
}

/// `to` is `from` itself or lies below it (review finding 3: the copy would descend into its own
/// target). Compared after resolving symlinks and `..`; `to` may not exist yet.
pub fn target_inside_source(from: &Path, to: &Path) -> bool {
    resolve_path(to).starts_with(resolve_path(from))
}

/// Result of [`copy_tree_progress`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyStats {
    /// newly copied
    pub copied: u64,
    /// already present with identical content, left untouched
    pub kept: u64,
    /// present with a different size (remainder of an interrupted copy) or different content
    /// (foreign or outdated file), replaced
    pub replaced: u64,
}

/// Copy one file via a temporary file in the target folder and rename it afterwards, so an
/// interruption never leaves a partial file under the final name (review finding 4). The temporary
/// file gets an unpredictable name and is created exclusively (audit PR-304): an existing file or
/// link under that name is never opened, followed or overwritten, and parallel runs do not share
/// temporary names.
fn copy_file_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut input = std::fs::File::open(src)?;
    let mut tries = 0;
    let (tmp, mut out) = loop {
        let t = dst.with_file_name(format!(".{:016x}.paperrust-part", rand::random::<u64>()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&t) {
            Ok(f) => break (t, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 16 => tries += 1,
            Err(e) => return Err(e),
        }
    };
    let written = (|| {
        std::io::copy(&mut input, &mut out)?;
        if let Ok(m) = input.metadata() {
            let _ = out.set_permissions(m.permissions());
        }
        // flush to disk before the rename makes the file visible under its final name
        out.sync_all()
    })();
    drop(out);
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, dst)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Read until `buf` is full or the file ends.
fn fill(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Do both files hold the same bytes? (audit PR-434: the same size alone proves nothing)
fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let (na, nb) = (fill(&mut fa, &mut ba)?, fill(&mut fb, &mut bb)?);
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// Make sure `dir` is a real folder below the target root (audit PR-304): an existing link or
/// file under that name is refused instead of followed.
fn ensure_real_dir(dir: &Path, root: &Path) -> std::io::Result<()> {
    let refuse = |why: &str| std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} {why}", dir.display()));
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(dir)?.file_type().is_dir() {
                return Err(refuse("ist im Ziel kein echter Ordner (Link oder Datei) – nicht verwendet"));
            }
        }
        Err(e) => return Err(e),
    }
    if !std::fs::canonicalize(dir)?.starts_with(root) {
        return Err(refuse("führt aus dem Ziel-Medienordner hinaus – nicht verwendet"));
    }
    Ok(())
}

/// Copy a folder recursively with progress display (every 2 s on stderr), symlinks are
/// skipped. An existing target file with identical content is kept; one with a different size
/// (remainder of an interrupted run) or different content (audit PR-434) gets replaced. Every
/// file is written to an exclusively created temporary file first and renamed afterwards. A
/// target inside the source is refused before anything is created; below the chosen target root
/// only real folders are used, links are refused (audit PR-304).
pub fn copy_tree_progress(from: &Path, to: &Path, total_files: u64, quiet: bool) -> std::io::Result<CopyStats> {
    struct St {
        stats: CopyStats,
        total: u64,
        last: Instant,
        quiet: bool,
        /// canonical target root
        root: PathBuf,
    }
    fn walk(from: &Path, to: &Path, st: &mut St) -> std::io::Result<()> {
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let ty = e.file_type()?;
            let dst = to.join(e.file_name());
            if ty.is_dir() {
                ensure_real_dir(&dst, &st.root)?;
                walk(&e.path(), &dst, st)?;
            } else if ty.is_file() {
                match std::fs::symlink_metadata(&dst) {
                    Ok(m) if m.is_file() => {
                        if m.len() == e.metadata()?.len() && same_content(&e.path(), &dst)? {
                            st.stats.kept += 1;
                        } else {
                            copy_file_atomic(&e.path(), &dst)?;
                            st.stats.replaced += 1;
                        }
                    }
                    Ok(_) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            format!("{} ist im Ziel keine Datei", dst.display()),
                        ));
                    }
                    Err(_) => {
                        copy_file_atomic(&e.path(), &dst)?;
                        st.stats.copied += 1;
                    }
                }
                if !st.quiet && st.last.elapsed() >= Duration::from_secs(2) {
                    st.last = Instant::now();
                    let done = st.stats.copied + st.stats.kept + st.stats.replaced;
                    let pct = if st.total > 0 { (done as f64 / st.total as f64 * 100.0).min(100.0) } else { 0.0 };
                    eprintln!("[....] Dateien kopieren: {done} von {} ({pct:.0} %)", st.total);
                }
            }
        }
        Ok(())
    }
    if target_inside_source(from, to) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Ziel-Medienordner {} liegt im Quell-Medienordner {} – bitte einen Ordner außerhalb wählen",
                to.display(),
                from.display()
            ),
        ));
    }
    // the chosen root itself may be a link (the operator picked it); everything below must be real
    std::fs::create_dir_all(to)?;
    let root = std::fs::canonicalize(to)?;
    let mut st = St { stats: CopyStats::default(), total: total_files, last: Instant::now(), quiet, root };
    walk(from, to, &mut st)?;
    Ok(st.stats)
}

/// Find `pg_dump`: `PAPERRUST_PG_BIN`, `PAPERRUST_DESKTOP_PG_BIN`, next to this program,
/// `pgsql/bin` next to it (desktop package), otherwise PATH.
pub fn find_pg_dump(get: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let name = format!("pg_dump{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for k in ["PAPERRUST_PG_BIN", "PAPERRUST_DESKTOP_PG_BIN"] {
        if let Some(d) = get(k).filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(d));
        }
    }
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(exe_dir.join("pgsql").join("bin"));
        dirs.push(exe_dir);
    }
    if let Some(path) = get("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.is_file())
}

/// Connection settings for `pg_dump` taken from a database URL, as environment variables only
/// (audit PR-022): nothing of the URL reaches the process arguments, so neither the password in the
/// user part nor one in a query parameter can be read from the process list. A query parameter
/// the backup does not know is refused (its value is never printed).
pub fn pg_dump_env(url: &str) -> Result<Vec<(String, String)>> {
    let u = url::Url::parse(url).map_err(|_| anyhow::anyhow!("Datenbank-URL ungültig"))?;
    let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| {
        env.retain(|(a, _)| a != k);
        env.push((k.to_string(), v));
    };
    if let Some(h) = u.host_str().filter(|h| !h.is_empty()) {
        set("PGHOST", dec(h.trim_matches(['[', ']'])));
    }
    if let Some(p) = u.port() {
        set("PGPORT", p.to_string());
    }
    if !u.username().is_empty() {
        set("PGUSER", dec(u.username()));
    }
    if let Some(p) = u.password() {
        set("PGPASSWORD", dec(p));
    }
    let db = dec(u.path().trim_start_matches('/'));
    if !db.is_empty() {
        set("PGDATABASE", db);
    }
    for (k, v) in u.query_pairs() {
        let var = match k.as_ref() {
            "password" => "PGPASSWORD",
            "sslmode" | "ssl-mode" => "PGSSLMODE",
            "sslrootcert" | "ssl-root-cert" | "ssl-ca" => "PGSSLROOTCERT",
            "sslcert" | "ssl-cert" => "PGSSLCERT",
            "sslkey" | "ssl-key" => "PGSSLKEY",
            "host" => "PGHOST",
            "port" => "PGPORT",
            "user" => "PGUSER",
            "dbname" => "PGDATABASE",
            "application_name" => "PGAPPNAME",
            "options" => "PGOPTIONS",
            "statement-cache-capacity" => continue,
            other => bail!("URL-Parameter {other} wird bei der Sicherung mit pg_dump nicht unterstützt"),
        };
        set(var, v.into_owned());
    }
    if !env.iter().any(|(k, _)| k == "PGDATABASE") {
        bail!("Datenbankname fehlt in der URL");
    }
    Ok(env)
}

/// Backup of the database `url` with `pg_dump -Fc` to `<dir>/paperless-vor-umstieg-<time>.pgdump`.
/// Host, user, database, password and TLS settings go via the environment (`PG*`), not via the
/// command line.
pub async fn pg_dump_backup(pg_dump: &Path, url: &str, dir: &Path) -> Result<PathBuf> {
    let env = pg_dump_env(url)?;
    std::fs::create_dir_all(dir).with_context(|| format!("Ordner {} anlegen", dir.display()))?;
    let file = dir.join(format!("paperless-vor-umstieg-{}.pgdump", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut c = tokio::process::Command::new(pg_dump);
    c.arg("-Fc").arg("--no-password").arg("-f").arg(&file);
    for (k, v) in env {
        c.env(k, v);
    }
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let out = c.output().await.with_context(|| format!("{} lässt sich nicht starten", pg_dump.display()))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&file);
        let msg = String::from_utf8_lossy(&out.stderr);
        bail!("pg_dump fehlgeschlagen: {}", msg.lines().next().unwrap_or("").trim());
    }
    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        bail!("pg_dump hat eine leere Datei geschrieben");
    }
    Ok(file)
}

/// Backup without `pg_dump`: complete copy of the database on the same server
/// (`CREATE DATABASE <name>_vor_umstieg_<time> TEMPLATE <name>`). Needs the CREATEDB privilege (in
/// Docker the database user is usually a superuser) and no other open connections to the
/// database (paperless-ngx stopped). Returns the name of the copy.
pub async fn template_copy(url: &str) -> Result<String> {
    use sqlx::Connection;
    let u = url::Url::parse(url).map_err(|_| anyhow::anyhow!("Datenbank-URL ungültig"))?;
    let db = percent_encoding::percent_decode_str(u.path().trim_start_matches('/')).decode_utf8_lossy().into_owned();
    if db.is_empty() {
        bail!("Datenbankname fehlt in der URL");
    }
    let copy = format!("{}_vor_umstieg_{}", db.chars().take(30).collect::<String>(), chrono::Local::now().format("%Y%m%d_%H%M%S"));
    let mut admin = u.clone();
    admin.set_path("/postgres");
    let mut c = match crate::migrate::connect_target(admin.as_str()).await {
        Ok(c) => c,
        Err(_) => {
            admin.set_path("/template1");
            crate::migrate::connect_target(admin.as_str()).await.context("Verbindung zur Verwaltungsdatenbank (postgres/template1)")?
        }
    };
    let others: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()")
        .bind(&db)
        .fetch_one(&mut c)
        .await
        .unwrap_or(0);
    if others > 0 {
        let _ = c.close().await;
        bail!("es sind noch {others} andere Verbindungen zur Datenbank offen – bitte paperless-ngx ganz anhalten");
    }
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let r = sqlx::raw_sql(sqlx::AssertSqlSafe(&*format!("CREATE DATABASE {} TEMPLATE {}", q(&copy), q(&db)))).execute(&mut c).await;
    let _ = c.close().await;
    r.context("Kopie der Datenbank auf dem Server (CREATE DATABASE … TEMPLATE) nicht möglich")?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_space_copy() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("x.pdf"), b"12345").unwrap();
        std::fs::write(src.join("sub").join("y.pdf"), b"123").unwrap();
        assert_eq!(dir_size(&src), (8, 2));
        assert!(free_space(&d.path().join("noch/nicht/da")).unwrap_or(1) > 0);
        let dst = d.path().join("b");
        std::fs::create_dir_all(&dst).unwrap();
        // identical content: kept untouched
        std::fs::write(dst.join("x.pdf"), b"12345").unwrap();
        assert_eq!(copy_tree_progress(&src, &dst, 2, true).unwrap(), CopyStats { copied: 1, kept: 1, replaced: 0 });
        assert_eq!(std::fs::read(dst.join("x.pdf")).unwrap(), b"12345");
        assert_eq!(human(2_500_000_000), "2.5 GB");
    }

    /// Review finding 3: a target folder below the source must be refused, not copied into
    /// itself.
    #[test]
    fn copy_refuses_target_inside_source() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("media");
        std::fs::create_dir_all(src.join("documents")).unwrap();
        std::fs::write(src.join("documents").join("x.pdf"), b"12345").unwrap();
        let dst = src.join("paperrust");
        assert!(copy_tree_progress(&src, &dst, 1, true).is_err());
        assert!(!dst.join("paperrust").exists(), "copied into itself");
        // also via a not yet existing deeper path and with `..` in it
        let dst2 = src.join("a").join("..").join("b").join("c");
        assert!(copy_tree_progress(&src, &dst2, 1, true).is_err());
        assert!(!src.join("b").exists());
        assert!(target_inside_source(&src, &src));
        assert!(!target_inside_source(&src, &d.path().join("media2")), "only a name prefix, not inside");
        assert!(!target_inside_source(&src.join("documents"), &src), "source inside target is allowed");
    }

    /// Review finding 4: a partial file from an interrupted copy is repaired on the next run.
    #[test]
    fn copy_repairs_partial_file_on_retry() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub").join("y.pdf"), b"0123456789").unwrap();
        let dst = d.path().join("b");
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        // what an interrupted run left behind: the first bytes only
        std::fs::write(dst.join("sub").join("y.pdf"), b"0123").unwrap();
        assert_eq!(copy_tree_progress(&src, &dst, 1, true).unwrap(), CopyStats { copied: 0, kept: 0, replaced: 1 });
        assert_eq!(std::fs::read(dst.join("sub").join("y.pdf")).unwrap(), b"0123456789");
        // second retry: now complete, kept
        assert_eq!(copy_tree_progress(&src, &dst, 1, true).unwrap(), CopyStats { copied: 0, kept: 1, replaced: 0 });
        let names: Vec<_> = std::fs::read_dir(dst.join("sub")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("y.pdf")], "no temp files left");
    }

    /// Audit PR-434: a foreign file of the same size in an occupied target is not taken over; the
    /// copy replaces it and a retry repairs wrong content.
    #[test]
    fn copy_replaces_same_size_foreign_file() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("a"), d.path().join("b"));
        std::fs::create_dir_all(src.join("documents/thumbnails")).unwrap();
        std::fs::create_dir_all(dst.join("documents/thumbnails")).unwrap();
        std::fs::write(src.join("documents/thumbnails/0000001.webp"), b"right").unwrap();
        std::fs::write(dst.join("documents/thumbnails/0000001.webp"), b"wrong").unwrap();
        assert_eq!(copy_tree_progress(&src, &dst, 1, true).unwrap(), CopyStats { copied: 0, kept: 0, replaced: 1 });
        assert_eq!(std::fs::read(dst.join("documents/thumbnails/0000001.webp")).unwrap(), b"right");
        assert_eq!(copy_tree_progress(&src, &dst, 1, true).unwrap(), CopyStats { copied: 0, kept: 1, replaced: 0 });
    }

    /// Make `link` point to the folder `target` (symlink; on Windows a junction, which needs no
    /// privilege). `false` if the platform refuses.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            false
        }
    }

    /// Audit PR-304: a linked sub-folder in the target is refused, nothing is written through it;
    /// a foreign file under an old temporary name is left alone.
    #[test]
    fn copy_refuses_linked_target_subfolder_and_keeps_foreign_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst, outside) = (d.path().join("a"), d.path().join("b"), d.path().join("outside"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub").join("y.pdf"), b"0123456789").unwrap();
        std::fs::write(src.join("x.pdf"), b"x").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        // what the old code used as temporary name: must survive untouched
        std::fs::write(dst.join(".x.pdf.paperrust-part"), b"foreign").unwrap();
        let linked = link_dir(&outside, &dst.join("sub"));
        if linked {
            let e = copy_tree_progress(&src, &dst, 2, true).unwrap_err();
            assert!(e.to_string().contains("kein echter Ordner"), "{e}");
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "written through the link");
            std::fs::remove_dir(dst.join("sub")).or_else(|_| std::fs::remove_file(dst.join("sub"))).unwrap();
        } else {
            eprintln!("note: could not create a folder link here, link part of the test skipped");
        }
        let first = copy_tree_progress(&src, &dst, 2, true).unwrap();
        assert_eq!(first.copied + first.kept + first.replaced, 2);
        assert_eq!(copy_tree_progress(&src, &dst, 2, true).unwrap(), CopyStats { copied: 0, kept: 2, replaced: 0 });
        assert_eq!(std::fs::read(dst.join(".x.pdf.paperrust-part")).unwrap(), b"foreign");
        let mut names: Vec<_> = std::fs::read_dir(&dst).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec![".x.pdf.paperrust-part", "sub", "x.pdf"], "no temp files of this run left");
    }

    /// Audit PR-023: relative paths from database/manifest never leave the root.
    #[test]
    fn root_locate_stays_inside() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("media");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("a.pdf"), b"a").unwrap();
        std::fs::write(d.path().join("secret.txt"), b"s").unwrap();
        let r = Root::new(&root);
        assert!(matches!(r.locate("sub/a.pdf"), Located::File(_)));
        assert!(matches!(r.locate("./sub\\a.pdf"), Located::File(_)));
        assert_eq!(r.locate("sub/none.pdf"), Located::Missing);
        assert_eq!(r.locate("sub"), Located::Missing, "a folder is not a file");
        assert_eq!(r.locate(""), Located::Missing);
        assert_eq!(r.locate("../secret.txt"), Located::Outside);
        assert_eq!(r.locate("sub/../../secret.txt"), Located::Outside);
        let abs = d.path().join("secret.txt");
        assert_eq!(r.locate(abs.to_str().unwrap()), Located::Outside);
        assert_eq!(r.locate("/etc/passwd"), Located::Outside);
        // a link inside the root that leads out of it
        let outside = d.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("o.pdf"), b"o").unwrap();
        if link_dir(&outside, &root.join("lnk")) {
            assert_eq!(r.locate("lnk/o.pdf"), Located::Outside);
        }
        assert_eq!(Root::new(&d.path().join("gone")).locate("a"), Located::Missing);
    }

    /// Audit PR-022: nothing of the URL reaches the pg_dump arguments; a password in a query
    /// parameter is handled like the one in the user part.
    #[test]
    fn pg_dump_settings_only_via_environment() {
        let env =
            pg_dump_env("postgres://us%40r:p%3Aw@db.example:5433/pap?sslmode=verify-full&sslrootcert=/ca.pem&password=q%20x").unwrap();
        let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PGHOST"), Some("db.example"));
        assert_eq!(get("PGPORT"), Some("5433"));
        assert_eq!(get("PGUSER"), Some("us@r"));
        assert_eq!(get("PGDATABASE"), Some("pap"));
        assert_eq!(get("PGPASSWORD"), Some("q x"), "query parameter wins like in sqlx");
        assert_eq!(get("PGSSLMODE"), Some("verify-full"));
        assert_eq!(get("PGSSLROOTCERT"), Some("/ca.pem"));
        assert_eq!(pg_dump_env("postgres://u:pw@h/db").unwrap().iter().filter(|(k, _)| k == "PGPASSWORD").count(), 1);
        let e = pg_dump_env("postgres://u@h/db?geheimnis=hunter2").unwrap_err().to_string();
        assert!(e.contains("geheimnis") && !e.contains("hunter2"), "{e}");
        assert!(pg_dump_env("postgres://u@h").is_err(), "no database name");
    }

    #[test]
    fn pg_dump_lookup_env() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join(format!("pg_dump{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"").unwrap();
        let dir = d.path().display().to_string();
        let found = find_pg_dump(&|k| (k == "PAPERRUST_PG_BIN").then(|| dir.clone()));
        assert_eq!(found.as_deref(), Some(exe.as_path()));
    }
}
