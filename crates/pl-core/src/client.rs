//! Client address and port for the audit log (django-auditlog `AuditlogMiddleware`).
//!
//! upstream: auditlog/middleware.py (django-auditlog 3.x, `_get_remote_addr`,
//! `_get_remote_port`); columns `auditlog_logentry.remote_addr` (`inet`) and
//! `remote_port` (`PositiveIntegerField`).
//!
//! Hardening (Review M4/M5): upstream writes the raw header text into the `inet`/`integer`
//! columns, so a malformed `X-Forwarded-For`/`-Port` makes PostgreSQL reject the insert and
//! the whole request rolls back (500). Here only a valid IP address and a port in
//! `0..=65535` are returned, anything else becomes `NULL`.
//!
//! PR-305: upstream trusts `X-Forwarded-For`/`X-Forwarded-Port` from anybody. The `*_trusted`
//! functions take the forwarding headers only from a configured trusted proxy
//! (`PAPERLESS_TRUSTED_PROXIES`, [`crate::Config::trusted_proxies`]) and walk the whole chain;
//! otherwise the TCP peer is recorded. New callers use these; [`audit_remote_addr`],
//! [`audit_remote_port`] and [`audit_remote`] keep the upstream behaviour for existing callers.
//!
//! PR-374: [`audit_actor_attributed`] records the authenticated user for every authentication
//! method (upstream leaves token/basic requests without an actor, see [`audit_actor`]).

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

/// Header value as Django's `request.headers.get` sees it (latin-1, duplicates joined by `,`).
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut out: Option<String> = None;
    for v in headers.get_all(name) {
        let s: String = v.as_bytes().iter().map(|&b| b as char).collect();
        match &mut out {
            None => out = Some(s),
            Some(o) => {
                o.push(',');
                o.push_str(&s);
            }
        }
    }
    out
}

/// `_get_remote_addr` (without `AUDITLOG_DISABLE_REMOTE_ADDR`, which paperless does not set),
/// restricted to valid IP addresses.
pub fn audit_remote_addr(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<IpAddr> {
    let xff = header(headers, "x-forwarded-for").filter(|s| !s.is_empty());
    let raw = match xff {
        None => return peer.map(|p| p.to_canonical()),
        Some(x) => {
            let mut a = x.split(',').next().unwrap_or("").to_string();
            if a.contains('.') && a.contains(':') {
                a = a.split(':').next().unwrap_or("").to_string();
            } else if a.contains('[') {
                a = a.chars().skip(1).collect::<String>().split(']').next().unwrap_or("").to_string();
            }
            a
        }
    };
    raw.trim().parse::<IpAddr>().ok()
}

/// `_get_remote_port` (`int(X-Forwarded-Port)`, else `None`), restricted to `0..=65535`.
pub fn audit_remote_port(headers: &HeaderMap) -> Option<i32> {
    let raw = header(headers, "x-forwarded-port")?;
    let t = raw.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit() || b == b'_') || t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    let n: u32 = t.replace('_', "").parse().ok()?;
    (n <= 65535).then_some(n as i32)
}

/// Both values as strings/ints ready to bind (`$n::inet`, integer).
pub fn audit_remote(headers: &HeaderMap, peer: Option<SocketAddr>) -> (Option<String>, Option<i32>) {
    (audit_remote_addr(headers, peer.map(|p| p.ip())).map(|a| a.to_string()), audit_remote_port(headers))
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            bits <= 32 && {
                let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                u32::from(a) & mask == u32::from(n) & mask
            }
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            bits <= 128 && {
                let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
                u128::from(a) & mask == u128::from(n) & mask
            }
        }
        _ => false,
    }
}

/// Does `ip` match an entry of `PAPERLESS_TRUSTED_PROXIES`? Entries: a network in CIDR form
/// (`172.16.0.0/12`, `fd00::/8`), a single address (exact) or – like python-ipware – a text
/// prefix (`10.0.0.`). Same rules as `pl_authz::clientip::is_trusted_proxy` (pl-authz depends on
/// pl-core, so the rule lives here once more).
pub fn is_trusted_proxy(ip: IpAddr, proxies: &[String]) -> bool {
    let ip = ip.to_canonical();
    proxies.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).any(|p| {
        if let Some((addr, bits)) = p.split_once('/') {
            return match (addr.trim().parse::<IpAddr>(), bits.trim().parse::<u32>()) {
                (Ok(net), Ok(bits)) => in_net(ip, net.to_canonical(), bits),
                _ => false,
            };
        }
        match p.parse::<IpAddr>() {
            Ok(single) => single.to_canonical() == ip,
            Err(_) => ip.to_string().starts_with(p),
        }
    })
}

/// One `X-Forwarded-For` entry as an address (`a.b.c.d`, `a.b.c.d:port`, `[v6]`, `[v6]:port`, `v6`).
fn forwarded_entry(entry: &str) -> Option<IpAddr> {
    let e = entry.trim();
    let host = if let Some(rest) = e.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else if e.contains('.') && e.contains(':') {
        e.split(':').next().unwrap_or("")
    } else {
        e
    };
    host.trim().parse::<IpAddr>().ok().map(|a| a.to_canonical())
}

/// Client address for the audit log (PR-305). The TCP peer counts unless it is a trusted proxy;
/// only then `X-Forwarded-For` is read, from the right: the first address that is not itself a
/// trusted proxy is the client (entries further left can be forged by that client). An
/// unreadable entry ends the walk at the last verified hop. Without a proxy list the headers
/// are never used.
pub fn audit_remote_addr_trusted(headers: &HeaderMap, peer: Option<IpAddr>, trusted_proxies: &[String]) -> Option<IpAddr> {
    let peer = peer?.to_canonical();
    if !is_trusted_proxy(peer, trusted_proxies) {
        return Some(peer);
    }
    let mut last = peer;
    if let Some(xff) = header(headers, "x-forwarded-for") {
        for entry in xff.rsplit(',') {
            match forwarded_entry(entry) {
                Some(ip) if is_trusted_proxy(ip, trusted_proxies) => last = ip,
                Some(ip) => return Some(ip),
                None => break,
            }
        }
    }
    Some(last)
}

/// Client port for the audit log (PR-305): `X-Forwarded-Port` only from a trusted proxy,
/// restricted to `0..=65535` like [`audit_remote_port`]; otherwise `NULL`.
pub fn audit_remote_port_trusted(headers: &HeaderMap, peer: Option<IpAddr>, trusted_proxies: &[String]) -> Option<i32> {
    if !is_trusted_proxy(peer?, trusted_proxies) {
        return None;
    }
    audit_remote_port(headers)
}

/// [`audit_remote_addr_trusted`] and [`audit_remote_port_trusted`] ready to bind (`$n::inet`,
/// integer). `trusted_proxies` = [`crate::Config::trusted_proxies`].
pub fn audit_remote_trusted(headers: &HeaderMap, peer: Option<SocketAddr>, trusted_proxies: &[String]) -> (Option<String>, Option<i32>) {
    let ip = peer.map(|p| p.ip());
    (
        audit_remote_addr_trusted(headers, ip, trusted_proxies).map(|a| a.to_string()),
        audit_remote_port_trusted(headers, ip, trusted_proxies),
    )
}

/// How the request user became known – decides django-auditlog's `actor`.
///
/// `AuditlogMiddleware` runs **before** DRF authentication and stores `request.user` as it is at
/// that point (`_get_actor`: a real `User` that `is_authenticated`, else `None`). `request.user`
/// there comes from Django middlewares only:
///
/// * `AuthenticationMiddleware` – the session user (DRF `SessionAuthentication`);
/// * `AutoLoginMiddleware` (`PAPERLESS_AUTO_LOGIN_USERNAME`);
/// * `HttpRemoteUserMiddleware` – for `/api/` only when `PAPERLESS_ENABLE_HTTP_REMOTE_USER_API`
///   (then DRF's `PaperlessRemoteUserAuthentication` sees the same user).
///
/// DRF `TokenAuthentication`, `PaperlessBasicAuthentication` and the DEBUG-only
/// `AngularApiAuthenticationOverride` set the user later → `actor_id`/`actor_email` stay `NULL`.
///
/// upstream: auditlog/middleware.py (`_get_actor`, `get_extra_data`), auditlog/context.py
/// (`_set_actor`: `actor_email = getattr(actor, "email", None)`), paperless/settings (MIDDLEWARE:
/// AuditlogMiddleware is appended last, after the remote-user middleware).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestUserSource {
    /// Set by a Django middleware (session, auto-login, remote-user middleware).
    DjangoMiddleware,
    /// Set by a DRF authentication class (token, basic, DEBUG angular override).
    DrfAuthentication,
}

/// `(actor_id, actor_email)` for an `auditlog_logentry` written during an API request.
pub fn audit_actor(user_id: i64, email: &str, source: RequestUserSource) -> (Option<i64>, Option<String>) {
    match source {
        RequestUserSource::DjangoMiddleware => (Some(user_id), Some(email.to_string())),
        RequestUserSource::DrfAuthentication => (None, None),
    }
}

/// `(actor_id, actor_email)` of the **authenticated** user, whatever the authentication method
/// (PR-374). Deliberately different from upstream ([`audit_actor`] leaves token, basic and other
/// DRF-authenticated requests without an actor): a logged change of an API client stays
/// attributable. Only the user id and e-mail are recorded – never the token or password that
/// authenticated the request.
pub fn audit_actor_attributed(user_id: i64, email: &str) -> (Option<i64>, Option<String>) {
    (Some(user_id), Some(email.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn addresses() {
        let peer: Option<IpAddr> = Some("127.0.0.1".parse().unwrap());
        assert_eq!(audit_remote_addr(&h(&[]), peer), peer);
        assert_eq!(audit_remote_addr(&h(&[("x-forwarded-for", "10.0.0.1:443, 1.2.3.4")]), peer), Some("10.0.0.1".parse().unwrap()));
        assert_eq!(audit_remote_addr(&h(&[("x-forwarded-for", "[::1]:80")]), peer), Some("::1".parse().unwrap()));
        assert_eq!(audit_remote_addr(&h(&[("x-forwarded-for", "2001:db8::1")]), peer), Some("2001:db8::1".parse().unwrap()));
        assert_eq!(audit_remote_addr(&h(&[("x-forwarded-for", "not-an-ip")]), peer), None);
        assert_eq!(audit_remote_addr(&h(&[("x-forwarded-for", "1.2.3.4'; drop")]), peer), None);
        assert_eq!(audit_remote_addr(&h(&[]), Some("::ffff:10.1.2.3".parse().unwrap())), Some("10.1.2.3".parse().unwrap()));
    }

    /// PR-305: forwarding headers count only behind a configured trusted proxy.
    #[test]
    fn trusted_addresses() {
        let ip = |s: &str| -> IpAddr { s.parse().unwrap() };
        let proxies = |l: &[&str]| -> Vec<String> { l.iter().map(|s| s.to_string()).collect() };
        let xff = |v: &'static str| h(&[("x-forwarded-for", v), ("x-forwarded-port", "8443")]);
        let none = proxies(&[]);
        let trusted = proxies(&["10.0.0.0/8", "192.168.1.5"]);
        // direct connection: headers (valid or not) never replace the peer, no port
        for v in ["1.2.3.4", "not-an-ip", "10.0.0.9", ""] {
            assert_eq!(audit_remote_addr_trusted(&xff(v), Some(ip("203.0.113.7")), &none), Some(ip("203.0.113.7")), "{v}");
            assert_eq!(audit_remote_addr_trusted(&xff(v), Some(ip("203.0.113.7")), &trusted), Some(ip("203.0.113.7")), "{v}");
            assert_eq!(audit_remote_port_trusted(&xff(v), Some(ip("203.0.113.7")), &trusted), None, "{v}");
        }
        assert_eq!(audit_remote_addr_trusted(&h(&[]), Some(ip("203.0.113.7")), &none), Some(ip("203.0.113.7")));
        // a proxy that is not configured is not trusted either
        assert_eq!(audit_remote_addr_trusted(&xff("1.2.3.4"), Some(ip("10.0.0.2")), &none), Some(ip("10.0.0.2")));
        // behind the trusted proxy: the client it reports, with the port
        assert_eq!(audit_remote_addr_trusted(&xff("1.2.3.4"), Some(ip("10.0.0.2")), &trusted), Some(ip("1.2.3.4")));
        assert_eq!(audit_remote_port_trusted(&xff("1.2.3.4"), Some(ip("10.0.0.2")), &trusted), Some(8443));
        assert_eq!(audit_remote_addr_trusted(&xff("1.2.3.4:5555"), Some(ip("::ffff:10.0.0.2")), &trusted), Some(ip("1.2.3.4")));
        assert_eq!(audit_remote_addr_trusted(&xff("[2001:db8::1]:80"), Some(ip("10.0.0.2")), &trusted), Some(ip("2001:db8::1")));
        // whole chain: entries left of the first untrusted hop are client-supplied and ignored
        assert_eq!(audit_remote_addr_trusted(&xff("6.6.6.6, 1.2.3.4, 192.168.1.5"), Some(ip("10.0.0.2")), &trusted), Some(ip("1.2.3.4")));
        // only proxies in the chain, no header, or garbage: the last verified hop
        assert_eq!(audit_remote_addr_trusted(&xff("10.1.1.1, 192.168.1.5"), Some(ip("10.0.0.2")), &trusted), Some(ip("10.1.1.1")));
        assert_eq!(audit_remote_addr_trusted(&h(&[]), Some(ip("10.0.0.2")), &trusted), Some(ip("10.0.0.2")));
        assert_eq!(audit_remote_addr_trusted(&xff("1.2.3.4'; drop, 192.168.1.5"), Some(ip("10.0.0.2")), &trusted), Some(ip("192.168.1.5")));
        assert_eq!(audit_remote_addr_trusted(&xff("not-an-ip"), Some(ip("10.0.0.2")), &trusted), Some(ip("10.0.0.2")));
        // invalid forwarded port from a trusted proxy stays NULL
        assert_eq!(audit_remote_port_trusted(&h(&[("x-forwarded-port", "99999")]), Some(ip("10.0.0.2")), &trusted), None);
        // no peer known: nothing to anchor the chain on
        assert_eq!(audit_remote_addr_trusted(&xff("1.2.3.4"), None, &trusted), None);
        let peer: SocketAddr = "10.0.0.2:40000".parse().unwrap();
        assert_eq!(audit_remote_trusted(&xff("1.2.3.4"), Some(peer), &trusted), (Some("1.2.3.4".into()), Some(8443)));
        assert_eq!(audit_remote_trusted(&xff("1.2.3.4"), Some(peer), &none), (Some("10.0.0.2".into()), None));
    }

    #[test]
    fn trusted_proxy_matching() {
        let ip = |s: &str| -> IpAddr { s.parse().unwrap() };
        let p = |l: &[&str]| -> Vec<String> { l.iter().map(|s| s.to_string()).collect() };
        assert!(is_trusted_proxy(ip("172.18.0.2"), &p(&["172.18.0.2"])));
        assert!(!is_trusted_proxy(ip("172.18.0.20"), &p(&["172.18.0.2"])));
        assert!(is_trusted_proxy(ip("172.18.5.1"), &p(&["172.16.0.0/12"])));
        assert!(is_trusted_proxy(ip("10.0.0.7"), &p(&["10.0.0."])));
        assert!(is_trusted_proxy(ip("fd00::1"), &p(&["fd00::/8"])));
        assert!(is_trusted_proxy(ip("::ffff:10.0.0.7"), &p(&["10.0.0.0/8"])));
        assert!(!is_trusted_proxy(ip("8.8.8.8"), &p(&["10.0.0.0/8", "bad/xx", "", "10.0.0.0/99"])));
        assert!(!is_trusted_proxy(ip("8.8.8.8"), &[]));
    }

    /// PR-374: the authenticated user is recorded for every authentication method.
    #[test]
    fn attributed_actor() {
        assert_eq!(audit_actor_attributed(3, "a@b"), (Some(3), Some("a@b".into())));
        assert_eq!(audit_actor_attributed(3, ""), (Some(3), Some(String::new())));
    }

    #[test]
    fn actor() {
        assert_eq!(audit_actor(3, "a@b", RequestUserSource::DjangoMiddleware), (Some(3), Some("a@b".into())));
        assert_eq!(audit_actor(3, "", RequestUserSource::DjangoMiddleware), (Some(3), Some(String::new())));
        assert_eq!(audit_actor(3, "a@b", RequestUserSource::DrfAuthentication), (None, None));
    }

    #[test]
    fn ports() {
        assert_eq!(audit_remote_port(&h(&[])), None);
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", " 8443 ")])), Some(8443));
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", "+1_0")])), Some(10));
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", "65536")])), None);
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", "99999999999")])), None);
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", "-1")])), None);
        assert_eq!(audit_remote_port(&h(&[("x-forwarded-port", "abc")])), None);
    }
}
