//! Remvia Signaling-Server.
//!
//! - `/ws/agent`  – WebSocket für Agents
//! - `/ws/viewer` – WebSocket für Browser-Viewer
//! - alles andere – statische Dateien aus `--web-dir`
//!
//! Der Server leitet nur Signaling-Nachrichten (SDP, ICE) innerhalb einer
//! Sitzung weiter. Bild- und Eingabedaten laufen per WebRTC direkt zwischen
//! Agent und Viewer.
//!
//! ACHTUNG (Etappe 1): noch keine Authentifizierung. Deshalb lauscht der
//! Server standardmäßig nur auf 127.0.0.1.

mod hub;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::IntoResponse,
    routing::get,
    Router,
};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use remvia_proto::{
    AgentToServer, IceServer, ServerToAgent, ServerToViewer, ViewerToServer, PROTOCOL_VERSION,
};
use serde::Serialize;
use tokio::sync::mpsc;
use tower_http::{services::ServeDir, trace::TraceLayer};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::hub::{ConnId, Hub};

#[derive(Parser, Debug)]
#[command(name = "remvia-server", version, about = "Remvia Signaling-Server")]
struct Args {
    /// Adresse, auf der der Server lauscht. Ohne Authentifizierung bitte nur lokal!
    #[arg(long, default_value = "127.0.0.1:8080")]
    listen: SocketAddr,

    /// Verzeichnis mit dem Web-Viewer.
    #[arg(long, default_value = "web")]
    web_dir: PathBuf,

    /// STUN/TURN-URLs, die an Agent und Viewer weitergegeben werden
    /// (mehrfach angebbar, z. B. `--ice stun:stun.example.org:3478`).
    #[arg(long = "ice")]
    ice: Vec<String>,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let ice_servers = args
        .ice
        .iter()
        .map(|url| IceServer {
            urls: vec![url.clone()],
            username: None,
            credential: None,
        })
        .collect();
    let hub = Arc::new(Hub::new(ice_servers));

    let app = Router::new()
        .route("/ws/agent", get(agent_ws))
        .route("/ws/viewer", get(viewer_ws))
        .fallback_service(ServeDir::new(&args.web_dir))
        .layer(TraceLayer::new_for_http())
        .with_state(hub);

    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    info!(
        "remvia-server {} lauscht auf http://{} (Web: {})",
        env!("CARGO_PKG_VERSION"),
        args.listen,
        args.web_dir.display()
    );
    axum::serve(listener, app).await
}

async fn agent_ws(ws: WebSocketUpgrade, State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_agent(socket, hub))
}

async fn viewer_ws(ws: WebSocketUpgrade, State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_viewer(socket, hub))
}

/// Teilt den Socket auf und startet einen Task, der Nachrichten aus dem
/// Kanal als JSON-Text an den Client schreibt.
fn spawn_writer<T: Serialize + Send + 'static>(
    sink: futures_util::stream::SplitSink<WebSocket, Message>,
) -> (mpsc::UnboundedSender<T>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<T>();
    let mut sink = sink;
    let handle = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let text = match serde_json::to_string(&msg) {
                Ok(t) => t,
                Err(e) => {
                    warn!("Serialisierung fehlgeschlagen: {e}");
                    continue;
                }
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });
    (tx, handle)
}

async fn handle_agent(socket: WebSocket, hub: Arc<Hub>) {
    let (sink, mut stream) = socket.split();
    let (tx, writer) = spawn_writer::<ServerToAgent>(sink);
    let conn = ConnId::new();
    let mut registered = false;

    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let msg: AgentToServer = match serde_json::from_str(text.as_str()) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(ServerToAgent::Error {
                    message: format!("Ungültige Nachricht: {e}"),
                });
                continue;
            }
        };

        match msg {
            AgentToServer::Hello { protocol, device } => {
                if protocol != PROTOCOL_VERSION {
                    let _ = tx.send(ServerToAgent::Error {
                        message: format!(
                            "Protokollversion {protocol} nicht unterstützt (Server: {PROTOCOL_VERSION})"
                        ),
                    });
                    break;
                }
                if !hub::is_valid_device_id(&device.device_id) {
                    let _ = tx.send(ServerToAgent::Error {
                        message: "Geräte-ID muss aus 9 Ziffern bestehen".into(),
                    });
                    break;
                }
                info!(
                    "Agent verbunden: {} ({}, {:?})",
                    device.device_id, device.hostname, device.os
                );
                let device_id = device.device_id.clone();
                hub.register_agent(conn, device, tx.clone());
                let _ = tx.send(ServerToAgent::Welcome { device_id });
                registered = true;
            }
            _ if !registered => {
                let _ = tx.send(ServerToAgent::Error {
                    message: "Erst `hello` senden".into(),
                });
            }
            AgentToServer::Offer { session_id, sdp } => {
                hub.agent_to_viewer(conn, &session_id, |sid| ServerToViewer::Offer {
                    session_id: sid,
                    sdp,
                });
            }
            AgentToServer::IceCandidate {
                session_id,
                candidate,
            } => {
                hub.agent_to_viewer(conn, &session_id, |sid| ServerToViewer::IceCandidate {
                    session_id: sid,
                    candidate,
                });
            }
            AgentToServer::SessionClosed { session_id, reason } => {
                hub.close_session_by_agent(conn, &session_id, &reason);
            }
        }
    }

    hub.remove_agent(conn);
    writer.abort();
}

async fn handle_viewer(socket: WebSocket, hub: Arc<Hub>) {
    let (sink, mut stream) = socket.split();
    let (tx, writer) = spawn_writer::<ServerToViewer>(sink);
    let conn = ConnId::new();

    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let msg: ViewerToServer = match serde_json::from_str(text.as_str()) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(ServerToViewer::Error {
                    message: format!("Ungültige Nachricht: {e}"),
                });
                continue;
            }
        };

        match msg {
            ViewerToServer::ListDevices => {
                let _ = tx.send(ServerToViewer::Devices {
                    devices: hub.list_devices(),
                });
            }
            ViewerToServer::Connect { device_id } => {
                if let Err(message) = hub.start_session(conn, &device_id, tx.clone()) {
                    let _ = tx.send(ServerToViewer::Error { message });
                }
            }
            ViewerToServer::Answer { session_id, sdp } => {
                hub.viewer_to_agent(conn, &session_id, |sid| ServerToAgent::Answer {
                    session_id: sid,
                    sdp,
                });
            }
            ViewerToServer::IceCandidate {
                session_id,
                candidate,
            } => {
                hub.viewer_to_agent(conn, &session_id, |sid| ServerToAgent::IceCandidate {
                    session_id: sid,
                    candidate,
                });
            }
            ViewerToServer::Disconnect { session_id } => {
                hub.close_session_by_viewer(conn, &session_id, "Viewer hat getrennt");
            }
        }
    }

    hub.remove_viewer(conn);
    writer.abort();
}
