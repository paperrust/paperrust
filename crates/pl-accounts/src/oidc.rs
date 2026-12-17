//! OpenID Connect protocol as allauth 65.20.1 (`openid_connect` provider on an OAuth2 basis).
//!
//! upstream: allauth socialaccount/providers/openid_connect/{provider,views}.py
//! (`server_url` + `/.well-known/openid-configuration`, `openid_configuration_overrides`,
//! `basic_auth`, `complete_login`: userinfo + ID token, `_decode_id_token` with
//! `verify_signature = not did_fetch_access_token`), socialaccount/providers/oauth2/{client,
//! provider,utils,views}.py (`get_redirect_url`, `get_access_token`, `_strip_empty_keys`,
//! `generate_code_challenge`, `get_pkce_params`, `get_scope`, `get_auth_params`,
//! `parse_token`), socialaccount/internal/jwtkit.py (`verify_and_decode`, `verify_jti`),
//! socialaccount/adapter.py (`get_requests_session`: Timeout `REQUESTS_TIMEOUT` = 5 s),
//! PyJWT 2.15 (`decode` without signature check: only `iss`, `aud`, `exp` are checked, because allauth
//! enables exactly these three explicitly; `iat`/`nbf`/`sub`/`jti` stay off).
//!
//! ID token signature: allauth does **not** check it in the code flow (token comes directly via TLS from the
//! token endpoint, OIDC Core 3.1.3.7 no. 6) – Rust does the same. allauth does not send a `nonce` for
//! `openid_connect`, so none is checked either.

use std::time::Duration;

use base64::Engine as _;
use rand::Rng;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::social::{self, App};
use crate::web::Ctx;

/// `SOCIALACCOUNT_REQUESTS_TIMEOUT`.
pub const REQUESTS_TIMEOUT: Duration = Duration::from_secs(5);

/// Error classes of the flow (like the Python exceptions).
#[derive(Debug)]
pub enum OidcError {
    /// `OAuth2Error` (→ error page 401).
    OAuth2(String),
    /// `requests.RequestException` (→ error page 401 in the callback, 500 at start).
    Request(String),
    /// Everything else (KeyError, ValueError …) → 500.
    Internal(String),
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OidcError::OAuth2(s) | OidcError::Request(s) | OidcError::Internal(s) => f.write_str(s),
        }
    }
}

/// Upper bound for one provider response body (discovery, token, userinfo, profile). Real
/// documents are a few KiB; the limit applies while reading, with or without `Content-Length`.
pub const MAX_PROVIDER_RESPONSE: usize = 1024 * 1024;

/// May provider traffic (which carries the authorization code, the client secret, tokens and the
/// identity) go to `url`? HTTPS always; plain HTTP only to this machine (loopback) or when the
/// operator allowed it (`PAPERRUST_SOCIALACCOUNT_ALLOW_INSECURE_HTTP`).
pub fn transport_ok(url: &url::Url, allow_insecure: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => {
            allow_insecure
                || match url.host() {
                    Some(url::Host::Domain(d)) => {
                        let d = d.trim_end_matches('.').to_ascii_lowercase();
                        d == "localhost" || d.ends_with(".localhost")
                    }
                    Some(url::Host::Ipv4(a)) => a.is_loopback(),
                    Some(url::Host::Ipv6(a)) => a.is_loopback(),
                    None => false,
                }
        }
        _ => false,
    }
}

/// [`transport_ok`] for a configured or discovered endpoint, before anything is sent to it.
pub fn ensure_transport(url: &str, allow_insecure: bool) -> Result<(), OidcError> {
    let parsed = url::Url::parse(url).map_err(|_| OidcError::Request("provider endpoint is not a valid URL".into()))?;
    if transport_ok(&parsed, allow_insecure) {
        Ok(())
    } else {
        Err(OidcError::Request(
            "provider endpoint is not HTTPS (PAPERRUST_SOCIALACCOUNT_ALLOW_INSECURE_HTTP=true allows plain HTTP)".into(),
        ))
    }
}

/// HTTP client for provider requests: timeout as allauth, and redirects only to endpoints that
/// pass [`transport_ok`] (no downgrade to plain HTTP behind an HTTPS endpoint).
///
/// DoS audit 2026-12: built once per `allow_insecure` value and reused (connection pool, TLS
/// sessions) instead of a new client per request; a clone is cheap.
pub(crate) fn client(allow_insecure: bool) -> Result<reqwest::Client, OidcError> {
    static SECURE: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    static INSECURE: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let cell = if allow_insecure { &INSECURE } else { &SECURE };
    if let Some(c) = cell.get() {
        return Ok(c.clone());
    }
    let c = build_client(allow_insecure)?;
    Ok(cell.get_or_init(|| c).clone())
}

fn build_client(allow_insecure: bool) -> Result<reqwest::Client, OidcError> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if !transport_ok(attempt.url(), allow_insecure) {
            attempt.error("redirect to an unencrypted provider endpoint refused")
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .user_agent(pl_core::brand::USER_AGENT)
        .timeout(REQUESTS_TIMEOUT)
        .redirect(policy)
        .build()
        .map_err(|e| OidcError::Internal(e.to_string()))
}

/// Read a response body up to [`MAX_PROVIDER_RESPONSE`]; a longer one aborts the request while
/// reading (the announced length is only a shortcut, it is not trusted).
pub(crate) async fn read_limited(mut r: reqwest::Response) -> Result<Vec<u8>, OidcError> {
    let too_large = || OidcError::Request("provider response too large".into());
    if r.content_length().is_some_and(|n| n > MAX_PROVIDER_RESPONSE as u64) {
        return Err(too_large());
    }
    let mut out = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|e| OidcError::Request(e.without_url().to_string()))? {
        if out.len() + chunk.len() > MAX_PROVIDER_RESPONSE {
            return Err(too_large());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Python `urllib.parse.quote_plus(s, safe="")` (UTF-8).
pub fn quote_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `django.utils.http.urlencode` / `urllib.parse.urlencode` for `(str, str)` pairs.
pub fn urlencode(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v))).collect::<Vec<_>>().join("&")
}

/// Python `dict.update` on an ordered pair list (existing keys keep their position).
pub fn dict_update(pairs: &mut Vec<(String, String)>, k: &str, v: String) {
    match pairs.iter_mut().find(|(a, _)| a == k) {
        Some((_, old)) => *old = v,
        None => pairs.push((k.to_string(), v)),
    }
}

/// `secrets.token_urlsafe(n)`.
pub fn token_urlsafe(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::thread_rng().fill(&mut b[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// `generate_code_challenge()` → (verifier, challenge).
pub fn code_challenge() -> (String, String) {
    let verifier = token_urlsafe(96);
    (verifier.clone(), challenge_for(&verifier))
}

pub fn challenge_for(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Setting of an app: `app.settings[key]`, otherwise `PROVIDERS[<provider>][KEY]`
/// (`<provider>` = class of the app, e.g. `openid_connect` or `github`).
fn app_or_provider(ctx: &Ctx, app: &App, key: &str, provider_key: &str) -> Option<Value> {
    match app.settings.get(key) {
        Some(Value::Null) | None => social::provider_settings(ctx, &app.provider).get(provider_key).cloned(),
        Some(v) => Some(v.clone()),
    }
}

/// `get_pkce_params` → enabled?
pub fn pkce_enabled(ctx: &Ctx, app: &App) -> bool {
    app_or_provider(ctx, app, "oauth_pkce_enabled", "OAUTH_PKCE_ENABLED").is_some_and(|v| social::py_truthy(&v))
}

fn py_str_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
        Value::String(s) => s.chars().map(|c| c.to_string()).collect(),
        _ => Vec::new(),
    }
}

/// `get_scope_from_request`: provider default (OIDC `["openid","profile","email"]`, see
/// `oauth2::default_scope`) or setting, plus `?scope=a,b`. Order in the URL does not matter
/// (allauth uses a `set`).
pub fn scope(ctx: &Ctx, app: &App) -> Vec<String> {
    let mut s = match app_or_provider(ctx, app, "scope", "SCOPE") {
        Some(v) => py_str_list(&v),
        None => crate::oauth2::default_scope(&app.provider),
    };
    if let Some(d) = ctx.get("scope").filter(|d| !d.is_empty()) {
        s.extend(d.split(',').map(str::to_string));
    }
    s
}

/// `get_auth_params_from_request`: setting `auth_params`/`AUTH_PARAMS` + `?auth_params=…`.
pub fn auth_params(ctx: &Ctx, app: &App) -> Vec<(String, String)> {
    let mut ret: Vec<(String, String)> = match app_or_provider(ctx, app, "auth_params", "AUTH_PARAMS") {
        Some(Value::Object(m)) => {
            m.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()
        }
        _ => Vec::new(),
    };
    if let Some(d) = ctx.get("auth_params").filter(|d| !d.is_empty()) {
        // dict(parse_qsl(...)): blank values discarded, last one wins
        for (k, v) in url::form_urlencoded::parse(d.as_bytes()) {
            if v.is_empty() {
                continue;
            }
            dict_update(&mut ret, &k, v.into_owned());
        }
    }
    ret
}

/// `provider.server_url` (`wk_server_url`).
pub fn server_url(app: &App) -> Result<String, OidcError> {
    let Some(Value::String(url)) = app.settings.get("server_url") else {
        return Err(OidcError::Internal("KeyError: 'server_url'".into()));
    };
    Ok(if url.contains("/.well-known/") { url.clone() } else { format!("{url}/.well-known/openid-configuration") })
}

async fn get_json(url: &str, bearer: Option<&str>, allow_insecure: bool) -> Result<Value, OidcError> {
    ensure_transport(url, allow_insecure)?;
    let c = client(allow_insecure)?;
    let mut rb = c.get(url);
    if let Some(t) = bearer {
        rb = rb.header("Authorization", format!("Bearer {t}"));
    }
    let r = rb.send().await.map_err(|e| OidcError::Request(e.to_string()))?;
    if r.status().is_client_error() || r.status().is_server_error() {
        return Err(OidcError::Request(format!("HTTP {}", r.status())));
    }
    let bytes = read_limited(r).await?;
    serde_json::from_slice(&bytes).map_err(|e| OidcError::Request(format!("JSONDecodeError: {e}")))
}

/// How long a fetched discovery document is reused (DoS audit 2026-12).
pub const DISCOVERY_TTL: Duration = Duration::from_secs(600);
/// Most discovery documents kept (one per configured provider URL in practice).
pub const DISCOVERY_CACHE_MAX: usize = 64;

/// Fetched discovery documents by (URL, allow_insecure), with the fetch time.
type DiscoveryCache = std::collections::HashMap<(String, bool), (std::time::Instant, Map<String, Value>)>;

fn discovery_cache() -> std::sync::MutexGuard<'static, DiscoveryCache> {
    static C: std::sync::OnceLock<std::sync::Mutex<DiscoveryCache>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A fresh cached document for `key`, if any.
fn discovery_cached(cache: &DiscoveryCache, key: &(String, bool), now: std::time::Instant) -> Option<Map<String, Value>> {
    cache.get(key).filter(|(at, _)| now.duration_since(*at) < DISCOVERY_TTL).map(|(_, m)| m.clone())
}

/// Store a document: expired entries go first; when still full, the oldest entry is evicted.
fn discovery_store(cache: &mut DiscoveryCache, key: (String, bool), doc: Map<String, Value>, now: std::time::Instant) {
    if cache.len() >= DISCOVERY_CACHE_MAX && !cache.contains_key(&key) {
        cache.retain(|_, (at, _)| now.duration_since(*at) < DISCOVERY_TTL);
        if cache.len() >= DISCOVERY_CACHE_MAX
            && let Some(oldest) = cache.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
    }
    cache.insert(key, (now, doc));
}

/// `OpenIDConnectOAuth2Adapter.openid_config` (discovery + overrides).
///
/// PaperRust (DoS audit 2026-12): the discovery document is cached per URL for
/// [`DISCOVERY_TTL`] (upstream fetches it on every login start and callback); failures are not
/// cached. The overrides are applied on every call.
pub async fn openid_config(app: &App, allow_insecure: bool) -> Result<Map<String, Value>, OidcError> {
    let url = server_url(app)?;
    let key = (url, allow_insecure);
    let cached = discovery_cached(&discovery_cache(), &key, std::time::Instant::now());
    let mut cfg = match cached {
        Some(m) => m,
        None => {
            let m = match get_json(&key.0, None, allow_insecure).await? {
                Value::Object(m) => m,
                _ => return Err(OidcError::Internal("openid configuration is not an object".into())),
            };
            discovery_store(&mut discovery_cache(), key, m.clone(), std::time::Instant::now());
            m
        }
    };
    if let Some(Value::Object(o)) = app.settings.get("openid_configuration_overrides") {
        for (k, v) in o {
            cfg.insert(k.clone(), v.clone());
        }
    }
    Ok(cfg)
}

pub fn cfg_str(cfg: &Map<String, Value>, k: &str) -> Result<String, OidcError> {
    match cfg.get(k) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(v) => Ok(v.to_string()),
        None => Err(OidcError::Internal(format!("KeyError: '{k}'"))),
    }
}

/// `OpenIDConnectOAuth2Adapter.basic_auth`.
pub fn basic_auth(app: &App, cfg: &Map<String, Value>) -> bool {
    if let Some(m) = app.settings.get("token_auth_method").filter(|v| social::py_truthy(v)) {
        return m.as_str() == Some("client_secret_basic");
    }
    let methods: Vec<&str> = cfg
        .get("token_endpoint_auth_methods_supported")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    !methods.contains(&"client_secret_post") && methods.contains(&"client_secret_basic")
}

/// `OAuth2Client.get_redirect_url(authorization_url, scope, extra_params)`.
pub fn redirect_url(
    authorize_url: &str,
    client_id: &str,
    callback: &str,
    scope: &[String],
    state: &str,
    extra: &[(String, String)],
) -> String {
    let mut uniq: Vec<String> = Vec::new();
    for s in scope {
        if !uniq.contains(s) {
            uniq.push(s.clone());
        }
    }
    let mut params: Vec<(String, String)> = vec![
        ("client_id".into(), client_id.to_string()),
        ("redirect_uri".into(), callback.to_string()),
        ("scope".into(), uniq.join(" ")),
        ("response_type".into(), "code".into()),
    ];
    if !state.is_empty() {
        params.push(("state".into(), state.to_string()));
    }
    for (k, v) in extra {
        dict_update(&mut params, k, v.clone());
    }
    format!("{authorize_url}?{}", urlencode(&params))
}

/// Python `base64.b64encode(f"{id}:{secret}".encode("latin1"))` (requests `HTTPBasicAuth`).
fn basic_header(id: &str, secret: &str) -> String {
    let raw: Vec<u8> = format!("{id}:{secret}").chars().map(|c| if (c as u32) < 256 { c as u32 as u8 } else { b'?' }).collect();
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(raw))
}

/// `OAuth2Client.get_access_token(code, pkce_code_verifier)`.
pub async fn access_token(
    app: &App,
    token_url: &str,
    callback: &str,
    code: &str,
    basic: bool,
    verifier: Option<&str>,
    allow_insecure: bool,
) -> Result<Map<String, Value>, OidcError> {
    // before the code, the PKCE verifier and the client secret leave this machine
    ensure_transport(token_url, allow_insecure)?;
    let mut data: Vec<(String, String)> =
        vec![("redirect_uri".into(), callback.into()), ("grant_type".into(), "authorization_code".into()), ("code".into(), code.into())];
    if !basic {
        data.push(("client_id".into(), app.client_id.clone()));
        data.push(("client_secret".into(), app.secret.clone()));
    }
    data.retain(|(_, v)| !v.is_empty());
    if let Some(v) = verifier.filter(|v| !v.is_empty())
        && !data.is_empty()
    {
        data.push(("code_verifier".into(), v.into()));
    }
    let c = client(allow_insecure)?;
    let mut rb = c.post(token_url).header("Content-Type", "application/x-www-form-urlencoded").body(urlencode(&data));
    if basic {
        rb = rb.header("Authorization", basic_header(&app.client_id, &app.secret));
    }
    let r = rb.send().await.map_err(|e| OidcError::Request(e.to_string()))?;
    let status = r.status().as_u16();
    let ct = r.headers().get("content-type").map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let body = read_limited(r).await?;
    let mut tok: Option<Map<String, Value>> = None;
    if status == 200 || status == 201 {
        let Some(ct) = ct else { return Err(OidcError::Internal("KeyError: 'content-type'".into())) };
        let text = String::from_utf8_lossy(&body);
        if ct.split(';').next() == Some("application/json") || text.starts_with("{\"") {
            match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Object(m)) => tok = Some(m),
                Ok(_) => tok = None,
                Err(e) => return Err(OidcError::Request(format!("JSONDecodeError: {e}"))),
            }
        } else {
            let mut m = Map::new();
            for (k, v) in url::form_urlencoded::parse(&body) {
                if !v.is_empty() {
                    m.insert(k.into_owned(), Value::from(v.into_owned()));
                }
            }
            tok = Some(m);
        }
    }
    match tok {
        Some(m) if !m.is_empty() && m.contains_key("access_token") => Ok(m),
        _ => Err(OidcError::OAuth2("Error retrieving access token".into())),
    }
}

/// `_fetch_user_info(access_token)`.
pub async fn userinfo(url: &str, token: &str, allow_insecure: bool) -> Result<Value, OidcError> {
    get_json(url, Some(token), allow_insecure).await
}

/// OIDC Core 5.3.2: the UserInfo `sub` must be exactly the `sub` of the ID token, otherwise the
/// UserInfo values must not be used. Missing, empty or differing subjects are an error (PR-170;
/// allauth 65.20.1 does not compare them).
pub fn check_userinfo_subject(userinfo: &Value, id_token: &Map<String, Value>) -> Result<(), OidcError> {
    let usable = |v: &Value| match v {
        Value::String(s) => !s.is_empty(),
        Value::Number(_) => true,
        _ => false,
    };
    match (userinfo.get("sub"), id_token.get("sub")) {
        (Some(a), Some(b)) if usable(a) && a == b => Ok(()),
        _ => Err(OidcError::OAuth2("userinfo subject does not match id_token".into())),
    }
}

fn b64url(seg: &str) -> Option<Vec<u8>> {
    // PyJWT base64url_decode: add padding, urlsafe_b64decode (non-alphabet characters are discarded)
    let clean: String = seg.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(clean.trim_end_matches('=')).ok()
}

/// `jwt.decode(credential, options={verify_signature: False, verify_iss/aud/exp: True},
/// issuer=…, audience=client_id)`. Error → `OAuth2Error("Invalid id_token")`.
/// Deviation (PR-173): `exp` is required (OIDC Core 2); PyJWT only checks it when present.
pub fn decode_id_token(token: &str, issuer: &str, audience: &str, now: f64) -> Result<Map<String, Value>, OidcError> {
    let bad = || OidcError::OAuth2("Invalid id_token".into());
    let (signing_input, sig) = token.rsplit_once('.').ok_or_else(bad)?;
    let (head, payload) = signing_input.split_once('.').ok_or_else(bad)?;
    let header: Value = serde_json::from_slice(&b64url(head).ok_or_else(bad)?).map_err(|_| bad())?;
    let Value::Object(header) = header else { return Err(bad()) };
    if header.get("kid").is_some_and(|k| !k.is_string()) {
        return Err(bad());
    }
    b64url(sig).ok_or_else(bad)?;
    let payload: Value = serde_json::from_slice(&b64url(payload).ok_or_else(bad)?).map_err(|_| bad())?;
    let Value::Object(p) = payload else { return Err(bad()) };
    // exp (mandatory)
    let exp = match p.get("exp") {
        Some(Value::Number(n)) => n.as_f64().map(|f| f.trunc()),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok().map(|i| i as f64),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    match exp {
        Some(e) if e > now => {}
        _ => return Err(bad()),
    }
    // iss
    match p.get("iss") {
        Some(Value::String(s)) if s == issuer => {}
        _ => return Err(bad()),
    }
    // aud
    let claims: Vec<&Value> = match p.get("aud") {
        None => return Err(bad()),
        Some(v) if !social::py_truthy(v) => return Err(bad()),
        Some(Value::String(_)) => vec![p.get("aud").ok_or_else(bad)?],
        Some(Value::Array(a)) => a.iter().collect(),
        Some(_) => return Err(bad()),
    };
    if claims.iter().any(|c| !c.is_string()) || !claims.iter().any(|c| c.as_str() == Some(audience)) {
        return Err(bad());
    }
    Ok(p)
}

/// `verify_jti`: cache key and lifetime (`None` = no check).
///
/// Deviation (PR-384): allauth uses the plain key `jwt:iss=…,jti=…`. Here the key lives under the
/// guarded prefix for one-time markers, `paperrust:once:` (`pl_core::cache::GUARDED_ONCE_PREFIX`,
/// one of the `GUARDED_KEY_PREFIXES`; no longer filed under the rate limits): such entries are shared
/// by all instances (always in `paperrust_cache`) and are never evicted before they expire, so a
/// `jti` stays consumed until the token expires. Issuer and id are hashed (fixed key length).
pub fn jti_key(p: &Map<String, Value>, now: f64) -> Option<(String, f64)> {
    let (iss, exp, jti) = (p.get("iss")?, p.get("exp")?, p.get("jti")?);
    if iss.is_null() || exp.is_null() || jti.is_null() {
        return None;
    }
    let py = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let timeout = exp.as_f64().unwrap_or(0.0) - now;
    let mut h = Sha256::new();
    h.update(py(iss).as_bytes());
    h.update([0u8]);
    h.update(py(jti).as_bytes());
    let digest: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Some((format!("{}oidc-jti:{digest}", pl_core::cache::GUARDED_ONCE_PREFIX), timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: &Value) -> String {
        let e = |v: &Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
        format!("{}.{}.{}", e(&serde_json::json!({"alg":"HS256","kid":"k"})), e(claims), "c2ln")
    }

    #[test]
    fn quote_like_python() {
        assert_eq!(quote_plus("a b~c*d/é"), "a+b~c%2Ad%2F%C3%A9");
        assert_eq!(urlencode(&[("scope".into(), "openid email".into())]), "scope=openid+email");
    }

    #[test]
    fn pkce_challenge() {
        // RFC 7636 Appendix B
        assert_eq!(challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let (v, c) = code_challenge();
        assert_eq!(v.len(), 128);
        assert_eq!(challenge_for(&v), c);
    }

    #[test]
    fn id_token_claims_like_pyjwt() {
        let now = 1_000_000.0;
        let ok = serde_json::json!({"iss":"https://idp","aud":"cid","exp":1_000_100,"sub":"x"});
        assert!(decode_id_token(&jwt(&ok), "https://idp", "cid", now).is_ok());
        let list = serde_json::json!({"iss":"https://idp","aud":["a","cid"],"exp":1_000_100});
        assert!(decode_id_token(&jwt(&list), "https://idp", "cid", now).is_ok());
        for bad in [
            serde_json::json!({"iss":"https://other","aud":"cid","exp":1_000_100}),
            serde_json::json!({"aud":"cid","exp":1_000_100}),
            serde_json::json!({"iss":"https://idp","aud":"other","exp":1_000_100}),
            serde_json::json!({"iss":"https://idp","exp":1_000_100}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":1_000_000}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":"soon"}),
            serde_json::json!({"iss":"https://idp","aud":["cid", 1],"exp":1_000_100}),
        ] {
            assert!(decode_id_token(&jwt(&bad), "https://idp", "cid", now).is_err(), "{bad}");
        }
        assert!(decode_id_token("a.b", "https://idp", "cid", now).is_err());
    }

    /// PR-173: `exp` is a required claim; missing, null, non-numeric or expired ends the login.
    #[test]
    fn id_token_requires_exp() {
        let now = 1_000_000.0;
        let valid = serde_json::json!({"iss":"https://idp","aud":"cid","exp":1_000_001});
        assert!(decode_id_token(&jwt(&valid), "https://idp", "cid", now).is_ok());
        for bad in [
            serde_json::json!({"iss":"https://idp","aud":"cid"}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":null}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":[1_000_100]}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":""}),
            serde_json::json!({"iss":"https://idp","aud":"cid","exp":999_999}),
        ] {
            assert!(decode_id_token(&jwt(&bad), "https://idp", "cid", now).is_err(), "{bad}");
        }
    }

    /// PR-170: UserInfo is only accepted with exactly the subject of the ID token.
    #[test]
    fn userinfo_subject_must_match_id_token() {
        let claims = |v: Value| v.as_object().cloned().unwrap_or_default();
        let tok = claims(serde_json::json!({"sub": "alice"}));
        assert!(check_userinfo_subject(&serde_json::json!({"sub": "alice", "groups": ["a"]}), &tok).is_ok());
        for bad in [
            serde_json::json!({"sub": "bob"}),
            serde_json::json!({"sub": "Alice"}),
            serde_json::json!({"sub": ""}),
            serde_json::json!({"sub": null}),
            serde_json::json!({"email": "alice@example.invalid"}),
            serde_json::json!("alice"),
            serde_json::json!(null),
        ] {
            assert!(check_userinfo_subject(&bad, &tok).is_err(), "{bad}");
        }
        // the ID token must carry a subject as well
        assert!(check_userinfo_subject(&serde_json::json!({"sub": "alice"}), &claims(serde_json::json!({}))).is_err());
        assert!(check_userinfo_subject(&serde_json::json!({"sub": ""}), &claims(serde_json::json!({"sub": ""}))).is_err());
    }

    /// PR-171: HTTPS is required; plain HTTP only for loopback or with the explicit switch.
    #[test]
    fn provider_transport_rules() {
        for ok in ["https://idp.example.invalid/x", "http://127.0.0.1:8141/x", "http://localhost/x", "http://[::1]:9/x"] {
            assert!(ensure_transport(ok, false).is_ok(), "{ok}");
        }
        for bad in [
            "http://idp.example.invalid/token",
            "http://192.0.2.10/token",
            "http://localhost.example.invalid/token",
            "ftp://idp.example.invalid/x",
            "file:///etc/passwd",
            "not a url",
            "",
        ] {
            assert!(ensure_transport(bad, false).is_err(), "{bad}");
        }
        assert!(ensure_transport("http://idp.example.invalid/token", true).is_ok());
        assert!(ensure_transport("ftp://idp.example.invalid/x", true).is_err());
    }

    /// PR-384: the replay key sits in the guarded cache area and identifies issuer + id.
    #[test]
    fn jti_key_is_guarded_and_distinct() {
        let claims =
            |iss: &str, jti: &str| serde_json::json!({"iss": iss, "jti": jti, "exp": 1_000_100}).as_object().cloned().unwrap_or_default();
        let (k, ttl) = jti_key(&claims("https://idp", "j1"), 1_000_000.0).unwrap();
        assert!(pl_core::cache::is_guarded_key(&k), "{k}");
        assert!(k.starts_with("paperrust:once:oidc-jti:") && !k.starts_with("allauth:rl:"), "{k}");
        assert_eq!(ttl, 100.0);
        assert_eq!(jti_key(&claims("https://idp", "j1"), 1_000_050.0).unwrap().0, k);
        assert_ne!(jti_key(&claims("https://idp", "j2"), 1_000_000.0).unwrap().0, k);
        assert_ne!(jti_key(&claims("https://other", "j1"), 1_000_000.0).unwrap().0, k);
        // no ambiguity between issuer and id
        assert_ne!(jti_key(&claims("a", "bc"), 0.0).unwrap().0, jti_key(&claims("ab", "c"), 0.0).unwrap().0);
        assert!(jti_key(&serde_json::json!({"iss": "https://idp", "exp": 1}).as_object().cloned().unwrap_or_default(), 0.0).is_none());
    }

    /// One-shot local HTTP server answering every connection with `response`.
    async fn serve_once(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let response = response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(&response).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        format!("http://{addr}/")
    }

    /// PR-035: an oversized provider response is refused while reading, with and without a
    /// `Content-Length` header; a normal one is parsed.
    #[tokio::test]
    async fn provider_response_size_is_limited() {
        let small = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"sub\":\"a\"}".to_vec(),
        )
        .await;
        assert_eq!(get_json(&small, None, false).await.unwrap(), serde_json::json!({"sub": "a"}));

        let body = vec![b' '; MAX_PROVIDER_RESPONSE + 1];
        let mut announced = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
        announced.extend_from_slice(&body);
        let mut unannounced = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        unannounced.extend_from_slice(&body);
        for resp in [announced, unannounced] {
            let url = serve_once(resp).await;
            match get_json(&url, None, false).await {
                Err(OidcError::Request(e)) => assert_eq!(e, "provider response too large"),
                other => panic!("expected size error, got {other:?}"),
            }
        }
    }

    /// PR-171: a redirect from an allowed endpoint to plain HTTP elsewhere is not followed.
    #[tokio::test]
    async fn downgrade_redirect_is_refused() {
        let url = serve_once(
            b"HTTP/1.1 302 Found\r\nLocation: http://idp.example.invalid/userinfo\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )
        .await;
        assert!(matches!(get_json(&url, Some("tok"), false).await, Err(OidcError::Request(_))));
    }

    #[test]
    fn redirect_url_order() {
        let u = redirect_url(
            "http://i/authorize",
            "cid",
            "https://h/cb/",
            &["openid".into(), "openid".into()],
            "st",
            &[("login_hint".into(), "a~b".into())],
        );
        assert_eq!(
            u,
            "http://i/authorize?client_id=cid&redirect_uri=https%3A%2F%2Fh%2Fcb%2F&scope=openid&response_type=code&state=st&login_hint=a~b"
        );
    }
}

#[cfg(test)]
mod discovery_cache_tests {
    use super::*;

    /// DoS audit 2026-12: entries expire after the TTL; the map never grows beyond its maximum.
    #[test]
    fn ttl_and_bound() {
        let t0 = std::time::Instant::now();
        let mut c = DiscoveryCache::default();
        let doc = |n: i64| {
            let mut m = Map::new();
            m.insert("n".into(), Value::from(n));
            m
        };
        let k = ("https://idp.example/.well-known/openid-configuration".to_string(), false);
        discovery_store(&mut c, k.clone(), doc(1), t0);
        assert_eq!(discovery_cached(&c, &k, t0 + Duration::from_secs(599)), Some(doc(1)));
        assert_eq!(discovery_cached(&c, &k, t0 + DISCOVERY_TTL), None, "expired");
        assert_eq!(discovery_cached(&c, &(k.0.clone(), true), t0), None, "insecure switch is part of the key");
        for i in 0..(DISCOVERY_CACHE_MAX as i64 + 10) {
            discovery_store(&mut c, (format!("https://idp{i}.example/"), false), doc(i), t0 + Duration::from_millis(i as u64 + 1));
        }
        assert!(c.len() <= DISCOVERY_CACHE_MAX);
        assert!(c.contains_key(&(format!("https://idp{}.example/", DISCOVERY_CACHE_MAX + 9), false)), "newest kept");
    }

    /// The client is built once per switch value and reused.
    #[test]
    fn client_reused() {
        assert!(client(false).is_ok());
        assert!(client(true).is_ok());
    }
}
