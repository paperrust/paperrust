//! Sample via API v1 of the running target: title, content hash, tags and the checksum of the
//! downloaded original of some documents against the source. GET calls only.
//!
//! Login: token (`Authorization: Token …`). `--api-temp-token`: the tool creates a token for an
//! active superuser that has none, for the duration of the sample, and deletes it afterwards (only
//! this one new record is written). A token that already exists is never read or used (audit
//! PR-026). The token is only sent over TLS, or over plain HTTP to this machine (audit PR-371).
//!
//! upstream: src/documents/views.py (`DocumentViewSet.retrieve`, `download` with `original=true`),
//! rest_framework.authtoken (table authtoken_token: key, created, user_id).

use crate::export::DocRow;
use crate::verify::{Spot, SpotRow};
use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::time::Duration;

/// Sample: evenly distributed over the (non-deleted) root documents (API v1 does not show
/// versions individually), first and last always included.
pub fn pick_sample(docs: &[DocRow], n: usize) -> Vec<&DocRow> {
    let live: Vec<&DocRow> = docs.iter().filter(|d| !d.deleted && d.root.is_none()).collect();
    if n == 0 || live.is_empty() {
        return vec![];
    }
    if live.len() <= n {
        return live;
    }
    let mut idx: Vec<usize> = (0..n).map(|i| if n == 1 { 0 } else { i * (live.len() - 1) / (n - 1) }).collect();
    idx.dedup();
    idx.into_iter().map(|i| live[i]).collect()
}

#[derive(Clone)]
pub struct TempToken {
    pub key: String,
    /// Token was created by us → delete afterwards
    pub created: bool,
    /// `auth_user.id` the token was created for (for the hint if deleting fails)
    pub user: Option<i32>,
}

/// Stable reason codes of a sample that could not run (`spot_check.reason` in the JSON report).
/// Part of the report format: do not rename.
/// Every active superuser already has a token and none is borrowed (audit PR-026).
pub const REASON_NO_TEMP_TOKEN: &str = "no_temp_token";
/// The target has no active superuser.
pub const REASON_NO_SUPERUSER: &str = "no_superuser";
/// The temporary token could not be created for another reason (database error).
pub const REASON_TOKEN_ERROR: &str = "token_error";
/// The API address is not allowed for sending a token (audit PR-371).
pub const REASON_API_URL_REFUSED: &str = "api_url_refused";
/// The API did not answer.
pub const REASON_API_UNREACHABLE: &str = "api_unreachable";
/// The API answered the first request with an error status.
pub const REASON_API_STATUS: &str = "api_status";
/// The HTTP client could not be built.
pub const REASON_CLIENT_ERROR: &str = "client_error";

/// Why [`temp_token`] created no token although the database answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRefusal {
    NoSuperuser,
    AllHaveToken,
}

impl TokenRefusal {
    pub fn code(self) -> &'static str {
        match self {
            TokenRefusal::NoSuperuser => REASON_NO_SUPERUSER,
            TokenRefusal::AllHaveToken => REASON_NO_TEMP_TOKEN,
        }
    }
}

impl std::fmt::Display for TokenRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TokenRefusal::NoSuperuser => "kein aktiver Superuser im Ziel – Stichprobe braucht --api-token",
            TokenRefusal::AllHaveToken => concat!(
                "jeder aktive Superuser im Ziel hat bereits einen API-Token; ein bestehender Token wird nicht verwendet – ",
                "bitte die Stichprobe mit --api-token <eigener Token> starten"
            ),
        })
    }
}

impl std::error::Error for TokenRefusal {}

/// Reason code for an error of [`temp_token`].
pub fn token_error_reason(e: &anyhow::Error) -> &'static str {
    e.downcast_ref::<TokenRefusal>().map_or(REASON_TOKEN_ERROR, |r| r.code())
}

/// Create a token for an active superuser that has none. Existing tokens stay in the database:
/// they are permanent credentials of their owner and are not handed to the sample (audit PR-026).
pub async fn temp_token(target_url: &str) -> Result<TempToken> {
    let mut c = crate::migrate::connect_target(target_url).await?;
    let uid: Option<i32> = sqlx::query_scalar(
        "SELECT u.id FROM auth_user u WHERE u.is_superuser AND u.is_active \
         AND NOT EXISTS (SELECT 1 FROM authtoken_token t WHERE t.user_id = u.id) ORDER BY u.id LIMIT 1",
    )
    .fetch_optional(&mut c)
    .await?;
    let Some(uid) = uid else {
        let any: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_user WHERE is_superuser AND is_active").fetch_one(&mut c).await?;
        if any == 0 {
            return Err(TokenRefusal::NoSuperuser.into());
        }
        return Err(TokenRefusal::AllHaveToken.into());
    };
    let key = crate::value::hex(&rand::random::<[u8; 20]>());
    sqlx::query("INSERT INTO authtoken_token (key, created, user_id) VALUES ($1, now(), $2)")
        .bind(&key)
        .bind(uid)
        .execute(&mut c)
        .await
        .context("vorübergehenden API-Token anlegen")?;
    Ok(TempToken { key, created: true, user: Some(uid) })
}

pub async fn drop_temp_token(target_url: &str, t: &TempToken) -> Result<()> {
    if t.created {
        let mut c = crate::migrate::connect_target(target_url).await?;
        sqlx::query("DELETE FROM authtoken_token WHERE key = $1").bind(&t.key).execute(&mut c).await?;
    }
    Ok(())
}

/// Audit PR-371: the token is a credential of an administrator. It is sent to another host only
/// over TLS (certificate checked by the HTTP client); plain HTTP is accepted only for this machine
/// (loopback address or `localhost`).
pub fn check_api_url(base: &str) -> Result<(), String> {
    let u = url::Url::parse(base).map_err(|_| "--api-url: keine gültige URL (erwartet https://… oder http://127.0.0.1:…)".to_string())?;
    match u.scheme() {
        "https" => Ok(()),
        "http" => {
            let local = match u.host() {
                Some(url::Host::Ipv4(a)) => a.is_loopback(),
                Some(url::Host::Ipv6(a)) => a.is_loopback(),
                Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
                None => false,
            };
            if local {
                Ok(())
            } else {
                Err("--api-url: unverschlüsseltes http ist nur für diesen Rechner erlaubt (127.0.0.1, [::1], localhost) – \
                     der API-Token wäre sonst im Netz lesbar; bitte https:// verwenden"
                    .to_string())
            }
        }
        _ => Err("--api-url: nur https:// (oder http:// für diesen Rechner) wird unterstützt".to_string()),
    }
}

/// Size limits of the sample (audit PR-370).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// JSON of one document (metadata and text content)
    pub json: u64,
    /// one downloaded original
    pub original: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { json: 128 << 20, original: 16 << 30 }
    }
}

/// Read a response body completely, but at most `max` bytes.
async fn read_limited(mut r: reqwest::Response, max: u64, what: &str) -> Result<Vec<u8>> {
    let too_big = || anyhow!("{what}: Antwort größer als {} MiB – nicht gelesen", (max >> 20).max(1));
    if r.content_length().is_some_and(|n| n > max) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|e| anyhow!("{what}: {}", e.without_url()))? {
        if out.len() as u64 + chunk.len() as u64 > max {
            return Err(too_big());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Checksum of a response body while it is read: constant extra memory, at most `max` bytes.
async fn hash_limited(mut r: reqwest::Response, expected: &str, max: u64) -> Result<String> {
    let too_big = || anyhow!("Download des Originals: Antwort größer als {} MiB – abgebrochen", (max >> 20).max(1));
    if r.content_length().is_some_and(|n| n > max) {
        return Err(too_big());
    }
    let mut h = crate::verify::FileDigest::new(expected);
    while let Some(chunk) = r.chunk().await.map_err(|e| anyhow!("Download des Originals: {}", e.without_url()))? {
        if h.bytes() + chunk.len() as u64 > max {
            return Err(too_big());
        }
        h.update(&chunk);
    }
    Ok(h.finish().actual)
}

/// Run the sample. `download`: additionally load the original and compute the checksum.
/// What API v1 shows for a root document: content and original of the newest version
/// (upstream `versions_newest_first`: version_index descending, NULL last, then id descending).
pub fn effective<'a>(docs: &'a [DocRow], root: &'a DocRow) -> &'a DocRow {
    docs.iter()
        .filter(|v| v.root == Some(root.id) && !v.deleted)
        .max_by_key(|v| (v.version_index.is_some(), v.version_index, v.id))
        .unwrap_or(root)
}

/// Run the sample. `docs` = all documents of the source (for versions).
pub async fn spot_check(base: &str, token: &str, docs: &[DocRow], sample: &[&DocRow], download: bool) -> Spot {
    spot_check_with(base, token, docs, sample, download, Limits::default()).await
}

pub async fn spot_check_with(base: &str, token: &str, docs: &[DocRow], sample: &[&DocRow], download: bool, limits: Limits) -> Spot {
    let base = base.trim_end_matches('/').to_string();
    // what the report shows: without user part/secrets
    let shown = crate::source::redact(&base);
    let mut spot = Spot { status: "done".into(), api_url: Some(shown.clone()), ..Default::default() };
    // never send the token over a transport that was not checked (audit PR-371)
    if let Err(e) = check_api_url(&base) {
        spot.status = "error".into();
        spot.message = Some(e);
        spot.reason = Some(REASON_API_URL_REFUSED.into());
        return spot;
    }
    // no redirects: the token must not follow to another address or to plain HTTP
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(120)).redirect(reqwest::redirect::Policy::none()).build() {
        Ok(c) => c,
        Err(e) => {
            spot.status = "error".into();
            spot.message = Some(e.to_string());
            spot.reason = Some(REASON_CLIENT_ERROR.into());
            return spot;
        }
    };
    let auth = format!("Token {token}");
    // Reachability + login once up front (clear message instead of N identical errors)
    match client.get(format!("{base}/api/documents/?page_size=1")).header("Authorization", &auth).send().await {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            spot.status = "error".into();
            spot.message = Some(format!("{shown}/api/documents/ antwortet {}", r.status()));
            spot.reason = Some(REASON_API_STATUS.into());
            return spot;
        }
        Err(e) => {
            spot.status = "error".into();
            spot.message = Some(format!("{shown} nicht erreichbar: {}", e.without_url()));
            spot.reason = Some(REASON_API_UNREACHABLE.into());
            return spot;
        }
    }
    for d in sample {
        let mut row = SpotRow { id: d.id, title: d.title.clone(), problems: vec![] };
        if let Err(e) = check_doc(&client, &base, &auth, d, effective(docs, d), download, limits, &mut row.problems).await {
            row.problems.push(format!("{e:#}"));
        }
        spot.rows.push(row);
    }
    spot
}

#[allow(clippy::too_many_arguments)]
async fn check_doc(
    client: &reqwest::Client,
    base: &str,
    auth: &str,
    d: &DocRow,
    eff: &DocRow,
    download: bool,
    limits: Limits,
    problems: &mut Vec<String>,
) -> Result<()> {
    let send =
        |url: String| async move { client.get(url).header("Authorization", auth).send().await.map_err(|e| anyhow!("{}", e.without_url())) };
    let r = send(format!("{base}/api/documents/{}/", d.id)).await?;
    if !r.status().is_success() {
        problems.push(format!("API antwortet {}", r.status()));
        return Ok(());
    }
    let body = read_limited(r, limits.json, "Dokument-Abfrage").await?;
    let v: Value = serde_json::from_slice(&body).context("Antwort ist kein JSON")?;
    drop(body);
    if v.get("title").and_then(Value::as_str) != Some(d.title.as_str()) {
        problems.push(format!("Titel: Quelle {:?}, API {:?}", d.title, v.get("title").and_then(Value::as_str).unwrap_or("")));
    }
    let content = v.get("content").and_then(Value::as_str).unwrap_or("");
    if crate::export::sha256_hex(content.as_bytes()) != eff.content_sha256 {
        problems.push("Inhalt (SHA-256 des Texts) abweichend".into());
    }
    let mut tags: Vec<i64> =
        v.get("tags").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    tags.sort_unstable();
    if tags != d.tags {
        problems.push(format!("Tags: Quelle {:?}, API {:?}", d.tags, tags));
    }
    if download && !eff.checksum.is_empty() {
        let r = send(format!("{base}/api/documents/{}/download/?original=true", d.id)).await?;
        if !r.status().is_success() {
            problems.push(format!("Download des Originals: {}", r.status()));
        } else {
            // hashed while reading: a large original never sits in memory (audit PR-370)
            let h = hash_limited(r, &eff.checksum, limits.original).await?;
            if !h.eq_ignore_ascii_case(&eff.checksum) {
                problems.push(format!("Original über API: Prüfsumme {h}, Quelle {}", eff.checksum));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::sha256_hex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn d(id: i64, deleted: bool) -> DocRow {
        DocRow { id, deleted, ..Default::default() }
    }

    #[test]
    fn sample_spread() {
        let docs: Vec<DocRow> = (1..=100).map(|i| d(i, i == 100)).collect();
        let s: Vec<i64> = pick_sample(&docs, 5).iter().map(|d| d.id).collect();
        assert_eq!(s, vec![1, 25, 50, 74, 99]);
        assert_eq!(pick_sample(&docs[..3], 10).len(), 3);
        assert!(pick_sample(&docs, 0).is_empty());
        assert_eq!(pick_sample(&docs, 1).len(), 1);
    }

    #[test]
    fn versions_resolve_like_api() {
        let v = |id, idx: Option<i64>, deleted| DocRow { id, root: Some(1), version_index: idx, deleted, ..Default::default() };
        let docs = vec![d(1, false), v(5, Some(1), false), v(6, Some(2), false), v(7, None, false), v(8, Some(3), true)];
        assert_eq!(effective(&docs, &docs[0]).id, 6, "höchster version_index, gelöschte nicht, NULL zuletzt");
        assert_eq!(effective(&docs[..1], &docs[0]).id, 1);
        assert_eq!(pick_sample(&docs, 10).len(), 1, "Versionen nicht in der Stichprobe");
    }

    /// Mini HTTP server: document 1 correct, document 2 with wrong title/tags/original.
    async fn serve(listener: tokio::net::TcpListener) {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                let authed = req.contains("Authorization: Token good") || req.contains("authorization: Token good");
                let (status, body): (&str, Vec<u8>) = if !authed {
                    ("401 Unauthorized", b"{}".to_vec())
                } else if path.starts_with("/api/documents/?") {
                    ("200 OK", br#"{"count":2,"results":[]}"#.to_vec())
                } else if path == "/api/documents/1/" {
                    ("200 OK", br#"{"id":1,"title":"Eins","content":"hallo","tags":[3,1]}"#.to_vec())
                } else if path == "/api/documents/2/" {
                    ("200 OK", br#"{"id":2,"title":"Falsch","content":"","tags":[]}"#.to_vec())
                } else if path == "/api/documents/1/download/?original=true" {
                    ("200 OK", b"PDF-1".to_vec())
                } else if path == "/api/documents/2/download/?original=true" {
                    ("200 OK", b"kaputt".to_vec())
                } else {
                    ("404 Not Found", b"{}".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    }

    /// Audit PR-026 follow-up: the refusal keeps its text and has a stable code.
    #[test]
    fn token_refusal_has_a_stable_reason() {
        let e: anyhow::Error = TokenRefusal::AllHaveToken.into();
        assert_eq!(token_error_reason(&e), "no_temp_token");
        assert!(format!("{e:#}").contains("hat bereits einen API-Token"));
        let e: anyhow::Error = TokenRefusal::NoSuperuser.into();
        assert_eq!(token_error_reason(&e), "no_superuser");
        assert_eq!(token_error_reason(&anyhow!("connection lost")), "token_error");
    }

    #[tokio::test]
    async fn spot_check_against_mock_api() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(serve(l));
        let one = DocRow {
            id: 1,
            title: "Eins".into(),
            content_sha256: sha256_hex(b"hallo"),
            checksum: sha256_hex(b"PDF-1"),
            tags: vec![1, 3],
            ..Default::default()
        };
        let two = DocRow {
            id: 2,
            title: "Zwei".into(),
            content_sha256: sha256_hex(b""),
            checksum: "0".repeat(32),
            tags: vec![4],
            ..Default::default()
        };
        let spot = spot_check(&base, "good", &[], &[&one, &two], true).await;
        assert_eq!(spot.status, "done");
        assert!(spot.rows[0].problems.is_empty(), "{:?}", spot.rows[0].problems);
        let p = spot.rows[1].problems.join(" | ");
        assert!(p.contains("Titel") && p.contains("Tags") && p.contains("Original über API"), "{p}");
        let spot = spot_check(&base, "bad", &[], &[&one], false).await;
        assert_eq!(spot.status, "error");
        assert!(spot.message.unwrap().contains("401"));
        let spot = spot_check("http://127.0.0.1:9", "good", &[], &[&one], false).await;
        assert_eq!(spot.status, "error");

        // Audit PR-370: responses above the limits end as a finding of that document, not in memory
        let small = Limits { json: 20, original: 16 << 30 };
        let spot = spot_check_with(&base, "good", &[], &[&one], true, small).await;
        assert!(spot.rows[0].problems.join(" | ").contains("Antwort größer als"), "{:?}", spot.rows[0].problems);
        let small = Limits { json: 128 << 20, original: 3 };
        let spot = spot_check_with(&base, "good", &[], &[&one], true, small).await;
        let p = spot.rows[0].problems.join(" | ");
        assert!(p.contains("Download des Originals") && p.contains("größer als"), "{p}");
    }

    /// Audit PR-371: the token leaves this machine only over TLS; a refused address is not contacted.
    #[tokio::test]
    async fn token_only_over_tls_or_loopback() {
        for ok in
            ["https://paperrust.example", "https://10.0.0.5:8443/", "http://127.0.0.1:8000", "http://localhost:8000/", "http://[::1]:8000"]
        {
            assert!(check_api_url(ok).is_ok(), "{ok}");
        }
        for bad in
            ["http://paperrust.example", "http://192.168.0.10:8000", "http://webserver:8000", "ftp://127.0.0.1", "127.0.0.1:8000", ""]
        {
            assert!(check_api_url(bad).is_err(), "{bad}");
        }
        let one = DocRow { id: 1, ..Default::default() };
        let spot = spot_check("http://192.0.2.1:8000", "secret-token", &[], &[&one], false).await;
        assert_eq!(spot.status, "error");
        assert!(spot.message.unwrap().contains("https"));
        assert!(spot.rows.is_empty());
        // a user part in the address does not reach the report
        let spot = spot_check("http://user:geheim@127.0.0.1:9", "t", &[], &[&one], false).await;
        assert!(!format!("{:?} {:?}", spot.api_url, spot.message).contains("geheim"));
    }
}
