//! allauth rate limiting in the shared Django cache.
//!
//! upstream: allauth 65.20.1 core/internal/ratelimit.py (`parse_rates`, `get_cache_key`,
//! `cache_lock`, `apply_rate`, `_consume_single_rate`, `SingleRateLimitUsage.rollback`, `clear`,
//! `handler429`), core/internal/httpkit.py (`get_client_ip`, `clean_client_ip`,
//! `get_client_ip_from_xff`).
//! Keys carry the time window since 2026-11-15 (security fix taken from allauth 65.21.1, own
//! implementation) – no longer identical to allauth 65.20.1; Django no longer runs alongside.
//!
//! Deviation (PR-366): allauth serialises writers with `cache.add("<key>:lock", True, 10)` and
//! deletes that lock without checking who owns it, so a writer that was paused for longer than
//! the lock lives could release its successor's lock and write back an older history. Here every
//! change of a history is an atomic compare-and-set against exactly the value that was read
//! (`pl_core::cache::Cache::compare_and_set`); a stale writer loses and starts over. No lock key.

use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::cache::{Cache, CacheError, pickle_float_list, unpickle_float_list};

/// `Rate(amount, duration, per)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub amount: usize,
    pub duration: f64,
    pub per: Per,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Per {
    Ip,
    User,
    Key,
}

fn parse_duration(d: &str) -> Option<f64> {
    let unit = d.chars().last()?;
    let mult = match unit {
        's' => 1.0,
        'm' => 60.0,
        'h' => 3600.0,
        'd' => 86400.0,
        _ => return None,
    };
    let v = &d[..d.len() - 1];
    let n = if v.is_empty() { 1.0 } else { v.parse::<f64>().ok()? };
    Some(n * mult)
}

/// `parse_rates("10/m/ip,5/300s/key")`.
pub fn parse_rates(rates: &str) -> Vec<Rate> {
    rates
        .trim()
        .split(',')
        .filter(|p| !p.trim().is_empty())
        .filter_map(|p| {
            let parts: Vec<&str> = p.trim().split('/').collect();
            let (amount, dur, per) = match parts.as_slice() {
                [a, d] => (*a, *d, "ip"),
                [a, d, p] => (*a, *d, *p),
                _ => return None,
            };
            Some(Rate {
                amount: amount.parse().ok()?,
                duration: parse_duration(dur)?,
                per: match per {
                    "ip" => Per::Ip,
                    "user" => Per::User,
                    "key" => Per::Key,
                    _ => return None,
                },
            })
        })
        .collect()
}

/// Source of the limit (IP, user id, arbitrary key).
#[derive(Debug, Clone, Default)]
pub struct Subject<'a> {
    pub ip: Option<&'a str>,
    pub user_id: Option<i64>,
    pub key: Option<&'a str>,
}

/// Time window as key part: whole seconds without decimals (`300s`), otherwise like `f64` (`0.5s`).
fn window_part(duration: f64) -> String {
    if duration.fract() == 0.0 && duration.abs() < 1e15 { format!("{}s", duration as i64) } else { format!("{duration}s") }
}

/// `get_cache_key(app="allauth.account", action, rate, key, user)`, additionally with the time window of the
/// rate: two limits for the same action and source with different windows (e.g. `5/m/ip,20/h/ip`)
/// count separately instead of sharing one counter (otherwise the short window trims the long one's
/// history when writing). Idea from allauth 65.21.1. Format:
/// `allauth:rl:allauth.account:<action>:<window>:<source>`.
pub fn cache_key(action: &str, rate: &Rate, s: &Subject<'_>) -> Option<String> {
    let source = match rate.per {
        Per::Ip => format!("ip:{}", s.ip?),
        Per::User => format!("user:{}", s.user_id?),
        Per::Key => {
            let h = Sha256::digest(s.key?.as_bytes());
            h.iter().map(|b| format!("{b:02x}")).collect()
        }
    };
    let window = window_part(rate.duration);
    Some(format!("allauth:rl:allauth.account:{action}:{window}:{source}"))
}

/// `apply_rate(history, now, rate)` → (allowed, new history).
pub fn apply_rate(mut history: Vec<f64>, now: f64, rate: &Rate, dry_run: bool) -> (bool, Vec<f64>) {
    while history.last().is_some_and(|&t| t <= now - rate.duration) {
        history.pop();
    }
    let allowed = history.len() < rate.amount;
    if allowed && !dry_run {
        history.insert(0, now);
    }
    (allowed, history)
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// One consumed unit (for `rollback`).
#[derive(Debug, Clone)]
pub struct Usage {
    pub cache_key: String,
    pub timestamp: f64,
    pub duration: f64,
}

/// Longest time a writer keeps retrying a contended history (allauth's lock waited 1 s as well).
const CONTENTION_DEADLINE: Duration = Duration::from_secs(1);

/// Change the history stored under `key` atomically. `change` gets the current history and
/// returns a result plus the history to store (`None` = nothing to write). The write only
/// succeeds if the stored value is still the one that was read; otherwise the step is repeated
/// with the fresh value. `Ok(None)`: no write got through before [`CONTENTION_DEADLINE`] (or the
/// guarded cache area is full) – callers treat that as "limited" (fail closed).
async fn update_history<T>(
    cache: &Cache,
    key: &str,
    ttl: u64,
    change: impl Fn(Vec<f64>) -> (T, Option<Vec<f64>>),
) -> Result<Option<T>, CacheError> {
    let deadline = std::time::Instant::now() + CONTENTION_DEADLINE;
    let mut retry = 0.005f64;
    loop {
        let raw = cache.get(key).await?;
        let current = raw.as_deref().map(|r| unpickle_float_list(r).unwrap_or_default()).unwrap_or_default();
        let (out, new) = change(current);
        let Some(new) = new else { return Ok(Some(out)) };
        if cache.compare_and_set(key, raw.as_deref(), &pickle_float_list(&new), ttl).await? {
            return Ok(Some(out));
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_secs_f64(retry).min(remaining)).await;
        retry = (retry * 2.0).min(0.05);
    }
}

/// `consume(request, action=…, key=…, user=…)` (POST; GET is not limited by allauth).
/// `Ok(None)` = limited.
pub async fn consume(cache: &Cache, action: &str, rates: &str, s: &Subject<'_>, dry_run: bool) -> Result<Option<Vec<Usage>>, CacheError> {
    let mut usages = Vec::new();
    for rate in parse_rates(rates) {
        let Some(key) = cache_key(action, &rate, s) else {
            // ImproperlyConfigured in allauth – does not occur with paperless
            continue;
        };
        let result = update_history(cache, &key, rate.duration as u64, |h| {
            let t = now();
            let (allowed, h) = apply_rate(h, t, &rate, dry_run);
            ((allowed, t), (allowed && !dry_run).then_some(h))
        })
        .await?;
        match result {
            Some((true, t)) => usages.push(Usage { cache_key: key, timestamp: t, duration: rate.duration }),
            _ => return Ok(None),
        }
    }
    Ok(Some(usages))
}

/// `RateLimitUsage.rollback()`.
pub async fn rollback(cache: &Cache, usages: &[Usage]) -> Result<(), CacheError> {
    for u in usages {
        // like allauth: if the history stays contended, the unit simply remains consumed
        update_history(cache, &u.cache_key, u.duration as u64, |h| {
            let before = h.len();
            let h: Vec<f64> = h.into_iter().filter(|t| *t != u.timestamp).collect();
            let changed = h.len() != before;
            ((), changed.then_some(h))
        })
        .await?;
    }
    Ok(())
}

/// `ratelimit.clear(request, action=…, key=…)`.
pub async fn clear(cache: &Cache, action: &str, rates: &str, s: &Subject<'_>) -> Result<(), CacheError> {
    for rate in parse_rates(rates) {
        if let Some(key) = cache_key(action, &rate, s) {
            // a single atomic delete; a concurrent `consume` notices it through its compare-and-set
            cache.delete(&key).await?;
        }
    }
    Ok(())
}

/// `handler429` without `429.html` (paperless/allauth ship none): status 429, `text/html`.
pub const HTML_429: &str = "<html>\n    <head><title>Too Many Requests</title></head>\n    <body>\n        <h1>429 Too Many Requests</h1>\n        <p>You have sent too many requests. Please try again later.</p>\n    </body>\n</html>";

/// `clean_client_ip`: strip port, normalize IP (`ipaddress.ip_address`).
pub fn clean_client_ip(ip: &str) -> Option<String> {
    let ip = ip.trim();
    let (domain, port) = pl_authz::csrf::split_domain_port(ip);
    let candidate = if !port.is_empty() && !domain.is_empty() {
        domain.trim_start_matches('[').trim_end_matches(']').to_string()
    } else {
        ip.to_string()
    };
    candidate.parse::<std::net::IpAddr>().ok().map(|a| a.to_string())
}

/// `truncate_ip`: IPv6 to the /64 prefix (`RATE_LIMIT_IPV6_PREFIX`).
pub fn truncate_ip(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(a)) => {
            let seg = a.segments();
            std::net::Ipv6Addr::new(seg[0], seg[1], seg[2], seg[3], 0, 0, 0, 0).to_string()
        }
        _ => ip.to_string(),
    }
}

/// `get_client_ip(request)` (trusted header or X-Forwarded-For with proxy count, otherwise
/// `REMOTE_ADDR`). `Err` = ImproperlyConfigured (too few XFF entries → 500).
/// Error: too few `X-Forwarded-For` entries for the proxy count.
#[derive(Debug, PartialEq, Eq)]
pub struct BadProxyCount;

pub fn client_ip(
    trusted_header: Option<&str>,
    trusted_proxy_count: i64,
    header: impl Fn(&str) -> Option<String>,
    remote_addr: Option<&str>,
) -> Result<Option<String>, BadProxyCount> {
    let ip = if let Some(h) = trusted_header {
        header(h)
    } else {
        let xff = header("x-forwarded-for");
        let from_xff = match xff {
            Some(x) if trusted_proxy_count > 0 => {
                let ips: Vec<&str> = x.split(',').collect();
                if (ips.len() as i64) < trusted_proxy_count {
                    return Err(BadProxyCount);
                }
                Some(ips[ips.len() - trusted_proxy_count as usize].to_string())
            }
            _ => None,
        };
        from_xff.filter(|s| !s.is_empty()).or_else(|| remote_addr.map(str::to_string))
    };
    Ok(ip.and_then(|i| clean_client_ip(&i)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates() {
        let r = parse_rates("10/m/ip,5/300s/key");
        assert_eq!(r[0], Rate { amount: 10, duration: 60.0, per: Per::Ip });
        assert_eq!(r[1], Rate { amount: 5, duration: 300.0, per: Per::Key });
        assert_eq!(parse_rates("30/m")[0].per, Per::Ip);
        assert!(parse_rates("").is_empty());
    }

    #[test]
    fn keys_like_allauth() {
        let rate = parse_rates("5/300s/key")[0];
        // sha256("127.0.0.1:8120:admin")
        let k = cache_key("login_failed", &rate, &Subject { key: Some("127.0.0.1:8120:admin"), ..Default::default() }).unwrap();
        assert!(k.starts_with("allauth:rl:allauth.account:login_failed:300s:"));
        assert_eq!(k.len(), "allauth:rl:allauth.account:login_failed:300s:".len() + 64);
        let ip = cache_key("login", &parse_rates("30/m/ip")[0], &Subject { ip: Some("1.2.3.4"), ..Default::default() }).unwrap();
        assert_eq!(ip, "allauth:rl:allauth.account:login:60s:ip:1.2.3.4");
        let user = cache_key("x", &parse_rates("1/0.5s/user")[0], &Subject { user_id: Some(7), ..Default::default() }).unwrap();
        assert_eq!(user, "allauth:rl:allauth.account:x:0.5s:user:7");
    }

    /// Audit 2026-12 finding B: the login page's MFA counter is exactly the cache entry that
    /// `/api/token/` and the device API consume (`pl_auth_api::mfa_budget`), with the same rate.
    #[test]
    fn mfa_budget_is_shared_with_the_token_api() {
        use pl_auth_api::mfa_budget;
        let rates = parse_rates(crate::settings::Settings::rate_limits("login_failed"));
        let key_rate = rates.iter().find(|r| r.per == Per::Key).copied().unwrap();
        assert_eq!(parse_rates(mfa_budget::RATE_SPEC), vec![key_rate]);
        assert_eq!(key_rate.amount, mfa_budget::RATE.num_requests);
        assert_eq!(key_rate.duration, mfa_budget::RATE.duration);
        let source = mfa_budget::source_key(7);
        assert_eq!(source, "mfa-auth-user-7");
        let page_key = cache_key("login_failed", &key_rate, &Subject { key: Some(&source), ..Default::default() }).unwrap();
        assert_eq!(page_key, mfa_budget::cache_key(7));
    }

    /// Attempts on the token API use up the login page's budget and vice versa.
    #[tokio::test]
    async fn mfa_budget_counts_across_entry_points() {
        use pl_auth_api::mfa_budget;
        let env = pl_core::config::Env::from_pairs([("PAPERLESS_DBHOST", "127.0.0.1"), ("PAPERLESS_SECRET_KEY", "test-only")]);
        let state = pl_core::AppState::new(pl_core::Config::from_env_map(env).unwrap()).unwrap();
        let cache = Cache::backend_only(&state);
        let source = mfa_budget::source_key(9);
        let s = Subject { ip: Some("1.2.3.4"), key: Some(&source), user_id: None };
        // three guesses on the token API, two on the login page: budget used up
        for _ in 0..3 {
            assert!(mfa_budget::consume(&state.cache(), 9).await.unwrap().is_ok());
        }
        for _ in 0..2 {
            assert!(consume(&cache, "login_failed", "5/300s/key", &s, false).await.unwrap().is_some());
        }
        assert!(consume(&cache, "login_failed", "5/300s/key", &s, false).await.unwrap().is_none(), "login page refuses the 6th");
        assert!(mfa_budget::consume(&state.cache(), 9).await.unwrap().is_err(), "token API refuses the 6th");
    }

    /// Two limits with different windows for the same action and source count separately.
    #[tokio::test]
    async fn windows_count_separately() {
        // process-local cache; the pool is never connected (lazy)
        let env = pl_core::config::Env::from_pairs([("PAPERLESS_DBHOST", "127.0.0.1"), ("PAPERLESS_SECRET_KEY", "test-only")]);
        let state = pl_core::AppState::new(pl_core::Config::from_env_map(env).unwrap()).unwrap();
        let cache = Cache::backend_only(&state);
        let rates = parse_rates("2/m/ip,3/h/ip");
        let s = Subject { ip: Some("1.2.3.4"), ..Default::default() };
        let minute = cache_key("login", &rates[0], &s).unwrap();
        let hour = cache_key("login", &rates[1], &s).unwrap();
        assert_ne!(minute, hour);
        for _ in 0..2 {
            assert!(consume(&cache, "login", "2/m/ip,3/h/ip", &s, false).await.unwrap().is_some());
        }
        // a separate counter per window with two hits
        let hits = |raw: Option<Vec<u8>>| raw.and_then(|r| unpickle_float_list(&r).ok()).map(|h| h.len());
        assert_eq!(hits(cache.get(&minute).await.unwrap()), Some(2));
        assert_eq!(hits(cache.get(&hour).await.unwrap()), Some(2));
        // third time: the minute limit (2) kicks in, the hour counter stays at 2
        assert!(consume(&cache, "login", "2/m/ip,3/h/ip", &s, false).await.unwrap().is_none());
        assert_eq!(hits(cache.get(&hour).await.unwrap()), Some(2));
        // only the hour limit: keeps counting alone up to 3
        assert!(consume(&cache, "login", "3/h/ip", &s, false).await.unwrap().is_some());
        assert_eq!(hits(cache.get(&hour).await.unwrap()), Some(3));
        assert!(consume(&cache, "login", "3/h/ip", &s, false).await.unwrap().is_none());
    }

    fn local_cache() -> Cache {
        let env = pl_core::config::Env::from_pairs([("PAPERLESS_DBHOST", "127.0.0.1"), ("PAPERLESS_SECRET_KEY", "test-only")]);
        let state = pl_core::AppState::new(pl_core::Config::from_env_map(env).unwrap()).unwrap();
        Cache::backend_only(&state)
    }

    /// PR-366: many simultaneous attempts never exceed the configured amount (no lost updates),
    /// and nothing is left behind besides the counter itself (no lock key).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_consumers_respect_the_limit() {
        let cache = local_cache();
        let mut tasks = Vec::new();
        for _ in 0..40 {
            let cache = cache.clone();
            tasks.push(tokio::spawn(async move {
                let s = Subject { ip: Some("1.2.3.4"), ..Default::default() };
                consume(&cache, "login_failed", "5/m/ip", &s, false).await.unwrap().is_some()
            }));
        }
        let mut allowed = 0;
        for t in tasks {
            if t.await.unwrap() {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 5);
        let key = cache_key("login_failed", &parse_rates("5/m/ip")[0], &Subject { ip: Some("1.2.3.4"), ..Default::default() }).unwrap();
        assert_eq!(cache.get(&key).await.unwrap().and_then(|r| unpickle_float_list(&r).ok()).map(|h| h.len()), Some(5));
        assert!(cache.get(&format!("{key}:lock")).await.unwrap().is_none());
    }

    /// PR-366: a writer that read an old history cannot publish it once somebody else wrote.
    #[tokio::test]
    async fn stale_writer_cannot_overwrite() {
        let cache = local_cache();
        let key = "allauth:rl:allauth.account:test:60s:ip:9.9.9.9";
        let old = pickle_float_list(&[1.0]);
        cache.set(key, &old, 60).await.unwrap();
        // successor writes a newer history
        let newer = pickle_float_list(&[3.0, 2.0, 1.0]);
        assert!(cache.compare_and_set(key, Some(&old), &newer, 60).await.unwrap());
        // the delayed writer still holds `old`: its write is refused and the newer state stays
        assert!(!cache.compare_and_set(key, Some(&old), &pickle_float_list(&[1.5, 1.0]), 60).await.unwrap());
        assert_eq!(cache.get(key).await.unwrap(), Some(newer));
    }

    /// Rollback removes exactly the consumed unit; `clear` empties the counter.
    #[tokio::test]
    async fn rollback_and_clear() {
        let cache = local_cache();
        let s = Subject { ip: Some("5.6.7.8"), ..Default::default() };
        let first = consume(&cache, "login_failed", "2/m/ip", &s, false).await.unwrap().unwrap();
        let second = consume(&cache, "login_failed", "2/m/ip", &s, false).await.unwrap().unwrap();
        assert!(consume(&cache, "login_failed", "2/m/ip", &s, false).await.unwrap().is_none());
        rollback(&cache, &second).await.unwrap();
        let hist = |raw: Option<Vec<u8>>| raw.and_then(|r| unpickle_float_list(&r).ok()).unwrap_or_default();
        assert_eq!(hist(cache.get(&first[0].cache_key).await.unwrap()), vec![first[0].timestamp]);
        assert!(consume(&cache, "login_failed", "2/m/ip", &s, false).await.unwrap().is_some());
        clear(&cache, "login_failed", "2/m/ip", &s).await.unwrap();
        assert!(cache.get(&first[0].cache_key).await.unwrap().is_none());
        // dry run never writes
        assert!(consume(&cache, "login_failed", "2/m/ip", &s, true).await.unwrap().is_some());
        assert!(cache.get(&first[0].cache_key).await.unwrap().is_none());
    }

    #[test]
    fn window() {
        let rate = Rate { amount: 2, duration: 60.0, per: Per::Ip };
        let (a, h) = apply_rate(vec![], 100.0, &rate, false);
        assert!(a);
        let (b, h) = apply_rate(h, 101.0, &rate, false);
        assert!(b);
        let (c, h) = apply_rate(h, 102.0, &rate, false);
        assert!(!c);
        assert_eq!(h, vec![101.0, 100.0]);
        let (d, h) = apply_rate(h, 160.5, &rate, false);
        assert!(d);
        assert_eq!(h, vec![160.5, 101.0]);
    }

    #[test]
    fn ips() {
        assert_eq!(clean_client_ip("127.0.0.1").as_deref(), Some("127.0.0.1"));
        assert_eq!(clean_client_ip("127.0.0.1:5555").as_deref(), Some("127.0.0.1"));
        assert_eq!(clean_client_ip("[::1]:80").as_deref(), Some("::1"));
        assert_eq!(clean_client_ip("nonsense"), None);
        assert_eq!(truncate_ip("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
        let h = |_: &str| Some("9.9.9.9, 10.0.0.1".to_string());
        assert_eq!(client_ip(None, 1, h, Some("127.0.0.1")), Ok(Some("10.0.0.1".into())));
        assert_eq!(client_ip(None, 2, h, Some("127.0.0.1")), Ok(Some("9.9.9.9".into())));
        assert_eq!(client_ip(None, 3, h, Some("127.0.0.1")), Err(BadProxyCount));
        assert_eq!(client_ip(None, 0, h, Some("127.0.0.1")), Ok(Some("127.0.0.1".into())));
    }
}
