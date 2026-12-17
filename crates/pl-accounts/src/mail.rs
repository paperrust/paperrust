//! Email delivery via SMTP with the upstream settings.
//!
//! upstream: src/paperless/settings/__init__.py@v3.4.2 (`EMAIL_HOST`, `EMAIL_PORT`,
//! `EMAIL_HOST_USER`, `EMAIL_HOST_PASSWORD`, `EMAIL_USE_TLS`, `EMAIL_USE_SSL`,
//! `DEFAULT_FROM_EMAIL`, `EMAIL_TIMEOUT = 30`), django/core/mail/backends/smtp.py@5.2
//! (`open`: SSL or STARTTLS, `login`), django/core/mail/message.py (`EmailMessage.message`:
//! header order Content-Type, MIME-Version, Content-Transfer-Encoding, Subject, From,
//! To, Date, Message-ID). No `EMAIL_CERTIFICATE_FILE`/client certificate (contract, KD).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::settings::Settings;

/// A text mail.
#[derive(Debug, Clone)]
pub struct Mail {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub body: String,
}

/// Subject of an account mail with the configured prefix (PR-367).
///
/// `PAPERRUST_EMAIL_SUBJECT_PREFIX` (environment or a value saved in the UI, read at send time)
/// replaces the bracketed site name allauth puts in front (`[<site name>] `). Not set: unchanged
/// `[<site name>] <subject>`. Set to an empty text: no prefix.
pub fn prefixed_subject(site_name: &str, subject: &str) -> String {
    prefixed_subject_with(pl_core::config::var("PAPERRUST_EMAIL_SUBJECT_PREFIX").as_deref(), site_name, subject)
}

/// [`prefixed_subject`] for a given setting value. A prefix that does not end in white space gets
/// one space (environment files often drop the trailing blank of `[Name] `).
pub fn prefixed_subject_with(prefix: Option<&str>, site_name: &str, subject: &str) -> String {
    match prefix {
        None => format!("[{site_name}] {subject}"),
        Some(p) if p.trim().is_empty() => subject.to_string(),
        Some(p) if p.ends_with(char::is_whitespace) => format!("{p}{subject}"),
        Some(p) => format!("{p} {subject}"),
    }
}

/// Longest accepted SMTP reply line (RFC 5321 4.5.3.1.5 allows 512 octets; some slack).
const MAX_REPLY_LINE: usize = 2048;
/// Upper bounds for one (multi-line) SMTP reply.
const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_REPLY_LINES: usize = 256;

fn is_line_break_or_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Can `addr` be written into an SMTP command (`RCPT TO:<…>`) and a header line without leaving
/// them (PR-361)? No control characters or line breaks anywhere, no angle brackets, exactly the
/// shape `local@domain`: the domain consists of letters, digits, `-`, `.` (or an address literal
/// `[…]`), the local part is either unquoted without blanks/quotes or a complete quoted string
/// in which `"` and `\` only occur escaped. This is a transport guard on top of the form
/// validation (`pl_auth_api::http::is_valid_email`), not a replacement for it.
pub fn address_is_safe(addr: &str) -> bool {
    if addr.is_empty() || addr.chars().any(|c| is_line_break_or_control(c) || c == '<' || c == '>') {
        return false;
    }
    let Some((local, domain)) = addr.rsplit_once('@') else { return false };
    if local.is_empty() || domain.is_empty() {
        return false;
    }
    if !domain.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '[' | ']' | ':')) {
        return false;
    }
    if local.starts_with('"') {
        if local.len() < 2 || !local.ends_with('"') {
            return false;
        }
        let mut escaped = false;
        for c in local[1..local.len() - 1].chars() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                return false;
            }
        }
        !escaped
    } else {
        !local.chars().any(|c| c.is_whitespace() || c == '"')
    }
}

/// Header value on one line: control characters and line breaks become blanks.
fn one_line(v: &str) -> String {
    v.chars().map(|c| if is_line_break_or_control(c) { ' ' } else { c }).collect()
}

fn encode_header(v: &str) -> String {
    let v = one_line(v);
    if v.is_ascii() { v } else { format!("=?utf-8?b?{}?=", base64::engine::general_purpose::STANDARD.encode(v.as_bytes())) }
}

/// RFC 5322 message like `EmailMessage.message().as_bytes(linesep="\r\n")`.
pub fn render(m: &Mail, date: chrono::DateTime<chrono::Utc>, msgid: &str) -> String {
    let (cte, body) = if m.body.is_ascii() { ("7bit", m.body.clone()) } else { ("8bit", m.body.clone()) };
    let body = body.replace("\r\n", "\n").replace('\n', "\r\n");
    // SMTP dot-stuffing
    let body =
        body.split("\r\n").map(|l| if l.starts_with('.') { format!(".{l}") } else { l.to_string() }).collect::<Vec<_>>().join("\r\n");
    format!(
        "Content-Type: text/plain; charset=\"utf-8\"\r\nMIME-Version: 1.0\r\nContent-Transfer-Encoding: {cte}\r\nSubject: {}\r\nFrom: {}\r\nTo: {}\r\nDate: {}\r\nMessage-ID: \r\n <{msgid}>\r\n\r\n{body}\r\n",
        encode_header(&m.subject),
        one_line(&m.from),
        one_line(&m.to),
        date.format("%a, %d %b %Y %H:%M:%S -0000"),
    )
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// One SMTP reply (all continuation lines). Line length, line count and total size are bounded
/// while reading (PR-364), so a misbehaving server cannot make this process buffer its output.
async fn reply<S: AsyncRead + Unpin>(r: &mut BufReader<S>) -> Result<(u16, String), String> {
    let mut all = String::new();
    let mut lines = 0usize;
    loop {
        let mut raw = Vec::new();
        let n = (&mut *r).take(MAX_REPLY_LINE as u64 + 1).read_until(b'\n', &mut raw).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("connection closed".into());
        }
        if raw.len() > MAX_REPLY_LINE {
            return Err("SMTP reply line too long".into());
        }
        lines += 1;
        if lines > MAX_REPLY_LINES || all.len() + raw.len() > MAX_REPLY_BYTES {
            return Err("SMTP reply too large".into());
        }
        let line = String::from_utf8_lossy(&raw);
        all.push_str(&line);
        if line.len() < 4 || line.as_bytes()[3] != b'-' {
            let code = line.get(..3).and_then(|c| c.parse().ok()).ok_or("bad reply")?;
            return Ok((code, all));
        }
    }
}

async fn cmd<S: AsyncRead + AsyncWrite + Unpin>(s: &mut BufReader<S>, line: &str, expect: &[u16]) -> Result<String, String> {
    s.get_mut().write_all(format!("{line}\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
    let (code, text) = reply(s).await?;
    if expect.contains(&code) { Ok(text) } else { Err(format!("SMTP {code}")) }
}

fn tls_connector() -> tokio_rustls::TlsConnector {
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    let cfg = tokio_rustls::rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

async fn session<S: Io>(stream: S, s: &Settings, m: &Mail, data: &str, starttls: bool) -> Result<(), String> {
    let mut r = BufReader::new(stream);
    let (code, _) = reply(&mut r).await?;
    if code != 220 {
        return Err(format!("SMTP greeting {code}"));
    }
    let ehlo = format!("EHLO {}", local_hostname());
    let caps = cmd(&mut r, &ehlo, &[250]).await?;
    if starttls {
        cmd(&mut r, "STARTTLS", &[220]).await?;
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(s.email_host.clone()).map_err(|e| e.to_string())?;
        let tls = tls_connector().connect(name, r.into_inner()).await.map_err(|e| e.to_string())?;
        return Box::pin(session_after_tls(tls, s, m, data)).await;
    }
    finish(&mut r, s, m, data, &caps).await
}

async fn session_after_tls<S: Io>(stream: S, s: &Settings, m: &Mail, data: &str) -> Result<(), String> {
    let mut r = BufReader::new(stream);
    let caps = cmd(&mut r, &format!("EHLO {}", local_hostname()), &[250]).await?;
    finish(&mut r, s, m, data, &caps).await
}

async fn finish<S: AsyncRead + AsyncWrite + Unpin>(
    r: &mut BufReader<S>,
    s: &Settings,
    m: &Mail,
    data: &str,
    caps: &str,
) -> Result<(), String> {
    if !s.email_host_user.is_empty() {
        let b64 = |v: &str| base64::engine::general_purpose::STANDARD.encode(v.as_bytes());
        let auth_line =
            caps.lines().find(|l| l[4.min(l.len())..].to_ascii_uppercase().starts_with("AUTH")).unwrap_or("").to_ascii_uppercase();
        if auth_line.contains("PLAIN") || !auth_line.contains("LOGIN") {
            let token = b64(&format!("\0{}\0{}", s.email_host_user, s.email_host_password));
            cmd(r, &format!("AUTH PLAIN {token}"), &[235]).await?;
        } else {
            cmd(r, "AUTH LOGIN", &[334]).await?;
            cmd(r, &b64(&s.email_host_user), &[334]).await?;
            cmd(r, &b64(&s.email_host_password), &[235]).await?;
        }
    }
    cmd(r, &format!("MAIL FROM:<{}>", m.from), &[250]).await?;
    cmd(r, &format!("RCPT TO:<{}>", m.to), &[250, 251]).await?;
    cmd(r, "DATA", &[354]).await?;
    r.get_mut().write_all(data.as_bytes()).await.map_err(|e| e.to_string())?;
    cmd(r, ".", &[250]).await?;
    let _ = cmd(r, "QUIT", &[221]).await;
    Ok(())
}

fn local_hostname() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "localhost".into()).to_lowercase()
}

/// `EmailMessage.send()` (error → exception → 500 in Django).
pub async fn send(s: &Settings, m: &Mail) -> Result<(), String> {
    // PR-361: nothing with a line break or outside the address shape reaches the SMTP dialogue
    if !address_is_safe(&m.to) {
        return Err("recipient address rejected".into());
    }
    if m.from.chars().any(is_line_break_or_control) {
        return Err("sender address rejected".into());
    }
    let now = chrono::Utc::now();
    let msgid = format!("{}{}.{}@{}", now.timestamp_millis() / 10, std::process::id(), rand::random::<u64>(), local_hostname());
    let data = render(m, now, &msgid);
    let addr = format!("{}:{}", s.email_host, s.email_port);
    let fut = async {
        let tcp = TcpStream::connect(&addr).await.map_err(|e| e.to_string())?;
        if s.email_use_ssl {
            let name = tokio_rustls::rustls::pki_types::ServerName::try_from(s.email_host.clone()).map_err(|e| e.to_string())?;
            let tls = tls_connector().connect(name, tcp).await.map_err(|e| e.to_string())?;
            session(tls, s, m, &data, false).await
        } else {
            session(tcp, s, m, &data, s.email_use_tls).await
        }
    };
    tokio::time::timeout(Duration::from_secs(30), fut).await.map_err(|_| "SMTP timeout".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-367: the configured subject prefix is used; without it the subject stays as before.
    #[test]
    fn subject_prefix_setting() {
        assert_eq!(prefixed_subject_with(None, "PaperRust", "Reset your password"), "[PaperRust] Reset your password");
        assert_eq!(prefixed_subject_with(Some("[Archiv] "), "PaperRust", "Hallo"), "[Archiv] Hallo");
        assert_eq!(prefixed_subject_with(Some("[Archiv]"), "PaperRust", "Hallo"), "[Archiv] Hallo");
        assert_eq!(prefixed_subject_with(Some(""), "PaperRust", "Hallo"), "Hallo");
        assert_eq!(prefixed_subject_with(Some("  "), "PaperRust", "Hallo"), "Hallo");
        // a line break in the setting cannot add a header: `render` folds header values onto one line
        let m = Mail {
            from: "a@x".into(),
            to: "b@y".into(),
            subject: prefixed_subject_with(Some("X\r\nBcc: c@z "), "S", "Hi"),
            body: "t".into(),
        };
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-08T07:22:19Z").unwrap().with_timezone(&chrono::Utc);
        let raw = render(&m, t, "1.2@h");
        assert!(!raw.contains("\r\nBcc:"), "{raw}");
    }

    #[test]
    fn message_layout() {
        let m = Mail { from: "a@x".into(), to: "b@y".into(), subject: "[PaperRust] Reset your password".into(), body: "Hi\n.dot".into() };
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-08T07:22:19Z").unwrap().with_timezone(&chrono::Utc);
        let r = render(&m, t, "1.2@h");
        assert!(r.starts_with("Content-Type: text/plain; charset=\"utf-8\"\r\nMIME-Version: 1.0\r\nContent-Transfer-Encoding: 7bit\r\nSubject: [PaperRust] Reset your password\r\nFrom: a@x\r\nTo: b@y\r\nDate: Sun, 08 Nov 2026 07:22:19 -0000\r\n"));
        assert!(r.ends_with("\r\n\r\nHi\r\n..dot\r\n"));
        assert_eq!(encode_header("Passwort zurücksetzen"), "=?utf-8?b?UGFzc3dvcnQgenVyw7xja3NldHplbg==?=");
    }

    /// PR-361: addresses that would leave the SMTP command or the header line are refused,
    /// regular, quoted and internationalised ones pass.
    #[test]
    fn address_guard() {
        for ok in [
            "a@example.invalid",
            "first.last+tag@sub.example.invalid",
            "\"quoted local\"@example.invalid",
            "\"a\\\"b\"@example.invalid",
            "user@bücher.example",
            "user@xn--bcher-kva.xn--p1ai",
            "user@[192.0.2.1]",
            "user@localhost",
        ] {
            assert!(address_is_safe(ok), "{ok}");
        }
        for bad in [
            "",
            "nope",
            "@example.invalid",
            "a@",
            "a@example.invalid\r\nRCPT TO:<x@evil.invalid>",
            "a@example.xn--\r\nDATA",
            "a@example.xn--x y",
            "\"a\r\nBcc: x@evil.invalid\"@example.invalid",
            "\"a\"> <\"b\"@example.invalid",
            "\"a\"b\"@example.invalid",
            "\"a\\\"@example.invalid",
            "a b@example.invalid",
            "a@exa mple.invalid",
            "a\u{2028}@example.invalid",
            "a\0@example.invalid",
            "<a@example.invalid>",
        ] {
            assert!(!address_is_safe(bad), "{bad:?}");
        }
    }

    /// PR-361: even a hand-built `Mail` cannot add header lines.
    #[test]
    fn headers_stay_on_one_line() {
        let m = Mail {
            from: "a@x\r\nBcc: evil@x".into(),
            to: "b@y\nCc: evil@y".into(),
            subject: "Hi\r\nX-Injected: 1".into(),
            body: "text".into(),
        };
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-08T07:22:19Z").unwrap().with_timezone(&chrono::Utc);
        let r = render(&m, t, "1.2@h");
        let head = r.split("\r\n\r\n").next().unwrap();
        assert_eq!(head.split("\r\n").count(), 9, "{head}");
        assert!(!head.contains("\r\nBcc:") && !head.contains("\r\nCc:") && !head.contains("\r\nX-Injected:"));
    }

    /// PR-361: `send` refuses such a recipient before any connection is made.
    #[tokio::test]
    async fn send_rejects_unsafe_recipient() {
        let env = pl_core::config::Env::from_pairs([("PAPERLESS_SECRET_KEY", "unit-test-only-secret-key-0123456789abcdef")]);
        let s = Settings::from_core(&pl_core::Config::from_env_map(env).expect("config"));
        let m = Mail {
            from: "a@localhost".into(),
            to: "b@example.invalid\r\nRCPT TO:<c@example.invalid>".into(),
            subject: "x".into(),
            body: "y".into(),
        };
        assert_eq!(send(&s, &m).await, Err("recipient address rejected".to_string()));
    }

    /// PR-364: single line, number of lines and total size of an SMTP reply are bounded.
    #[tokio::test]
    async fn smtp_reply_is_bounded() {
        let mut ok = BufReader::new(&b"250-first\r\n250 last\r\n"[..]);
        assert_eq!(reply(&mut ok).await, Ok((250, "250-first\r\n250 last\r\n".to_string())));

        let long = vec![b'a'; MAX_REPLY_LINE * 4];
        let mut r = BufReader::new(&long[..]);
        assert_eq!(reply(&mut r).await, Err("SMTP reply line too long".to_string()));

        let many = "250-x\r\n".repeat(MAX_REPLY_LINES + 5);
        let mut r = BufReader::new(many.as_bytes());
        assert_eq!(reply(&mut r).await, Err("SMTP reply too large".to_string()));

        let line = format!("250-{}\r\n", "y".repeat(MAX_REPLY_LINE - 10));
        let big = line.repeat(MAX_REPLY_BYTES / line.len() + 2);
        let mut r = BufReader::new(big.as_bytes());
        assert_eq!(reply(&mut r).await, Err("SMTP reply too large".to_string()));

        let mut closed = BufReader::new(&b""[..]);
        assert_eq!(reply(&mut closed).await, Err("connection closed".to_string()));
    }
}
