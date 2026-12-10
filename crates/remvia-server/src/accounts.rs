//! Konten: Kennwort-Hashes (Argon2id), TOTP (RFC 6238), Sitzungs-Token,
//! Wiederherstellungscodes und die Login-Bremse.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};
use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("Zufallsquelle des Betriebssystems");
    b
}

/// Zufälliges Token (Cookie, API) und sein Hash für die Datenbank.
pub fn new_token() -> (String, String) {
    let token = B64URL.encode(random_bytes::<32>());
    let hash = token_hash(&token);
    (token, hash)
}

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

// ------------------------------------------------------------------ Kennwörter

pub fn check_password_policy(pw: &str) -> Result<()> {
    if pw.chars().count() < 10 {
        return Err(anyhow!("Das Kennwort muss mindestens 10 Zeichen lang sein"));
    }
    Ok(())
}

/// Argon2id – bewusst langsam, daher im Blocking-Thread.
pub async fn hash_password(pw: String) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(pw.as_bytes())
            .map(|h| h.to_string())
            .map_err(|e| anyhow!("Kennwort-Hash: {e}"))
    })
    .await?
}

pub async fn verify_password(pw: String, hash: Option<String>) -> bool {
    // Ohne Hash trotzdem rechnen, damit die Antwortzeit nichts verrät.
    const DUMMY: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$wJfUqWRp9i/KDOCMHyD8yzX7vqpCN0pVJ0DkCXLmkeg";
    tokio::task::spawn_blocking(move || {
        let stored = hash.as_deref().unwrap_or(DUMMY);
        let ok = PasswordHash::new(stored)
            .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
            .unwrap_or(false);
        ok && hash.is_some()
    })
    .await
    .unwrap_or(false)
}

// ------------------------------------------------------------------ TOTP

pub const TOTP_STEP: u64 = 30;

pub fn new_totp_secret() -> String {
    data_encoding::BASE32_NOPAD.encode(&random_bytes::<20>())
}

fn hotp(secret: &[u8], counter: u64) -> u32 {
    let mut mac = <Hmac<sha1::Sha1> as KeyInit>::new_from_slice(secret).expect("HMAC");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let bin = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    bin % 1_000_000
}

/// Prüft einen 6-stelligen Code (±1 Zeitschritt). Liefert den Zeitschritt,
/// damit derselbe Code nicht zweimal verwendet werden kann.
pub fn verify_totp(secret_b32: &str, code: &str, unix: u64, last_step: i64) -> Option<i64> {
    let secret = data_encoding::BASE32_NOPAD.decode(secret_b32.as_bytes()).ok()?;
    let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if code.len() != 6 {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let now = unix / TOTP_STEP;
    for step in [now.saturating_sub(1), now, now + 1] {
        if step as i64 > last_step && hotp(&secret, step) == want {
            return Some(step as i64);
        }
    }
    None
}

#[cfg(test)]
pub fn totp_now(secret_b32: &str, unix: u64) -> String {
    let secret = data_encoding::BASE32_NOPAD.decode(secret_b32.as_bytes()).unwrap();
    format!("{:06}", hotp(&secret, unix / TOTP_STEP))
}

pub fn otpauth_uri(issuer: &str, account: &str, secret: &str) -> String {
    let enc = |s: &str| -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    format!(
        "otpauth://totp/{}:{}?secret={secret}&issuer={}&algorithm=SHA1&digits=6&period=30",
        enc(issuer),
        enc(account),
        enc(issuer)
    )
}

pub fn qr_svg(data: &str) -> String {
    qrcode::QrCode::new(data.as_bytes())
        .map(|q| {
            q.render::<qrcode::render::svg::Color>()
                .min_dimensions(200, 200)
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------ Wiederherstellungscodes

/// 10 Codes der Form `abcd-efgh`; gespeichert werden nur Hashes.
pub fn new_recovery_codes() -> Vec<String> {
    const ALPHA: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    (0..10)
        .map(|_| {
            let r = random_bytes::<8>();
            let s: String = r.iter().map(|b| ALPHA[*b as usize % ALPHA.len()] as char).collect();
            format!("{}-{}", &s[..4], &s[4..])
        })
        .collect()
}

pub fn recovery_hash(code: &str) -> String {
    let norm: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
    token_hash(&format!("remvia-recovery|{norm}"))
}

// ------------------------------------------------------------------ Login-Bremse

const WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct Limiter {
    failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
}

impl Limiter {
    pub fn blocked(&self, ip: IpAddr, max: u32) -> bool {
        let mut f = self.failures.lock().expect("Limiter");
        let list = f.entry(ip).or_default();
        list.retain(|t| t.elapsed() < WINDOW);
        list.len() as u32 >= max
    }

    pub fn fail(&self, ip: IpAddr) {
        let mut f = self.failures.lock().expect("Limiter");
        f.entry(ip).or_default().push(Instant::now());
        // Speicher begrenzen
        if f.len() > 10_000 {
            f.retain(|_, v| v.iter().any(|t| t.elapsed() < WINDOW));
        }
    }

    pub fn reset(&self, ip: IpAddr) {
        self.failures.lock().expect("Limiter").remove(&ip);
    }
}

// ------------------------------------------------------------------ Zwischenschritte

/// Was nach Kennwort (oder Einrichtung) noch fehlt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// TOTP-Code eingeben.
    Totp,
    /// TOTP einrichten (Pflicht, noch nicht eingerichtet).
    TotpSetup,
}

#[derive(Debug, Clone)]
pub struct Pending {
    pub user_id: i64,
    pub stage: Stage,
    /// Bei der Einrichtung: das vorgeschlagene Secret.
    pub secret: Option<String>,
    created: Instant,
}

/// Kurzlebige Tickets zwischen den Login-Schritten (5 Minuten).
#[derive(Default)]
pub struct Tickets {
    map: Mutex<HashMap<String, Pending>>,
}

impl Tickets {
    pub fn issue(&self, user_id: i64, stage: Stage) -> String {
        let (ticket, _) = new_token();
        let mut m = self.map.lock().expect("Tickets");
        m.retain(|_, p| p.created.elapsed() < Duration::from_secs(300));
        m.insert(ticket.clone(), Pending { user_id, stage, secret: None, created: Instant::now() });
        ticket
    }

    pub fn get(&self, ticket: &str) -> Option<Pending> {
        let m = self.map.lock().expect("Tickets");
        m.get(ticket).filter(|p| p.created.elapsed() < Duration::from_secs(300)).cloned()
    }

    pub fn set_secret(&self, ticket: &str, secret: String) {
        if let Some(p) = self.map.lock().expect("Tickets").get_mut(ticket) {
            p.secret = Some(secret);
        }
    }

    pub fn take(&self, ticket: &str) -> Option<Pending> {
        self.map.lock().expect("Tickets").remove(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238, Anhang B (SHA-1, 8 Stellen → hier die letzten 6).
    #[test]
    fn totp_rfc_vectors() {
        let secret = data_encoding::BASE32_NOPAD.encode(b"12345678901234567890");
        for (t, code) in [(59u64, "287082"), (1111111109, "081804"), (1234567890, "005924"), (2000000000, "279037")] {
            assert_eq!(totp_now(&secret, t), code, "t={t}");
        }
        let step = verify_totp(&secret, "287 082", 59, 0).unwrap();
        // Derselbe Code kein zweites Mal
        assert!(verify_totp(&secret, "287082", 59, step).is_none());
        assert!(verify_totp(&secret, "000000", 59, 0).is_none());
    }

    #[tokio::test]
    async fn password_hash_roundtrip() {
        let h = hash_password("richtig-geheim".into()).await.unwrap();
        assert!(verify_password("richtig-geheim".into(), Some(h.clone())).await);
        assert!(!verify_password("falsch".into(), Some(h)).await);
        assert!(!verify_password("egal".into(), None).await);
    }

    #[test]
    fn recovery_codes_normalized() {
        let codes = new_recovery_codes();
        assert_eq!(codes.len(), 10);
        assert_eq!(recovery_hash(&codes[0]), recovery_hash(&codes[0].to_uppercase().replace('-', " ")));
    }

    #[test]
    fn limiter_blocks() {
        let l = Limiter::default();
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        for _ in 0..3 {
            assert!(!l.blocked(ip, 3));
            l.fail(ip);
        }
        assert!(l.blocked(ip, 3));
        l.reset(ip);
        assert!(!l.blocked(ip, 3));
    }
}
