//! Dienst des Agents: Verbindung zum Server, Sitzungen, Hauptfenster und
//! LAN-Dienst. Wird vom Programm `remvia-agent` und von der Android-App
//! gestartet.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use bytes::Bytes;
use ed25519_dalek::Signer;
use futures_util::{SinkExt, StreamExt};
use remvia_proto::{
    agent_proof_message, AgentToServer, DeviceInfo, Os, ServerToAgent, PROTOCOL_VERSION, RELAY_SESSION_ID_LEN,
};
use tokio::sync::{mpsc, watch, Notify};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

use crate::{access::Access, config, lan, session::{self, Session}, ui, video::VideoSettings};

/// Start-Optionen des Dienstes.
#[derive(Debug, Clone)]
pub struct Options {
    /// Server-Adresse von der Kommandozeile (wird gespeichert).
    pub server: Option<String>,
    /// Zusätzliches CA-Zertifikat (PEM).
    pub ca_cert: Option<PathBuf>,
    pub video: VideoSettings,
    /// Hauptfenster anzeigen (und Einmal-Kennwort anbieten).
    pub show_window: bool,
    /// Gerätename; ohne Angabe der Rechnername.
    pub hostname: Option<String>,
    /// Löst aus, wenn Remvia erneut gestartet wurde: Hauptfenster nach vorn.
    pub raise: Option<Arc<Notify>>,
    /// Hauptfenster auch bei „Minimiert starten“ zeigen (Neustart nach Update).
    pub force_show: bool,
}

/// Läuft, bis der Prozess beendet wird.
pub async fn run_service(cfg: config::AgentConfig, opts: Options) -> Result<()> {
    let video = opts.video;

    let device = DeviceInfo {
        device_id: cfg.device_id.clone(),
        hostname: opts.hostname.clone().unwrap_or_else(|| {
            hostname::get()
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "unbekannt".into())
        }),
        os: Os::current(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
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

    let show_window = opts.show_window;
    let access = Arc::new(Access::new(cfg.clone(), show_window));
    if let Some(server) = opts.server.clone().map(|s| normalize_server(&s)).transpose()? {
        if access.config().server.as_deref() != Some(server.as_str()) {
            access.update(|c| c.server = Some(server))?;
        }
    }
    let (online_tx, online_rx) = watch::channel(false);
    let (owner_tx, owner_rx) = watch::channel::<Option<String>>(None);
    // Nachrichten an den Server, die nicht zu einer Sitzung gehören (z. B. Zuordnung zum Konto).
    let (outbox_tx, mut outbox_rx) = mpsc::unbounded_channel::<AgentToServer>();
    if show_window {
        #[cfg(windows)]
        if let Some(console) = crate::winsvc::console() {
            spawn_desktop_per_user(console, access.clone(), online_rx, owner_rx, outbox_tx, opts.raise.clone());
        } else {
            spawn_desktop(access.clone(), online_rx, owner_rx, outbox_tx, opts.raise.clone(), opts.force_show);
        }
        #[cfg(not(windows))]
        spawn_desktop(access.clone(), online_rx, owner_rx, outbox_tx, opts.raise.clone(), opts.force_show);
    }
    lan::spawn(access.clone(), device.clone(), video);

    let mut cfg_rx = access.subscribe_config();
    loop {
        let server = access.config().server.unwrap_or_else(|| DEFAULT_SERVER.to_string());
        // Auch eine von Hand eingetragene https://-Adresse in der Konfiguration.
        let base = normalize_server(&server).unwrap_or_else(|_| server.clone());
        let url = format!("{base}/ws/agent");
        let connector = if url.starts_with("wss://") {
            Some(tls_connector(opts.ca_cert.as_deref())?)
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

pub const DEFAULT_SERVER: &str = "ws://127.0.0.1:8080";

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

/// Server-Adresse wie im Browser (`https://remote.example.org`) in die
/// WebSocket-Basis umwandeln, unter der der Agent `/ws/agent` erreicht.
///
/// - `https://…` → `wss://…`, `http://…` → `ws://…`, `wss://`/`ws://` bleiben.
/// - Ohne Schema (`remote.example.org`) wird https angenommen.
/// - Ein angehängtes `/ws/agent` bzw. `/ws/viewer` wird entfernt.
pub fn normalize_server(input: &str) -> Result<String> {
    let s = input.trim();
    if s.is_empty() {
        bail!("Bitte eine Server-Adresse angeben, z. B. https://remote.example.org");
    }
    let (scheme, rest) = match s.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "https" | "wss" => ("wss", rest),
            "http" | "ws" => ("ws", rest),
            _ => bail!("Server-Adresse muss mit https:// oder http:// beginnen"),
        },
        None => ("wss", s),
    };
    let mut rest = rest.trim_end_matches('/');
    for suffix in ["/ws/agent", "/ws/viewer"] {
        if let Some(r) = rest.strip_suffix(suffix) {
            rest = r.trim_end_matches('/');
        }
    }
    if rest.is_empty() || rest.starts_with('/') || rest.contains(char::is_whitespace) {
        bail!("Ungültige Server-Adresse: {input}");
    }
    Ok(format!("{scheme}://{rest}"))
}

/// Gespeicherte Server-Adresse so, wie man sie im Browser eingibt (https://…).
pub fn server_display(server: &str) -> String {
    if let Some(r) = server.strip_prefix("wss://") {
        format!("https://{r}")
    } else if let Some(r) = server.strip_prefix("ws://") {
        format!("http://{r}")
    } else {
        server.to_string()
    }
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
        // Z. B. Android: kein lesbarer System-Zertifikatsspeicher.
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
}

pub fn has_display() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
    } else {
        true
    }
}

fn ui_config(access: &Access, owner: Option<String>) -> remvia_proto::UiConfig {
    let c = access.config();
    let by_service = service_mode();
    remvia_proto::UiConfig {
        device_id: c.device_id.clone(),
        server: c.server.clone().unwrap_or_else(|| DEFAULT_SERVER.to_string()),
        password_set: c.password.is_some(),
        confirm: c.allow_confirm,
        clipboard: c.allow_clipboard,
        files: c.allow_files,
        upload_dir: match &c.upload_dir {
            None if by_service => r"Downloads\Remvia des angemeldeten Benutzers".to_string(),
            _ => c.upload_dir().display().to_string(),
        },
        lan: c.lan_enabled,
        owner,
        close_to_tray: c.close_to_tray,
        start_minimized: c.start_minimized,
        auto_update: c.auto_update,
        autostart: by_service || crate::autostart::is_enabled(),
        autostart_by_service: by_service,
    }
}

/// Windows-Dienst: Fenster laufen als angemeldeter Benutzer, Beenden und
/// Neustart übernimmt Windows bzw. der Installer.
fn service_mode() -> bool {
    #[cfg(windows)]
    {
        crate::winsvc::console().is_some()
    }
    #[cfg(not(windows))]
    false
}

/// Windows-Dienst: Infobereich und Hauptfenster für den jeweils an der
/// Konsole angemeldeten Benutzer; bei Ab- oder Ummeldung neu aufbauen.
#[cfg(windows)]
fn spawn_desktop_per_user(
    mut console: watch::Receiver<remvia_win::console::Console>,
    access: Arc<Access>,
    online: watch::Receiver<bool>,
    owner: watch::Receiver<Option<String>>,
    outbox: mpsc::UnboundedSender<AgentToServer>,
    raise: Option<Arc<Notify>>,
) {
    tokio::spawn(async move {
        let mut current: Option<((u32, String), tokio::task::JoinHandle<()>)> = None;
        loop {
            let c = console.borrow_and_update().clone();
            let key = c.session.zip(c.user);
            if current.as_ref().map(|(k, _)| k) != key.as_ref() {
                if let Some((_, task)) = current.take() {
                    task.abort();
                }
                if let Some((session, user)) = key {
                    // Nach der Anmeldung braucht der Desktop (Taskleiste) einen Moment.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    if console.borrow().session == Some(session) && console.borrow().user.as_ref() == Some(&user) {
                        info!("Fenster für {user} (Sitzung {session})");
                        let task = spawn_desktop(
                            access.clone(),
                            online.clone(),
                            owner.clone(),
                            outbox.clone(),
                            raise.clone(),
                            false,
                        );
                        current = task.map(|t| ((session, user), t));
                    }
                    continue;
                }
            }
            if console.changed().await.is_err() {
                return;
            }
        }
    });
}

/// Umgebungsvariable für den Neustart nach einem Update: Der neue Agent
/// wartet auf die Sperre des alten und zeigt sein Hauptfenster.
pub const RESTART_ENV: &str = "REMVIA_RESTARTED";

/// Abstand der automatischen Update-Prüfungen.
#[cfg(not(target_os = "android"))]
const UPDATE_INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// Ergebnis einer Update-Prüfung; `manual` = vom Benutzer angestoßen.
type UpdateCheck = (bool, Result<Option<remvia_proto::UpdateInfo>>);

/// Hauptfenster (Geräte-ID, Einmal-Kennwort, Status, Einstellungen), Symbol
/// im Infobereich und Update-Prüfung.
///
/// Das Hauptfenster ist ein eigener Prozess. Mit „In den Infobereich
/// minimieren“ beendet Schließen nur diesen Prozess; über das Symbol oder
/// einen erneuten Start von Remvia öffnet es sich wieder. Ohne die Option
/// beendet Schließen den Agent.
fn spawn_desktop(
    access: Arc<Access>,
    mut online: watch::Receiver<bool>,
    mut owner: watch::Receiver<Option<String>>,
    outbox: mpsc::UnboundedSender<AgentToServer>,
    raise: Option<Arc<Notify>>,
    force_show: bool,
) -> Option<tokio::task::JoinHandle<()>> {
    let (home_tx, mut home_rx) = mpsc::unbounded_channel();
    let (tray_tx, mut tray_rx) = mpsc::unbounded_channel();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<UpdateCheck>();
    let device_id = access.config().device_id;

    #[cfg(not(target_os = "android"))]
    let mut tray = match ui::Window::tray(tray_tx) {
        Ok(t) => Some(t),
        Err(e) => {
            warn!("Symbol im Infobereich nicht verfügbar: {e:#}");
            None
        }
    };
    #[cfg(target_os = "android")]
    let mut tray: Option<ui::Window> = {
        drop((tray_tx, upd_tx.clone()));
        None
    };

    // Ohne Symbol im Infobereich nie unsichtbar starten.
    let hidden = !force_show && access.config().start_minimized && tray.is_some();
    let mut home = if hidden {
        info!("Minimiert gestartet – Remvia läuft im Infobereich");
        None
    } else {
        open_home(&device_id, &home_tx)
    };
    if home.is_none() && tray.is_none() {
        return None;
    }

    #[cfg(not(target_os = "android"))]
    {
        let access = access.clone();
        let upd_tx = upd_tx.clone();
        tokio::spawn(async move {
            // Nicht gleich beim Anmelden: erst Netz und Server abwarten.
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                if access.config().auto_update {
                    let res = ui::check_update().await;
                    if upd_tx.send((false, res)).is_err() {
                        return;
                    }
                }
                tokio::time::sleep(UPDATE_INTERVAL).await;
            }
        });
    }

    let mut otp = access.subscribe_otp();
    let mut cfg = access.subscribe_config();
    let mut active_sessions = crate::session::subscribe_active();
    Some(tokio::spawn(async move {
        let mut update: Option<remvia_proto::UpdateInfo> = None;
        if let Some(w) = home.as_mut() {
            init_home(w, &access, &otp, &owner, &online, &active_sessions, update.as_ref()).await;
        }
        if let Some(t) = tray.as_mut() {
            let active = active_sessions.borrow().clone();
            if !active.is_empty() {
                t.set_sessions(active).await;
            }
        }
        loop {
            tokio::select! {
                Ok(()) = otp.changed() => {
                    let current = otp.borrow_and_update().clone();
                    if let (Some(p), Some(w)) = (current, home.as_mut()) {
                        w.set_otp(&p).await;
                    }
                }
                Ok(()) = online.changed() => {
                    let on = *online.borrow_and_update();
                    if let Some(w) = home.as_mut() {
                        w.set_online(on).await;
                    }
                    if let Some(t) = tray.as_mut() {
                        t.set_online(on).await;
                    }
                }
                Ok(()) = cfg.changed() => {
                    cfg.borrow_and_update();
                    if let Some(w) = home.as_mut() {
                        let o = owner.borrow().clone();
                        w.set_config(ui_config(&access, o)).await;
                    }
                }
                Ok(()) = owner.changed() => {
                    let o = owner.borrow_and_update().clone();
                    if let Some(w) = home.as_mut() {
                        w.set_config(ui_config(&access, o)).await;
                    }
                }
                Ok(()) = active_sessions.changed() => {
                    let list = active_sessions.borrow_and_update().clone();
                    if let Some(w) = home.as_mut() {
                        w.set_sessions(list.clone()).await;
                    }
                    if let Some(t) = tray.as_mut() {
                        t.set_sessions(list).await;
                    }
                }
                _ = async { raise.as_ref().unwrap().notified().await }, if raise.is_some() => {
                    show_home(&mut home, &device_id, &home_tx, &access, &otp, &owner, &online, &active_sessions, update.as_ref()).await;
                }
                Some((manual, res)) = upd_rx.recv() => {
                    let msg = match res {
                        Ok(Some(info)) => {
                            let text = format!("Remvia {} ist verfügbar.", info.version);
                            if update.as_ref() != Some(&info) {
                                info!("Update verfügbar: {}", info.version);
                                if let Some(w) = home.as_mut() {
                                    w.set_update(&info).await;
                                }
                                if let Some(t) = tray.as_mut() {
                                    t.set_update(&info).await;
                                }
                                update = Some(info);
                            }
                            (true, text)
                        }
                        Ok(None) => (true, format!("Remvia {} ist aktuell.", env!("CARGO_PKG_VERSION"))),
                        Err(e) => {
                            warn!("Update-Prüfung: {e:#}");
                            (false, format!("Update-Prüfung fehlgeschlagen: {e:#}"))
                        }
                    };
                    if manual {
                        if let Some(w) = home.as_mut() {
                            w.result(msg.0, msg.1).await;
                        }
                    }
                }
                ev = tray_rx.recv(), if tray.is_some() => match ev {
                    Some(ui::UiEvent::Show) => {
                        show_home(&mut home, &device_id, &home_tx, &access, &otp, &owner, &online, &active_sessions, update.as_ref()).await;
                    }
                    Some(ui::UiEvent::DisconnectSession(session_id)) => {
                        crate::session::disconnect(&session_id);
                    }
                    Some(ui::UiEvent::Quit) if service_mode() => {
                        info!("Remvia läuft als Dienst und lässt sich nicht beenden");
                        if let Some(w) = home.take() {
                            w.close().await;
                        }
                    }
                    Some(ui::UiEvent::Quit) => quit(),
                    Some(ui::UiEvent::Closed) | None => {
                        warn!("Symbol im Infobereich beendet");
                        if let Some(t) = tray.take() {
                            t.close().await;
                        }
                    }
                    Some(_) => {}
                },
                ev = home_rx.recv() => match ev {
                    Some(ui::UiEvent::NewOtp) => access.rotate_otp(),
                    Some(ui::UiEvent::DisconnectSession(session_id)) => {
                        crate::session::disconnect(&session_id);
                    }
                    Some(ui::UiEvent::Request(req)) => {
                        let Some(w) = home.as_mut() else { continue };
                        let (ok, msg) = match handle_ui_request(&access, &outbox, req).await {
                            Ok(Some(m)) => (true, m),
                            Ok(None) => continue,
                            Err(e) => (false, format!("{e:#}")),
                        };
                        w.result(ok, msg).await;
                        let o = owner.borrow().clone();
                        w.set_config(ui_config(&access, o)).await;
                    }
                    Some(ui::UiEvent::CheckUpdate) => {
                        #[cfg(not(target_os = "android"))]
                        {
                            let upd_tx = upd_tx.clone();
                            tokio::spawn(async move {
                                let _ = upd_tx.send((true, ui::check_update().await));
                            });
                        }
                    }
                    // Dienst: Der Installer stoppt und startet ihn selbst.
                    Some(ui::UiEvent::Restart) if service_mode() => {}
                    Some(ui::UiEvent::Restart) => restart(),
                    Some(ui::UiEvent::Quit) if service_mode() => {
                        if let Some(w) = home.take() {
                            w.close().await;
                        }
                    }
                    Some(ui::UiEvent::Quit) => quit(),
                    Some(ui::UiEvent::Closed) | None => {
                        if cfg!(target_os = "android") {
                            // Die App hat ihr Fenster selbst geschlossen und
                            // öffnet die Oberfläche bei Bedarf neu.
                            home = None;
                            continue;
                        }
                        if let Some(w) = home.take() {
                            w.close().await;
                        }
                        if access.config().close_to_tray || service_mode() {
                            info!("Hauptfenster geschlossen – Remvia läuft im Hintergrund weiter");
                        } else {
                            info!("Hauptfenster geschlossen – Agent wird beendet");
                            std::process::exit(0);
                        }
                    }
                    Some(_) => {}
                },
            }
        }
    }))
}

fn open_home(device_id: &str, events: &mpsc::UnboundedSender<ui::UiEvent>) -> Option<ui::Window> {
    match ui::Window::home(device_id, events.clone()) {
        Ok(w) => Some(w),
        Err(e) => {
            warn!("Hauptfenster nicht verfügbar: {e:#}");
            None
        }
    }
}

/// Aktuellen Stand an ein (neu geöffnetes) Hauptfenster schicken.
async fn init_home(
    w: &mut ui::Window,
    access: &Access,
    otp: &watch::Receiver<Option<String>>,
    owner: &watch::Receiver<Option<String>>,
    online: &watch::Receiver<bool>,
    active_sessions: &watch::Receiver<Vec<remvia_proto::ActiveSession>>,
    update: Option<&remvia_proto::UpdateInfo>,
) {
    let current = otp.borrow().clone();
    if let Some(p) = current {
        w.set_otp(&p).await;
    }
    let on = *online.borrow();
    w.set_online(on).await;
    let o = owner.borrow().clone();
    w.set_config(ui_config(access, o)).await;
    let sessions = active_sessions.borrow().clone();
    w.set_sessions(sessions).await;
    if let Some(info) = update {
        w.set_update(info).await;
    }
}

/// Hauptfenster nach vorn holen bzw. wieder öffnen.
#[allow(clippy::too_many_arguments)]
async fn show_home(
    home: &mut Option<ui::Window>,
    device_id: &str,
    events: &mpsc::UnboundedSender<ui::UiEvent>,
    access: &Access,
    otp: &watch::Receiver<Option<String>>,
    owner: &watch::Receiver<Option<String>>,
    online: &watch::Receiver<bool>,
    active_sessions: &watch::Receiver<Vec<remvia_proto::ActiveSession>>,
    update: Option<&remvia_proto::UpdateInfo>,
) {
    if let Some(w) = home.as_mut() {
        w.raise().await;
        return;
    }
    *home = open_home(device_id, events);
    if let Some(w) = home.as_mut() {
        init_home(w, access, otp, owner, online, active_sessions, update).await;
    }
}

fn quit() -> ! {
    info!("Remvia wird beendet");
    std::process::exit(0);
}

/// Startet den Agent mit den (durch das Update ersetzten) Programmdateien
/// neu: gleiche Argumente, der neue Prozess wartet auf unsere Sperre.
fn restart() -> ! {
    let exe = std::env::current_exe().map(|p| {
        // Linux: ersetzte Datei → „/pfad/remvia-agent (deleted)“.
        let s = p.to_string_lossy();
        match s.strip_suffix(" (deleted)") {
            Some(clean) => PathBuf::from(clean),
            None => p,
        }
    });
    match exe {
        Ok(exe) => {
            info!("Neustart nach Update: {}", exe.display());
            let res = std::process::Command::new(&exe)
                .args(std::env::args_os().skip(1))
                .env(RESTART_ENV, "1")
                .stdin(std::process::Stdio::null())
                .spawn();
            if let Err(e) = res {
                error!("Neustart fehlgeschlagen: {e}");
            }
        }
        Err(e) => error!("Programmpfad unbekannt: {e}"),
    }
    std::process::exit(0);
}

/// Änderung aus dem Hauptfenster; `Ok(Some(text))` = Erfolgsmeldung.
async fn handle_ui_request(
    access: &Access,
    outbox: &mpsc::UnboundedSender<AgentToServer>,
    req: remvia_proto::UiLine,
) -> Result<Option<String>> {
    use remvia_proto::UiLine;
    #[cfg(windows)]
    if service_mode() && !matches!(req, UiLine::GetConfig) && !crate::winsvc::console_user_is_admin() {
        bail!("Nur Administratoren können die Einstellungen des Remvia-Dienstes ändern");
    }
    Ok(Some(match req {
        UiLine::GetConfig => return Ok(None),
        UiLine::SetOptions { confirm, clipboard, files, upload_dir, lan, close_to_tray, start_minimized, auto_update, autostart } => {
            if let Some(v) = autostart {
                if service_mode() {
                    bail!("Im Dienstmodus startet Windows Remvia bereits automatisch");
                }
                crate::autostart::set_enabled(v)?;
            }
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
                if let Some(v) = close_to_tray {
                    c.close_to_tray = v;
                }
                if let Some(v) = start_minimized {
                    c.start_minimized = v;
                }
                if let Some(v) = auto_update {
                    c.auto_update = v;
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
            format!("Server geändert: {}", server_display(&url))
        }
        UiLine::Claim { token } => {
            outbox.send(AgentToServer::Claim { token }).context("keine Verbindung zum Server")?;
            "Gerät wird dem Konto zugeordnet …".into()
        }
        _ => return Ok(None),
    }))
}

/// Unterbefehle zur Verwaltung.
pub fn format_id(id: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_https_wird_wss() {
        assert_eq!(normalize_server("https://remote.example.org").unwrap(), "wss://remote.example.org");
        assert_eq!(normalize_server(" https://remote.example.org/ ").unwrap(), "wss://remote.example.org");
        assert_eq!(normalize_server("HTTPS://remote.example.org:8443/remvia").unwrap(), "wss://remote.example.org:8443/remvia");
        assert_eq!(normalize_server("http://10.0.0.2:8080").unwrap(), "ws://10.0.0.2:8080");
        assert_eq!(normalize_server("wss://remote.example.org").unwrap(), "wss://remote.example.org");
        assert_eq!(normalize_server("ws://127.0.0.1:8080").unwrap(), "ws://127.0.0.1:8080");
    }

    #[test]
    fn server_ohne_schema_und_mit_pfad() {
        assert_eq!(normalize_server("remote.example.org").unwrap(), "wss://remote.example.org");
        assert_eq!(normalize_server("https://remote.example.org/ws/agent").unwrap(), "wss://remote.example.org");
        assert_eq!(normalize_server("wss://remote.example.org/ws/viewer/").unwrap(), "wss://remote.example.org");
    }

    #[test]
    fn server_ungueltig() {
        for bad in ["", "   ", "https://", "ftp://x", "https:///pfad", "https://a b"] {
            assert!(normalize_server(bad).is_err(), "{bad:?} sollte abgelehnt werden");
        }
    }

    #[test]
    fn server_anzeige() {
        assert_eq!(server_display("wss://remote.example.org"), "https://remote.example.org");
        assert_eq!(server_display("ws://127.0.0.1:8080"), "http://127.0.0.1:8080");
    }
}
