//! Relay-Transport: Ende-zu-Ende-Verschlüsselung für Verbindungen, die statt
//! WebRTC über den Signaling-WebSocket des Servers laufen (z. B. hinter einem
//! Cloudflare-Tunnel ohne UDP).
//!
//! - Schlüsseltausch: ephemeres ECDH über P-256 (in jedem Browser per
//!   WebCrypto verfügbar). Die öffentlichen Schlüssel laufen über das
//!   Signaling.
//! - Schlüsselableitung: HKDF-SHA256, Salt `remvia-relay-v1`, getrennte
//!   Schlüssel je Richtung.
//! - Rahmen: AES-256-GCM, Nonce = 4 Null-Bytes + 64-Bit-Zähler (Big Endian).
//!   Der Zähler wird nicht übertragen: Der WebSocket liefert in Reihenfolge,
//!   jeder fehlende, doppelte oder vertauschte Rahmen scheitert an der
//!   Authentifizierung.
//! - Klartext eines Rahmens: 1 Byte Art ([`kind`]) + Nutzdaten.
//!
//! Wie bei WebRTC (DTLS) bindet sich die Anmeldung an die Fingerabdrücke der
//! Schlüssel ([`fingerprint`]). Tauscht ein Server die Schlüssel aus, sehen
//! Agent und Viewer verschiedene Fingerabdrücke → Kennwort-HMAC ungültig,
//! Sicherheitscodes verschieden.

use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit};
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use hkdf::Hkdf;
use p256::{ecdh::EphemeralSecret, elliptic_curve::Generate, PublicKey};
use sha2::{Digest, Sha256};

/// Arten von Relay-Rahmen.
pub mod kind {
    /// [`remvia_proto::ViewerControl`] / [`remvia_proto::AgentControl`] als JSON.
    pub const CONTROL: u8 = 1;
    /// [`remvia_proto::InputEvent`] als JSON.
    pub const INPUT: u8 = 2;
    /// [`remvia_proto::FileMessage`] als JSON.
    pub const FILE_TEXT: u8 = 3;
    /// Dateiinhalt.
    pub const FILE_DATA: u8 = 4;
    /// Teil eines VP8-Bildes: 1 Byte Flags ([`super::VIDEO_KEYFRAME`],
    /// [`super::VIDEO_LAST`]) + Daten.
    pub const VIDEO: u8 = 5;
    /// Viewer bittet um ein Schlüsselbild (z. B. nach Dekodierfehler).
    pub const KEYFRAME_REQUEST: u8 = 6;
    /// Ein einzelnes Opus-Audio-Paket (48 kHz Stereo, 20 ms).
    pub const AUDIO: u8 = 7;
}

pub const VIDEO_KEYFRAME: u8 = 1;
pub const VIDEO_LAST: u8 = 2;

/// Größte Nutzlast eines Video-Rahmens; größere Bilder werden geteilt.
pub const VIDEO_CHUNK: usize = 60 * 1024;

pub use remvia_proto::RELAY_SESSION_ID_LEN as SESSION_ID_LEN;

const SALT: &[u8] = b"remvia-relay-v1";

/// Wer welche Richtung verschlüsselt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Agent,
    Viewer,
}

/// `"RELAY " + HEX(SHA-256(öffentlicher Schlüssel))`.
pub fn fingerprint(public_raw: &[u8]) -> String {
    format!("RELAY {}", hex::encode_upper(Sha256::digest(public_raw)))
}

/// Ephemeres Schlüsselpaar für eine Relay-Sitzung.
pub struct KeyPair {
    secret: EphemeralSecret,
    public: Vec<u8>,
}

impl Default for KeyPair {
    fn default() -> Self {
        Self::generate()
    }
}

impl KeyPair {
    pub fn generate() -> Self {
        let secret = EphemeralSecret::generate();
        let public = secret.public_key().to_sec1_bytes().into_vec();
        Self { secret, public }
    }

    /// Öffentlicher Schlüssel (SEC1, unkomprimiert) als Base64.
    pub fn public_b64(&self) -> String {
        B64.encode(&self.public)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }

    /// Schlüsseltausch abschließen. Liefert Sender, Empfänger und den
    /// Fingerabdruck der Gegenseite.
    pub fn finish(self, role: Role, peer_b64: &str) -> Result<Channel> {
        let peer_raw = B64.decode(peer_b64.trim())?;
        let peer = PublicKey::from_sec1_bytes(&peer_raw).map_err(|_| anyhow!("ungültiger Relay-Schlüssel"))?;
        let shared = self.secret.diffie_hellman(&peer);
        let (agent_pub, viewer_pub) = match role {
            Role::Agent => (&self.public, &peer_raw),
            Role::Viewer => (&peer_raw, &self.public),
        };
        let mut ch = Channel::from_shared(shared.raw_secret_bytes().as_slice(), agent_pub, viewer_pub, role)?;
        ch.peer_fingerprint = fingerprint(&peer_raw);
        Ok(ch)
    }
}

/// Fertig ausgehandelter Relay-Kanal.
pub struct Channel {
    pub sealer: Sealer,
    pub opener: Opener,
    pub peer_fingerprint: String,
}

impl Channel {
    /// Deterministisch aus dem gemeinsamen Geheimnis (für Tests und den
    /// Browser-Selbsttest).
    pub fn from_shared(shared: &[u8], agent_pub: &[u8], viewer_pub: &[u8], role: Role) -> Result<Self> {
        let hk = Hkdf::<Sha256>::new(Some(SALT), shared);
        let derive = |label: &[u8]| -> Result<Aes256Gcm> {
            let mut info = Vec::with_capacity(label.len() + agent_pub.len() + viewer_pub.len());
            info.extend_from_slice(label);
            info.extend_from_slice(agent_pub);
            info.extend_from_slice(viewer_pub);
            let mut key = [0u8; 32];
            hk.expand(&info, &mut key).map_err(|_| anyhow!("HKDF"))?;
            Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow!("AES-Schlüssel"))
        };
        let a2v = derive(b"remvia a2v")?;
        let v2a = derive(b"remvia v2a")?;
        let (send, recv) = match role {
            Role::Agent => (a2v, v2a),
            Role::Viewer => (v2a, a2v),
        };
        Ok(Self {
            sealer: Sealer { cipher: send, counter: 0 },
            opener: Opener { cipher: recv, counter: 0 },
            peer_fingerprint: String::new(),
        })
    }
}

fn nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}

pub struct Sealer {
    cipher: Aes256Gcm,
    counter: u64,
}

impl Sealer {
    pub fn seal(&mut self, kind: u8, data: &[u8]) -> Vec<u8> {
        let mut plain = Vec::with_capacity(1 + data.len());
        plain.push(kind);
        plain.extend_from_slice(data);
        let n = nonce(self.counter);
        self.counter += 1;
        self.cipher
            .encrypt(&n.into(), plain.as_slice())
            .expect("AES-GCM-Verschlüsselung schlägt nicht fehl")
    }
}

pub struct Opener {
    cipher: Aes256Gcm,
    counter: u64,
}

impl Opener {
    /// Entschlüsselt den nächsten Rahmen → (Art, Nutzdaten).
    pub fn open(&mut self, frame: &[u8]) -> Result<(u8, Vec<u8>)> {
        let n = nonce(self.counter);
        let mut plain = self
            .cipher
            .decrypt(&n.into(), frame)
            .map_err(|_| anyhow!("Relay-Rahmen ungültig (manipuliert oder verloren)"))?;
        self.counter += 1;
        if plain.is_empty() {
            bail!("leerer Relay-Rahmen");
        }
        let kind = plain.remove(0);
        Ok((kind, plain))
    }
}

/// Teilt ein VP8-Bild in Relay-Nutzlasten (jeweils Flags + Daten).
pub fn video_chunks(data: &[u8], keyframe: bool) -> Vec<Vec<u8>> {
    let parts: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(VIDEO_CHUNK).collect() };
    let n = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let mut flags = 0;
            if keyframe {
                flags |= VIDEO_KEYFRAME;
            }
            if i + 1 == n {
                flags |= VIDEO_LAST;
            }
            let mut v = Vec::with_capacity(1 + p.len());
            v.push(flags);
            v.extend_from_slice(p);
            v
        })
        .collect()
}

/// Maximale Größe eines zusammengesetzten Video-Bildes (Schutz gegen Speichererschöpfung).
pub const MAX_VIDEO_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// Setzt geteilte Video-Rahmen wieder zusammen.
#[derive(Default)]
pub struct VideoAssembler {
    buf: Vec<u8>,
    discarding: bool,
}

impl VideoAssembler {
    /// Liefert (Schlüsselbild?, Bild), sobald der letzte Teil da ist.
    /// Übergroße Bilder werden verworfen, bis das nächste Bild beginnt.
    pub fn push(&mut self, chunk: &[u8]) -> Option<(bool, Vec<u8>)> {
        let (&flags, data) = chunk.split_first()?;
        let is_last = flags & VIDEO_LAST != 0;
        if self.discarding {
            if is_last {
                self.discarding = false;
            }
            return None;
        }
        if self.buf.len().saturating_add(data.len()) > MAX_VIDEO_FRAME_SIZE {
            self.buf.clear();
            if !is_last {
                self.discarding = true;
            }
            return None;
        }
        self.buf.extend_from_slice(data);
        is_last.then(|| (flags & VIDEO_KEYFRAME != 0, std::mem::take(&mut self.buf)))
    }
}

/// VP8: Bit 0 des ersten Bytes ist 0 bei Schlüsselbildern.
pub fn is_vp8_keyframe(data: &[u8]) -> bool {
    data.first().is_some_and(|b| b & 1 == 0)
}

/// H.264 (Annex-B): enthält mindestens eine IDR-Slice (NAL-Typ 5) oder SPS (7).
pub fn is_h264_keyframe(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                3
            } else if i + 4 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };
        if start_len > 0 {
            let nal_type = data[i + start_len] & 0x1f;
            if nal_type == 5 || nal_type == 7 {
                return true;
            }
            i += start_len + 1;
        } else {
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_and_roundtrip() {
        let a = KeyPair::generate();
        let v = KeyPair::generate();
        let (a_pub, v_pub) = (a.public_b64(), v.public_b64());
        let (a_fp, v_fp) = (a.fingerprint(), v.fingerprint());
        let mut agent = a.finish(Role::Agent, &v_pub).unwrap();
        let mut viewer = v.finish(Role::Viewer, &a_pub).unwrap();
        assert_eq!(agent.peer_fingerprint, v_fp);
        assert_eq!(viewer.peer_fingerprint, a_fp);

        for i in 0..3u8 {
            let f = agent.sealer.seal(kind::CONTROL, &[i; 10]);
            assert_eq!(viewer.opener.open(&f).unwrap(), (kind::CONTROL, vec![i; 10]));
        }
        let f = viewer.sealer.seal(kind::INPUT, b"hallo");
        assert_eq!(agent.opener.open(&f).unwrap(), (kind::INPUT, b"hallo".to_vec()));
    }

    #[test]
    fn rejects_tampering_and_replay() {
        let a = KeyPair::generate();
        let v = KeyPair::generate();
        let a_pub = a.public_b64();
        let mut agent = a.finish(Role::Agent, &v.public_b64()).unwrap();
        let mut viewer = v.finish(Role::Viewer, &a_pub).unwrap();

        let f1 = agent.sealer.seal(kind::CONTROL, b"eins");
        let f2 = agent.sealer.seal(kind::CONTROL, b"zwei");
        let mut bad = f1.clone();
        bad[3] ^= 1;
        assert!(viewer.opener.open(&bad).is_err());
        assert!(viewer.opener.open(&f2).is_err(), "Reihenfolge wird erzwungen");
        assert!(viewer.opener.open(&f1).is_ok());
        assert!(viewer.opener.open(&f1).is_err(), "Wiederholung wird abgelehnt");
        assert!(viewer.opener.open(&f2).is_ok());
    }

    #[test]
    fn video_chunking() {
        let data: Vec<u8> = (0..VIDEO_CHUNK * 2 + 5).map(|i| i as u8).collect();
        let chunks = video_chunks(&data, true);
        assert_eq!(chunks.len(), 3);
        let mut asm = VideoAssembler::default();
        assert!(asm.push(&chunks[0]).is_none());
        assert!(asm.push(&chunks[1]).is_none());
        assert_eq!(asm.push(&chunks[2]), Some((true, data)));
        assert!(is_vp8_keyframe(&[0x10]));
        assert!(!is_vp8_keyframe(&[0x11]));
    }

    #[test]
    fn video_assembler_drops_oversized_frame() {
        let mut asm = VideoAssembler::default();
        let big = vec![0u8; MAX_VIDEO_FRAME_SIZE / 2 + 1];
        let mut c1 = vec![0u8];
        c1.extend_from_slice(&big);
        let mut c2 = vec![VIDEO_LAST];
        c2.extend_from_slice(&big);
        assert!(asm.push(&c1).is_none());
        assert!(asm.push(&c2).is_none());
        // Danach funktioniert das nächste reguläre Bild wieder.
        assert_eq!(asm.push(&[VIDEO_LAST | VIDEO_KEYFRAME, 1, 2, 3]), Some((true, vec![1, 2, 3])));
    }

    /// Fester Wert, den der Web-Viewer (WebCrypto) im Selbsttest nachrechnet.
    #[test]
    fn known_vector() {
        let mut ch = Channel::from_shared(&[7u8; 32], &[1u8; 65], &[2u8; 65], Role::Agent).unwrap();
        let f = ch.sealer.seal(kind::CONTROL, b"hi");
        println!("relay={}", hex::encode(&f));
        assert_eq!(f.len(), 3 + 16);
    }
}
