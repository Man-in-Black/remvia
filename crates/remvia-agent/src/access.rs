//! Zugangsregeln des Agents: dauerhaftes Kennwort, Einmal-Kennwort für
//! Ad-hoc-Sitzungen und Bestätigung am Gerät.
//!
//! Beide Kennwörter werden mit demselben Salt abgeleitet, damit der Viewer
//! nur eine Antwort berechnen muss. Der Agent prüft sie gegen beide.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::Result;
use sha2::Sha256;
use tokio::sync::watch;
use tracing::info;

use crate::{
    auth::{random_bytes, PasswordVerifier},
    config::AgentConfig,
};

/// Wie sich ein Viewer angemeldet hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Password,
    OneTime,
    Confirmed,
}

impl Method {
    pub fn label(self) -> &'static str {
        match self {
            Method::Password => "dauerhaftes Kennwort",
            Method::OneTime => "Einmal-Kennwort",
            Method::Confirmed => "Bestätigung am Gerät",
        }
    }
}

pub struct Access {
    /// Aktuelle Konfiguration; Änderungen werden gespeichert und an
    /// Abonnenten (Hauptfenster, Server-Verbindung) gemeldet.
    config: watch::Sender<AgentConfig>,
    /// Salt und Iterationen für dauerhaftes und Einmal-Kennwort.
    keys: Mutex<(Vec<u8>, u32)>,
    otp: Mutex<Option<PasswordVerifier>>,
    otp_enabled: bool,
    /// Aktuelles Einmal-Kennwort im Klartext (für das ID-Fenster).
    otp_plain: watch::Sender<Option<String>>,
    /// Fehlgeschlagene Kennwort-Anmeldungen (über alle Sitzungen).
    failures: Mutex<Vec<Instant>>,
}

/// Höchstens so viele Fehlversuche je Zeitfenster, danach Sperre.
const MAX_FAILURES: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Zeichen ohne Verwechslungsgefahr (kein 0/O, 1/l/I).
const OTP_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
const OTP_LEN: usize = 8;

impl Access {
    pub fn new(config: AgentConfig, otp_enabled: bool) -> Self {
        let keys = keys_for(&config);
        let (otp_plain, _) = watch::channel(None);
        let access = Self {
            config: watch::channel(config).0,
            keys: Mutex::new(keys),
            otp: Mutex::new(None),
            otp_enabled,
            otp_plain,
            failures: Mutex::new(Vec::new()),
        };
        if otp_enabled {
            access.rotate_otp();
        }
        access
    }

    /// Momentaufnahme der Konfiguration.
    pub fn config(&self) -> AgentConfig {
        self.config.borrow().clone()
    }

    pub fn subscribe_config(&self) -> watch::Receiver<AgentConfig> {
        self.config.subscribe()
    }

    /// Ändert und speichert die Konfiguration.
    pub fn update(&self, f: impl FnOnce(&mut AgentConfig)) -> Result<()> {
        let mut cfg = self.config();
        f(&mut cfg);
        cfg.save()?;
        self.config.send_replace(cfg);
        Ok(())
    }

    /// Setzt oder entfernt das dauerhafte Kennwort (Ableitung im Hintergrund).
    pub async fn set_password(&self, password: Option<String>) -> Result<()> {
        let verifier = match password {
            Some(pw) => Some(tokio::task::spawn_blocking(move || PasswordVerifier::new(&pw)).await??),
            None => None,
        };
        self.update(|c| c.password = verifier)?;
        *self.keys.lock().unwrap() = keys_for(&self.config());
        // Einmal-Kennwort mit dem neuen Salt neu ableiten.
        self.rotate_otp();
        info!("Dauerhaftes Kennwort {}", if self.config().password.is_some() { "gesetzt" } else { "entfernt" });
        Ok(())
    }

    pub fn subscribe_otp(&self) -> watch::Receiver<Option<String>> {
        self.otp_plain.subscribe()
    }

    /// Erzeugt ein neues Einmal-Kennwort (macht das alte ungültig).
    pub fn rotate_otp(&self) {
        if !self.otp_enabled {
            return;
        }
        let bytes = random_bytes::<OTP_LEN>();
        let plain: String = bytes
            .iter()
            .map(|b| OTP_ALPHABET[*b as usize % OTP_ALPHABET.len()] as char)
            .collect();
        let (salt, iterations) = self.keys.lock().unwrap().clone();
        let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(plain.as_bytes(), &salt, iterations);
        *self.otp.lock().unwrap() = Some(PasswordVerifier {
            salt: hex::encode(&salt),
            iterations,
            key: hex::encode(key),
        });
        self.otp_plain.send_replace(Some(plain));
        info!("Neues Einmal-Kennwort erzeugt");
    }

    pub fn password_possible(&self) -> bool {
        self.config.borrow().password.is_some() || (self.otp.lock().unwrap().is_some() && attended())
    }

    /// Dauerhaftes Kennwort gesetzt (unbeaufsichtigter Zugriff).
    pub fn has_password(&self) -> bool {
        self.config.borrow().password.is_some()
    }

    pub fn confirm_possible(&self) -> bool {
        self.config.borrow().allow_confirm && attended()
    }

    pub fn salt_hex(&self) -> String {
        hex::encode(&self.keys.lock().unwrap().0)
    }

    pub fn iterations(&self) -> u32 {
        self.keys.lock().unwrap().1
    }

    /// Verbleibende Sperrzeit nach zu vielen Fehlversuchen (schützt das
    /// Kennwort gegen Durchprobieren über viele Sitzungen).
    pub fn locked_out(&self) -> Option<Duration> {
        let mut f = self.failures.lock().unwrap();
        f.retain(|t| t.elapsed() < FAILURE_WINDOW);
        (f.len() >= MAX_FAILURES).then(|| FAILURE_WINDOW.saturating_sub(f[0].elapsed()))
    }

    pub fn record_failure(&self) {
        self.failures.lock().unwrap().push(Instant::now());
    }

    /// Prüft die Antwort gegen dauerhaftes und Einmal-Kennwort.
    pub fn verify(&self, message: &str, response: &str) -> Option<Method> {
        if let Some(v) = &self.config.borrow().password {
            if v.verify(message, response) {
                return Some(Method::Password);
            }
        }
        if let Some(v) = self.otp.lock().unwrap().as_ref() {
            if attended() && v.verify(message, response) {
                return Some(Method::OneTime);
            }
        }
        None
    }
}

/// Sitzt jemand am Gerät, der das Einmal-Kennwort sieht bzw. bestätigen
/// kann? Im Windows-Dienst nur, wenn an der Konsole jemand angemeldet ist;
/// sonst gilt allein das dauerhafte Kennwort.
fn attended() -> bool {
    #[cfg(windows)]
    if let Some(c) = crate::winsvc::console() {
        return c.borrow().user.is_some();
    }
    true
}

fn keys_for(config: &AgentConfig) -> (Vec<u8>, u32) {
    match &config.password {
        Some(v) => (
            hex::decode(&v.salt).unwrap_or_else(|_| random_bytes::<16>().to_vec()),
            v.iterations,
        ),
        None => (random_bytes::<16>().to_vec(), remvia_proto::PBKDF2_ITERATIONS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, KeyInit, Mac};

    fn cfg() -> AgentConfig {
        serde_json::from_str(r#"{"device_id":"123456789"}"#).unwrap()
    }

    #[test]
    fn otp_verifies_and_rotates() {
        let access = Access::new(cfg(), true);
        access.keys.lock().unwrap().1 = 1_000;
        access.rotate_otp();
        let otp = access.subscribe_otp().borrow().clone().unwrap();
        assert_eq!(otp.len(), OTP_LEN);

        let msg = remvia_proto::auth_message("aa", "F1", "F2");
        let salt = access.keys.lock().unwrap().0.clone();
        let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(otp.as_bytes(), &salt, 1_000);
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&key).unwrap();
        mac.update(msg.as_bytes());
        let resp = hex::encode(mac.finalize().into_bytes());

        assert_eq!(access.verify(&msg, &resp), Some(Method::OneTime));
        access.rotate_otp();
        assert_eq!(access.verify(&msg, &resp), None);
    }

    #[test]
    fn lockout_after_failures() {
        let access = Access::new(cfg(), false);
        for _ in 0..MAX_FAILURES {
            assert!(access.locked_out().is_none());
            access.record_failure();
        }
        assert!(access.locked_out().is_some());
    }

    #[test]
    fn without_window_no_otp() {
        let access = Access::new(cfg(), false);
        assert!(!access.password_possible());
        assert!(access.confirm_possible());
    }
}
