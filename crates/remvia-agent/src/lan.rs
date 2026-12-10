//! Direktverbindungen im lokalen Netz – ohne Server.
//!
//! Ist „LAN-Zugriff“ eingeschaltet, nimmt der Agent auf [`LAN_PORT`]
//! WebSocket-Verbindungen an und spricht dort dasselbe Protokoll wie der
//! Server auf `/ws/viewer` – nur für dieses eine Gerät. Viewer nutzen also
//! denselben Code für Server- und Direktverbindungen; Bild und Eingaben
//! laufen danach per WebRTC (DTLS) bzw. Relay-Verschlüsselung.
//!
//! Das Signaling selbst ist unverschlüsselt. Die Anmeldung ist trotzdem
//! sicher: Kennwort-HMAC und Sicherheitscode sind an die Fingerabdrücke
//! beider Seiten gebunden, ein Angreifer im LAN fällt dadurch auf.
//!
//! Gerätesuche: UDP-Broadcast [`DISCOVERY_REQUEST`] auf [`DISCOVERY_PORT`],
//! Antwort [`DiscoveryReply`] als JSON.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use remvia_proto::{
    AgentToServer, DeviceInfo, DiscoveryReply, ServerToViewer, ViewerToServer, DISCOVERY_PORT, DISCOVERY_REQUEST,
    LAN_PORT, RELAY_SESSION_ID_LEN,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{mpsc, watch},
};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::{
    access::Access,
    config::AgentConfig,
    session::{Params, Session},
    video::VideoSettings,
};

/// Startet/stoppt den LAN-Dienst je nach Einstellung.
pub fn spawn(access: Arc<Access>, device: DeviceInfo, video: VideoSettings) {
    tokio::spawn(async move {
        let mut cfg = access.subscribe_config();
        loop {
            let enabled = cfg.borrow_and_update().lan_enabled;
            if enabled {
                info!("LAN-Zugriff aktiv (TCP {LAN_PORT}, Suche UDP {DISCOVERY_PORT})");
                tokio::select! {
                    res = serve(access.clone(), device.clone(), video) => {
                        if let Err(e) = res {
                            warn!("LAN-Dienst: {e:#}");
                        }
                        // Nicht in einer Schleife neu starten (z. B. Port belegt).
                        wait_for_change(&mut cfg, true).await;
                    }
                    _ = wait_for_change(&mut cfg, true) => info!("LAN-Zugriff beendet"),
                }
            } else {
                wait_for_change(&mut cfg, false).await;
            }
        }
    });
}

async fn wait_for_change(cfg: &mut watch::Receiver<AgentConfig>, current: bool) {
    loop {
        if cfg.changed().await.is_err() {
            return std::future::pending().await;
        }
        if cfg.borrow().lan_enabled != current {
            return;
        }
    }
}

async fn serve(access: Arc<Access>, device: DeviceInfo, video: VideoSettings) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", LAN_PORT)).await.with_context(|| format!("TCP {LAN_PORT} belegt"))?;
    let udp = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).await.with_context(|| format!("UDP {DISCOVERY_PORT} belegt"))?;
    let reply = serde_json::to_vec(&DiscoveryReply {
        device_id: device.device_id.clone(),
        hostname: device.hostname.clone(),
        port: LAN_PORT,
    })?;
    let mut buf = [0u8; 64];
    loop {
        tokio::select! {
            conn = listener.accept() => {
                let (stream, peer) = conn?;
                let (a, d) = (access.clone(), device.clone());
                tokio::spawn(async move {
                    if let Err(e) = handle(stream, peer, a, d, video).await {
                        debug!("LAN-Verbindung {peer}: {e:#}");
                    }
                });
            }
            r = udp.recv_from(&mut buf) => {
                let (n, from) = r?;
                if &buf[..n] == DISCOVERY_REQUEST {
                    let _ = udp.send_to(&reply, from).await;
                }
            }
        }
    }
}

/// Eine Direktverbindung: Mini-Server für genau dieses Gerät.
async fn handle(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    access: Arc<Access>,
    device: DeviceInfo,
    video: VideoSettings,
) -> Result<()> {
    let ws = tokio_tungstenite::accept_async(stream).await?;
    let (mut tx, mut rx) = ws.split();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<AgentToServer>();
    let (relay_tx, mut relay_rx) = mpsc::channel::<Bytes>(64);
    let mut sessions: HashMap<String, Session> = HashMap::new();
    let json = |m: &ServerToViewer| Message::text(serde_json::to_string(m).expect("JSON"));
    info!("Direktverbindung von {peer}");

    loop {
        tokio::select! {
            msg = rx.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    _ => break,
                };
                match msg {
                    Message::Text(t) => {
                        let Ok(m) = serde_json::from_str::<ViewerToServer>(t.as_str()) else { continue };
                        match m {
                            ViewerToServer::ListDevices => tx.send(json(&ServerToViewer::Devices { devices: vec![device.clone()] })).await?,
                            ViewerToServer::Connect { device_id, relay_key } => {
                                if device_id != device.device_id {
                                    tx.send(json(&ServerToViewer::Error { message: "Falsche Geräte-ID".into() })).await?;
                                    continue;
                                }
                                if !sessions.is_empty() {
                                    tx.send(json(&ServerToViewer::Error { message: "Es läuft bereits eine Sitzung".into() })).await?;
                                    continue;
                                }
                                let session_id = uuid::Uuid::new_v4().to_string();
                                tx.send(json(&ServerToViewer::SessionStarted {
                                    session_id: session_id.clone(),
                                    device: device.clone(),
                                    ice_servers: vec![],
                                })).await?;
                                let params = Params {
                                    session_id: session_id.clone(),
                                    video,
                                    access: access.clone(),
                                    signal_tx: signal_tx.clone(),
                                };
                                let started = match relay_key {
                                    Some(key) => Session::start_relay(params, &key, relay_tx.clone()),
                                    None => Session::start_webrtc(params, vec![]).await,
                                };
                                match started {
                                    Ok(s) => {
                                        sessions.insert(session_id, s);
                                    }
                                    Err(e) => {
                                        tx.send(json(&ServerToViewer::SessionClosed { session_id, reason: format!("Agent-Fehler: {e}") })).await?;
                                    }
                                }
                            }
                            ViewerToServer::Answer { session_id, sdp } => {
                                if let Some(s) = sessions.get(&session_id) {
                                    s.set_answer(sdp).await?;
                                }
                            }
                            ViewerToServer::IceCandidate { session_id, candidate } => {
                                if let Some(s) = sessions.get(&session_id) {
                                    let _ = s.add_ice_candidate(candidate).await;
                                }
                            }
                            ViewerToServer::Disconnect { session_id } => {
                                if let Some(s) = sessions.remove(&session_id) {
                                    s.close().await;
                                }
                            }
                        }
                    }
                    Message::Binary(frame) => {
                        let sid = frame.get(..RELAY_SESSION_ID_LEN).and_then(|b| std::str::from_utf8(b).ok());
                        if let Some(s) = sid.and_then(|sid| sessions.get(sid)) {
                            s.relay_in(&frame[RELAY_SESSION_ID_LEN..]);
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Some(out) = signal_rx.recv() => {
                // Was sonst der Server weiterleitet, geht hier direkt zum Viewer.
                let msg = match out {
                    AgentToServer::Offer { session_id, sdp } => ServerToViewer::Offer { session_id, sdp },
                    AgentToServer::IceCandidate { session_id, candidate } => ServerToViewer::IceCandidate { session_id, candidate },
                    AgentToServer::RelayAccept { session_id, key } => ServerToViewer::RelayAccept { session_id, key },
                    AgentToServer::SessionClosed { session_id, reason } => {
                        if let Some(s) = sessions.remove(&session_id) {
                            s.close().await;
                        }
                        ServerToViewer::SessionClosed { session_id, reason }
                    }
                    _ => continue,
                };
                tx.send(json(&msg)).await?;
            }
            Some(frame) = relay_rx.recv() => tx.send(Message::Binary(frame)).await?,
        }
    }
    for (_, s) in sessions.drain() {
        s.close().await;
    }
    info!("Direktverbindung von {peer} beendet");
    Ok(())
}
