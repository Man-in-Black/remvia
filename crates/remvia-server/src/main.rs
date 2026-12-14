//! Remvia-Server: Signaling, Relay, Web-Oberfläche, Konten und Adressbuch.
//!
//! - `/ws/agent`  – WebSocket für Agents (Ed25519-Identität, TOFU)
//! - `/ws/viewer` – WebSocket für Viewer (Browser und Client)
//! - `/api/…`, `/auth/oidc/…` – REST-API, siehe [`api`]
//! - alles andere – statische Dateien aus dem Web-Verzeichnis
//!
//! Der Server sieht weder Bild noch Eingaben noch Kennwörter der Geräte:
//! Sitzungen laufen per WebRTC oder als Ende-zu-Ende-verschlüsseltes Relay.
//!
//! Konfiguration: Kommandozeile > Umgebung/`.env` > Standard. Alles, was zur
//! Laufzeit änderbar ist, lässt sich zusätzlich in der Web-Oberfläche setzen
//! (siehe [`settings`]).

mod accounts;
mod api;
mod db;
mod hub;
mod oidc;
mod settings;

use std::{
    collections::HashMap,
    io::BufRead,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    http::HeaderMap,
    middleware,
    response::IntoResponse,
    routing::get,
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use remvia_proto::{
    agent_proof_message, AgentToServer, ServerToAgent, ServerToViewer, ViewerToServer, PROTOCOL_VERSION,
    RELAY_SESSION_ID_LEN as SESSION_ID_LEN,
};
use serde::Serialize;
use tokio::sync::mpsc;
use tower_http::{services::ServeDir, trace::TraceLayer};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::{
    api::{App, AppState, Startup},
    db::{Db, KeyCheck, User},
    hub::{ConnId, Hub, Peer},
};

#[derive(Parser, Debug)]
#[command(name = "remvia-server", version, about = "Remvia-Server: Signaling, Relay, Web-Oberfläche")]
struct Args {
    /// Adresse, auf der der Server lauscht. Hinter einem Cloudflare-Tunnel
    /// oder Reverse-Proxy: 127.0.0.1:PORT.
    #[arg(long, env = "REMVIA_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,

    /// Verzeichnis mit der Web-Oberfläche.
    #[arg(long, env = "REMVIA_WEB_DIR", default_value = "web")]
    web_dir: PathBuf,

    /// Verzeichnis für die Datenbank.
    #[arg(long, env = "REMVIA_DATA_DIR", default_value = "data")]
    data_dir: PathBuf,

    /// TLS-Zertifikat (PEM, inkl. Zwischenzertifikate) für HTTPS/WSS.
    #[arg(long, env = "REMVIA_TLS_CERT", requires = "tls_key")]
    tls_cert: Option<PathBuf>,

    /// Privater Schlüssel (PEM) zum TLS-Zertifikat.
    #[arg(long, env = "REMVIA_TLS_KEY", requires = "tls_cert")]
    tls_key: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Benutzer verwalten (z. B. wenn niemand mehr Zugang hat).
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
}

#[derive(Subcommand, Debug)]
enum UserCmd {
    /// Benutzer anlegen; Kennwort wird von der Standardeingabe gelesen.
    Add {
        name: String,
        #[arg(long)]
        admin: bool,
    },
    /// Neues Kennwort setzen (von der Standardeingabe).
    Passwd { name: String },
    /// 2FA zurücksetzen; beim nächsten Login wird sie neu eingerichtet.
    Reset2fa { name: String },
    /// Alle Benutzer auflisten.
    List,
}

/// `.env` laden: Pfad aus `REMVIA_ENV_FILE`, sonst `./.env`.
fn load_env_file() -> Option<String> {
    let path = std::env::var("REMVIA_ENV_FILE").unwrap_or_else(|_| ".env".into());
    match dotenvy::from_path(&path) {
        Ok(()) => Some(path),
        Err(e) if e.not_found() => None,
        Err(e) => {
            eprintln!("{path}: {e}");
            None
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let env_file = load_env_file();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let args = Args::parse();
    let db = Db::open(&args.data_dir.join("remvia.db"))?;

    if let Some(Cmd::User { cmd }) = args.cmd {
        return manage_users(&db, cmd).await;
    }

    let overrides = db.run(db::settings).await?;
    let store = settings::Store::new(|k| std::env::var(k).ok(), overrides);

    let setup_token = if db.run(db::user_count).await? == 0 {
        let token = std::env::var("REMVIA_SETUP_TOKEN")
            .ok()
            .filter(|t| t.len() >= 12)
            .unwrap_or_else(|| accounts::new_token().0);
        let base = match store.get().public_url.as_str() {
            "" => {
                // 0.0.0.0 (z. B. im Container) ist im Browser nicht aufrufbar.
                let host = args.listen.to_string().replace("0.0.0.0", "localhost").replace("[::]", "localhost");
                format!("{}://{host}", if args.tls_cert.is_some() { "https" } else { "http" })
            }
            url => url.to_string(),
        };
        warn!("Noch kein Benutzer angelegt. Einrichtung: {base}/login.html?token={token}");
        Some(token)
    } else {
        None
    };

    let app: AppState = Arc::new(App {
        hub: Hub::new(),
        db,
        settings: store,
        oidc: oidc::Oidc::new()?,
        limiter: Default::default(),
        tickets: Default::default(),
        codes: Mutex::new(HashMap::new()),
        setup_token: Mutex::new(setup_token),
        startup: Startup {
            listen: args.listen.to_string(),
            tls: args.tls_cert.is_some(),
            data_dir: args.data_dir.display().to_string(),
            web_dir: args.web_dir.display().to_string(),
            env_file,
        },
    });

    let router = Router::new()
        .route("/ws/agent", get(agent_ws))
        .route("/ws/viewer", get(viewer_ws))
        .merge(api::router())
        .fallback_service(ServeDir::new(&args.web_dir))
        .layer(middleware::from_fn(api::same_origin))
        .layer(middleware::from_fn(api::security_headers))
        .layer(TraceLayer::new_for_http())
        .with_state(app);
    let service = router.into_make_service_with_connect_info::<SocketAddr>();

    if let (Some(cert), Some(key)) = (&args.tls_cert, &args.tls_key) {
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
        info!("remvia-server {} lauscht auf https://{}", env!("CARGO_PKG_VERSION"), args.listen);
        axum_server::bind_rustls(args.listen, tls).serve(service).await?;
        return Ok(());
    }
    if !args.listen.ip().is_loopback() {
        warn!("Server läuft ohne TLS im Netzwerk. Für den Betrieb TLS verwenden oder hinter einen Cloudflare-Tunnel/Reverse-Proxy auf 127.0.0.1 legen.");
    }
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    info!("remvia-server {} lauscht auf http://{}", env!("CARGO_PKG_VERSION"), args.listen);
    axum::serve(listener, service).await?;
    Ok(())
}

fn read_password() -> Result<String> {
    eprintln!("Kennwort (Eingabe wird angezeigt, mindestens 10 Zeichen):");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    accounts::check_password_policy(&pw)?;
    Ok(pw)
}

async fn manage_users(db: &Db, cmd: UserCmd) -> Result<()> {
    match cmd {
        UserCmd::Add { name, admin } => {
            let hash = accounts::hash_password(read_password()?).await?;
            let n = name.clone();
            db.run(move |c| db::create_user(c, &n, "", "", Some(&hash), admin, None))
                .await
                .context("Benutzer anlegen (Name vergeben?)")?;
            println!("Benutzer {name} angelegt{}. 2FA wird beim ersten Login eingerichtet.", if admin { " (Admin)" } else { "" });
        }
        UserCmd::Passwd { name } => {
            let hash = accounts::hash_password(read_password()?).await?;
            let n = name.clone();
            let changed = db
                .run(move |c| c.execute("UPDATE users SET password_hash = ?2 WHERE username = ?1", rusqlite::params![n, hash]))
                .await?;
            if changed == 0 {
                bail!("Benutzer {name} nicht gefunden");
            }
            println!("Kennwort für {name} gesetzt.");
        }
        UserCmd::Reset2fa { name } => {
            let n = name.clone();
            let changed = db
                .run(move |c| {
                    c.execute(
                        "UPDATE users SET totp_secret = NULL, totp_enabled = 0, totp_last_step = 0 WHERE username = ?1",
                        [&n],
                    )
                })
                .await?;
            if changed == 0 {
                bail!("Benutzer {name} nicht gefunden");
            }
            println!("2FA für {name} zurückgesetzt.");
        }
        UserCmd::List => {
            for u in db.run(db::list_users).await? {
                println!(
                    "{:<24} {}{}{}{}",
                    u.username,
                    if u.is_admin { "Admin " } else { "" },
                    if u.totp_enabled { "2FA " } else { "" },
                    if u.oidc { "OIDC " } else { "" },
                    if u.disabled { "gesperrt" } else { "" }
                );
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ WebSockets

/// Höchstgröße einzelner WebSocket-Nachrichten und -Rahmen (Relay-Teile sind ≤ 60 KiB).
const MAX_WS_MESSAGE: usize = 512 * 1024;

/// Zeitlimit beim Weiterleiten eines Relay-Rahmens an einen vollen Empfänger.
const RELAY_SEND_TIMEOUT: Duration = Duration::from_secs(10);

async fn agent_ws(
    ws: WebSocketUpgrade,
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let ip = api::client_ip(&app, &headers, peer).to_string();
    ws.max_message_size(MAX_WS_MESSAGE)
        .max_frame_size(MAX_WS_MESSAGE)
        .on_upgrade(move |socket| handle_agent(socket, app, ip))
}

async fn viewer_ws(
    ws: WebSocketUpgrade,
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // CSWSH-Schutz: Browser senden Origin (und bei Web-Login das Sitzungs-Cookie).
    let has_origin = headers.contains_key(axum::http::header::ORIGIN);
    if (api::has_cookie_auth(&headers) || has_origin) && !api::origin_matches_host(&headers) {
        warn!("WebSocket /ws/viewer mit fremdem Ursprung abgelehnt");
        return (axum::http::StatusCode::FORBIDDEN, "Ungültiger Ursprung").into_response();
    }
    let ip = api::client_ip(&app, &headers, peer).to_string();
    let user = api::current_user(&app, &headers).await;
    ws.max_message_size(MAX_WS_MESSAGE)
        .max_frame_size(MAX_WS_MESSAGE)
        .on_upgrade(move |socket| handle_viewer(socket, app, user, ip))
        .into_response()
}

/// Abstand der WebSocket-Pings. Hält Verbindungen durch Proxys und
/// Cloudflare-Tunnel offen (Cloudflare trennt nach 100 s Leerlauf).
const PING_INTERVAL: Duration = Duration::from_secs(30);

/// Startet den Schreib-Task einer Verbindung: JSON-Nachrichten,
/// Relay-Binärrahmen und regelmäßige Pings.
fn spawn_writer<T: Serialize + Send + 'static>(
    mut sink: futures_util::stream::SplitSink<WebSocket, Message>,
) -> (Peer<T>, tokio::task::JoinHandle<()>) {
    let (json, mut json_rx) = mpsc::unbounded_channel::<T>();
    let (bin, mut bin_rx) = mpsc::channel::<Bytes>(64);
    let handle = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        loop {
            let msg = tokio::select! {
                m = json_rx.recv() => match m {
                    Some(m) => match serde_json::to_string(&m) {
                        Ok(t) => Message::Text(t.into()),
                        Err(e) => {
                            warn!("Serialisierung fehlgeschlagen: {e}");
                            continue;
                        }
                    },
                    None => break,
                },
                Some(b) = bin_rx.recv() => Message::Binary(b),
                _ = ping.tick() => Message::Ping(Bytes::new()),
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });
    (Peer { json, bin }, handle)
}

/// Sitzungs-ID am Anfang eines Relay-Rahmens.
fn relay_session(frame: &[u8]) -> Option<&str> {
    frame.get(..SESSION_ID_LEN).and_then(|id| std::str::from_utf8(id).ok())
}

/// Prüft die Ed25519-Signatur eines Agents.
fn verify_proof(public_key_b64: &str, nonce: &str, device_id: &str, signature_b64: &str) -> bool {
    let (Ok(pk), Ok(sig)) = (B64.decode(public_key_b64), B64.decode(signature_b64)) else { return false };
    let (Ok(pk), Ok(sig)) = (<[u8; 32]>::try_from(pk.as_slice()), <[u8; 64]>::try_from(sig.as_slice())) else {
        return false;
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&pk) else { return false };
    let sig = ed25519_dalek::Signature::from_bytes(&sig);
    key.verify_strict(agent_proof_message(nonce, device_id).as_bytes(), &sig).is_ok()
}

async fn handle_agent(socket: WebSocket, app: AppState, ip: String) {
    let (sink, mut stream) = socket.split();
    let (tx, writer) = spawn_writer::<ServerToAgent>(sink);
    let conn = ConnId::new();
    let kick = Arc::new(tokio::sync::Notify::new());
    // Nach `hello`: (Gerät, Schlüssel, Challenge) bis zum Beweis.
    let mut pending: Option<(remvia_proto::DeviceInfo, String, String)> = None;
    let mut device_id: Option<String> = None;

    loop {
        let msg = tokio::select! {
            m = stream.next() => match m {
                Some(Ok(m)) => m,
                _ => break,
            },
            _ = kick.notified() => {
                tx.send(ServerToAgent::Error { message: "Verbindung vom Server getrennt".into() });
                tokio::time::sleep(Duration::from_millis(100)).await;
                break;
            }
        };
        let text = match msg {
            Message::Text(t) => t,
            Message::Binary(frame) => {
                // Relay-Rahmen: unverändert an den Viewer der Sitzung.
                // Bei vollem Empfänger mit Zeitlimit warten, statt den Agent
                // (und andere Sitzungen) dauerhaft zu blockieren.
                if let Some(sid) = relay_session(&frame).map(str::to_string) {
                    if let Some(target) = app.hub.relay_target_for_agent(conn, &sid) {
                        match target.try_send(frame) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(frame)) => {
                                if tokio::time::timeout(RELAY_SEND_TIMEOUT, target.send(frame)).await.is_err() {
                                    warn!("Sitzung {sid}: Viewer nimmt keine Relay-Daten mehr ab – Sitzung wird beendet");
                                    app.hub.close_session_by_agent(conn, &sid, "Verbindung zu langsam");
                                }
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {}
                        }
                    }
                }
                continue;
            }
            Message::Close(_) => break,
            _ => continue,
        };
        let msg: AgentToServer = match serde_json::from_str(text.as_str()) {
            Ok(m) => m,
            Err(e) => {
                tx.send(ServerToAgent::Error { message: format!("Ungültige Nachricht: {e}") });
                continue;
            }
        };

        match msg {
            AgentToServer::Hello { protocol, device, public_key } => {
                if protocol != PROTOCOL_VERSION {
                    tx.send(ServerToAgent::Error {
                        message: format!("Protokollversion {protocol} nicht unterstützt (Server: {PROTOCOL_VERSION}) – bitte Agent aktualisieren"),
                    });
                    break;
                }
                if !hub::is_valid_device_id(&device.device_id) {
                    tx.send(ServerToAgent::Error { message: "Geräte-ID muss aus 9 Ziffern bestehen".into() });
                    break;
                }
                let nonce = hex::encode(accounts::random_bytes::<16>());
                tx.send(ServerToAgent::Challenge { nonce: nonce.clone() });
                pending = Some((device, public_key, nonce));
            }
            AgentToServer::Proof { signature } => {
                let Some((device, key, nonce)) = pending.take() else { continue };
                if !verify_proof(&key, &nonce, &device.device_id, &signature) {
                    warn!("Agent {} ({ip}): Signatur ungültig", device.device_id);
                    tx.send(ServerToAgent::Error { message: "Signatur ungültig".into() });
                    break;
                }
                let (d2, k2) = (device.clone(), key.clone());
                let check = app
                    .db
                    .run(move |c| {
                        let r = db::check_device_key(c, &d2, &k2)?;
                        let owner = db::device(c, &d2.device_id)?.and_then(|d| d.owner);
                        Ok((r, owner))
                    })
                    .await;
                let (check, owner) = match check {
                    Ok(x) => x,
                    Err(e) => {
                        warn!("Geräteprüfung: {e:#}");
                        break;
                    }
                };
                if check == KeyCheck::Mismatch {
                    warn!("Agent {} ({ip}): anderer Geräteschlüssel als bekannt – abgelehnt", device.device_id);
                    let (id, ip2) = (device.device_id.clone(), ip.clone());
                    let _ = app
                        .db
                        .run(move |c| db::audit(c, None, "device_key_mismatch", Some(&id), &ip2, "Anmeldung mit fremdem Schlüssel abgelehnt"))
                        .await;
                    tx.send(ServerToAgent::Error {
                        message: "Diese Geräte-ID ist mit einem anderen Schlüssel registriert. Ein Admin muss das Gerät in der Verwaltung zurücksetzen.".into(),
                    });
                    break;
                }
                info!(
                    "Agent verbunden: {} ({}, {:?}){}",
                    device.device_id,
                    device.hostname,
                    device.os,
                    if check == KeyCheck::New { " – neu angelernt" } else { "" }
                );
                let id = device.device_id.clone();
                app.hub.register_agent(conn, device, tx.clone(), kick.clone());
                tx.send(ServerToAgent::Welcome { device_id: id.clone(), owner });
                device_id = Some(id);
            }
            _ if device_id.is_none() => {
                tx.send(ServerToAgent::Error { message: "Erst anmelden (hello)".into() });
            }
            AgentToServer::Claim { token } => {
                let id = device_id.clone().unwrap_or_default();
                let user = api::user_for_token(&app, &token).await;
                let reply = match user {
                    Some(u) => {
                        let (uid, id2, u2, ip2) = (u.id, id.clone(), u.clone(), ip.clone());
                        let _ = app
                            .db
                            .run(move |c| {
                                c.execute("UPDATE devices SET owner_id = ?2 WHERE device_id = ?1", rusqlite::params![id2, uid])?;
                                db::audit(c, Some(&u2), "device_claimed", Some(&id2), &ip2, "")
                            })
                            .await;
                        ServerToAgent::Claimed { owner: Some(u.username), message: None }
                    }
                    None => ServerToAgent::Claimed { owner: None, message: Some("Anmeldung ungültig oder abgelaufen".into()) },
                };
                tx.send(reply);
            }
            AgentToServer::RelayAccept { session_id, key } => {
                app.hub.agent_to_viewer(conn, &session_id, |sid| ServerToViewer::RelayAccept { session_id: sid, key });
            }
            AgentToServer::Offer { session_id, sdp } => {
                app.hub.agent_to_viewer(conn, &session_id, |sid| ServerToViewer::Offer { session_id: sid, sdp });
            }
            AgentToServer::IceCandidate { session_id, candidate } => {
                app.hub
                    .agent_to_viewer(conn, &session_id, |sid| ServerToViewer::IceCandidate { session_id: sid, candidate });
            }
            AgentToServer::SessionClosed { session_id, reason } => {
                app.hub.close_session_by_agent(conn, &session_id, &reason);
            }
        }
    }

    app.hub.remove_agent(conn);
    writer.abort();
}

async fn handle_viewer(socket: WebSocket, app: AppState, user: Option<User>, ip: String) {
    let (sink, mut stream) = socket.split();
    let (tx, writer) = spawn_writer::<ServerToViewer>(sink);
    let conn = ConnId::new();

    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Binary(frame) => {
                if let Some(sid) = relay_session(&frame).map(str::to_string) {
                    if let Some(target) = app.hub.relay_target_for_viewer(conn, &sid) {
                        match target.try_send(frame) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(frame)) => {
                                if tokio::time::timeout(RELAY_SEND_TIMEOUT, target.send(frame)).await.is_err() {
                                    warn!("Sitzung {sid}: Agent nimmt keine Relay-Daten mehr ab – Sitzung wird beendet");
                                    app.hub.close_session_by_viewer(conn, &sid, "Verbindung zu langsam");
                                }
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {}
                        }
                    }
                }
                continue;
            }
            Message::Close(_) => break,
            _ => continue,
        };
        let msg: ViewerToServer = match serde_json::from_str(text.as_str()) {
            Ok(m) => m,
            Err(e) => {
                tx.send(ServerToViewer::Error { message: format!("Ungültige Nachricht: {e}") });
                continue;
            }
        };

        match msg {
            ViewerToServer::ListDevices => {
                // Ohne Konto keine Geräteliste (nur Verbinden per ID).
                let devices = match &user {
                    Some(u) => {
                        let u = u.clone();
                        let visible = app.db.run(move |c| db::visible_device_ids(c, &u)).await.unwrap_or_default();
                        let mut list: Vec<_> = visible.iter().filter_map(|id| app.hub.device_info(id)).collect();
                        list.sort_by(|a, b| a.hostname.cmp(&b.hostname));
                        list
                    }
                    None => vec![],
                };
                tx.send(ServerToViewer::Devices { devices });
            }
            ViewerToServer::Connect { device_id, relay_key } => {
                let s = app.settings.get();
                if s.require_login && user.is_none() {
                    tx.send(ServerToViewer::Error { message: "Bitte zuerst am Server anmelden".into() });
                    continue;
                }
                if relay_key.is_some() && !s.relay_enabled {
                    tx.send(ServerToViewer::Error { message: "Relay ist auf diesem Server deaktiviert".into() });
                    continue;
                }
                let relay = relay_key.is_some();
                match app.hub.start_session(conn, &device_id, tx.clone(), relay_key, s.ice_servers.clone()) {
                    Ok(_) => {
                        let (u, id, ip2) = (user.clone(), device_id.clone(), ip.clone());
                        let detail = if relay { "Relay" } else { "WebRTC" };
                        let _ = app.db.run(move |c| db::audit(c, u.as_ref(), "session_start", Some(&id), &ip2, detail)).await;
                    }
                    Err(message) => tx.send(ServerToViewer::Error { message }),
                }
            }
            ViewerToServer::Answer { session_id, sdp } => {
                app.hub.viewer_to_agent(conn, &session_id, |sid| ServerToAgent::Answer { session_id: sid, sdp });
            }
            ViewerToServer::IceCandidate { session_id, candidate } => {
                app.hub
                    .viewer_to_agent(conn, &session_id, |sid| ServerToAgent::IceCandidate { session_id: sid, candidate });
            }
            ViewerToServer::Disconnect { session_id } => {
                app.hub.close_session_by_viewer(conn, &session_id, "Viewer hat getrennt");
            }
        }
    }

    app.hub.remove_viewer(conn);
    writer.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;

    #[test]
    fn agent_proof() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let pk = B64.encode(key.verifying_key().to_bytes());
        let sig = B64.encode(key.sign(agent_proof_message("abc", "123456789").as_bytes()).to_bytes());
        assert!(verify_proof(&pk, "abc", "123456789", &sig));
        assert!(!verify_proof(&pk, "abd", "123456789", &sig));
        assert!(!verify_proof(&pk, "abc", "987654321", &sig));
        assert!(!verify_proof("kaputt", "abc", "123456789", &sig));
    }
}
