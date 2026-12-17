//! Loop protection for mails and webhooks the server sends itself (PaperRust, audit 2026-12 B).
//!
//! upstream has none: a workflow e-mail sent into the consume inbox of the same instance is
//! fetched again, consumed, triggers the workflow again, and so on.
//!
//! * Every mail the server sends from workflows and "e-mail documents" carries
//!   `Auto-Submitted: auto-generated` (RFC 3834) and [`INSTANCE_HEADER`] with this instance's
//!   marker. The mail fetcher skips a message that carries this instance's marker.
//! * Every workflow webhook carries [`WEBHOOK_HOP_HEADER`]. The receiving side cannot act on it
//!   yet (see docs/contract/pl-mail.md, Known differences).

use sha2::{Digest, Sha256};

/// Header with the marker of the sending instance.
pub const INSTANCE_HEADER: &str = "X-PaperRust-Instance";
/// RFC 3834 header of automatically generated mail.
pub const AUTO_SUBMITTED: &str = "Auto-Submitted: auto-generated";
/// Hop counter header of outgoing workflow webhooks.
pub const WEBHOOK_HOP_HEADER: &str = "X-PaperRust-Webhook-Hop";

/// Marker of this instance: 32 hex characters of SHA-256 over a fixed label and the instance id
/// (`PAPERRUST_INSTANCE_ID`) or, without one, the secret key. Stable across restarts, the same on
/// every process of one installation, and it reveals neither value.
pub fn instance_marker(instance_id: Option<&str>, secret_key: &str) -> String {
    let source = instance_id.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(secret_key);
    let digest = Sha256::digest(format!("paperrust-mail-loop:{source}").as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// [`instance_marker`] from the server configuration.
pub fn marker_from_core(core: &pl_core::Config) -> String {
    instance_marker(pl_core::config::var("PAPERRUST_INSTANCE_ID").as_deref(), &core.secret_key)
}

/// Does the fetched message carry `marker` in an [`INSTANCE_HEADER`] (any occurrence)?
pub fn is_own_mail(msg: &pl_parsers::mail::MailMessage, marker: &str) -> bool {
    !marker.is_empty() && msg.msg.get_all(INSTANCE_HEADER).iter().any(|v| v.py_str().trim() == marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_is_stable_and_hides_the_source() {
        let a = instance_marker(None, "secret-1");
        assert_eq!(a.len(), 32);
        assert_eq!(a, instance_marker(Some("  "), "secret-1"));
        assert_ne!(a, instance_marker(None, "secret-2"));
        assert_ne!(a, instance_marker(Some("nas"), "secret-1"));
        assert!(!a.contains("secret"));
    }

    #[test]
    fn own_mail_is_recognised() {
        let marker = instance_marker(None, "k");
        let own = format!("From: a@example.org\r\n{INSTANCE_HEADER}: {marker}\r\nSubject: s\r\n\r\nbody\r\n");
        let other = format!("From: a@example.org\r\n{INSTANCE_HEADER}: {}\r\nSubject: s\r\n\r\nbody\r\n", instance_marker(None, "x"));
        let plain = "From: a@example.org\r\nSubject: s\r\n\r\nbody\r\n";
        assert!(is_own_mail(&pl_parsers::mail::MailMessage::from_bytes(own.as_bytes(), 1000), &marker));
        assert!(!is_own_mail(&pl_parsers::mail::MailMessage::from_bytes(other.as_bytes(), 1000), &marker));
        assert!(!is_own_mail(&pl_parsers::mail::MailMessage::from_bytes(plain.as_bytes(), 1000), &marker));
        assert!(!is_own_mail(&pl_parsers::mail::MailMessage::from_bytes(own.as_bytes(), 1000), ""));
    }
}
