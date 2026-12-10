//! Gemeinsame Nachrichtentypen für Remvia.
//!
//! Alle Nachrichten werden als JSON übertragen; das Feld `type` dient als
//! Diskriminator (`snake_case`).

use serde::{Deserialize, Serialize};

/// Protokollversion; wird im `hello` mitgeschickt.
pub const PROTOCOL_VERSION: u32 = 1;

/// Name des WebRTC-DataChannels für Eingabe-Events.
pub const INPUT_CHANNEL: &str = "input";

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
    },
    Offer {
        session_id: SessionId,
        sdp: String,
    },
    IceCandidate {
        session_id: SessionId,
        candidate: IceCandidate,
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
    Welcome {
        device_id: DeviceId,
    },
    /// Ein Viewer möchte sich verbinden; der Agent soll ein Offer erstellen.
    SessionRequest {
        session_id: SessionId,
        ice_servers: Vec<IceServer>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_connect_json() {
        let msg = ViewerToServer::Connect {
            device_id: "123456789".into(),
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
}
