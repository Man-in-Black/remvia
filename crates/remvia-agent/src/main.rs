//! Remvia Agent.
//!
//! Verbindet sich mit dem Signaling-Server, wartet auf Sitzungsanfragen und
//! streamt den Bildschirm per WebRTC zum Viewer.
//!
//! Unterbefehle verwalten Kennwort und Einstellungen, siehe `--help`.

mod access;
mod auth;
mod capture;
mod clipboard;
mod config;
mod convert;
mod encoder;
mod files;
mod keymap;
mod lan;
mod link;
mod session;
mod ui;
mod video;

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use bytes::Bytes;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use ed25519_dalek::Signer;
use remvia_proto::{
    agent_proof_message, AgentToServer, DeviceInfo, Os, ServerToAgent, PROTOCOL_VERSION, RELAY_SESSION_ID_LEN,
};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::{
    access::Access,
    auth::PasswordVerifier,
    session::Session,
    video::{SourceKind, VideoSettings},
};

#[derive(Parser, Debug)]
#[command(name = "remvia-agent", version, about = "Remvia Agent")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    run: Args,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Dauerhaftes Kennwort für unbeaufsichtigten Zugriff setzen.
    SetPassword {
        /// Kennwort von stdin lesen statt interaktiv abfragen.
        #[arg(long)]
        stdin: bool,
    },
    /// Dauerhaftes Kennwort entfernen.
    ClearPassword,
    /// Einstellungen ändern.
    Configure {
        /// Zugriff nach Bestätigung am Gerät erlauben.
        #[arg(long)]
        confirm: Option<bool>,
        /// Zwischenablage-Synchronisation erlauben.
        #[arg(long)]
        clipboard: Option<bool>,
        /// Dateiübertragung erlauben.
        #[arg(long)]
        files: Option<bool>,
        /// Zielordner für hochgeladene Dateien.
        #[arg(long)]
        upload_dir: Option<PathBuf>,
        /// Direktverbindungen im LAN annehmen (ohne Server).
        #[arg(long)]
        lan: Option<bool>,
    },
    /// Aktuelle Einstellungen anzeigen.
    Status,
}

#[derive(clap::Args, Debug)]
struct Args {
    /// Adresse des Signaling-Servers (ws:// oder wss://). Wird gespeichert
    /// und lässt sich danach im Hauptfenster ändern.
    #[arg(long)]
    server: Option<String>,

    /// Zusätzliches CA-Zertifikat (PEM), z. B. für ein selbst signiertes
    /// Server-Zertifikat. Die System-Zertifikate gelten weiterhin.
    #[arg(long)]
    ca_cert: Option<PathBuf>,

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

    /// Kein ID-Fenster anzeigen (z. B. als Dienst). Ohne Fenster gibt es
    /// kein Einmal-Kennwort.
    #[arg(long)]
    no_window: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,webrtc=warn,rtc=warn,rtc_dtls=error,rtc_mdns=error")),
        )
        .init();
    let cli = Cli::parse();
    let mut cfg = config::load_or_create()?;
    if let Some(cmd) = cli.cmd {
        return manage(cmd, &mut cfg);
    }
    let args = cli.run;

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
    info!(
        "Zugang: Kennwort {}, Bestätigung am Gerät {}",
        if cfg.password.is_some() { "gesetzt" } else { "nicht gesetzt" },
        if cfg.allow_confirm { "erlaubt" } else { "aus" }
    );

    let show_window = !args.no_window && has_display();
    let access = Arc::new(Access::new(cfg.clone(), show_window));
    if let Some(server) = args.server.clone().map(|s| normalize_server(&s)).transpose()? {
        if access.config().server.as_deref() != Some(server.as_str()) {
            access.update(|c| c.server = Some(server))?;
        }
    }
    let (online_tx, online_rx) = watch::channel(false);
    let (owner_tx, owner_rx) = watch::channel::<Option<String>>(None);
    // Nachrichten an den Server, die nicht zu einer Sitzung gehören (z. B. Zuordnung zum Konto).
    let (outbox_tx, mut outbox_rx) = mpsc::unbounded_channel::<AgentToServer>();
    if show_window {
        spawn_home_window(access.clone(), online_rx, owner_rx, outbox_tx);
    }
    lan::spawn(access.clone(), device.clone(), video);

    let mut cfg_rx = access.subscribe_config();
    loop {
        let server = access.config().server.unwrap_or_else(|| DEFAULT_SERVER.to_string());
        let url = format!("{}/ws/agent", server.trim_end_matches('/'));
        let connector = if url.starts_with("wss://") {
            Some(tls_connector(args.ca_cert.as_deref())?)
        } else {
            warn!("Verbindung zum Server ohne TLS (ws://) – nur für Tests im lokalen Netz geeignet");
            None
        };
        let changed = tokio::select! {
            res = run(&url, connector, &device, video, &access, &online_tx, &owner_tx, &mut outbox_rx) => {
                match res {
                    Ok(()) => info!("Verbindung zum Server beendet"),
                    Err(e) => warn!("Verbindung zum Server: {e:#}"),
                }
                false
            }
            _ = server_changed(&mut cfg_rx, &server) => true,
        };
        online_tx.send_replace(false);
        if changed {
            info!("Server-Adresse geändert – verbinde neu");
            continue;
        }
        info!("Neuer Verbindungsversuch in 5 s …");
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            _ = server_changed(&mut cfg_rx, &server) => {}
        }
    }
}

const DEFAULT_SERVER: &str = "ws://127.0.0.1:8080";

/// Wartet, bis sich die Server-Adresse in der Konfiguration ändert.
async fn server_changed(rx: &mut watch::Receiver<config::AgentConfig>, current: &str) {
    loop {
        if rx.changed().await.is_err() {
            return std::future::pending().await;
        }
        let now = rx.borrow_and_update().server.clone().unwrap_or_else(|| DEFAULT_SERVER.to_string());
        if now != current {
            return;
        }
    }
}

/// Akzeptiert auch https://… bzw. http://… und wandelt in wss:// bzw. ws:// um.
fn normalize_server(input: &str) -> Result<String> {
    let s = input.trim().trim_end_matches('/');
    let s = if let Some(rest) = s.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = s.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        s.to_string()
    };
    if !(s.starts_with("wss://") || s.starts_with("ws://")) || s.len() < 8 {
        bail!("Server-Adresse muss mit https://, wss://, http:// oder ws:// beginnen");
    }
    Ok(s)
}

/// TLS-Konfiguration: System-Zertifikate plus optional eigene CA.
fn tls_connector(ca: Option<&std::path::Path>) -> Result<tokio_tungstenite::Connector> {
    use rustls_pki_types::{pem::PemObject, CertificateDer};

    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca {
        let pem = std::fs::read(path).with_context(|| format!("{} nicht lesbar", path.display()))?;
        let mut n = 0;
        for cert in CertificateDer::pem_slice_iter(&pem) {
            roots.add(cert.context("ungültiges Zertifikat")?)?;
            n += 1;
        }
        if n == 0 {
            bail!("{} enthält kein Zertifikat", path.display());
        }
        info!("Eigene CA geladen: {}", path.display());
    }
    if roots.is_empty() {
        bail!("Keine vertrauenswürdigen Zertifikate gefunden");
    }
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
}

fn has_display() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
    } else {
        true
    }
}

fn ui_config(access: &Access, owner: Option<String>) -> remvia_proto::UiConfig {
    let c = access.config();
    remvia_proto::UiConfig {
        device_id: c.device_id.clone(),
        server: c.server.clone().unwrap_or_else(|| DEFAULT_SERVER.to_string()),
        password_set: c.password.is_some(),
        confirm: c.allow_confirm,
        clipboard: c.allow_clipboard,
        files: c.allow_files,
        upload_dir: c.upload_dir().display().to_string(),
        lan: c.lan_enabled,
        owner,
    }
}

/// Hauptfenster: Geräte-ID, Einmal-Kennwort, Status und Einstellungen.
/// Schließen des Fensters beendet den Agent.
fn spawn_home_window(
    access: Arc<Access>,
    mut online: watch::Receiver<bool>,
    mut owner: watch::Receiver<Option<String>>,
    outbox: mpsc::UnboundedSender<AgentToServer>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let device_id = access.config().device_id;
    let mut window = match ui::Window::home(&device_id, tx) {
        Ok(w) => w,
        Err(e) => {
            warn!("Hauptfenster nicht verfügbar: {e:#}");
            return;
        }
    };
    let mut otp = access.subscribe_otp();
    let mut cfg = access.subscribe_config();
    tokio::spawn(async move {
        let first = otp.borrow_and_update().clone();
        if let Some(p) = first {
            window.set_otp(&p).await;
        }
        let o = owner.borrow().clone();
        window.set_config(ui_config(&access, o)).await;
        loop {
            tokio::select! {
                Ok(()) = otp.changed() => {
                    let current = otp.borrow_and_update().clone();
                    if let Some(p) = current {
                        window.set_otp(&p).await;
                    }
                }
                Ok(()) = online.changed() => {
                    let on = *online.borrow_and_update();
                    window.set_online(on).await;
                }
                Ok(()) = cfg.changed() => {
                    cfg.borrow_and_update();
                    let o = owner.borrow().clone();
                    window.set_config(ui_config(&access, o)).await;
                }
                Ok(()) = owner.changed() => {
                    let o = owner.borrow_and_update().clone();
                    window.set_config(ui_config(&access, o)).await;
                }
                ev = rx.recv() => match ev {
                    Some(ui::UiEvent::NewOtp) => access.rotate_otp(),
                    Some(ui::UiEvent::Request(req)) => {
                        let (ok, msg) = match handle_ui_request(&access, &outbox, req).await {
                            Ok(Some(m)) => (true, m),
                            Ok(None) => continue,
                            Err(e) => (false, format!("{e:#}")),
                        };
                        window.result(ok, msg).await;
                        let o = owner.borrow().clone();
                        window.set_config(ui_config(&access, o)).await;
                    }
                    Some(ui::UiEvent::Closed) | None => {
                        info!("Hauptfenster geschlossen – Agent wird beendet");
                        std::process::exit(0);
                    }
                    Some(_) => {}
                },
            }
        }
    });
}

/// Änderung aus dem Hauptfenster; `Ok(Some(text))` = Erfolgsmeldung.
async fn handle_ui_request(
    access: &Access,
    outbox: &mpsc::UnboundedSender<AgentToServer>,
    req: remvia_proto::UiLine,
) -> Result<Option<String>> {
    use remvia_proto::UiLine;
    Ok(Some(match req {
        UiLine::GetConfig => return Ok(None),
        UiLine::SetOptions { confirm, clipboard, files, upload_dir, lan } => {
            let upload_dir = match upload_dir.map(|d| d.trim().to_string()) {
                Some(d) if d.is_empty() => Some(None),
                Some(d) => {
                    let p = PathBuf::from(&d);
                    if !p.is_absolute() {
                        bail!("Upload-Ordner muss ein absoluter Pfad sein");
                    }
                    Some(Some(p))
                }
                None => None,
            };
            access.update(|c| {
                if let Some(v) = confirm {
                    c.allow_confirm = v;
                }
                if let Some(v) = clipboard {
                    c.allow_clipboard = v;
                }
                if let Some(v) = files {
                    c.allow_files = v;
                }
                if let Some(v) = upload_dir {
                    c.upload_dir = v;
                }
                if let Some(v) = lan {
                    c.lan_enabled = v;
                }
            })?;
            "Einstellungen gespeichert".into()
        }
        UiLine::SetPassword { password } => {
            let set = password.is_some();
            access.set_password(password).await?;
            if set { "Dauerhaftes Kennwort gesetzt".into() } else { "Dauerhaftes Kennwort entfernt".into() }
        }
        UiLine::SetServer { url } => {
            let url = normalize_server(&url)?;
            access.update(|c| c.server = Some(url.clone()))?;
            format!("Server geändert: {url}")
        }
        UiLine::Claim { token } => {
            outbox.send(AgentToServer::Claim { token }).context("keine Verbindung zum Server")?;
            "Gerät wird dem Konto zugeordnet …".into()
        }
        _ => return Ok(None),
    }))
}

/// Unterbefehle zur Verwaltung.
fn manage(cmd: Cmd, cfg: &mut config::AgentConfig) -> Result<()> {
    match cmd {
        Cmd::SetPassword { stdin } => {
            let password = if stdin {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                line.trim_end_matches(['\r', '\n']).to_string()
            } else {
                let p1 = rpassword::prompt_password("Neues Kennwort: ")?;
                let p2 = rpassword::prompt_password("Wiederholen: ")?;
                if p1 != p2 {
                    bail!("Die Kennwörter stimmen nicht überein");
                }
                p1
            };
            println!("Kennwort wird abgeleitet …");
            cfg.password = Some(PasswordVerifier::new(&password)?);
            cfg.save()?;
            println!("Dauerhaftes Kennwort gesetzt. Der Agent muss neu gestartet werden.");
        }
        Cmd::ClearPassword => {
            cfg.password = None;
            cfg.save()?;
            println!("Dauerhaftes Kennwort entfernt.");
        }
        Cmd::Configure { confirm, clipboard, files, upload_dir, lan } => {
            if let Some(v) = lan {
                cfg.lan_enabled = v;
            }
            if let Some(v) = confirm {
                cfg.allow_confirm = v;
            }
            if let Some(v) = clipboard {
                cfg.allow_clipboard = v;
            }
            if let Some(v) = files {
                cfg.allow_files = v;
            }
            if let Some(d) = upload_dir {
                cfg.upload_dir = Some(d);
            }
            cfg.save()?;
            print_status(cfg);
        }
        Cmd::Status => print_status(cfg),
    }
    Ok(())
}

fn print_status(cfg: &config::AgentConfig) {
    let yn = |b: bool| if b { "ja" } else { "nein" };
    println!("Geräte-ID:            {}", format_id(&cfg.device_id));
    println!("Dauerhaftes Kennwort: {}", if cfg.password.is_some() { "gesetzt" } else { "nicht gesetzt" });
    println!("Bestätigung am Gerät: {}", yn(cfg.allow_confirm));
    println!("Zwischenablage:       {}", yn(cfg.allow_clipboard));
    println!("Dateiübertragung:     {}", yn(cfg.allow_files));
    println!("Upload-Ordner:        {}", cfg.upload_dir().display());
    println!("LAN-Zugriff:          {}", yn(cfg.lan_enabled));
    println!("Server:               {}", cfg.server.as_deref().unwrap_or(DEFAULT_SERVER));
    if let Ok(p) = config::config_path() {
        println!("Konfiguration:        {}", p.display());
    }
}

fn format_id(id: &str) -> String {
    id.as_bytes()
        .chunks(3)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

#[allow(clippy::too_many_arguments)]
async fn run(
    url: &str,
    connector: Option<tokio_tungstenite::Connector>,
    device: &DeviceInfo,
    video: VideoSettings,
    access: &Arc<Access>,
    online: &watch::Sender<bool>,
    owner: &watch::Sender<Option<String>>,
    outbox: &mut mpsc::UnboundedReceiver<AgentToServer>,
) -> Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(url, None, false, connector)
        .await
        .with_context(|| format!("{url} nicht erreichbar"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<AgentToServer>();
    // Relay-Rahmen (begrenzt: bremst Sender bei langsamer Verbindung).
    let (relay_tx, mut relay_rx) = mpsc::channel::<Bytes>(64);
    let mut ping = tokio::time::interval(Duration::from_secs(30));

    let signing = access.config().signing_key()?;
    signal_tx.send(AgentToServer::Hello {
        protocol: PROTOCOL_VERSION,
        device: device.clone(),
        public_key: B64.encode(signing.verifying_key().to_bytes()),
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
            Some(frame) = relay_rx.recv() => {
                ws_tx.send(Message::Binary(frame)).await?;
            }
            Some(msg) = outbox.recv() => {
                ws_tx.send(Message::text(serde_json::to_string(&msg)?)).await?;
            }
            _ = ping.tick() => {
                ws_tx.send(Message::Ping(Bytes::new())).await?;
            }
            incoming = ws_rx.next() => {
                let msg = match incoming {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Binary(frame))) => {
                        let sid = frame.get(..RELAY_SESSION_ID_LEN).and_then(|b| std::str::from_utf8(b).ok());
                        if let Some(s) = sid.and_then(|sid| sessions.get(sid)) {
                            s.relay_in(&frame[RELAY_SESSION_ID_LEN..]);
                        }
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break Err(e.into()),
                };
                let msg: ServerToAgent = match serde_json::from_str(msg.as_str()) {
                    Ok(m) => m,
                    Err(e) => { warn!("Unbekannte Nachricht vom Server: {e}"); continue; }
                };
                match &msg {
                    ServerToAgent::Welcome { owner: o, .. } => {
                        online.send_replace(true);
                        owner.send_replace(o.clone());
                    }
                    ServerToAgent::Claimed { owner: Some(o), .. } => {
                        owner.send_replace(Some(o.clone()));
                    }
                    ServerToAgent::Challenge { nonce } => {
                        let proof = agent_proof_message(nonce, &device.device_id);
                        let signature = B64.encode(signing.sign(proof.as_bytes()).to_bytes());
                        signal_tx.send(AgentToServer::Proof { signature })?;
                        continue;
                    }
                    _ => {}
                }
                handle(msg, &mut sessions, &signal_tx, &relay_tx, video, access).await;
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
    relay_tx: &mpsc::Sender<Bytes>,
    video: VideoSettings,
    access: &Arc<Access>,
) {
    match msg {
        ServerToAgent::Welcome { device_id, owner } => match owner {
            Some(o) => info!("Beim Server angemeldet als {} (Konto {o})", format_id(&device_id)),
            None => info!("Beim Server angemeldet als {}", format_id(&device_id)),
        },
        ServerToAgent::Claimed { owner, message } => match owner {
            Some(o) => info!("Gerät dem Konto {o} zugeordnet"),
            None => warn!("Zuordnung fehlgeschlagen: {}", message.unwrap_or_default()),
        },
        ServerToAgent::Challenge { .. } => {}
        ServerToAgent::SessionRequest {
            session_id,
            ice_servers,
            relay_key,
        } => {
            info!("Sitzungsanfrage {session_id}");
            let params = session::Params {
                session_id: session_id.clone(),
                video,
                access: access.clone(),
                signal_tx: signal_tx.clone(),
            };
            let started = match relay_key {
                Some(key) => Session::start_relay(params, &key, relay_tx.clone()),
                None => Session::start_webrtc(params, ice_servers).await,
            };
            match started {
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
