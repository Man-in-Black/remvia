//! Kleiner HTTP-Client für die Server-API (Client-Login, Adressbuch).
//! Blockierend – nur aus Hintergrund-Threads aufrufen.

use std::time::Duration;

use serde_json::Value;

/// Zertifikate aus dem System (ureq nimmt sonst die – hier nicht
/// eingebauten – webpki-roots und bricht bei https:// ab).
pub fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .tls_config(tls())
        .build()
        .into()
}

fn finish(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value, String> {
    let mut res = res.map_err(|e| format!("Server nicht erreichbar: {e}"))?;
    let status = res.status();
    let body: Value = res.body_mut().read_json().unwrap_or(Value::Null);
    if status.is_success() {
        Ok(body)
    } else {
        Err(body.get("error").and_then(|e| e.as_str()).map(str::to_string).unwrap_or_else(|| format!("Fehler {status}")))
    }
}

pub fn get(url: &str, token: Option<&str>) -> Result<Value, String> {
    let mut req = agent().get(url);
    if let Some(t) = token {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    finish(req.call())
}

pub fn post(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let mut req = agent().post(url);
    if let Some(t) = token {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    finish(req.send_json(body))
}
