//! Native Bibliothek der Android-App (`libremvia.so`).
//!
//! JNI-Funktionen der Klasse `org.remvia.app.Native`:
//!
//! - Agent (dieses Gerät fernwarten lassen): `agentStart`, `agentPoll`,
//!   `agentSend`, `agentFrame` – siehe `remvia_agent::android`.
//! - Viewer (ein anderes Gerät steuern): `viewerOpen`, `viewerPoll`,
//!   `viewerSend`, `viewerSurface`, `viewerClose` – siehe [`viewer`].
//! - `discoverLan`: Geräte im lokalen Netz suchen.
//!
//! Alle Nachrichten sind JSON-Texte; Abholen per Poll mit Zeitlimit, damit
//! kein Rückruf aus Rust-Threads in die JVM nötig ist.

pub mod viewer;

#[cfg(target_os = "android")]
mod jni;
#[cfg(target_os = "android")]
mod logcat;
#[cfg(target_os = "android")]
mod render;

use std::time::{Duration, Instant};

use serde_json::json;

/// Gerätesuche per UDP-Broadcast; Ergebnis als JSON-Liste
/// `[{device_id, hostname, port, ip}]`.
pub fn discover_lan(timeout: Duration) -> String {
    let mut out: Vec<serde_json::Value> = vec![];
    let mut seen = std::collections::HashSet::new();
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return "[]".into() };
    let _ = sock.set_broadcast(true);
    let _ = sock.send_to(remvia_proto::DISCOVERY_REQUEST, ("255.255.255.255", remvia_proto::DISCOVERY_PORT));
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 512];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let _ = sock.set_read_timeout(Some(left.max(Duration::from_millis(1))));
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(r) = serde_json::from_slice::<remvia_proto::DiscoveryReply>(&buf[..n]) {
                    if seen.insert(r.device_id.clone()) {
                        let mut v = serde_json::to_value(&r).unwrap_or_default();
                        v["ip"] = json!(from.ip().to_string());
                        out.push(v);
                    }
                }
            }
            Err(_) => break,
        }
    }
    serde_json::Value::Array(out).to_string()
}
