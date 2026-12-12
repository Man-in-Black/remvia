//! TLS für WebSocket-Verbindungen: System-Zertifikate, ersatzweise die
//! eingebauten Mozilla-Wurzelzertifikate (z. B. unter Android, wo es keinen
//! lesbaren System-Speicher gibt).

use std::sync::Arc;

/// Vertrauenswürdige Wurzelzertifikate.
pub fn root_store() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    roots
}

pub fn connector() -> tokio_tungstenite::Connector {
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store())
        .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(config))
}
