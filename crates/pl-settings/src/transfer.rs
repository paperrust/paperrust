//! Export with secrets, encrypted with a passphrase (docs/SETTINGS.md §2.7).
//!
//! Format (JSON): `{"format":"paperrust-settings-encrypted","version":1,"kdf":"pbkdf2-sha256",
//! "iterations":N,"salt":B64,"nonce":B64,"ciphertext":B64}`; key = PBKDF2-HMAC-SHA256
//! (passphrase, 16 bytes salt, 600,000 rounds), cipher XChaCha20-Poly1305 over the plaintext export
//! ([`crate::store::export`]). Deviation from upstream (`document_exporter --passphrase`: Fernet per
//! field): one envelope for the whole file; paperless-ngx does not know this file anyway.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde_json::{Value, json};

pub const FORMAT: &str = "paperrust-settings-encrypted";
const ITERATIONS: u32 = 600_000;
/// Envelope version written by [`encrypt`]; [`decrypt`] reads exactly this one.
const VERSION: u64 = 1;
const KDF: &str = "pbkdf2-sha256";
/// Upper bound of the iteration count [`decrypt_in_background`] accepts from a file (cost budget
/// of a server request; own exports use [`ITERATIONS`]). The synchronous [`decrypt`] (command
/// line) keeps the wider bound.
pub const MAX_BACKGROUND_ITERATIONS: u32 = 2_000_000;

fn b64(d: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(d)
}

fn unb64(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| "invalid base64".to_string())
}

fn key(passphrase: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut k = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(passphrase.as_bytes(), salt, iterations, &mut k);
    k
}

/// Encrypts an export.
pub fn encrypt(doc: &Value, passphrase: &str) -> Result<Value, String> {
    if passphrase.chars().count() < 8 {
        return Err("passphrase must have at least 8 characters".into());
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce);
    let k = key(passphrase, &salt, ITERATIONS);
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&k));
    let plain = serde_json::to_vec(doc).map_err(|e| e.to_string())?;
    let ct = cipher.encrypt(XNonce::from_slice(&nonce), plain.as_slice()).map_err(|_| "encryption failed".to_string())?;
    Ok(json!({
        "format": FORMAT, "version": VERSION, "kdf": KDF, "iterations": ITERATIONS,
        "salt": b64(&salt), "nonce": b64(&nonce), "ciphertext": b64(&ct),
    }))
}

/// Is this an encrypted export?
pub fn is_encrypted(doc: &Value) -> bool {
    doc.get("format").and_then(Value::as_str) == Some(FORMAT)
}

/// Iteration count a file asks for (default [`ITERATIONS`]); `Err` outside `10_000..=max`.
fn iterations_of(doc: &Value, max: u32) -> Result<u32, String> {
    let iterations = match doc.get("iterations") {
        None => ITERATIONS,
        Some(v) => v.as_u64().and_then(|i| u32::try_from(i).ok()).ok_or_else(|| "unsupported iteration count".to_string())?,
    };
    if !(10_000..=max).contains(&iterations) {
        return Err("unsupported iteration count".into());
    }
    Ok(iterations)
}

/// At most one passphrase derivation of server requests at a time (audit PR-139).
static KDF_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// [`decrypt`] for server requests (audit PR-139): the key derivation is CPU work of up to
/// seconds, so it runs on the blocking pool instead of an async server thread, one at a time, and
/// only for files that ask for at most [`MAX_BACKGROUND_ITERATIONS`] rounds (checked before
/// waiting for the slot).
pub async fn decrypt_in_background(doc: Value, passphrase: String) -> Result<Value, String> {
    iterations_of(&doc, MAX_BACKGROUND_ITERATIONS)?;
    let _slot = KDF_SLOT.acquire().await.map_err(|_| "decryption unavailable".to_string())?;
    tokio::task::spawn_blocking(move || decrypt(&doc, &passphrase)).await.map_err(|_| "decryption failed".to_string())?
}

/// [`encrypt`] for server requests: same blocking pool and the same single slot as
/// [`decrypt_in_background`].
pub async fn encrypt_in_background(doc: Value, passphrase: String) -> Result<Value, String> {
    let _slot = KDF_SLOT.acquire().await.map_err(|_| "encryption unavailable".to_string())?;
    tokio::task::spawn_blocking(move || encrypt(&doc, &passphrase)).await.map_err(|_| "encryption failed".to_string())?
}

/// Decrypts an export (wrong passphrase → error). Audit PR-441: envelope version and key
/// derivation are checked first; a file of another version is rejected, not guessed at.
pub fn decrypt(doc: &Value, passphrase: &str) -> Result<Value, String> {
    if !is_encrypted(doc) {
        return Err("format: not an encrypted paperrust-settings export".into());
    }
    match doc.get("version") {
        Some(v) if v.as_u64() == Some(VERSION) => {}
        Some(v) => return Err(format!("version: unsupported format version {v} (this server reads version {VERSION})")),
        None => return Err("version: missing format version".into()),
    }
    if doc.get("kdf").and_then(Value::as_str) != Some(KDF) {
        return Err("kdf: unsupported key derivation".into());
    }
    let s = |k: &str| doc.get(k).and_then(Value::as_str).ok_or_else(|| format!("missing field {k}"));
    let iterations = iterations_of(doc, 10_000_000)?;
    let salt = unb64(s("salt")?)?;
    let nonce = unb64(s("nonce")?)?;
    if nonce.len() != 24 {
        return Err("invalid nonce".into());
    }
    let ct = unb64(s("ciphertext")?)?;
    let k = key(passphrase, &salt, iterations);
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&k));
    let plain = cipher.decrypt(XNonce::from_slice(&nonce), ct.as_slice()).map_err(|_| "wrong passphrase or damaged file".to_string())?;
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let doc = json!({"format":"paperrust-settings","settings":{"PAPERLESS_EMAIL_HOST_PASSWORD":"hunter2"}});
        let enc = encrypt(&doc, "correct horse").unwrap();
        assert!(is_encrypted(&enc));
        assert!(!enc.to_string().contains("hunter2"));
        assert_eq!(decrypt(&enc, "correct horse").unwrap(), doc);
        assert!(decrypt(&enc, "wrong horse!").unwrap_err().contains("wrong passphrase"));
        assert!(encrypt(&doc, "short").is_err());
    }

    /// Audit PR-441: another envelope version or key derivation is rejected before any work.
    #[test]
    fn foreign_envelope_versions_are_rejected() {
        let enc = encrypt(&json!({"format":"paperrust-settings"}), "correct horse").unwrap();
        let with = |k: &str, v: Value| {
            let mut e = enc.clone();
            e[k] = v;
            e
        };
        assert!(decrypt(&with("version", json!(2)), "correct horse").unwrap_err().starts_with("version:"));
        assert!(decrypt(&with("kdf", json!("argon2")), "correct horse").unwrap_err().starts_with("kdf:"));
        assert!(decrypt(&with("iterations", json!("many")), "correct horse").is_err());
        let mut no_version = enc.clone();
        no_version.as_object_mut().unwrap().remove("version");
        assert!(decrypt(&no_version, "correct horse").unwrap_err().starts_with("version:"));
        assert!(decrypt(&json!({"format": "paperrust-settings"}), "correct horse").unwrap_err().starts_with("format:"));
    }

    /// Audit PR-139: the derivation runs off the async threads (a timer on the same
    /// single-threaded runtime keeps firing meanwhile), and an over-budget iteration count is
    /// refused before any work.
    #[tokio::test]
    async fn background_decrypt_keeps_the_runtime_responsive() {
        let doc = json!({"format":"paperrust-settings","version":1,"settings":{},"appconfig":{}});
        let enc = encrypt_in_background(doc.clone(), "correct horse".into()).await.unwrap();
        let work = tokio::spawn(decrypt_in_background(enc.clone(), "correct horse".into()));
        let mut ticks = 0u32;
        while !work.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            ticks += 1;
        }
        assert_eq!(work.await.unwrap().unwrap(), doc);
        assert!(ticks > 0, "the runtime thread was blocked during the key derivation");

        let mut costly = enc.clone();
        costly["iterations"] = json!(MAX_BACKGROUND_ITERATIONS + 1);
        let started = std::time::Instant::now();
        assert_eq!(decrypt_in_background(costly, "correct horse".into()).await.unwrap_err(), "unsupported iteration count");
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
    }
}
