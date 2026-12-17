//! `GET /api/oauth/callback/` – `OauthCallbackView` (standalone, docs/STANDALONE-GAPS.md).
//!
//! upstream: src/paperless_mail/views.py@v3.4.2 (`OauthCallbackView.get`),
//! src/paperless_mail/oauth.py@v3.4.2 (`PaperlessMailOAuth2Manager`: `oauth_callback_url`,
//! `oauth_redirect_url`, `validate_state`, `get_gmail_access_token`/`get_outlook_access_token`),
//! httpx_oauth/oauth2.py@0.17.0 (`get_access_token`: `client_secret_post`, `Accept:
//! application/json`, HTTP status ≥ 400 / invalid JSON → `GetAccessTokenError`).
//!
//! The `oauth_state` session value is written by `ui_settings.get` (pl-auth-api).
//! Permissions: `IsAuthenticated` only (DRF 401/403 from pl-authz); without
//! `paperless_mail.add_mailaccount` → 400 text.

use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use pl_authz::AuthUser;
use pl_core::{ApiError, AppState, QueryParams};
use serde_json::Value;

const INVALID: &str = "Invalid request, see logs for more detail";

fn bad_request(text: &str) -> Response {
    ApiError::django_text(StatusCode::BAD_REQUEST, text).into_response()
}

/// `HttpResponseRedirect(url)`.
fn redirect(url: &str) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FOUND;
    if let Ok(v) = HeaderValue::from_str(url) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r
}

/// `oauth_redirect_url`: `f"{'http://localhost:4200/' if DEBUG else BASE_URL}mail"`.
pub fn oauth_redirect_url(cfg: &pl_core::Config) -> String {
    format!("{}mail", if cfg.debug { "http://localhost:4200/" } else { cfg.base_url.as_str() })
}

/// `oauth_callback_url` (same as pl-auth-api `ui_settings::oauth_callback_url`).
pub fn oauth_callback_url(cfg: &pl_core::Config) -> String {
    let base = cfg.oauth_callback_base_url.clone().or_else(|| cfg.paperless_url.clone()).unwrap_or_else(|| "None".into());
    format!("{base}{}api/oauth/callback/", cfg.base_url)
}

/// How long a state from the session list `oauth_states` is accepted.
pub const OAUTH_STATE_TTL_SECS: i64 = 600;

/// The states this session may complete an authorization with.
///
/// upstream keeps one value, `oauth_state`, replaced by every load of the UI settings, so a
/// second tab invalidates a sign-in already started. PaperRust also accepts the list
/// `oauth_states`: an object `{"<state>": <created, unix seconds>}` (entries older than
/// [`OAUTH_STATE_TTL_SECS`] are ignored) or an array of state strings.
pub fn accepted_states(session: &serde_json::Map<String, Value>, now_unix: i64) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(s) = session.get("oauth_state").and_then(Value::as_str) {
        out.push(s.to_string());
    }
    match session.get("oauth_states") {
        Some(Value::Object(m)) => {
            for (state, created) in m {
                let fresh = created.as_i64().is_some_and(|c| c <= now_unix && now_unix - c <= OAUTH_STATE_TTL_SECS);
                if fresh {
                    out.push(state.clone());
                }
            }
        }
        Some(Value::Array(a)) => out.extend(a.iter().filter_map(Value::as_str).map(str::to_string)),
        _ => {}
    }
    out.retain(|s| !s.is_empty());
    out
}

/// `request.session.get("oauth_state")` (+ the PaperRust list, see [`accepted_states`]).
async fn session_oauth_states(state: &AppState, headers: &HeaderMap) -> Result<Vec<String>, ApiError> {
    let cfg = state.config();
    let cookies = pl_authz::csrf::parse_cookies(headers);
    let Some(key) = pl_authz::csrf::cookie(&cookies, &cfg.session_cookie_name).map(str::to_string) else {
        return Ok(Vec::new());
    };
    if key.chars().count() < 8 || key.contains('\0') {
        return Ok(Vec::new());
    }
    let row: Option<(String,)> = sqlx::query_as("SELECT session_data FROM django_session WHERE session_key = $1 AND expire_date > now()")
        .bind(&key)
        .fetch_optional(state.db())
        .await?;
    Ok(row.map(|(d,)| accepted_states(&pl_authz::signing::decode_session(&d, &cfg.secret_key), Utc::now().timestamp())).unwrap_or_default())
}

/// Which provider the callback is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Gmail,
    Outlook,
}

/// `scope is not None and "google" in scope` → Gmail; `scope is None` → Outlook; else invalid.
pub fn provider_for_scope(scope: Option<&str>) -> Option<Provider> {
    match scope {
        Some(s) if s.contains("google") => Some(Provider::Gmail),
        None => Some(Provider::Outlook),
        Some(_) => None,
    }
}

/// `str(timezone.now())` (aware UTC datetime).
fn py_now_str(now: chrono::DateTime<Utc>) -> String {
    let us = now.timestamp_subsec_micros();
    if us == 0 { now.format("%Y-%m-%d %H:%M:%S+00:00").to_string() } else { format!("{}.{us:06}+00:00", now.format("%Y-%m-%d %H:%M:%S")) }
}

/// `get_access_token(code, redirect_uri)`; `Ok(None)` = `GetAccessTokenError`.
async fn get_access_token(url: &str, code: &str, redirect_uri: &str, client_id: &str, client_secret: &str) -> Option<Value> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("client_secret", client_secret),
    ];
    let client = reqwest::Client::builder()
        .user_agent(pl_core::brand::USER_AGENT)
        .timeout(crate::oauth::OAUTH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let resp = match client.post(url).header("Accept", "application/json").form(&form).send().await {
        Ok(r) if r.status().as_u16() >= 400 => {
            tracing::error!(target: "paperless_mail", "Error getting access token from OAuth provider (HTTP {})", r.status());
            return None;
        }
        Ok(r) => r,
        Err(e) => {
            tracing::error!(target: "paperless_mail", "Error getting access token from OAuth provider: {}", e.without_url());
            return None;
        }
    };
    resp.json::<Value>().await.ok()
}

/// `GET /api/oauth/callback/`
pub async fn callback(State(state): State<AppState>, auth: AuthUser, headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let user = auth.user();
    if !user.has_perm("paperless_mail.add_mailaccount") {
        return bad_request("You do not have permission to add mail accounts");
    }
    let params = QueryParams::parse(q.as_deref().unwrap_or(""));
    let Some(code) = params.get("code").map(str::to_string) else {
        tracing::error!(target: "paperless_mail", "Invalid oauth callback request: missing code");
        return bad_request(INVALID);
    };
    // Gmail passes scope as a query param, Outlook does not
    let scope = params.get("scope").map(str::to_string);
    let cfg = state.config().clone();
    let stored = match session_oauth_states(&state, &headers).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let given = params.get("state").unwrap_or("");
    // validate_state: settings.DEBUG or (len(state) > 0 and state == self.state)
    if !(cfg.debug || (!given.is_empty() && stored.iter().any(|s| s == given))) {
        tracing::error!(target: "paperless_mail", "Invalid oauth callback request: state validation failed");
        return bad_request(INVALID);
    }
    let Some(provider) = provider_for_scope(scope.as_deref()) else {
        tracing::error!(target: "paperless_mail", "Invalid oauth callback request: unrecognized scope {:?}", scope.unwrap_or_default());
        return bad_request(INVALID);
    };
    let mail = crate::ctx::config(&cfg);
    let now = Utc::now();
    // client id/secret as they are now (a change saved in the settings applies without restart)
    let (account_type, imap_server, name, token_url, (client_id, client_secret)) = match provider {
        Provider::Gmail => (
            crate::oauth::ACCOUNT_TYPE_GMAIL,
            "imap.gmail.com",
            format!("Gmail OAuth {}", py_now_str(now)),
            mail.gmail_token_url.clone(),
            mail.gmail_credentials(),
        ),
        Provider::Outlook => (
            crate::oauth::ACCOUNT_TYPE_OUTLOOK,
            "outlook.office365.com",
            format!("Outlook OAuth {}", py_now_str(now)),
            mail.outlook_token_url.clone(),
            mail.outlook_credentials(),
        ),
    };
    let redirect_base = oauth_redirect_url(&cfg);
    let Some(result) = get_access_token(&token_url, &code, &oauth_callback_url(&cfg), &client_id, &client_secret).await else {
        tracing::error!(target: "paperless_mail", "Error getting access token from OAuth provider");
        return redirect(&format!("{redirect_base}?oauth_success=0"));
    };
    // result["access_token"] / ["refresh_token"] / ["expires_in"]: KeyError → 500
    let (Some(access_token), Some(refresh_token), Some(expires_in)) = (
        result.get("access_token").and_then(Value::as_str),
        result.get("refresh_token").and_then(Value::as_str),
        result.get("expires_in").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))),
    ) else {
        return ApiError::internal("KeyError in OAuth token response").into_response();
    };
    // upstream: `timedelta(seconds=…)` / the addition raise OverflowError → 500 (no panic here)
    let Some(expiration) = crate::oauth::expiration_after(Utc::now(), expires_in) else {
        return ApiError::internal("OverflowError in OAuth token response").into_response();
    };
    // MailAccount.objects.update_or_create(password, is_token, imap_server, refresh_token,
    // expiration, owner, defaults={name, username "", imap_security SSL, imap_port 993, account_type})
    let inserted: Result<(i32,), sqlx::Error> = sqlx::query_as(
        "INSERT INTO paperless_mail_mailaccount \
         (name, imap_server, imap_port, imap_security, username, password, is_token, character_set, \
          account_type, refresh_token, expiration, owner_id) \
         VALUES ($1, $2, 993, 2, '', $3, TRUE, 'UTF-8', $4, $5, $6, $7) RETURNING id",
    )
    .bind(&name)
    .bind(imap_server)
    .bind(access_token)
    .bind(account_type)
    .bind(refresh_token)
    .bind(expiration)
    .bind(i32::try_from(user.id).unwrap_or_default())
    .fetch_one(state.db())
    .await;
    match inserted {
        Ok((id,)) => {
            // PR-453: a state is good for one completed authorization. The account exists already,
            // so a failure here is logged and does not fail the callback.
            if let Err(e) = pl_authz::session::consume_oauth_state(&state, &headers, given).await {
                tracing::error!(target: "paperless_mail", error = ?e.status(), "could not invalidate the used OAuth state");
            }
            redirect(&format!("{redirect_base}?oauth_success=1&account_id={id}"))
        }
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// Route `oauth.callback`.
pub fn routes() -> Vec<pl_core::ApiRoute> {
    use axum::http::Method;
    use axum::routing::get;
    use pl_core::route::{ALLOW_READ_ONLY, drf_view};
    vec![pl_core::ApiRoute::new(
        "oauth.callback",
        Method::GET,
        "/api/oauth/callback/",
        "src/paperless_mail/views.py::OauthCallbackView.get",
        drf_view(get(callback), ALLOW_READ_ONLY),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_dispatch() {
        assert_eq!(provider_for_scope(Some("https://mail.google.com/")), Some(Provider::Gmail));
        assert_eq!(provider_for_scope(None), Some(Provider::Outlook));
        assert_eq!(provider_for_scope(Some("")), None);
        assert_eq!(provider_for_scope(Some("openid")), None);
    }

    /// PR-453: several authorizations started in one browser session can each be completed.
    #[test]
    fn several_states_per_session() {
        let now = 1_800_000_000;
        let session = |v: Value| v.as_object().cloned().unwrap_or_default();
        // upstream shape: one value
        assert_eq!(accepted_states(&session(serde_json::json!({"oauth_state": "a"})), now), vec!["a".to_string()]);
        // list with creation times: fresh ones count, expired and future-dated ones do not
        let s = session(serde_json::json!({
            "oauth_state": "c",
            "oauth_states": {"a": now - 30, "b": now - 599, "old": now - 601, "future": now + 5, "bad": "x"}
        }));
        let mut got = accepted_states(&s, now);
        got.sort();
        assert_eq!(got, vec!["a".to_string(), "b".to_string(), "c".to_string()]);
        assert_eq!(
            accepted_states(&session(serde_json::json!({"oauth_states": ["a", "", 5, "b"]})), now),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(accepted_states(&session(serde_json::json!({"oauth_state": ""})), now).is_empty());
        assert!(accepted_states(&session(serde_json::json!({})), now).is_empty());
    }

    #[test]
    fn python_datetime_str() {
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-09T23:40:12.000120Z").unwrap().with_timezone(&Utc);
        assert_eq!(py_now_str(t), "2026-11-09 23:40:12.000120+00:00");
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-09T23:40:12Z").unwrap().with_timezone(&Utc);
        assert_eq!(py_now_str(t), "2026-11-09 23:40:12+00:00");
    }
}
