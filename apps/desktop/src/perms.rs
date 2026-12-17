//! Permissions of the desktop data (security review M4).
//!
//! The data directory contains all originals, the database, `desktop.toml` (DB password,
//! `SECRET_KEY`) and logs. On multi-user machines only the owning user may read it:
//!
//! - **Unix:** all directories `0700`, private files `0600` (independent of the umask).
//! - **Windows:** once, a protected ACL on the root directory – inheritance from the
//!   parent folder is cut, the only entry is "current user: full access", inherited by all
//!   subfolders/files (`icacls /inheritance:r /grant:r *<SID>:(OI)(CI)F`). Files
//!   below it (also `desktop.toml`, `run/initdb.pw`, logs, `pgdata`) inherit that. PostgreSQL runs with
//!   a restricted token of the **same** user (pg_ctl) and thereby keeps access
//!   (smoke test D1). Administrators can take ownership, as anywhere on Windows.
//! - **Location:** if `PAPERRUST_DESKTOP_HOME` lies outside the user's own profile (`%LOCALAPPDATA%`,
//!   `%USERPROFILE%` or `$HOME`), a warning is issued – shared permissions are more likely there.

use std::path::{Path, PathBuf};

use crate::paths::Os;

/// Creates `dir` (recursively); on Unix with `0700` – even if it already exists.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Warning if `home` lies outside the user's own profile (`None` = fine).
pub fn location_warning(os: Os, home: &Path, get: impl Fn(&str) -> Option<String>) -> Option<String> {
    let roots: Vec<PathBuf> = match os {
        Os::Windows => {
            ["LOCALAPPDATA", "USERPROFILE"].iter().filter_map(|k| get(k)).filter(|v| !v.trim().is_empty()).map(PathBuf::from).collect()
        }
        Os::MacOs | Os::Unix => get("HOME").filter(|v| !v.trim().is_empty()).map(PathBuf::from).into_iter().collect(),
    };
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if os == Os::Windows { s.to_lowercase() } else { s }
    };
    let h = norm(home);
    let inside = roots.iter().any(|r| {
        let r = norm(r);
        !r.is_empty() && (h == r || h.starts_with(&format!("{r}/")))
    });
    (!inside).then(|| {
        format!(
            "Datenverzeichnis {} liegt außerhalb des eigenen Benutzerprofils – andere Konten auf diesem Rechner könnten Dokumente, Datenbank und Schlüssel lesen. Empfohlen: Standardort (ohne PAPERRUST_DESKTOP_HOME).",
            home.display()
        )
    })
}

/// SID of the logged-in user from `whoami /user /fo csv /nh` (`"machine\name","S-1-5-21-…"`).
pub fn parse_whoami_sid(out: &str) -> Option<String> {
    out.lines()
        .flat_map(|l| l.split(','))
        .map(|f| f.trim().trim_matches('"'))
        .find(|f| f.starts_with("S-1-") && f.len() > 4 && f.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'S'))
        .map(str::to_string)
}

/// `icacls` arguments for "current user only, inherited, inheritance from above cut".
pub fn icacls_args(dir: &Path, sid: &str) -> Vec<std::ffi::OsString> {
    vec![dir.as_os_str().to_owned(), "/inheritance:r".into(), "/grant:r".into(), format!("*{sid}:(OI)(CI)F").into(), "/Q".into()]
}

#[cfg(windows)]
fn hidden(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Text of an `icacls /save` file (UTF-16LE without BOM, or UTF-8 in tests) → the DACL in SDDL
/// form (`D:…`, without a following SACL), `None` if there is none.
pub fn sddl_dacl(saved: &[u8]) -> Option<String> {
    let (pairs, odd) = saved.as_chunks::<2>();
    // UTF-16LE of mostly ASCII text: (nearly) every second byte is zero.
    let text = if !pairs.is_empty() && odd.is_empty() && pairs.iter().filter(|p| p[1] == 0).count() * 2 >= pairs.len() {
        let units: Vec<u16> = pairs.iter().map(|p| u16::from_le_bytes(*p)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(saved).into_owned()
    };
    let line = text.lines().map(|l| l.trim_start_matches('\u{feff}').trim()).find(|l| l.starts_with("D:"))?;
    // "D:<flags>(ace)(ace)…S:<sacl>" – the SACL part does not matter here.
    let end = line.find(")S:").map_or(line.len(), |i| i + 1);
    Some(line[..end].to_string())
}

/// Does the DACL (SDDL, from [`sddl_dacl`]) give access to nobody but `own_sid`?
///
/// Required: inheritance from the parent folder cut (`P`), an allow entry for `own_sid`, and no
/// entry at all for any other account. SYSTEM and the Administrators group are tolerated (an
/// elevated process gets them from its default DACL; both reach every folder anyway, module doc).
/// The built-in Administrator account appears as the alias `LA` in SDDL.
pub fn dacl_is_private(dacl: &str, own_sid: &str) -> bool {
    let Some(rest) = dacl.strip_prefix("D:") else { return false };
    let (flags, aces) = match rest.find('(') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if !flags.contains('P') {
        return false;
    }
    let is_own = |t: &str| t.eq_ignore_ascii_case(own_sid) || (t == "LA" && own_sid.ends_with("-500"));
    let tolerated = |t: &str| matches!(t, "SY" | "BA" | "S-1-5-18" | "S-1-5-32-544");
    let mut own_allowed = false;
    for ace in aces.split(')').map(|a| a.trim_start_matches('(')).filter(|a| !a.is_empty()) {
        let f: Vec<&str> = ace.split(';').collect();
        if f.len() < 6 {
            return false;
        }
        let (kind, trustee) = (f[0], f[5]);
        if is_own(trustee) {
            own_allowed |= kind == "A";
        } else if !tolerated(trustee) {
            return false;
        }
    }
    own_allowed
}

#[cfg(windows)]
mod win {
    use std::io::Error;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn run(mut cmd: Command, what: &str) -> std::io::Result<std::process::Output> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        super::hidden(&mut cmd);
        let out = cmd.output()?;
        if out.status.success() {
            Ok(out)
        } else {
            Err(Error::other(format!("{what} ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim())))
        }
    }

    pub fn current_sid() -> std::io::Result<String> {
        let mut who = Command::new("whoami");
        who.args(["/user", "/fo", "csv", "/nh"]);
        let out = run(who, "whoami")?;
        super::parse_whoami_sid(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| Error::other("SID des Benutzers nicht lesbar"))
    }

    /// DACL of `dir` itself in SDDL form (`icacls /save` writes it language-independently).
    pub fn read_dacl(dir: &Path) -> std::io::Result<String> {
        use rand::distributions::{Alphanumeric, DistString};
        let tmp = std::env::temp_dir().join(format!(
            "paperrust-acl-{}-{}.txt",
            std::process::id(),
            Alphanumeric.sample_string(&mut rand::thread_rng(), 12)
        ));
        let mut ic = Command::new("icacls");
        ic.arg(dir).arg("/save").arg(&tmp).arg("/Q");
        let res = run(ic, "icacls /save").and_then(|_| std::fs::read(&tmp));
        let _ = std::fs::remove_file(&tmp);
        super::sddl_dacl(&res?).ok_or_else(|| Error::other("Zugriffsliste nicht lesbar"))
    }

    pub fn grant_only(dir: &Path, sid: &str) -> std::io::Result<()> {
        let mut ic = Command::new("icacls");
        ic.args(super::icacls_args(dir, sid));
        run(ic, "icacls").map(|_| ())
    }

    /// Drop every explicit entry on `dir` and everything below it (back to pure inheritance).
    pub fn reset_tree(dir: &Path) -> std::io::Result<()> {
        let mut ic = Command::new("icacls");
        ic.arg(dir).args(["/reset", "/T", "/C", "/Q"]);
        run(ic, "icacls /reset").map(|_| ())
    }
}

/// Make the root directory accessible only to the current user (Windows: ACL, Unix: 0700).
///
/// Windows: `/inheritance:r /grant:r` only removes inherited entries and replaces the user's own
/// explicit ones – explicit entries of **other** accounts (a folder that was shared on purpose, a
/// portable folder taken over) survive it. So the result is read back; if anyone else is still
/// listed, all explicit entries of the folder and its content are dropped (`icacls /reset /T`) and
/// the protected ACL is set again. If the folder is still not private after that, this is an error
/// with the reason (audit PR-079) – never a silent "protected".
pub fn protect_home(home: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let sid = win::current_sid()?;
        win::grant_only(home, &sid)?;
        if dacl_is_private(&win::read_dacl(home)?, &sid) {
            return Ok(());
        }
        // Foreign explicit entries. The folder was open to those accounts already, so the short
        // moment with the parent's inherited rights between the two calls widens nothing.
        win::reset_tree(home)?;
        win::grant_only(home, &sid)?;
        if dacl_is_private(&win::read_dacl(home)?, &sid) {
            Ok(())
        } else {
            Err(std::io::Error::other(
                "andere Konten haben weiterhin Zugriffsrechte auf den Ordner (Zugriffsliste ließ sich nicht bereinigen)",
            ))
        }
    }
    #[cfg(not(windows))]
    {
        create_private_dir(home)
    }
}

/// Check on every start that `home` is private and repair it if not (`Ok(true)` = had to be
/// repaired). Unlike a stored "done once" flag this also holds after the data directory was moved,
/// copied or pointed elsewhere (`PAPERRUST_DESKTOP_HOME`), and it covers the remote mode, which has
/// no supervisor (audit PR-079, PR-413). Windows: two short tool calls when everything is fine.
pub fn ensure_private(home: &Path) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        let sid = win::current_sid()?;
        if dacl_is_private(&win::read_dacl(home)?, &sid) {
            return Ok(false);
        }
        protect_home(home).map(|()| true)
    }
    #[cfg(not(windows))]
    {
        create_private_dir(home).map(|()| false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn warns_outside_profile() {
        let w = env(&[("LOCALAPPDATA", r"C:\Users\a\AppData\Local"), ("USERPROFILE", r"C:\Users\a")]);
        assert_eq!(location_warning(Os::Windows, Path::new(r"C:\Users\a\AppData\Local\PaperRust"), &w), None);
        assert_eq!(location_warning(Os::Windows, Path::new(r"c:\users\A\Dokumente\pr"), &w), None);
        assert!(location_warning(Os::Windows, Path::new(r"D:\PaperRust"), &w).is_some());
        assert!(location_warning(Os::Windows, Path::new(r"C:\Users\ab\x"), &w).is_some());
        assert!(location_warning(Os::Windows, Path::new(r"C:\Users\Public\PaperRust"), &w).is_some());
        let u = env(&[("HOME", "/home/a")]);
        assert_eq!(location_warning(Os::Unix, Path::new("/home/a/.local/share/paperrust"), &u), None);
        assert!(location_warning(Os::Unix, Path::new("/srv/paperrust"), &u).is_some());
        assert!(location_warning(Os::MacOs, Path::new("/tmp/x"), env(&[])).is_some());
    }

    #[test]
    fn whoami_and_icacls() {
        assert_eq!(parse_whoami_sid("\"pc\\jane\",\"S-1-5-21-1-2-3-1001\"\r\n").as_deref(), Some("S-1-5-21-1-2-3-1001"));
        assert_eq!(parse_whoami_sid("Zugriff verweigert"), None);
        let a: Vec<String> = icacls_args(Path::new(r"C:\d"), "S-1-5-21-9").iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(a[1..], ["/inheritance:r", "/grant:r", "*S-1-5-21-9:(OI)(CI)F", "/Q"]);
    }

    #[test]
    fn sddl_reading_and_verdict() {
        let own = "S-1-5-21-1-2-3-1001";
        // `icacls /save`: UTF-16LE without BOM, first line the name, second the SDDL
        let utf16: Vec<u8> = format!("home\r\nD:PAI(A;OICI;FA;;;{own})\r\n").encode_utf16().flat_map(u16::to_le_bytes).collect();
        let dacl = sddl_dacl(&utf16).unwrap();
        assert_eq!(dacl, format!("D:PAI(A;OICI;FA;;;{own})"));
        assert!(dacl_is_private(&dacl, own));
        assert_eq!(sddl_dacl(b"home\r\nD:P(A;;FA;;;SY)S:AI(AU;SA;FA;;;WD)\r\n").as_deref(), Some("D:P(A;;FA;;;SY)"));
        assert_eq!(sddl_dacl(b"home\r\n"), None);

        // SYSTEM and Administrators next to the user are tolerated
        assert!(dacl_is_private(&format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{own})"), own));
        // PR-079: an explicit entry of another account survives /inheritance:r /grant:r
        assert!(!dacl_is_private(&format!("D:PAI(A;OICI;FA;;;{own})(A;OICI;0x1200a9;;;S-1-5-21-1-2-3-1002)"), own));
        assert!(!dacl_is_private(&format!("D:PAI(A;OICI;FA;;;{own})(A;OICI;0x1200a9;;;BU)"), own));
        assert!(!dacl_is_private(&format!("D:PAI(A;OICI;FA;;;{own})(A;;FR;;;WD)"), own));
        // inheritance not cut, own entry missing or only denied, broken text
        assert!(!dacl_is_private(&format!("D:AI(A;OICIID;FA;;;{own})"), own));
        assert!(!dacl_is_private("D:P(A;OICI;FA;;;SY)", own));
        assert!(!dacl_is_private(&format!("D:P(D;OICI;FA;;;{own})"), own));
        assert!(!dacl_is_private("D:P", own));
        assert!(!dacl_is_private(&format!("D:P(A;OICI;FA;{own})"), own));
        assert!(!dacl_is_private("", own));
        // built-in Administrator account: SDDL alias LA
        assert!(dacl_is_private("D:P(A;OICI;FA;;;LA)", "S-1-5-21-1-2-3-500"));
        assert!(!dacl_is_private("D:P(A;OICI;FA;;;LA)", own));
    }

    /// PR-079 / PR-413: a folder that carries an explicit entry of another account (here the
    /// well-known group "Users", S-1-5-32-545) is private afterwards – on the folder and below it.
    #[cfg(windows)]
    #[test]
    fn protect_removes_foreign_explicit_entries() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        create_private_dir(&home.join("media")).unwrap();
        std::fs::write(home.join("media").join("doc.pdf"), b"x").unwrap();
        let grant = |p: &Path, spec: &str| {
            let st = std::process::Command::new("icacls").arg(p).args(["/grant", spec, "/Q"]).output().unwrap();
            assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        };
        grant(&home, "*S-1-5-32-545:(OI)(CI)RX");
        grant(&home.join("media").join("doc.pdf"), "*S-1-5-32-545:R");
        let sid = win::current_sid().unwrap();
        assert!(!dacl_is_private(&win::read_dacl(&home).unwrap(), &sid));

        assert!(ensure_private(&home).unwrap(), "had to repair");
        assert!(dacl_is_private(&win::read_dacl(&home).unwrap(), &sid), "{}", win::read_dacl(&home).unwrap());
        for p in [home.join("media"), home.join("media").join("doc.pdf")] {
            let d = win::read_dacl(&p).unwrap();
            assert!(!d.contains(";BU)") && !d.contains("S-1-5-32-545"), "{p:?}: {d}");
        }
        // second start: nothing to do
        assert!(!ensure_private(&home).unwrap());
        // a fresh folder (remote mode, first start) becomes private as well
        let fresh = dir.path().join("fresh");
        create_private_dir(&fresh).unwrap();
        assert!(ensure_private(&fresh).unwrap());
        assert!(dacl_is_private(&win::read_dacl(&fresh).unwrap(), &sid));
    }

    /// Real permissions: Unix 0700/0600; Windows exactly one (inheritable) entry for the user.
    #[test]
    fn protect_real_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        create_private_dir(&home.join("media")).unwrap();
        protect_home(&home).unwrap();
        crate::config::write_private(&home.join("secret.toml"), b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&home), 0o700);
            assert_eq!(mode(&home.join("media")), 0o700);
            assert_eq!(mode(&home.join("secret.toml")), 0o600);
        }
        #[cfg(windows)]
        {
            for p in [home.clone(), home.join("media"), home.join("secret.toml")] {
                let out = std::process::Command::new("icacls").arg(&p).output().unwrap();
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                // Output: "<path> <ACE>\n<indentation><ACE>…\n\n<status line>" – ACE lines contain ":(".
                let aces: Vec<&str> = text.lines().filter(|l| l.contains(":(")).collect();
                // An elevated process (e.g. the GitHub Windows runner) additionally gets SYSTEM and
                // Administrators from its default DACL; both can reach every folder anyway (module doc).
                // Every other entry – Users, Everyone, other accounts – must be gone.
                let principal = |l: &str| {
                    let ace = l.trim_start().strip_prefix(&*p.to_string_lossy()).unwrap_or(l).trim_start().to_string();
                    ace.split(":(").next().unwrap_or("").to_string()
                };
                let admin_or_system =
                    |n: &str| n.ends_with("\\SYSTEM") || n.ends_with("\\Administrators") || n.ends_with("\\Administratoren");
                let own: Vec<&&str> = aces.iter().filter(|l| !admin_or_system(&principal(l))).collect();
                assert_eq!(own.len(), 1, "{p:?}: {text}");
                assert!(own[0].contains("(F)"), "{text}");
            }
        }
    }
}
