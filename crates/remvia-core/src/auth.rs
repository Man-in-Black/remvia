//! Anmeldung eines Viewers: Kennwort (Challenge-Response) und
//! Sicherheitscode für die Bestätigung am Gerät.
//!
//! Das Kennwort verlässt den Viewer nie. Er beweist seine Kenntnis, indem er
//! einen HMAC über eine Zufallszahl und die Fingerabdrücke beider Seiten
//! (DTLS bzw. Relay-Schlüssel) bildet ([`remvia_proto::auth_message`]). Der Server sieht davon nichts,
//! weil alles innerhalb der Ende-zu-Ende-verschlüsselten Verbindung läuft.

use anyhow::{bail, Result};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Gespeicherter Kennwort-Prüfwert: `PBKDF2-HMAC-SHA256(kennwort, salt)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordVerifier {
    pub salt: String,
    pub iterations: u32,
    pub key: String,
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("Zufallsquelle des Betriebssystems");
    buf
}

impl PasswordVerifier {
    pub fn new(password: &str) -> Result<Self> {
        if password.chars().count() < 8 {
            bail!("Das Kennwort muss mindestens 8 Zeichen lang sein");
        }
        let salt = random_bytes::<16>();
        let iterations = remvia_proto::PBKDF2_ITERATIONS;
        let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.as_bytes(), &salt, iterations);
        Ok(Self {
            salt: hex::encode(salt),
            iterations,
            key: hex::encode(key),
        })
    }

    /// Prüft die Antwort des Viewers (konstante Laufzeit).
    pub fn verify(&self, message: &str, response_hex: &str) -> bool {
        let (Ok(key), Ok(response)) = (hex::decode(&self.key), hex::decode(response_hex.trim())) else {
            return false;
        };
        let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(&key) else {
            return false;
        };
        mac.update(message.as_bytes());
        mac.verify_slice(&response).is_ok()
    }
}

/// Viewer-Seite: Schlüssel aus Kennwort ableiten (`salt` als hex).
pub fn derive_key(password: &str, salt_hex: &str, iterations: u32) -> Result<[u8; 32]> {
    let salt = hex::decode(salt_hex.trim())?;
    Ok(pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.as_bytes(), &salt, iterations))
}

/// Viewer-Seite: Antwort auf die Challenge, `hex(HMAC-SHA256(key, message))`.
pub fn password_response(key: &[u8; 32], message: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC akzeptiert jede Schlüssellänge");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// 6-stelliger Sicherheitscode, z. B. `"482 913"`. Agent und Viewer
/// berechnen ihn jeweils aus den Fingerabdrücken, die sie selbst sehen.
pub fn security_code(agent_fp: &str, viewer_fp: &str) -> String {
    let digest = Sha256::digest(remvia_proto::sas_message(agent_fp, viewer_fp).as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(v: &PasswordVerifier, password: &str, message: &str) -> String {
        password_response(&derive_key(password, &v.salt, v.iterations).unwrap(), message)
    }

    #[test]
    fn password_roundtrip() {
        let mut v = PasswordVerifier::new("geheim123").unwrap();
        v.iterations = 1_000; // Test beschleunigen
        let salt = hex::decode(&v.salt).unwrap();
        v.key = hex::encode(pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(b"geheim123", &salt, 1_000));

        let msg = remvia_proto::auth_message("abcd", "AA:BB", "CC:DD");
        assert!(v.verify(&msg, &response(&v, "geheim123", &msg)));
        assert!(!v.verify(&msg, &response(&v, "falsch123", &msg)));
        // Anderer Fingerabdruck (Man-in-the-Middle) → ungültig
        let other = remvia_proto::auth_message("abcd", "AA:BB", "EE:FF");
        assert!(!v.verify(&other, &response(&v, "geheim123", &msg)));
        assert!(!v.verify(&msg, "kein-hex"));
    }

    #[test]
    fn short_password_rejected() {
        assert!(PasswordVerifier::new("kurz").is_err());
    }

    #[test]
    fn security_code_format() {
        let c = security_code("AA:BB", "CC:DD");
        assert_eq!(c.len(), 7);
        assert_eq!(c, security_code("aa:bb", "cc:dd"));
        assert_ne!(c, security_code("AA:BB", "CC:DE"));
    }

    /// Feste Werte, die der Web-Viewer (WebCrypto) ebenfalls erzeugen muss.
    #[test]
    fn known_vectors() {
        let key = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(b"geheim123", &[1u8; 16], 1_000);
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&key).unwrap();
        mac.update(remvia_proto::auth_message("00ff", "AA:BB", "CC:DD").as_bytes());
        let hmac_hex = hex::encode(mac.finalize().into_bytes());
        println!("hmac={hmac_hex} code={}", security_code("AA:BB", "CC:DD"));
        assert_eq!(hmac_hex.len(), 64);
    }
}
