//! Small writers for values inside an existing Django session (PaperRust helper, PR-453).
//!
//! upstream: django/contrib/sessions/backends/{base,db,cached_db}.py@5.2 (`load`, `save` with
//! `must_create=False`, `cached_db.KEY_PREFIX`), src/paperless_mail/oauth.py@v3.4.2
//! (`PaperlessMailOAuth2Manager.state`, one value per session).
//!
//! Deviation (PR-453): upstream keeps exactly one mail OAuth state per session (`oauth_state`),
//! replaced by every load of the UI settings. PaperRust keeps a short list under `oauth_states`
//! (`{"<state>": <created, unix seconds>}`): several authorizations started in one browser session
//! can be completed independently, every state expires after [`OAUTH_STATE_TTL_SECS`] and is
//! removed once it was used ([`consume_oauth_state`]).

use axum::http::HeaderMap;
use pl_core::{ApiError, AppState};
use serde_json::{Map, Value};

/// `cached_db.KEY_PREFIX`: the cache copy of a session lives under this prefix + session key.
pub const CACHE_KEY_PREFIX: &str = "django.contrib.sessions.cached_db";

/// Session key of the mail OAuth state list.
pub const OAUTH_STATES_KEY: &str = "oauth_states";
/// Session key of upstream's single state (no longer written, removed when the list is written).
pub const LEGACY_OAUTH_STATE_KEY: &str = "oauth_state";
/// How long a state is accepted (same value as `pl_mail::oauth_callback::OAUTH_STATE_TTL_SECS`).
pub const OAUTH_STATE_TTL_SECS: i64 = 600;
/// Most states kept per session; the oldest ones go first.
pub const OAUTH_STATES_MAX: usize = 5;

/// Add `state` (created at `now_unix`) to the session's list: expired, future-dated and malformed
/// entries are dropped, at most [`OAUTH_STATES_MAX`] entries stay (newest kept), and upstream's
/// single `oauth_state` value is removed (it had no expiry).
pub fn add_oauth_state(session: &mut Map<String, Value>, state: &str, now_unix: i64) {
    let mut entries: Vec<(String, i64)> = match session.get(OAUTH_STATES_KEY) {
        Some(Value::Object(m)) => m
            .iter()
            .filter_map(|(k, v)| v.as_i64().map(|c| (k.clone(), c)))
            // `checked_sub`: for a stored time far in the past `now_unix - c` leaves the i64 range
            // (panic with overflow checks, otherwise a negative "age" that passed as fresh).
            .filter(|(k, c)| {
                !k.is_empty() && k != state && now_unix.checked_sub(*c).is_some_and(|age| (0..=OAUTH_STATE_TTL_SECS).contains(&age))
            })
            .collect(),
        _ => Vec::new(),
    };
    entries.push((state.to_string(), now_unix));
    // oldest first; the sort is stable, so entries of the same second keep their order
    entries.sort_by_key(|(_, c)| *c);
    if entries.len() > OAUTH_STATES_MAX {
        entries.drain(..entries.len() - OAUTH_STATES_MAX);
    }
    session.insert(OAUTH_STATES_KEY.to_string(), Value::Object(entries.into_iter().map(|(k, c)| (k, Value::from(c))).collect()));
    session.shift_remove(LEGACY_OAUTH_STATE_KEY);
}

/// Remove a used `state` from the session (list entry, array entry and upstream's single value).
/// Returns whether anything changed.
pub fn remove_oauth_state(session: &mut Map<String, Value>, state: &str) -> bool {
    let mut changed = false;
    match session.get_mut(OAUTH_STATES_KEY) {
        Some(Value::Object(m)) => changed |= m.shift_remove(state).is_some(),
        Some(Value::Array(a)) => {
            let before = a.len();
            a.retain(|v| v.as_str() != Some(state));
            changed |= a.len() != before;
        }
        _ => {}
    }
    if session.get(LEGACY_OAUTH_STATE_KEY).and_then(Value::as_str) == Some(state) {
        session.shift_remove(LEGACY_OAUTH_STATE_KEY);
        changed = true;
    }
    changed
}

/// Change the stored session named by the request's session cookie, in place.
///
/// The row is read and written under a row lock (`FOR UPDATE`) in one transaction, so two
/// requests changing the same session do not lose each other's change. `change` returns whether
/// the data was modified; only then the row is written (expiry unchanged, no new cookie needed)
/// and the `cached_db` copy is deleted. `Ok(false)`: no cookie, no live session, or nothing to do.
/// A session is never created here.
pub async fn update_existing(
    state: &AppState,
    headers: &HeaderMap,
    change: impl FnOnce(&mut Map<String, Value>) -> bool,
) -> Result<bool, ApiError> {
    let cfg = state.live_config();
    let cookies = crate::csrf::parse_cookies(headers);
    let Some(key) = crate::csrf::cookie(&cookies, &cfg.session_cookie_name).map(str::to_string) else {
        return Ok(false);
    };
    // SessionBase._validate_session_key
    if key.chars().count() < 8 || key.contains('\0') {
        return Ok(false);
    }
    let mut tx = state.db().begin().await?;
    let row: Option<(String,)> =
        sqlx::query_as("SELECT session_data FROM django_session WHERE session_key = $1 AND expire_date > now() FOR UPDATE")
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((stored,)) = row else {
        return Ok(false);
    };
    let mut data = crate::signing::decode_session(&stored, &cfg.secret_key);
    if !change(&mut data) {
        return Ok(false);
    }
    let json = crate::signing::python_json_dumps(&Value::Object(data));
    let encoded = crate::signing::encode_session(&json, &cfg.secret_key, chrono::Utc::now().timestamp());
    sqlx::query("UPDATE django_session SET session_data = $2 WHERE session_key = $1").bind(&key).bind(&encoded).execute(&mut *tx).await?;
    tx.commit().await?;
    // cached_db: drop the cache copy so the next reader loads the row
    state.cache().delete(&format!("{CACHE_KEY_PREFIX}{key}")).await?;
    Ok(true)
}

/// Invalidate a mail OAuth `state` after it was used successfully (PR-453): removes it from the
/// session of the request. Returns whether the session contained it.
pub async fn consume_oauth_state(state: &AppState, headers: &HeaderMap, used: &str) -> Result<bool, ApiError> {
    if used.is_empty() {
        return Ok(false);
    }
    update_existing(state, headers, |data| remove_oauth_state(data, used)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    /// PR-453: a second load of the UI settings keeps the state of the first one.
    #[test]
    fn states_accumulate_and_expire() {
        let now = 1_800_000_000;
        let mut s = session(json!({"_auth_user_id": "3", "oauth_state": "legacy"}));
        add_oauth_state(&mut s, "a", now);
        add_oauth_state(&mut s, "b", now + 30);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"a": now, "b": now + 30})));
        assert!(!s.contains_key(LEGACY_OAUTH_STATE_KEY), "the value without expiry is gone");
        assert_eq!(s.get("_auth_user_id"), Some(&json!("3")), "other session values untouched");
        // 600 s after "a": still accepted at exactly 600, dropped one second later
        add_oauth_state(&mut s, "c", now + OAUTH_STATE_TTL_SECS);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"a": now, "b": now + 30, "c": now + 600})));
        add_oauth_state(&mut s, "d", now + OAUTH_STATE_TTL_SECS + 1);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"b": now + 30, "c": now + 600, "d": now + 601})));
    }

    #[test]
    fn list_is_bounded_and_tolerant() {
        let now = 1_800_000_000;
        let mut s = session(json!({"oauth_states": {"future": now + 50, "bad": "x", "": now, "ok": now - 5}}));
        add_oauth_state(&mut s, "new", now);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"ok": now - 5, "new": now})));
        for i in 0..10 {
            add_oauth_state(&mut s, &format!("s{i}"), now + 1 + i);
        }
        let kept: Vec<&String> = s.get(OAUTH_STATES_KEY).and_then(Value::as_object).map(|m| m.keys().collect()).unwrap_or_default();
        assert_eq!(kept, ["s5", "s6", "s7", "s8", "s9"], "newest {OAUTH_STATES_MAX} stay");
        // a value of another shape is replaced, not trusted
        let mut s = session(json!({"oauth_states": ["x", "y"]}));
        add_oauth_state(&mut s, "z", now);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"z": now})));
        // adding the same state again only refreshes its time
        add_oauth_state(&mut s, "z", now + 9);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"z": now + 9})));
    }

    /// Lean proof `Authz.lean` (finding A2): a stored creation time so far in the past that
    /// `now - created` leaves the i64 range is dropped as expired (no panic, not kept as fresh).
    #[test]
    fn far_past_state_is_dropped() {
        let now = 1_800_000_000;
        let mut s = session(json!({"oauth_states": {"ancient": i64::MIN, "old": i64::MIN + 1, "ok": now - 1}}));
        add_oauth_state(&mut s, "new", now);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"ok": now - 1, "new": now})));
        // also with a negative clock value nothing overflows
        let mut s = session(json!({"oauth_states": {"far": i64::MAX}}));
        add_oauth_state(&mut s, "new", -5);
        assert_eq!(s.get(OAUTH_STATES_KEY), Some(&json!({"new": -5})));
    }

    /// PR-453: a used state is removed, the others stay usable.
    #[test]
    fn used_state_is_removed() {
        let mut s = session(json!({"oauth_state": "a", "oauth_states": {"a": 1, "b": 2}}));
        assert!(remove_oauth_state(&mut s, "a"));
        assert_eq!(Value::Object(s.clone()), json!({"oauth_states": {"b": 2}}));
        assert!(!remove_oauth_state(&mut s, "a"), "already gone");
        assert!(!remove_oauth_state(&mut s, "unknown"));
        let mut s = session(json!({"oauth_states": ["a", "b", 5]}));
        assert!(remove_oauth_state(&mut s, "b"));
        assert_eq!(Value::Object(s), json!({"oauth_states": ["a", 5]}));
        let mut s = session(json!({"oauth_state": "keep"}));
        assert!(!remove_oauth_state(&mut s, "other"));
        assert_eq!(Value::Object(s), json!({"oauth_state": "keep"}));
    }
}
