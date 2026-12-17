//! `/api/logs/` and `/api/logs/{pk}/`.
//!
//! upstream: src/documents/views.py@v3.4.2 (`LogViewSet.list`, `LogViewSet.retrieve`).
//! Permissions: `(IsAuthenticated, PaperlessAdminPermissions)`.

use std::path::{Path, PathBuf};

use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use pl_authz::AuthUser;
use pl_core::{ApiError, AppState, Drf, QueryParams, RequestContext};
use serde_json::{Value, json};

use crate::error::Result;
use crate::py;

/// `LogViewSet.ALLOWED_LOG_FILES` (dict order). PaperRust writes `paperrust.log` instead of
/// upstream's `paperless.log`; an older `paperless.log` (earlier PaperRust, paperless-ngx) stays
/// readable under its old key (Known difference: extra key `paperrust` first).
pub const ALLOWED_LOG_FILES: &[(&str, &str)] =
    &[("paperrust", "paperrust.log"), ("paperless", "paperless.log"), ("mail", "mail.log"), ("celery", "celery.log")];

/// `paperless` falls back to `paperrust.log` when no `paperless.log` exists, so clients that ask
/// for upstream's key (`/api/logs/paperless/`) keep working (parity rerun 2026-11-20).
fn log_file(dir: &Path, key: &str) -> Option<PathBuf> {
    let path = ALLOWED_LOG_FILES.iter().find(|(k, _)| *k == key).map(|(_, f)| dir.join(f))?;
    if key == "paperless" && !path.is_file() {
        return Some(dir.join("paperrust.log"));
    }
    Some(path)
}

/// Keys whose log file exists (`Path.is_file()`).
pub fn existing_logs(dir: &Path) -> Vec<&'static str> {
    ALLOWED_LOG_FILES.iter().filter(|(_, f)| dir.join(f).is_file()).map(|(k, _)| *k).collect()
}

/// Outcome of `retrieve` without HTTP concerns.
#[derive(Debug, PartialEq, Eq)]
pub enum LogResult {
    Lines(Vec<String>),
    NotFound,
    InvalidLimit,
    /// Python would raise (decode error, OverflowError, I/O error) → 500.
    Error(String),
}

/// `LogViewSet.retrieve` core.
pub fn read_log(dir: &Path, key: &str, limit_param: Option<&str>) -> LogResult {
    let Some(path) = log_file(dir, key) else { return LogResult::NotFound };
    if !path.is_file() {
        return LogResult::NotFound;
    }
    let limit = match limit_param {
        None => None,
        Some(raw) => match py::int(raw) {
            Some(n) if n >= 1 => Some(n),
            _ => return LogResult::InvalidLimit,
        },
    };
    // deque(maxlen=n): OverflowError beyond ssize_t
    if limit.is_some_and(|n| n > isize::MAX as i128) {
        return LogResult::Error("Python int too large to convert to C ssize_t".into());
    }
    let limit = limit.map(|n| n as usize);
    // Audit PR-204: with a limit only the end of the file is read (in blocks, from the back),
    // not the whole file; memory grows with the returned lines plus one block.
    let bytes = match limit {
        Some(n) => read_tail(&path, n),
        None => std::fs::read(&path),
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => return LogResult::Error(format!("reading {}: {e}", path.display())),
    };
    let mut lines = match py::text_lines(&bytes) {
        Ok(l) => l,
        Err(e) => return LogResult::Error(format!("decoding {}: {e}", path.display())),
    };
    if let Some(n) = limit
        && lines.len() > n
    {
        lines.drain(..lines.len() - n);
    }
    LogResult::Lines(lines)
}

/// Block size of [`read_tail`].
const TAIL_BLOCK: usize = 64 * 1024;

/// Line ends in `block` as Python's universal newlines count them (`\n`, `\r\n`, lone `\r`);
/// `next` = the byte that follows the block in the file (a `\r` right before a `\n` is one end).
fn line_ends(block: &[u8], next: Option<u8>) -> usize {
    let mut n = 0;
    for (i, b) in block.iter().enumerate() {
        let after = block.get(i + 1).copied().or(next);
        if *b == b'\n' || (*b == b'\r' && after != Some(b'\n')) {
            n += 1;
        }
    }
    n
}

/// The end of the file that holds at least its last `lines` lines, starting at a line start.
/// Reads backwards in blocks of [`TAIL_BLOCK`] until enough line ends are seen (or the start of
/// the file is reached), then drops the first, possibly partial, line.
fn read_tail(path: &Path, lines: usize) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let mut pos = f.seek(SeekFrom::End(0))?;
    // Blocks from the back, each one in file order.
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    let mut ends = 0usize;
    // `lines` complete lines plus the end of the line before them.
    let wanted = lines.saturating_add(1);
    while pos > 0 && ends < wanted {
        let take = TAIL_BLOCK.min(usize::try_from(pos).unwrap_or(TAIL_BLOCK));
        pos -= take as u64;
        f.seek(SeekFrom::Start(pos))?;
        let mut block = vec![0u8; take];
        f.read_exact(&mut block)?;
        let next = blocks.last().and_then(|b| b.first().copied());
        ends += line_ends(&block, next);
        blocks.push(block);
    }
    let mut out = Vec::with_capacity(blocks.iter().map(Vec::len).sum());
    for b in blocks.iter().rev() {
        out.extend_from_slice(b);
    }
    if pos > 0 {
        // Not at the start of the file: the first line may be cut (even inside a UTF-8 sequence).
        // Start after its end; line ends are ASCII, so that is a character boundary.
        let cut = match out.iter().position(|b| *b == b'\n' || *b == b'\r') {
            Some(i) if out[i] == b'\r' && out.get(i + 1) == Some(&b'\n') => i + 2,
            Some(i) => i + 1,
            None => out.len(),
        };
        out.drain(..cut);
    }
    Ok(out)
}

/// `GET /api/logs/`
pub async fn list(State(state): State<AppState>, _ctx: RequestContext, auth: AuthUser) -> Result<Response> {
    auth.require_admin()?;
    let dir = &state.config().logging_dir;
    Ok(Drf::ok(Value::from(existing_logs(dir))).into_response())
}

/// `GET /api/logs/{pk}/`
pub async fn retrieve(
    State(state): State<AppState>,
    _ctx: RequestContext,
    auth: AuthUser,
    UrlPath(pk): UrlPath<String>,
    query: QueryParams,
) -> Result<Response> {
    auth.require_admin()?;
    // Review 2 N16: file I/O off the runtime threads
    let dir = state.config().logging_dir.clone();
    let limit = query.get("limit").map(str::to_string);
    let result = tokio::task::spawn_blocking(move || read_log(&dir, &pk, limit.as_deref()))
        .await
        .unwrap_or_else(|e| LogResult::Error(format!("log reader task failed: {e}")));
    match result {
        LogResult::Lines(l) => Ok(Drf::ok(Value::from(l)).into_response()),
        LogResult::NotFound => Err(ApiError::not_found().into()),
        LogResult::InvalidLimit => Err(ApiError::validation(json!({"limit": "Must be a positive integer"})).into()),
        LogResult::Error(e) => Err(ApiError::internal(e).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paperless_key_falls_back_to_paperrust_log() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("paperrust.log"),
            "a
b
",
        )
        .unwrap();
        assert_eq!(read_log(dir.path(), "paperless", Some("1")), LogResult::Lines(vec!["b".into()]));
        assert_eq!(read_log(dir.path(), "paperless", Some("x")), LogResult::InvalidLimit);
    }

    #[test]
    fn list_and_read_like_upstream_tests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mail.log"), "test\ntest2\n").unwrap();
        std::fs::write(dir.path().join("paperless.log"), "test1\ntest2\ntest3\n").unwrap();
        assert_eq!(existing_logs(dir.path()), vec!["paperless", "mail"]);
        std::fs::write(dir.path().join("paperrust.log"), "neu\n").unwrap();
        assert_eq!(existing_logs(dir.path()), vec!["paperrust", "paperless", "mail"]);
        assert_eq!(read_log(dir.path(), "paperrust", None), LogResult::Lines(vec!["neu".into()]));
        assert_eq!(read_log(dir.path(), "bogus_log", None), LogResult::NotFound);
        assert_eq!(read_log(dir.path(), "celery", None), LogResult::NotFound);
        assert_eq!(read_log(dir.path(), "paperless", None), LogResult::Lines(vec!["test1".into(), "test2".into(), "test3".into()]));
        assert_eq!(read_log(dir.path(), "paperless", Some("2")), LogResult::Lines(vec!["test2".into(), "test3".into()]));
        assert_eq!(read_log(dir.path(), "paperless", Some("abc")), LogResult::InvalidLimit);
        assert_eq!(read_log(dir.path(), "paperless", Some("-5")), LogResult::InvalidLimit);
        assert_eq!(read_log(dir.path(), "paperless", Some("0")), LogResult::InvalidLimit);
        assert_eq!(read_log(dir.path(), "paperless", Some("100")), LogResult::Lines(vec!["test1".into(), "test2".into(), "test3".into()]));
    }

    /// Audit PR-204: a small limit on a large log reads only the end of the file and returns the
    /// same lines as reading everything (also across block borders, with `\r\n`, lone `\r`,
    /// multi-byte characters and a file without a final line end).
    #[test]
    fn limit_reads_only_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("paperrust.log");
        let mut text = String::new();
        for i in 0..40_000 {
            let end = match i % 3 {
                0 => "\n",
                1 => "\r\n",
                _ => "\r",
            };
            text.push_str(&format!("Zeile {i} – äöü €{end}"));
        }
        text.push_str("last line without end");
        std::fs::write(&path, &text).unwrap();
        assert!(text.len() > 10 * TAIL_BLOCK);
        let all = py::text_lines(text.as_bytes()).unwrap();
        for n in [1usize, 2, 3, 7, 1000, 5000] {
            let tail = read_tail(&path, n).unwrap();
            assert!(tail.len() < text.len() / 2 || n >= 5000, "limit {n} read {} of {} bytes", tail.len(), text.len());
            let want = all[all.len() - n..].to_vec();
            assert_eq!(read_log(dir.path(), "paperrust", Some(&n.to_string())), LogResult::Lines(want), "limit {n}");
        }
        // limit=1 stays within a few blocks, whatever the file size
        assert!(read_tail(&path, 1).unwrap().len() <= 2 * TAIL_BLOCK);
        // a limit beyond the number of lines returns the whole file
        assert_eq!(read_log(dir.path(), "paperrust", Some("999999")), LogResult::Lines(all));
        // line ends split across a block border are one end, not two
        assert_eq!(line_ends(b"a\r", Some(b'\n')), 0);
        assert_eq!(line_ends(b"a\r", Some(b'x')), 1);
        assert_eq!(line_ends(b"a\r\nb\rc\n", None), 3);
    }

    #[test]
    fn missing_dir() {
        assert!(existing_logs(Path::new("bogus_dir")).is_empty());
        assert_eq!(read_log(Path::new("bogus_dir"), "paperless", None), LogResult::NotFound);
    }
}
