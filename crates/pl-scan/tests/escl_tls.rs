//! PR-168: an `https` scanner is bound to its certificate. Test scanner = the eSCL fake of
//! `tests/support` behind TLS on 127.0.0.1 (test certificates in `tests/data`), no real device.

mod support;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use pl_scan::escl::{Client, ScanError, TlsTrust, cert_fingerprint, normalize_base};
use support::Fake;
use tokio_rustls::rustls;

fn data_path(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name).to_string_lossy().into_owned()
}

/// TCP listener that hands out connections after the TLS handshake (failed handshakes – e.g. a
/// client that refuses the certificate – are skipped).
struct TlsListener {
    tcp: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((stream, addr)) = self.tcp.accept().await else { continue };
            if let Ok(tls) = self.acceptor.accept(stream).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// Start the fake scanner behind TLS → (fake, base URL, fingerprint of its certificate).
async fn start_tls_fake(f: Fake) -> (Arc<Fake>, url::Url, String) {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject as _;
    let f = Arc::new(f);
    let config = pl_scan::smtp::load_tls(&data_path("test-cert.pem"), &data_path("test-key.pem")).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let listener = TlsListener { tcp, acceptor: tokio_rustls::TlsAcceptor::from(config) };
    let app = support::router(f.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let pem = std::fs::read(data_path("test-cert.pem")).unwrap();
    let cert = CertificateDer::pem_slice_iter(&pem).next().unwrap().unwrap();
    let base = normalize_base(&format!("https://127.0.0.1:{port}/eSCL/")).unwrap();
    (f, base, cert_fingerprint(cert.as_ref()))
}

/// Registration (capture) records the certificate; afterwards exactly this one is accepted.
#[tokio::test]
async fn capture_then_pinned() {
    let (_f, base, expected) = start_tls_fake(Fake { sheets: 1, ..Default::default() }).await;
    let reg = Client::with_trust(base.clone(), TlsTrust::Capture).unwrap();
    assert!(reg.is_https() && reg.seen_fingerprint().is_none());
    reg.capabilities().await.unwrap();
    let seen = reg.seen_fingerprint().expect("certificate recorded");
    assert_eq!(seen, expected);
    assert_eq!(seen.len(), 64);

    let pinned = Client::with_trust(base.clone(), TlsTrust::Pinned(seen.clone())).unwrap();
    let caps = pinned.capabilities().await.unwrap();
    assert_eq!(caps.make_and_model.as_deref(), Some("HP OfficeJet Pro 9010 series"));
    assert!(pinned.status().await.unwrap().is_idle());
    // fingerprints are compared without regard to case
    let upper = Client::with_trust(base, TlsTrust::Pinned(seen.to_ascii_uppercase())).unwrap();
    upper.capabilities().await.unwrap();
}

/// A device with another certificate (changed, or somebody in the network path) is refused
/// before any request reaches it – in particular before a scan job is created.
#[tokio::test]
async fn changed_certificate_is_refused_before_any_request() {
    let (fake, base, expected) = start_tls_fake(Fake { sheets: 1, ..Default::default() }).await;
    let other = cert_fingerprint(b"another certificate");
    assert_ne!(other, expected);
    let client = Client::with_trust(base, TlsTrust::Pinned(other)).unwrap();
    assert!(matches!(client.capabilities().await, Err(ScanError::CertificateChanged)));
    assert!(matches!(client.status().await, Err(ScanError::CertificateChanged)));
    let caps = pl_scan::escl::parse_capabilities(include_bytes!("data/caps_officejet.xml")).unwrap();
    let settings = pl_scan::escl::ScanSettings::resolve(&caps, pl_scan::escl::Source::Adf, None, None).unwrap();
    assert!(matches!(client.create_job(&settings).await, Err(ScanError::CertificateChanged)));
    assert!(fake.settings_xml.lock().unwrap().is_empty(), "no job reached the device");
    // the presented certificate is still reported, so an administrator can compare it
    assert_eq!(client.seen_fingerprint(), Some(expected));
}

/// An https scanner without a confirmed certificate is not used at all; plain http is unaffected.
#[tokio::test]
async fn unconfirmed_https_is_refused() {
    let (fake, base, _) = start_tls_fake(Fake { sheets: 1, ..Default::default() }).await;
    let client = Client::new(base).unwrap();
    assert!(matches!(client.capabilities().await, Err(ScanError::CertificateUnconfirmed)));
    assert!(fake.settings_xml.lock().unwrap().is_empty());
    let (_f, http) = support::start_fake(Fake { sheets: 1, ..Default::default() }).await;
    assert!(!http.is_https());
    http.capabilities().await.unwrap();
}
