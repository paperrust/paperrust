// upstream: src/documents/models.py@v3.4.2 (Document.source_path / archive_path:
//           `settings.ORIGINALS_DIR / Path(fname)`), pathlib (PurePosixPath / PureWindowsPath)
//
//! Shared `safe_join` for stored relative file names (security review final C-N1).
//!
//! Used by pl-files (download/preview/bundles), pl-documents-write (write paths) and
//! pl-consumer (worker). Previously each crate had its own version with slightly different
//! handling of `\`; now the same rules apply everywhere:
//!
//! * Separators like the platform's `pathlib.Path`: `/` always, `\` **only on Windows** (there the
//!   reference stores names like `ACME Corp\2019\a.pdf`; on Linux `\` is an ordinary character as in
//!   `PosixPath`, `a\..\b.pdf` is a single file name there).
//! * Lexical normalization (`.`/empty parts are dropped, `..` removes the previous component),
//!   without resolving symlinks – symlinked media directories keep working.
//! * PaperRust additionally (upstream has no containment): `None` for an absolute path, drive/
//!   prefix (`C:`, `\\srv`), NUL or a `..` that leads beyond the root; on Windows also
//!   for components consisting only of dots/spaces (Win32 shortens `.. ` / `...` to `.`/`..`).
//! * On Windows additionally `None` for `:` in a part (`name:stream`), device names (`CON`,
//!   `nul.pdf`, `COM1` …) and a dot/space at the end of a part (security review 2026-11-19
//!   F12). On Linux these are ordinary names (PosixPath) and stay valid.

use std::path::{Component, Path, PathBuf};

/// Path separator like the platform's `pathlib.Path` (`\` only on Windows).
pub const PATH_SEPS: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };

/// `(root / rel)` lexically normalized and confined to `root`; rules see module header.
/// `rel == ""` yields `root` itself (Python: `DIR / Path("") == DIR`).
pub fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    if rel.contains('\0') || rel.starts_with(PATH_SEPS) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in rel.split(PATH_SEPS) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            x => {
                // exactly one normal component (no "C:", no prefix, no root part)
                let mut comps = Path::new(x).components();
                // Security review 2026-11-19 F12: on Windows also no `name:stream`, no
                // device name, no dot/space at the end (also covers `...`/`.. `).
                let win_bad = cfg!(windows) && is_windows_reserved_component(x);
                match (comps.next(), comps.next()) {
                    (Some(Component::Normal(_)), None) if !win_bad => parts.push(x),
                    _ => return None,
                }
            }
        }
    }
    let mut p = root.to_path_buf();
    for x in parts {
        p.push(x);
    }
    Some(p)
}

/// Does `path` (an existing file) really lie inside `root` once every symlink / junction on the
/// way is resolved? `root` itself may be a link (a media root linked as a whole keeps working); a
/// link *below* it that leads out of it does not (audit PR-123). [`safe_join`] only checks the
/// spelling of the stored name, this checks where the name actually leads. Same rule as
/// `pl_files::serve::is_within`, here for crates without a pl-files dependency.
///
/// Blocking (a few `lstat`/`readlink` calls). A missing file or root is an error (`NotFound`).
pub fn is_within(root: &Path, path: &Path) -> std::io::Result<bool> {
    let real = std::fs::canonicalize(path)?;
    let real_root = std::fs::canonicalize(root)?;
    Ok(real.starts_with(real_root))
}

/// May a reader open `path` (built from `root` with [`safe_join`])? `false` when the existing file
/// leaves `root` through a link, or when that cannot be determined. A file that does not exist
/// answers `true`: the caller's own open then reports "missing" as before.
pub fn readable_within(root: &Path, path: &Path) -> bool {
    match is_within(root, path) {
        Ok(inside) => {
            if !inside {
                tracing::warn!(path = %path.display(), root = %root.display(), "refusing a file that leaves its media directory through a link");
            }
            inside
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::warn!(path = %path.display(), root = %root.display(), error = %e, "cannot verify that a file lies in its media directory");
            false
        }
    }
}

/// Windows device name, also with an extension or spaces before the dot (`CON`, `nul.pdf`,
/// `COM1.txt`, `lpt5 .txt`, `CONIN$`). Security review 2026-11-19 F12.
pub fn is_windows_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        s => {
            let mut it = s.chars();
            let head: String = it.by_ref().take(3).collect();
            let tail: Vec<char> = it.collect();
            (head == "COM" || head == "LPT") && matches!(tail.as_slice(), [c] if c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
        }
    }
}

/// Name part that Win32 reinterprets: contains `:` (drive/alternate data stream `name:stream`), is
/// a device name or ends with a dot/space (Win32 silently shortens these). Security review
/// 2026-11-19 F12.
pub fn is_windows_reserved_component(part: &str) -> bool {
    part.contains(':') || part.ends_with(['.', ' ']) || is_windows_device_name(part)
}

/// Make a single name part harmless on all platforms (instead of an error): `:`, `/`,
/// `\`, control characters and characters forbidden on Windows → `_`, trailing dots/spaces removed,
/// device names get a `_` prefix; empty or `.`/`..` → `fallback`. The extension is kept.
/// Shared for the working copy in the consumer (F4) and other callers (security review
/// 2026-11-19 F12).
pub fn sanitize_component(part: &str, fallback: &str) -> String {
    let mapped: String = part
        .chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let mut s = mapped.trim_end_matches([' ', '.']).to_string();
    if is_windows_device_name(&s) {
        s.insert(0, '_');
    }
    if s.is_empty() || s == "." || s == ".." {
        s = fallback.to_string();
    }
    s
}

/// Same relative names after [`safe_join`] normalization (platform separators).
pub fn same_rel(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split(PATH_SEPS).filter(|p| !p.is_empty() && *p != ".").collect::<Vec<_>>().join("/");
    norm(a) == norm(b)
}

/// Django `MultiPartParser.sanitize_file_name` (django/http/multipartparser.py): `html.unescape`,
/// base name (`/` and `\`), printable characters only; `""`, `.`, `..` → no name (part skipped).
/// Shared for pl-server (uploads) and pl-documents-write (`update_version`), security review
/// final W-N4.
pub fn sanitize_file_name(name: &str) -> Option<String> {
    let unescaped = html_unescape(name);
    let base = unescaped.rsplit('/').next().unwrap_or("");
    let base = base.rsplit('\\').next().unwrap_or("");
    let s: String = base.chars().filter(|c| py_isprintable(*c)).collect();
    if s.is_empty() || s == "." || s == ".." { None } else { Some(s) }
}

/// Python `str.isprintable` (approximation: not Cc/Cf/Zl/Zp/Zs except the space).
fn py_isprintable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    !(c.is_control()
        || c.is_whitespace()
        || matches!(c as u32, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB))
}

/// CPython `html.unescape` (Lib/html/__init__.py `unescape`/`_replace_charref`, PR-256): all
/// HTML5 named references (with `;`, the legacy ones also without, longest-prefix match), decimal
/// and hexadecimal references with or without `;`, the Windows-1252 remapping and the invalid
/// code points exactly as CPython handles them. Tables: [`crate::html_entities`].
///
/// Pattern (as in CPython): `&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\f <&#;]{1,32};?)`.
pub fn html_unescape(s: &str) -> String {
    use crate::html_entities::{INVALID_CHARREFS, INVALID_CODEPOINTS, NAMED};
    if !s.contains('&') {
        return s.to_string();
    }
    let named = |name: &str| NAMED.binary_search_by(|(k, _)| (*k).cmp(name)).ok().map(|i| NAMED[i].1);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(num) = after.strip_prefix('#') {
            // numeric reference
            let (digits, radix) = match num.strip_prefix(['x', 'X']) {
                Some(hex) => (hex, 16),
                None => (num, 10),
            };
            let len = digits.bytes().take_while(|b| if radix == 16 { b.is_ascii_hexdigit() } else { b.is_ascii_digit() }).count();
            if len == 0 {
                out.push('&');
                rest = after;
                continue;
            }
            // Arbitrarily long numbers: saturate (everything above 0x10FFFF is U+FFFD anyway)
            let n = digits[..len]
                .bytes()
                .fold(0u32, |acc, b| acc.saturating_mul(radix).saturating_add((b as char).to_digit(radix).unwrap_or(0)));
            let mut tail = &digits[len..];
            tail = tail.strip_prefix(';').unwrap_or(tail);
            if let Ok(k) = INVALID_CHARREFS.binary_search_by(|(c, _)| c.cmp(&n)) {
                out.push(INVALID_CHARREFS[k].1);
            } else if (0xD800..=0xDFFF).contains(&n) || n > 0x10FFFF {
                out.push('\u{FFFD}');
            } else if INVALID_CODEPOINTS.binary_search(&n).is_err()
                && let Some(c) = char::from_u32(n)
            {
                out.push(c);
            }
            rest = tail;
            continue;
        }
        // named reference: up to 32 characters, then an optional `;`
        let mut end = 0usize;
        for (count, (pos, c)) in after.char_indices().enumerate() {
            if count == 32 || matches!(c, '\t' | '\n' | '\u{c}' | ' ' | '<' | '&' | '#' | ';') {
                break;
            }
            end = pos + c.len_utf8();
        }
        if end == 0 {
            out.push('&');
            rest = after;
            continue;
        }
        if after[end..].starts_with(';') {
            end += 1;
        }
        let name = &after[..end];
        if let Some(v) = named(name) {
            out.push_str(v);
        } else {
            // longest prefix that is a (legacy, semicolon-less) name; at least two characters
            let cuts: Vec<usize> = name.char_indices().map(|(p, _)| p).collect();
            let hit = cuts.iter().skip(2).rev().find_map(|&cut| named(&name[..cut]).map(|v| (v, cut)));
            match hit {
                Some((v, cut)) => {
                    out.push_str(v);
                    out.push_str(&name[cut..]);
                }
                None => {
                    out.push('&');
                    out.push_str(name);
                }
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Audit PR-123: a link below the root must not lead out of it; a root that is itself a link
    /// keeps working; a missing file is left to the caller's open.
    #[test]
    fn readable_within_follows_links() {
        let tmp = std::env::temp_dir().join(format!("plcore-within-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (root, outside) = (tmp.join("media"), tmp.join("outside"));
        std::fs::create_dir_all(root.join("2024")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("2024").join("a.pdf"), b"inside").unwrap();
        std::fs::write(outside.join("secret.txt"), b"outside").unwrap();

        let p = safe_join(&root, "2024/a.pdf").unwrap();
        assert!(is_within(&root, &p).unwrap());
        assert!(readable_within(&root, &p));
        let missing = root.join("nope.pdf");
        assert!(is_within(&root, &missing).is_err());
        assert!(readable_within(&root, &missing), "a missing file is reported by the caller's open");

        let linked_root = tmp.join("media-link");
        if link_dir(&root, &linked_root) {
            assert!(
                readable_within(&linked_root, &safe_join(&linked_root, "2024/a.pdf").unwrap()),
                "a linked media root must keep working"
            );
        } else {
            eprintln!("cannot create directory links here, skipping the linked-root part");
        }
        if link_dir(&outside, &root.join("evil")) {
            let p = safe_join(&root, "evil/secret.txt").unwrap();
            assert!(std::fs::read(&p).is_ok(), "the link itself resolves");
            assert!(!is_within(&root, &p).unwrap());
            assert!(!readable_within(&root, &p));
        } else {
            eprintln!("cannot create directory links here, skipping the escaping-link part");
        }
        // remove the links first so that nothing outside is touched
        for l in [root.join("evil"), linked_root] {
            let _ = std::fs::remove_dir(&l);
            let _ = std::fs::remove_file(&l);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// W-N4: like Django incl. `html.unescape` (this was previously missing in pl-documents-write).
    #[test]
    fn sanitize_file_name_like_django() {
        assert_eq!(sanitize_file_name("C:\\x\\a&amp;b.pdf").as_deref(), Some("a&b.pdf"));
        assert_eq!(sanitize_file_name("Rechnung &#228;&#x41;.pdf").as_deref(), Some("Rechnung äA.pdf"));
        assert_eq!(sanitize_file_name("a&unknown;b").as_deref(), Some("a&unknown;b"));
        assert_eq!(sanitize_file_name("../.."), None);
        assert_eq!(sanitize_file_name("x/&#46;&#46;"), None);
        assert_eq!(sanitize_file_name("dir/file\u{0}.txt").as_deref(), Some("file.txt"));
    }

    /// PR-256: same results as CPython 3.12 `html.unescape` (expected values generated with it).
    #[test]
    fn html_unescape_like_cpython() {
        let cases: &[(&str, &str)] = &[
            ("a&amp;b", "a&b"),
            ("&ampx", "&x"),
            ("&amp", "&"),
            ("&notit;", "\u{ac}it;"),
            ("&notin;", "\u{2209}"),
            ("&copy 2020", "\u{a9} 2020"),
            ("&eacute;t&eacute", "\u{e9}t\u{e9}"),
            ("&#x80;", "\u{20ac}"),
            ("&#128;", "\u{20ac}"),
            ("&#0;", "\u{fffd}"),
            ("&#xD800;", "\u{fffd}"),
            ("&#x110000;", "\u{fffd}"),
            ("&#99999999999999999999;", "\u{fffd}"),
            ("&#1;", ""),
            ("&#x7f;", ""),
            ("&#65", "A"),
            ("&#x41g", "Ag"),
            ("&#;", "&#;"),
            ("&#x;", "&#x;"),
            ("&unknown;", "&unknown;"),
            ("&;", "&;"),
            ("& b", "& b"),
            ("&&amp;", "&&"),
            ("&NotEqualTilde;", "\u{2242}\u{338}"),
            ("&fjlig;", "fj"),
            ("x&hearts;y", "x\u{2665}y"),
            ("&lt;script&gt;", "<script>"),
            ("&AMP;&LT", "&<"),
            ("&abcdefghijklmnopqrstuvwxyzabcdefghij;", "&abcdefghijklmnopqrstuvwxyzabcdefghij;"),
            ("&nbsp;&nbsp", "\u{a0}\u{a0}"),
            ("&#X41;", "A"),
            ("&#xfdd0;", ""),
            ("&#11;", ""),
            ("&ThickSpace;", "\u{205f}\u{200a}"),
            ("&\u{e9}amp;", "&\u{e9}amp;"),
            ("&ampamp;", "&amp;"),
            ("&lta", "<a"),
            ("&#38;amp;", "&amp;"),
            ("&#x0D;", "\u{d}"),
            ("&#13;", "\u{d}"),
            ("&am", "&am"),
            ("&a", "&a"),
            ("&#x1F600;", "\u{1f600}"),
            ("&#9;x", "\u{9}x"),
            ("&notin", "\u{ac}in"),
            ("&xnotin;", "&xnotin;"),
            ("R&#228;&#x41;", "R\u{e4}A"),
            ("&#x41", "A"),
            ("&#0065;", "A"),
            ("&aacute", "\u{e1}"),
            ("&Aacute;", "\u{c1}"),
            ("&abcdefghijklmnopqrstuvwxyzabcdef;", "&abcdefghijklmnopqrstuvwxyzabcdef;"),
            ("&abcdefghijklmnopqrstuvwxyzabcdefg;", "&abcdefghijklmnopqrstuvwxyzabcdefg;"),
            ("&amp\u{e9}", "&\u{e9}"),
            ("&copy\u{9}x", "\u{a9}\u{9}x"),
        ];
        for (input, want) in cases {
            assert_eq!(html_unescape(input), *want, "{input:?}");
        }
        // the tables are sorted (binary search)
        assert!(crate::html_entities::NAMED.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(crate::html_entities::INVALID_CHARREFS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(crate::html_entities::INVALID_CODEPOINTS.windows(2).all(|w| w[0] < w[1]));
        // names and the path protection: a decoded separator still only yields the base name
        assert_eq!(sanitize_file_name("Caf&eacute; &copy 2020.pdf").as_deref(), Some("Caf\u{e9} \u{a9} 2020.pdf"));
        assert_eq!(sanitize_file_name("a&sol;..&sol;b&bsol;c.pdf").as_deref(), Some("c.pdf"));
        assert_eq!(sanitize_file_name("x&sol;&period;&period;"), None);
    }

    #[test]
    fn normalizes_and_stays_in_root() {
        let r = Path::new("/m/originals");
        assert_eq!(safe_join(r, "a//b/./c.pdf"), Some(r.join("a").join("b").join("c.pdf")));
        assert_eq!(safe_join(r, "2020/./a/../b.pdf"), Some(r.join("2020").join("b.pdf")));
        assert_eq!(safe_join(r, ""), Some(r.to_path_buf()));
        for bad in ["../x", "a/../../x", "/etc/passwd", "x\0y", "../../etc/passwd"] {
            assert_eq!(safe_join(r, bad), None, "{bad:?}");
        }
    }

    /// C-N1: `\` is a separator exactly on Windows, like `pathlib`; legacy names from the
    /// Windows reference remain findable.
    #[test]
    fn backslash_platform_like_pathlib() {
        let r = Path::new("/m/originals");
        if cfg!(windows) {
            assert_eq!(safe_join(r, "ACME Corp\\2019\\a.pdf"), Some(PathBuf::from("/m/originals/ACME Corp/2019/a.pdf")));
            assert_eq!(safe_join(r, "a\\..\\b.pdf"), Some(PathBuf::from("/m/originals/b.pdf")));
            for bad in ["..\\x", "\\\\srv\\x", "C:\\x", "a/C:x", "a\\.. \\..\\x", "a/.../b"] {
                assert_eq!(safe_join(r, bad), None, "{bad:?}");
            }
            assert!(same_rel("a\\b.pdf", "a/./b.pdf"));
        } else {
            // PosixPath: a single file name, no reinterpretation within the root
            assert_eq!(safe_join(r, "a\\..\\b.pdf"), Some(r.join("a\\..\\b.pdf")));
            assert_eq!(safe_join(r, "..\\x"), Some(r.join("..\\x")));
            assert!(!same_rel("a\\b.pdf", "a/./b.pdf"));
        }
    }

    /// Security review 2026-11-19 F12: parts that Win32 reinterprets (stream `name:stream`, drive
    /// in the middle of the path, device names also with an extension, dot/space at the end) are rejected
    /// by `safe_join` on Windows. On Linux these are ordinary names (PosixPath, upstream parity).
    #[test]
    fn windows_reserved_components() {
        let r = Path::new("/m/originals");
        let cases = [
            "a/x.pdf:strom",
            "x.pdf:Zone.Identifier:$DATA",
            "a/b:c/d.pdf",
            "CON",
            "a/nul.pdf",
            "Com1.txt",
            "LPT9",
            "aux .tar.gz",
            "conin$",
            "a/b./c.pdf",
            "a/b /c.pdf",
            "x.pdf.",
            "x.pdf ",
        ];
        for bad in cases {
            let got = safe_join(r, bad);
            if cfg!(windows) {
                assert_eq!(got, None, "{bad:?}");
            } else {
                assert!(got.is_some_and(|p| p.starts_with(r)), "{bad:?}");
            }
        }
        // normal names that merely look similar stay valid
        for ok in ["console.pdf", "COM10.pdf", "nuller/a.pdf", "LPT.pdf", "a.b/c d.pdf", ".hidden"] {
            assert!(safe_join(r, ok).is_some(), "{ok:?}");
        }
    }

    #[test]
    fn device_names_and_sanitize() {
        for d in ["CON", "con.pdf", "PRN", "AUX", "NUL.tar.gz", "COM1", "com9.x", "LPT1", "lpt5 .txt", "CONOUT$"] {
            assert!(is_windows_device_name(d), "{d:?}");
        }
        for n in ["CONS", "COM10", "COMA", "LPT", "xnul", "nul_", ""] {
            assert!(!is_windows_device_name(n), "{n:?}");
        }
        assert_eq!(sanitize_component("C:start.bat", "document"), "C_start.bat");
        assert_eq!(sanitize_component("x.pdf:strom", "document"), "x.pdf_strom");
        assert_eq!(sanitize_component("a/b\\c", "document"), "a_b_c");
        assert_eq!(sanitize_component("CON.pdf", "document"), "_CON.pdf");
        assert_eq!(sanitize_component("ok. ", "document"), "ok");
        assert_eq!(sanitize_component("...", "x"), "x");
        assert_eq!(sanitize_component("Rechnung März.pdf", "d"), "Rechnung März.pdf");
        // Result is a single, inconspicuous part everywhere
        for n in ["C:start.bat", "D:..\\x", "\\\\server\\share\\f.pdf", "/etc/passwd", "nul", "a:b", " . "] {
            let s = sanitize_component(n, "document");
            assert!(!is_windows_reserved_component(&s), "{n:?} -> {s:?}");
            assert!(safe_join(r_root(), &s).is_some_and(|p| p.parent() == Some(r_root())), "{n:?} -> {s:?}");
        }
    }

    fn r_root() -> &'static Path {
        Path::new("/m/originals")
    }
}
