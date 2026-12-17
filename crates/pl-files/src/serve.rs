// upstream: django/http/response.py (FileResponse: streamed body, Content-Length from the file)
//           src/documents/models.py@v3.4.2 (source_path / archive_path / thumbnail_path)
//
// Streaming file bodies with constant memory, plus the path-traversal guard.

use std::path::{Path, PathBuf};

use axum::body::Body;
use futures::stream;
use tokio::io::AsyncReadExt;

const CHUNK: usize = 64 * 1024;

/// Join a DB-provided relative path onto a base directory, rejecting absolute paths, drive
/// prefixes and any `..` that would leave the base (lexical check, so symlinked media directories
/// still work). `\` is a separator only on Windows, like `pathlib` – shared with pl-documents-write
/// and pl-consumer (security review final C-N1).
pub use pl_core::safepath::safe_join;

#[derive(Debug)]
pub enum OpenError {
    /// FileNotFoundError (also: path rejected by [`safe_join`]).
    NotFound,
    /// Any other OSError (e.g. IsADirectoryError) – a 500 upstream.
    Other(std::io::Error),
}

pub struct OpenedFile {
    pub file: tokio::fs::File,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

pub async fn open(path: Option<&Path>) -> Result<OpenedFile, OpenError> {
    let Some(path) = path else {
        return Err(OpenError::NotFound);
    };
    let file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(OpenError::NotFound),
        Err(e) => return Err(OpenError::Other(e)),
    };
    let meta = file.metadata().await.map_err(OpenError::Other)?;
    if meta.is_dir() {
        return Err(OpenError::Other(std::io::Error::other("is a directory")));
    }
    Ok(OpenedFile { file, len: meta.len(), modified: meta.modified().ok() })
}

/// Does `path` (an existing file) really lie inside `root` once every symlink / junction on the
/// way is resolved? `root` itself may be a link (a media root linked as a whole keeps working);
/// a link *below* it that leads out of it does not (audit PR-123). [`safe_join`] only checks the
/// spelling of the stored name, this checks where the name actually leads.
///
/// Blocking (a few `lstat`/`readlink` calls): call it from a blocking context.
pub fn is_within(root: &Path, path: &Path) -> std::io::Result<bool> {
    let real = std::fs::canonicalize(path)?;
    let real_root = std::fs::canonicalize(root)?;
    Ok(real.starts_with(real_root))
}

/// [`open`] for a file below `root` (the configured media directory the path was built from with
/// [`safe_join`]): a path that leaves `root` through a link answers [`OpenError::NotFound`].
///
/// One blocking hop for open, metadata and the containment check together.
pub async fn open_within(root: &Path, path: Option<&Path>) -> Result<OpenedFile, OpenError> {
    let Some(path) = path else {
        return Err(OpenError::NotFound);
    };
    let (root, path) = (root.to_path_buf(), path.to_path_buf());
    let opened = tokio::task::spawn_blocking(move || open_within_blocking(&root, &path)).await;
    match opened {
        Ok(Ok((file, len, modified))) => Ok(OpenedFile { file: tokio::fs::File::from_std(file), len, modified }),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(OpenError::Other(std::io::Error::other(e))),
    }
}

fn open_within_blocking(root: &Path, path: &Path) -> Result<(std::fs::File, u64, Option<std::time::SystemTime>), OpenError> {
    let not_found = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { OpenError::NotFound } else { OpenError::Other(e) };
    let file = std::fs::File::open(path).map_err(not_found)?;
    let meta = file.metadata().map_err(OpenError::Other)?;
    if meta.is_dir() {
        return Err(OpenError::Other(std::io::Error::other("is a directory")));
    }
    if !is_within(root, path).map_err(not_found)? {
        tracing::warn!(path = %path.display(), root = %root.display(), "pl_files: refusing a file that leaves its media directory through a link");
        return Err(OpenError::NotFound);
    }
    Ok((file, meta.len(), meta.modified().ok()))
}

/// Removes a temporary file once the body that streams it is dropped.
pub struct TempGuard(pub Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Stream a file in fixed-size chunks.
pub fn file_body(file: tokio::fs::File, guard: Option<TempGuard>) -> Body {
    file_body_guarded(file, guard)
}

/// [`file_body`] with any value that must live exactly as long as the body (temp file guard,
/// capacity permit, …). The file handle is dropped before `guard`, so a guard that deletes the
/// streamed file also works where an open file cannot be removed (Windows).
pub fn file_body_guarded<G: Send + 'static>(file: tokio::fs::File, guard: G) -> Body {
    let s = stream::unfold((file, guard, false), |(mut file, guard, done)| async move {
        if done {
            return None;
        }
        let mut buf = vec![0u8; CHUNK];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), (file, guard, false)))
            }
            Err(e) => Some((Err(e), (file, guard, true))),
        }
    });
    Body::from_stream(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_rejected() {
        let base = Path::new("/media/documents/originals");
        assert!(safe_join(base, "../../etc/passwd").is_none());
        assert!(safe_join(base, "/etc/passwd").is_none());
        assert!(safe_join(base, "a/../../x").is_none());
        assert_eq!(safe_join(base, "2020/./a/../b.pdf").unwrap(), base.join("2020").join("b.pdf"));
        assert_eq!(safe_join(base, "0000001.pdf").unwrap(), base.join("0000001.pdf"));
    }

    /// C-N1: download/bundle use the same function as the write path and the worker – `\` is exactly
    /// on Windows a separator (legacy names of the Windows reference stay findable), on Linux a
    /// normal character (no reinterpretation `a\..\b.pdf` → `b.pdf`).
    #[test]
    fn backslash_like_pathlib() {
        let base = Path::new("/media/documents/originals");
        if cfg!(windows) {
            assert_eq!(safe_join(base, "ACME Corp\\2019\\a.pdf").unwrap(), base.join("ACME Corp").join("2019").join("a.pdf"));
            assert!(safe_join(base, "..\\..\\x").is_none());
            assert!(safe_join(base, "C:\\x").is_none());
        } else {
            assert_eq!(safe_join(base, "a\\..\\b.pdf").unwrap(), base.join("a\\..\\b.pdf"));
        }
        assert_eq!(safe_join(base, "").unwrap(), base.to_path_buf());
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        match tokio::runtime::Builder::new_current_thread().build() {
            Ok(rt) => rt.block_on(f),
            Err(e) => panic!("runtime: {e}"),
        }
    }

    /// Directory link `link` → `target` (symlink; on Windows a junction, which needs no
    /// privilege). `false` when the platform refuses (the test then skips that part).
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
                || std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .output()
                    .is_ok_and(|o| o.status.success())
        }
    }

    /// Audit PR-123: a link below the media root must not lead out of it; a media root that is
    /// itself a link keeps working.
    #[test]
    fn links_below_the_root_cannot_leave_it() {
        let tmp = std::env::temp_dir().join(format!("plfiles-within-{}", uuid::Uuid::new_v4().simple()));
        let real_root = tmp.join("real-media");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(real_root.join("2024")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(real_root.join("2024").join("a.pdf"), b"inside").unwrap();
        std::fs::write(outside.join("secret.txt"), b"outside").unwrap();

        // plain file inside the root
        let p = safe_join(&real_root, "2024/a.pdf").unwrap();
        assert!(is_within(&real_root, &p).unwrap());
        let f = run(open_within(&real_root, Some(&p))).unwrap();
        assert_eq!(f.len, 6);
        // missing file → NotFound, no path → NotFound
        assert!(matches!(run(open_within(&real_root, Some(&real_root.join("nope.pdf")))), Err(OpenError::NotFound)));
        assert!(matches!(run(open_within(&real_root, None)), Err(OpenError::NotFound)));

        // the whole root reached through a link: still served
        let linked_root = tmp.join("media-link");
        if link_dir(&real_root, &linked_root) {
            let p = safe_join(&linked_root, "2024/a.pdf").unwrap();
            assert!(run(open_within(&linked_root, Some(&p))).is_ok(), "a linked media root must keep working");
        } else {
            eprintln!("cannot create directory links here, skipping the linked-root part");
        }

        // a link below the root that points outside: the lexical check passes, the open does not
        if link_dir(&outside, &real_root.join("evil")) {
            let p = safe_join(&real_root, "evil/secret.txt").unwrap();
            assert!(std::fs::read(&p).is_ok(), "the link itself resolves");
            assert!(!is_within(&real_root, &p).unwrap());
            assert!(matches!(run(open_within(&real_root, Some(&p))), Err(OpenError::NotFound)));
            // and the plain `open` (no root known) would have served it
            assert!(run(open(Some(&p))).is_ok());
        } else {
            eprintln!("cannot create directory links here, skipping the escaping-link part");
        }
        // remove links first so that nothing outside is touched
        let _ = std::fs::remove_dir(real_root.join("evil"));
        let _ = std::fs::remove_file(real_root.join("evil"));
        let _ = std::fs::remove_dir(&linked_root);
        let _ = std::fs::remove_file(&linked_root);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
