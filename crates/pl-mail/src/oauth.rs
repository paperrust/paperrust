//! OAuth token refresh for the connection test (Gmail/Outlook).
//!
//! upstream: src/paperless_mail/oauth.py@v3.4.2 (PaperlessMailOAuth2Manager.refresh_account_oauth_token),
//! httpx_oauth/oauth2.py@0.17.0 (BaseOAuth2.refresh_token, build_request with client_secret_post,
//! send_request → RefreshTokenError on HTTP error/status ≥ 400, get_json).
//! The callback `/api/oauth/callback/` is in [`crate::oauth_callback`].

use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::ctx;
use crate::error::{ApiError, ApiResult};

pub const ACCOUNT_TYPE_GMAIL: i16 = 2;
pub const ACCOUNT_TYPE_OUTLOOK: i16 = 3;

/// Stored account, as far as needed for the refresh.
#[derive(Debug, Clone)]
pub struct StoredAccount {
    pub id: i32,
    pub account_type: i16,
    pub refresh_token: Option<String>,
}

/// httpx default (review 2 N27): 5 s timeout, no redirects. Without a timeout,
/// `POST /api/mail_accounts/test/` would hang until the OS TCP timeout.
pub const OAUTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn oauth_client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(pl_core::brand::USER_AGENT)
            .timeout(OAUTH_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    })
}

/// Answer of the token endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TokenGrant {
    access_token: String,
    expires_in: i64,
    refresh_token: Option<String>,
}

/// The request to the token endpoint (no database). `Ok(None)` = `RefreshTokenError` (logged),
/// `Err` = missing response fields (upstream KeyError → 500).
async fn request_refresh(account: &StoredAccount, refresh_token: &str, cfg: &ctx::MailConfig) -> ApiResult<Option<TokenGrant>> {
    let (url, (client_id, client_secret)) = match account.account_type {
        ACCOUNT_TYPE_GMAIL => (&cfg.gmail_token_url, cfg.gmail_credentials()),
        ACCOUNT_TYPE_OUTLOOK => (&cfg.outlook_token_url, cfg.outlook_credentials()),
        _ => {
            tracing::error!(target: "pl_mail", "Account {} does not use OAuth", account.id);
            return Ok(None);
        }
    };
    // httpx encodes None as an empty string
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
    ];
    let resp = oauth_client().post(url).header("Accept", "application/json").form(&form).send().await;
    let resp = match resp {
        Ok(r) if r.status().is_client_error() || r.status().is_server_error() => {
            tracing::error!(target: "pl_mail", "Failed to refresh oauth token for account {}: HTTP {}", account.id, r.status());
            return Ok(None);
        }
        Ok(r) => r,
        Err(e) => {
            tracing::error!(target: "pl_mail", "Failed to refresh oauth token for account {}: {}", account.id, e.without_url());
            return Ok(None);
        }
    };
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => {
            tracing::error!(target: "pl_mail", "Failed to refresh oauth token for account {}: Invalid JSON content", account.id);
            return Ok(None);
        }
    };
    let access_token = data
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::internal("oauth refresh: access_token missing"))?
        .to_string();
    let expires_in = data
        .get("expires_in")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .ok_or_else(|| ApiError::internal("oauth refresh: expires_in missing"))?;
    let refresh_token = data.get("refresh_token").and_then(Value::as_str).map(str::to_string);
    Ok(Some(TokenGrant { access_token, expires_in, refresh_token }))
}

/// Expiry of a token granted at `now` for `expires_in` seconds. `expires_in` comes from the
/// provider's answer: `None` if it does not give a representable time (`Duration::seconds` and
/// `DateTime + Duration` panic there).
pub(crate) fn expiration_after(now: chrono::DateTime<Utc>, expires_in: i64) -> Option<chrono::DateTime<Utc>> {
    now.checked_add_signed(Duration::try_seconds(expires_in)?)
}

/// What to do once the account row is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// The row is the one the caller read and its token is expired: ask the provider.
    Refresh,
    /// The stored token is valid (another refresh finished first): use it, no request.
    UseStored,
    /// Credentials or provider were changed since the caller read the account: leave them.
    Changed,
}

fn decide(
    caller: &StoredAccount,
    stored_refresh: Option<&str>,
    stored_type: i16,
    is_token: bool,
    expiration: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> Decision {
    let valid = is_token && expiration.is_some_and(|e| e > now);
    if valid {
        return Decision::UseStored;
    }
    if !is_token || stored_type != caller.account_type || stored_refresh != caller.refresh_token.as_deref() {
        return Decision::Changed;
    }
    Decision::Refresh
}

/// `refresh_account_oauth_token(account)`: `Ok(Some(password to log in with))` on success,
/// `Ok(None)` on failure (→ MailError), `Err` for exceptions that upstream does not
/// catch (KeyError on missing response fields → 500).
///
/// PaperRust (Known differences): upstream saves the new tokens by account id alone. Here the
/// account row is locked (`FOR UPDATE`) for the refresh, so refreshes of one account run one
/// after the other and an account edit waits for the result; the row is read again under the
/// lock and the tokens are stored only if it still is the version `account` was read from. A
/// token another refresh stored meanwhile is used as it is; credentials changed on purpose are
/// never overwritten.
pub async fn refresh_account_oauth_token(db: &PgPool, account: &StoredAccount, cfg: &ctx::MailConfig) -> ApiResult<Option<String>> {
    let Some(refresh_token) = account.refresh_token.as_deref() else {
        tracing::error!(target: "pl_mail", "Account {} has no refresh token to use", account.id);
        return Ok(None);
    };
    if !matches!(account.account_type, ACCOUNT_TYPE_GMAIL | ACCOUNT_TYPE_OUTLOOK) {
        tracing::error!(target: "pl_mail", "Account {} does not use OAuth", account.id);
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    #[allow(clippy::type_complexity)]
    let row: Option<(String, Option<String>, Option<chrono::DateTime<Utc>>, i16, bool)> = sqlx::query_as(
        "SELECT password, refresh_token, expiration, account_type, is_token FROM paperless_mail_mailaccount WHERE id = $1 FOR UPDATE",
    )
    .bind(account.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((password, stored_refresh, expiration, stored_type, is_token)) = row else {
        tracing::error!(target: "pl_mail", "Account {} no longer exists", account.id);
        return Ok(None);
    };
    match decide(account, stored_refresh.as_deref(), stored_type, is_token, expiration, Utc::now()) {
        Decision::UseStored => {
            tracing::debug!(target: "pl_mail", "Account {} already has a valid oauth token", account.id);
            return Ok(Some(password));
        }
        Decision::Changed => {
            tracing::warn!(target: "pl_mail", "Account {} was changed while its oauth token was due; not refreshed in this run", account.id);
            return Ok(None);
        }
        Decision::Refresh => {}
    }
    let Some(grant) = request_refresh(account, refresh_token, cfg).await? else {
        return Ok(None);
    };
    // upstream: `timezone.now() + timedelta(seconds=…)` raises OverflowError for a number outside
    // the range of a date (uncaught → 500); here the same request fails without a panic.
    let Some(expiration) = expiration_after(Utc::now(), grant.expires_in) else {
        return Err(ApiError::internal("oauth refresh: expires_in out of range"));
    };
    // account.save(): password, expiry and possibly new refresh token
    sqlx::query(
        "UPDATE paperless_mail_mailaccount SET password = $2, expiration = $3, \
         refresh_token = COALESCE($4, refresh_token) WHERE id = $1",
    )
    .bind(account.id)
    .bind(&grant.access_token)
    .bind(expiration)
    .bind(grant.refresh_token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::debug!(target: "pl_mail", "Successfully refreshed oauth token for account {}", account.id);
    Ok(Some(grant.access_token))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 2 N27: a token endpoint that never answers leads, after the httpx timeout, to
    /// `Ok(None)` (→ "Unable to refresh oauth token") instead of a hanging request.
    #[tokio::test]
    async fn refresh_times_out_like_httpx() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept().await {
                held.push(s); // never answer
            }
        });
        let core = pl_core::Config::from_env_map(pl_core::config::Env::from_pairs([(
            "PAPERLESS_SECRET_KEY",
            "pl-mail-tests-only-0123456789abcdefghijklmnopqrstuvwxyz",
        )]))
        .unwrap();
        let mut cfg = ctx::MailConfig::from_core(&core);
        cfg.gmail_token_url = format!("http://{addr}/token");
        let acc = StoredAccount { id: 1, account_type: ACCOUNT_TYPE_GMAIL, refresh_token: Some("r".into()) };
        let start = std::time::Instant::now();
        let r = tokio::time::timeout(OAUTH_TIMEOUT * 3, request_refresh(&acc, "r", &cfg)).await;
        assert!(matches!(r, Ok(Ok(None))), "must give up after the client timeout");
        assert!(start.elapsed() >= OAUTH_TIMEOUT);
    }

    /// Lean finding M-1: an `expires_in` outside the range of a date is refused instead of
    /// panicking in `Duration::seconds` / `DateTime + Duration`.
    #[test]
    fn expiry_from_the_provider_cannot_panic() {
        let now = Utc::now();
        assert_eq!(expiration_after(now, 3600), Some(now + Duration::minutes(60)));
        assert_eq!(expiration_after(now, -60), Some(now - Duration::minutes(1)));
        assert_eq!(expiration_after(now, i64::MAX), None);
        assert_eq!(expiration_after(now, i64::MIN), None);
        // inside the range of `Duration`, outside the range of a date
        assert_eq!(expiration_after(now, i64::MAX / 1000), None);
    }

    /// PR-387: a refresh only stores tokens for the account version it started from.
    #[test]
    fn refresh_respects_changes_made_meanwhile() {
        let now = Utc::now();
        let past = Some(now - Duration::minutes(5));
        let future = Some(now + Duration::minutes(50));
        let caller = StoredAccount { id: 1, account_type: ACCOUNT_TYPE_GMAIL, refresh_token: Some("r1".into()) };
        // unchanged and expired: refresh
        assert_eq!(decide(&caller, Some("r1"), ACCOUNT_TYPE_GMAIL, true, past, now), Decision::Refresh);
        // another refresh finished while this one waited for the row lock (rotated or not)
        assert_eq!(decide(&caller, Some("r2"), ACCOUNT_TYPE_GMAIL, true, future, now), Decision::UseStored);
        assert_eq!(decide(&caller, Some("r1"), ACCOUNT_TYPE_GMAIL, true, future, now), Decision::UseStored);
        // the user connected the account anew / changed the provider / switched to a password
        assert_eq!(decide(&caller, Some("r2"), ACCOUNT_TYPE_GMAIL, true, past, now), Decision::Changed);
        assert_eq!(decide(&caller, Some("r1"), ACCOUNT_TYPE_OUTLOOK, true, past, now), Decision::Changed);
        assert_eq!(decide(&caller, Some("r1"), ACCOUNT_TYPE_GMAIL, false, past, now), Decision::Changed);
        assert_eq!(decide(&caller, None, ACCOUNT_TYPE_GMAIL, true, None, now), Decision::Changed);
    }

    /// PR-452: client data saved in the UI after start applies to the next use.
    #[test]
    fn oauth_client_data_is_read_live() {
        let core = pl_core::Config::from_env_map(pl_core::config::Env::from_pairs([
            ("PAPERLESS_SECRET_KEY", "pl-mail-tests-only-0123456789abcdefghijklmnopqrstuvwxyz"),
            ("PAPERLESS_OUTLOOK_OAUTH_CLIENT_ID", "old-id"),
            ("PAPERLESS_OUTLOOK_OAUTH_CLIENT_SECRET", "old-secret"),
        ]))
        .unwrap();
        let cfg = ctx::MailConfig::from_core(&core);
        if std::env::var_os("PAPERLESS_OUTLOOK_OAUTH_CLIENT_ID").is_some() || std::env::var_os("PAPERRUST_OUTLOOK_OAUTH_CLIENT_ID").is_some() {
            return; // the process environment wins over saved values; nothing to show here
        }
        assert_eq!(cfg.outlook_credentials(), ("old-id".to_string(), "old-secret".to_string()));
        // what pl-settings publishes after a change in the UI
        pl_core::config::set_live_overlay(
            [("PAPERRUST_OUTLOOK_OAUTH_CLIENT_ID".to_string(), "new-id".to_string())].into_iter().collect(),
        );
        let now = cfg.outlook_credentials();
        pl_core::config::set_live_overlay(Default::default());
        assert_eq!(now, ("new-id".to_string(), "old-secret".to_string()));
    }

    #[test]
    fn mail_config_from_core() {
        let core = pl_core::Config::from_env_map(pl_core::config::Env::from_pairs([
            ("PAPERLESS_SECRET_KEY", "pl-mail-tests-only-0123456789abcdefghijklmnopqrstuvwxyz"),
            ("PAPERLESS_EMAIL_ALLOW_INTERNAL_HOSTS", "false"),
            ("PAPERLESS_GMAIL_OAUTH_CLIENT_ID", "cid"),
            ("PAPERLESS_PROXY_SSL_HEADER", r#"["HTTP_X_FORWARDED_PROTO", "https"]"#),
        ]))
        .unwrap();
        let c = ctx::MailConfig::from_core(&core);
        assert!(!c.allow_internal_hosts);
        assert_eq!(c.gmail_client_id.as_deref(), Some("cid"));
        assert_eq!(c.proxy_ssl_header, Some(("x-forwarded-proto".into(), "https".into())));
    }
}
