//! Gemeinsame Nachrichtentypen für Remvia.
//!
//! Alle Nachrichten werden als JSON übertragen; das Feld `type` dient als
//! Diskriminator (`snake_case`).

use serde::{Deserialize, Serialize};

/// Protokollversion; wird im `hello` mitgeschickt.
pub const PROTOCOL_VERSION: u32 = 3;

/// Name des WebRTC-DataChannels für Eingabe-Events (zuverlässig, geordnet).
pub const INPUT_CHANNEL: &str = "input";

/// Name des WebRTC-DataChannels für latenzarme Mausbewegungen (ungeordnet,
/// ohne Neuübertragung). Fällt bei älteren Peers auf [`INPUT_CHANNEL`] zurück.
pub const INPUT_UNRELIABLE_CHANNEL: &str = "input-fast";

/// Name des WebRTC-DataChannels für Steuer-Nachrichten ([`ViewerControl`],
/// [`AgentControl`]).
pub const CONTROL_CHANNEL: &str = "control";

/// Name des WebRTC-DataChannels für Dateiübertragungen ([`FileMessage`] als
/// Text, Dateiinhalt als Binärnachrichten).
pub const FILE_CHANNEL: &str = "files";

/// Größe eines Datei-Blocks auf dem Dateikanal.
pub const FILE_CHUNK_SIZE: usize = 16 * 1024;

/// TCP-Port für Direktverbindungen im LAN (WebSocket, gleiches Protokoll
/// wie `/ws/viewer`).
pub const LAN_PORT: u16 = 21118;
/// UDP-Port für die Gerätesuche im LAN.
pub const DISCOVERY_PORT: u16 = 21119;
/// Suchanfrage (UDP-Broadcast).
pub const DISCOVERY_REQUEST: &[u8] = b"REMVIA-DISCOVER-1";

/// Antwort auf die Gerätesuche.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiscoveryReply {
    pub device_id: DeviceId,
    pub hostname: String,
    pub port: u16,
}

/// Was ein Agent signiert, um seine Identität zu beweisen.
pub fn agent_proof_message(nonce: &str, device_id: &str) -> String {
    format!("remvia-agent-v1|{nonce}|{device_id}")
}

/// Relay-Binärrahmen auf dem Signaling-WebSocket beginnen mit der
/// Sitzungs-ID (UUID als Text, 36 Bytes); danach folgt der verschlüsselte
/// Rahmen (siehe `remvia-core::relay`). Der Server leitet sie nur weiter.
pub const RELAY_SESSION_ID_LEN: usize = 36;

/// Iterationen für PBKDF2-HMAC-SHA256 bei der Kennwortableitung.
pub const PBKDF2_ITERATIONS: u32 = 600_000;

/// Eindeutige Kennung einer Sitzung (vom Server vergeben).
pub type SessionId = String;

/// Geräte-ID eines Agents, z. B. `"482915736"` (9 Ziffern).
pub type DeviceId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Linux,
    Macos,
    Android,
    /// Auch für künftige, hier noch unbekannte Systeme.
    #[serde(other)]
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(target_os = "android") {
            Os::Android
        } else {
            Os::Other
        }
    }
}

/// Öffentliche Infos über einen verbundenen Agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_id: DeviceId,
    pub hostname: String,
    pub os: Os,
    pub agent_version: String,
}

/// Nachrichten Agent → Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentToServer {
    Hello {
        protocol: u32,
        device: DeviceInfo,
        /// Öffentlicher Ed25519-Schlüssel des Geräts (Base64). Der Server
        /// merkt ihn sich beim ersten Kontakt; danach kann niemand sonst
        /// unter dieser Geräte-ID auftreten.
        public_key: String,
    },
    /// Antwort auf [`ServerToAgent::Challenge`]: Ed25519-Signatur (Base64)
    /// über [`agent_proof_message`].
    Proof {
        signature: String,
    },
    /// Gerät einem Benutzerkonto zuordnen (API-Token aus dem Client-Login).
    Claim {
        token: String,
    },
    Offer {
        session_id: SessionId,
        sdp: String,
    },
    IceCandidate {
        session_id: SessionId,
        candidate: IceCandidate,
    },
    /// Antwort auf eine Relay-Sitzungsanfrage: öffentlicher ECDH-Schlüssel
    /// des Agents (statt eines WebRTC-Offers).
    RelayAccept {
        session_id: SessionId,
        key: String,
    },
    /// Agent beendet oder lehnt eine Sitzung ab.
    SessionClosed {
        session_id: SessionId,
        reason: String,
    },
}

/// Nachrichten Server → Agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToAgent {
    /// Nach `hello`: Agent muss den Besitz seines Schlüssels beweisen.
    Challenge {
        nonce: String,
    },
    Welcome {
        device_id: DeviceId,
        /// Benutzerkonto, dem das Gerät zugeordnet ist.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Antwort auf [`AgentToServer::Claim`].
    Claimed {
        owner: Option<String>,
        message: Option<String>,
    },
    /// Ein Viewer möchte sich verbinden; der Agent soll ein Offer erstellen.
    SessionRequest {
        session_id: SessionId,
        ice_servers: Vec<IceServer>,
        /// Gesetzt, wenn der Viewer über das Relay statt WebRTC verbinden
        /// will: sein öffentlicher ECDH-Schlüssel (siehe `remvia-core`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay_key: Option<String>,
    },
    Answer {
        session_id: SessionId,
        sdp: String,
    },
    IceCandidate {
        session_id: SessionId,
        candidate: IceCandidate,
    },
    SessionClosed {
        session_id: SessionId,
        reason: String,
    },
    Error {
        message: String,
    },
}

/// Nachrichten Viewer → Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewerToServer {
    ListDevices,
    Connect {
        device_id: DeviceId,
        /// Öffentlicher ECDH-Schlüssel für eine Relay-Sitzung (statt WebRTC).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay_key: Option<String>,
    },
    Answer {
        session_id: SessionId,
        sdp: String,
    },
    IceCandidate {
        session_id: SessionId,
        candidate: IceCandidate,
    },
    Disconnect {
        session_id: SessionId,
    },
}

/// Nachrichten Server → Viewer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToViewer {
    Devices {
        devices: Vec<DeviceInfo>,
    },
    SessionStarted {
        session_id: SessionId,
        device: DeviceInfo,
        ice_servers: Vec<IceServer>,
    },
    Offer {
        session_id: SessionId,
        sdp: String,
    },
    /// Relay-Sitzung angenommen: öffentlicher ECDH-Schlüssel des Agents.
    RelayAccept {
        session_id: SessionId,
        key: String,
    },
    IceCandidate {
        session_id: SessionId,
        candidate: IceCandidate,
    },
    SessionClosed {
        session_id: SessionId,
        reason: String,
    },
    Error {
        message: String,
    },
}

/// ICE-Kandidat im Format von `RTCIceCandidateInit` (Browser-kompatibel).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    pub candidate: String,
    pub sdp_mid: Option<String>,
    #[serde(rename = "sdpMLineIndex")]
    pub sdp_mline_index: Option<u16>,
}

/// STUN/TURN-Server im Format von `RTCIceServer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Eingabe-Events Viewer → Agent über den DataChannel [`INPUT_CHANNEL`].
///
/// Koordinaten sind auf 0.0–1.0 normiert (relativ zum gestreamten Bildschirm),
/// damit der Viewer die Auflösung des Agents nicht kennen muss.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    /// Relative Mausbewegung in Pixeln (für Mausfang / Pointer Lock / 3D / Spiele).
    MouseMoveRel { dx: f32, dy: f32 },
    MouseButton { button: MouseButton, down: bool },
    Wheel { dx: f32, dy: f32 },
    /// `code` entspricht `KeyboardEvent.code` im Browser (z. B. `"KeyA"`).
    Key { code: String, down: bool },
    /// Text-Eingabe (z. B. für Zeichen, die keinem Tastencode entsprechen).
    Text { text: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

// ------------------------------------------------------------------ Steuerkanal

/// Viewer → Agent über den Steuerkanal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewerControl {
    /// Antwort auf [`AgentControl::AuthChallenge`] mit Kennwort:
    /// `hex(HMAC-SHA256(PBKDF2(kennwort, salt), nachricht))`, siehe
    /// [`auth_message`].
    AuthPassword {
        response: String,
        /// Name des Technikers für das Sitzungsfenster am Gerät.
        #[serde(default)]
        viewer_name: Option<String>,
    },
    /// Bitte um Bestätigung durch den Benutzer am Gerät.
    AuthConfirm { viewer_name: String },
    /// Bildschirm wählen; [`ALL_MONITORS`] = alle zusammen.
    SelectMonitor { index: u32 },
    /// Bildrate (1–60) und Bitrate in kbit/s (200–30000); der Agent begrenzt.
    SetQuality { fps: u32, bitrate_kbps: u32 },
    /// Echtzeit-/Low-Latency-Modus (Parsec-ähnlich: 60 fps, hohe Bitrate,
    /// minimaler Encoder-Puffer) ein- oder ausschalten.
    SetRealtime { enabled: bool },
    /// System-Audio-Stream (Opus) ein- oder ausschalten.
    SetAudio { enabled: bool },
    /// Ziel-Auflösung ändern (0×0 = Originalauflösung wiederherstellen).
    /// Mit `virtual_display = true` wird (sofern unterstützt, z. B. KDE Wayland)
    /// ein virtuelles Display angelegt und auf diese Auflösung gestellt.
    SetResolution {
        width: u32,
        height: u32,
        #[serde(default)]
        virtual_display: bool,
    },
    SetClipboardSync { enabled: bool },
    /// Zwischenablage des Viewers → Gerät.
    Clipboard { text: String },
    /// Text auf dem Gerät eintippen (z. B. Zwischenablage in ein Feld, das
    /// kein Einfügen erlaubt).
    TypeText { text: String },
    Chat { text: String },
    /// Verzeichnis auflisten; `None` = Startverzeichnis.
    ListDir { path: Option<String> },
    /// Datei vom Gerät herunterladen; Antwort auf dem Dateikanal.
    Download { id: u32, path: String },
}

/// Agent → Viewer über den Steuerkanal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentControl {
    AuthChallenge {
        /// Zufallswert (hex) für diese Anmeldung.
        nonce: String,
        /// Salt (hex) für PBKDF2, falls ein Kennwort gesetzt ist.
        salt: Option<String>,
        iterations: u32,
        /// Anmeldung per Kennwort möglich.
        password: bool,
        /// Bestätigung am Gerät möglich.
        confirm: bool,
        /// Ein dauerhaftes Kennwort ist gesetzt (unbeaufsichtigter Zugriff):
        /// Viewer fragt zuerst nach dem Kennwort und fordert die Bestätigung
        /// am Gerät nur auf Wunsch an. Fehlt bei älteren Agents.
        #[serde(default)]
        unattended: bool,
    },
    AuthResult { ok: bool, message: Option<String> },
    /// Nach erfolgreicher Anmeldung und sobald die Aufnahme läuft.
    SessionInfo {
        monitors: Vec<MonitorInfo>,
        monitor: u32,
        control: bool,
        clipboard: bool,
        files: bool,
        /// Aktiver Video-Codec (fehlt bei älteren Agents → VP8).
        #[serde(default)]
        codec: VideoCodec,
        /// Zielsystem unterstützt Auflösungswechsel bzw. virtuelles Display.
        #[serde(default)]
        resolution_change: bool,
        /// Zielsystem unterstützt System-Audio-Übertragung (Opus).
        #[serde(default)]
        audio: bool,
    },
    MonitorChanged { index: u32 },
    /// Zwischenablage des Geräts → Viewer.
    Clipboard { text: String },
    Chat { text: String },
    DirListing {
        path: String,
        parent: Option<String>,
        entries: Vec<DirEntry>,
    },
    /// Der Benutzer am Gerät hat die Sitzung beendet.
    SessionEnded { reason: String },
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonitorInfo {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Lage im Gesamtbild bei [`ALL_MONITORS`] (logische Pixel).
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

/// Monitor-Index für „alle Bildschirme zusammen“.
pub const ALL_MONITORS: u32 = u32::MAX;

/// Verwendeter Video-Codec für den Stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    Vp8,
    H264,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

// ------------------------------------------------------------------ Dateikanal

/// Kopf-Nachrichten auf dem Dateikanal (beide Richtungen). Zwischen `start`
/// und `end` folgen die Daten als Binärnachrichten; pro Richtung läuft
/// höchstens eine Übertragung gleichzeitig.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileMessage {
    Start { id: u32, name: String, size: u64 },
    End { id: u32 },
    /// Bestätigung des Empfängers, wohin die Datei gespeichert wurde.
    Saved { id: u32, path: String },
    Error { id: u32, message: String },
}

// ------------------------------------------------------------------ Anmeldung

/// Text, über den bei der Kennwort-Anmeldung der HMAC gebildet wird. Er
/// enthält die DTLS-Fingerabdrücke beider Seiten: Schaltet sich ein
/// manipulierter Server dazwischen, sehen Agent und Viewer verschiedene
/// Fingerabdrücke und die Prüfung schlägt fehl.
pub fn auth_message(nonce_hex: &str, agent_fingerprint: &str, viewer_fingerprint: &str) -> String {
    format!(
        "remvia-auth-v1|{nonce_hex}|{}|{}",
        agent_fingerprint.to_ascii_uppercase(),
        viewer_fingerprint.to_ascii_uppercase()
    )
}

/// Text für den Sicherheitscode (SHA-256, erste 4 Bytes → 6 Ziffern).
pub fn sas_message(agent_fingerprint: &str, viewer_fingerprint: &str) -> String {
    format!(
        "remvia-sas-v1|{}|{}",
        agent_fingerprint.to_ascii_uppercase(),
        viewer_fingerprint.to_ascii_uppercase()
    )
}

/// Liest den ersten `a=fingerprint:<algo> <wert>`-Eintrag aus einer SDP.
pub fn sdp_fingerprint(sdp: &str) -> Option<String> {
    sdp.lines()
        .find_map(|l| l.trim().strip_prefix("a=fingerprint:"))
        .and_then(|v| v.split_whitespace().nth(1))
        .map(|v| v.to_ascii_uppercase())
}

// ------------------------------------------------------------------ Agent ↔ Oberfläche

/// JSON-Zeilen zwischen Agent und `remvia-ui` (stdin/stdout des Fensters).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiLine {
    // Sitzungsfenster
    /// Chat-Nachricht (Agent → Fenster: vom Techniker, Fenster → Agent: vom Benutzer).
    Chat { text: String },
    /// Benutzer beendet die Sitzung.
    End,

    // Hauptfenster: Agent → Fenster
    Otp { password: String },
    Status { online: bool },
    Config(UiConfig),
    /// Ergebnis einer Änderung.
    Result { ok: bool, message: String },
    /// Fenster in den Vordergrund holen (Remvia wurde erneut gestartet).
    Raise,
    /// Neue Version verfügbar (auch an das Symbol im Infobereich).
    Update(UpdateInfo),
    /// Aktuell verbundene Fernwartungs-Sitzungen auf diesem Gerät.
    Sessions { sessions: Vec<ActiveSession> },

    // Symbol im Infobereich → Agent
    /// Hauptfenster öffnen.
    Show,
    /// Remvia ganz beenden.
    Quit,

    // Hauptfenster: Fenster → Agent
    NewOtp,
    GetConfig,
    /// Eine aktive eingehende Sitzung vom Gerät aus trennen.
    DisconnectSession { session_id: SessionId },
    SetOptions {
        #[serde(default)]
        confirm: Option<bool>,
        #[serde(default)]
        clipboard: Option<bool>,
        #[serde(default)]
        files: Option<bool>,
        #[serde(default)]
        upload_dir: Option<String>,
        #[serde(default)]
        lan: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        close_to_tray: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_minimized: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_update: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        autostart: Option<bool>,
    },
    /// Jetzt nach einer neuen Version suchen.
    CheckUpdate,
    /// Update ist installiert: Agent mit den neuen Programmdateien neu starten.
    Restart,
    /// `None` = dauerhaftes Kennwort entfernen.
    SetPassword { password: Option<String> },
    SetServer { url: String },
    /// Gerät dem angemeldeten Konto zuordnen (API-Token).
    Claim { token: String },
}

/// Eine aktive eingehende Sitzung (Anzeige im Hauptfenster des Geräts).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveSession {
    pub session_id: SessionId,
    pub viewer_name: String,
}

/// Einstellungen des Agents für das Hauptfenster.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UiConfig {
    pub device_id: String,
    pub server: String,
    pub password_set: bool,
    pub confirm: bool,
    pub clipboard: bool,
    pub files: bool,
    pub upload_dir: String,
    pub lan: bool,
    /// Konto, dem das Gerät am Server zugeordnet ist.
    pub owner: Option<String>,
    /// Schließen (X) blendet das Hauptfenster nur aus; Remvia läuft im
    /// Infobereich weiter.
    #[serde(default)]
    pub close_to_tray: bool,
    /// Beim Start nur das Symbol im Infobereich zeigen.
    #[serde(default)]
    pub start_minimized: bool,
    /// Regelmäßig nach neuen Versionen suchen.
    #[serde(default)]
    pub auto_update: bool,
    /// Remvia automatisch bei der Anmeldung starten.
    #[serde(default)]
    pub autostart: bool,
    /// Autostart wird vom Windows-Dienst übernommen (Schalter nicht änderbar).
    #[serde(default)]
    pub autostart_by_service: bool,
}

/// Neue Version aus den GitHub-Releases.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateInfo {
    /// Ohne führendes „v“, z. B. `0.2.6`.
    pub version: String,
    /// Release-Seite (Versionshinweise, manueller Download).
    pub notes_url: String,
    /// Passendes Paket für diese Installation; `None` = nur manuell.
    #[serde(default)]
    pub asset: Option<UpdateAsset>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: u64,
    /// SHA-256 (hex), sofern GitHub ihn liefert.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_from_old_agent_is_attended() {
        let json = r#"{"type":"auth_challenge","nonce":"aa","salt":null,"iterations":1,"password":true,"confirm":true}"#;
        match serde_json::from_str::<AgentControl>(json).unwrap() {
            AgentControl::AuthChallenge { unattended, .. } => assert!(!unattended),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unknown_os_is_other() {
        assert_eq!(serde_json::from_str::<Os>(r#""android""#).unwrap(), Os::Android);
        assert_eq!(serde_json::from_str::<Os>(r#""haiku""#).unwrap(), Os::Other);
    }

    #[test]
    fn viewer_connect_json() {
        let msg = ViewerToServer::Connect {
            device_id: "123456789".into(),
            relay_key: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"type":"connect","device_id":"123456789"}"#);
    }

    #[test]
    fn ice_candidate_is_browser_compatible() {
        let c = IceCandidate {
            candidate: "candidate:1 1 UDP 1 1.2.3.4 5000 typ host".into(),
            sdp_mid: Some("0".into()),
            sdp_mline_index: Some(0),
        };
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""sdpMid":"0""#));
        assert!(json.contains(r#""sdpMLineIndex":0"#));
    }

    #[test]
    fn input_event_roundtrip() {
        let ev = InputEvent::MouseButton {
            button: MouseButton::Left,
            down: true,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(json, r#"{"type":"mouse_button","button":"left","down":true}"#);
        assert_eq!(serde_json::from_str::<InputEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn fingerprint_from_sdp() {
        let sdp = "v=0\r\na=group:BUNDLE 0\r\na=fingerprint:sha-256 ab:CD:01\r\n";
        assert_eq!(sdp_fingerprint(sdp).as_deref(), Some("AB:CD:01"));
        assert_eq!(sdp_fingerprint("v=0"), None);
    }

    #[test]
    fn control_json() {
        let m = ViewerControl::SelectMonitor { index: 1 };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"type":"select_monitor","index":1}"#);
        let a: AgentControl = serde_json::from_str(r#"{"type":"chat","text":"hi"}"#).unwrap();
        assert_eq!(a, AgentControl::Chat { text: "hi".into() });
    }

    #[test]
    fn auth_message_is_case_insensitive() {
        assert_eq!(auth_message("00", "ab", "cd"), "remvia-auth-v1|00|AB|CD");
    }
}
