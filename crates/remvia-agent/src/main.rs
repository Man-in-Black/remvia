//! Remvia Agent.
//!
//! Verbindet sich mit dem Signaling-Server, wartet auf Sitzungsanfragen und
//! streamt den Bildschirm per WebRTC zum Viewer.

mod capture;
mod config;
mod convert;
mod encoder;
mod keymap;
mod session;
mod video;

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use remvia_proto::{AgentToServer, DeviceInfo, Os, ServerToAgent, PROTOCOL_VERSION};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::{
    session::Session,
    video::{SourceKind, VideoSettings},
};

#[derive(Parser, Debug)]
#[command(name = "remvia-agent", version, about = "Remvia Agent")]
struct Args {
    /// Adresse des Signaling-Servers (ws:// oder wss://).
    #[arg(long, default_value = "ws://127.0.0.1:8080")]
    server: String,

    /// Statt des Bildschirms ein bewegtes Testbild senden.
    #[arg(long)]
    test_pattern: bool,

    /// Bildrate.
    #[arg(long, default_value_t = 30)]
    fps: u32,

    /// Zielbitrate in kbit/s.
    #[arg(long, default_value_t = 4000)]
    bitrate: u32,

    /// Breitere Bildschirme ganzzahlig verkleinern (z. B. 4K → 1920×1080).
    /// 0 = immer Originalauflösung.
    #[arg(long, default_value_t = 1920)]
    max_width: u32,

    /// Nur Bildschirm übertragen, keine Fernsteuerung zulassen.
    #[arg(long)]
    view_only: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,webrtc=warn,rtc=warn,rtc_dtls=error,rtc_mdns=error")),
        )
        .init();
    let args = Args::parse();
    let cfg = config::load_or_create()?;

    let device = DeviceInfo {
        device_id: cfg.device_id.clone(),
        hostname: hostname::get()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unbekannt".into()),
        os: Os::current(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
    };
    let video = VideoSettings {
        source: if args.test_pattern {
            SourceKind::TestPattern
        } else {
            SourceKind::Screen
        },
        fps: args.fps,
        bitrate_kbps: args.bitrate,
        max_width: args.max_width,
        control: !args.view_only,
    };

    info!(
        "remvia-agent {} – Geräte-ID: {}",
        env!("CARGO_PKG_VERSION"),
        format_id(&cfg.device_id)
    );

    let url = format!("{}/ws/agent", args.server.trim_end_matches('/'));
    loop {
        match run(&url, &device, video).await {
            Ok(()) => info!("Verbindung zum Server beendet"),
            Err(e) => warn!("Verbindung zum Server: {e:#}"),
        }
        info!("Neuer Verbindungsversuch in 5 s …");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn format_id(id: &str) -> String {
    id.as_bytes()
        .chunks(3)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn run(url: &str, device: &DeviceInfo, video: VideoSettings) -> Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .with_context(|| format!("{url} nicht erreichbar"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<AgentToServer>();

    signal_tx.send(AgentToServer::Hello {
        protocol: PROTOCOL_VERSION,
        device: device.clone(),
    })?;

    let mut sessions: HashMap<String, Session> = HashMap::new();

    let result = loop {
        tokio::select! {
            out = signal_rx.recv() => {
                let Some(msg) = out else { break Ok(()) };
                if let AgentToServer::SessionClosed { session_id, .. } = &msg {
                    if let Some(s) = sessions.remove(session_id) {
                        s.close().await;
                    }
                }
                ws_tx.send(Message::text(serde_json::to_string(&msg)?)).await?;
            }
            incoming = ws_rx.next() => {
                let msg = match incoming {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break Err(e.into()),
                };
                let msg: ServerToAgent = match serde_json::from_str(msg.as_str()) {
                    Ok(m) => m,
                    Err(e) => { warn!("Unbekannte Nachricht vom Server: {e}"); continue; }
                };
                handle(msg, &mut sessions, &signal_tx, video).await;
            }
        }
    };

    for (_, s) in sessions.drain() {
        s.close().await;
    }
    result
}

async fn handle(
    msg: ServerToAgent,
    sessions: &mut HashMap<String, Session>,
    signal_tx: &mpsc::UnboundedSender<AgentToServer>,
    video: VideoSettings,
) {
    match msg {
        ServerToAgent::Welcome { device_id } => {
            info!("Beim Server angemeldet als {}", format_id(&device_id));
        }
        ServerToAgent::SessionRequest {
            session_id,
            ice_servers,
        } => {
            info!("Sitzungsanfrage {session_id}");
            match Session::start(session_id.clone(), ice_servers, video, signal_tx.clone()).await {
                Ok(s) => {
                    sessions.insert(session_id, s);
                }
                Err(e) => {
                    error!("Sitzung konnte nicht gestartet werden: {e:#}");
                    let _ = signal_tx.send(AgentToServer::SessionClosed {
                        session_id,
                        reason: format!("Agent-Fehler: {e}"),
                    });
                }
            }
        }
        ServerToAgent::Answer { session_id, sdp } => {
            if let Some(s) = sessions.get(&session_id) {
                if let Err(e) = s.set_answer(sdp).await {
                    error!("Answer ungültig: {e:#}");
                }
            }
        }
        ServerToAgent::IceCandidate {
            session_id,
            candidate,
        } => {
            if let Some(s) = sessions.get(&session_id) {
                if let Err(e) = s.add_ice_candidate(candidate).await {
                    warn!("ICE-Kandidat abgelehnt: {e:#}");
                }
            }
        }
        ServerToAgent::SessionClosed { session_id, reason } => {
            if let Some(s) = sessions.remove(&session_id) {
                info!("Sitzung vom Server beendet: {reason}");
                s.close().await;
            }
        }
        ServerToAgent::Error { message } => {
            error!("Server meldet: {message}");
        }
    }
}
