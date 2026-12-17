//! One shared budget of second-factor attempts per user (PaperRust, security audit 2026-12
//! finding B).
//!
//! upstream: allauth 65.20.1 mfa/base/forms.py (`BaseAuthenticateForm.clean_code`:
//! `ratelimit.consume(request, action="login_failed", key=f"mfa-auth-user-{user.pk}")` with
//! `ACCOUNT_RATE_LIMITS["login_failed"] = "10/m/ip,5/300s/key"`), core/internal/ratelimit.py
//! (`get_cache_key`: the `key` source is the SHA-256 hex digest).
//!
//! Upstream limits only the allauth login page; `/api/token/` checks the TOTP code with no
//! limit of its own besides the DRF `login` throttle (5/min). With a stolen password that added
//! up to 5 guesses per minute on the token API plus 5 per 300 s on the login page. Here every
//! second-factor check – `/api/token/`, `POST /rs/api/v2/auth/devices` and the login page in
//! pl-accounts – counts against the **same** cache entry: the `5/300s/key` limit of allauth's
//! `login_failed` action with the key `mfa-auth-user-<uid>`. An attempt is counted before the
//! code is compared; a correct code clears the budget (like allauth's `ratelimit.clear`).
//! The history uses the same pickle float list and the same compare-and-set as pl-accounts'
//! `ratelimit::consume`, so both sides see one counter.

use sha2::{Digest, Sha256};

use crate::throttle::{self, Rate};

/// allauth `BaseAuthenticateForm.clean_code`: `key=f"mfa-auth-user-{user.pk}"`.
pub fn source_key(user_id: i64) -> String {
    format!("mfa-auth-user-{user_id}")
}

/// The per-key part of allauth's `login_failed` rate (`5/300s/key`).
pub const RATE: Rate = Rate { num_requests: 5, duration: 300.0 };

/// The rate string as pl-accounts writes it into `ACCOUNT_RATE_LIMITS["login_failed"]`.
pub const RATE_SPEC: &str = "5/300s/key";

/// Cache key of the budget: `allauth:rl:allauth.account:login_failed:300s:<sha256(source_key)>`
/// (same format as pl-accounts' `ratelimit::cache_key` for a `key` rate).
pub fn cache_key(user_id: i64) -> String {
    let digest: String = Sha256::digest(source_key(user_id).as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("allauth:rl:allauth.account:login_failed:300s:{digest}")
}

fn now_f64() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Count one second-factor attempt of `user_id`. `Ok(Ok(()))` = allowed (the attempt is
/// recorded), `Ok(Err(wait))` = budget used up, the code must not be compared at all.
pub async fn consume(cache: &pl_core::cache::DjangoCache<'_>, user_id: i64) -> Result<Result<(), Option<f64>>, pl_core::ApiError> {
    throttle::allow_cached(cache, &cache_key(user_id), RATE, now_f64()).await
}

/// A correct code was given: empty the budget (allauth `ratelimit.clear` after a successful
/// `clean_code`).
pub async fn clear(cache: &pl_core::cache::DjangoCache<'_>, user_id: i64) -> Result<(), pl_core::ApiError> {
    cache.delete(&cache_key(user_id)).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit 2026-12 finding B: key format equals allauth's `get_cache_key` for a `key` rate
    /// (checked against pl-accounts in its own test), and the budget is 5 attempts per 300 s.
    #[test]
    fn key_and_rate() {
        let k = cache_key(7);
        assert!(k.starts_with("allauth:rl:allauth.account:login_failed:300s:"));
        assert_eq!(k.len(), "allauth:rl:allauth.account:login_failed:300s:".len() + 64);
        assert_ne!(cache_key(7), cache_key(8));
        assert!(pl_core::cache::is_guarded_key(&k));
        let mut h = Vec::new();
        for i in 0..5 {
            h = throttle::decide(h, RATE, 1000.0 + f64::from(i)).unwrap();
        }
        assert!(throttle::decide(h.clone(), RATE, 1100.0).is_err(), "sixth attempt within 300 s refused");
        assert!(throttle::decide(h, RATE, 1300.5).is_ok(), "window over");
    }

    /// Audit 2026-12 finding B: attempts from different entry points share one budget.
    #[tokio::test]
    async fn token_and_device_attempts_share_one_budget() {
        let env = pl_core::config::Env::from_pairs([("PAPERLESS_SECRET_KEY", "test-only-0123456789abcdefghijklmnopqrstuvwxyzABCDEFG")]);
        let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://u:p@127.0.0.1:1/x").unwrap();
        let st = pl_core::AppState::with_pool(pl_core::Config::from_env_map(env).unwrap(), pool).unwrap();
        st.keep_guarded_keys_local();
        let cache = st.cache();
        for _ in 0..5 {
            assert!(consume(&cache, 42).await.unwrap().is_ok());
        }
        assert!(consume(&cache, 42).await.unwrap().is_err(), "sixth attempt refused, whichever endpoint");
        assert!(consume(&cache, 43).await.unwrap().is_ok(), "other users unaffected");
        clear(&cache, 42).await.unwrap();
        assert!(consume(&cache, 42).await.unwrap().is_ok(), "a correct code resets the budget");
    }
}
