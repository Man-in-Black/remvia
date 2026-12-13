//! Startet `remvia-ui` (liegt neben dem Agent) für Dialoge und Fenster auf
//! dem Gerät und spricht über stdin/stdout (JSON-Zeilen) mit ihm.
//!
//! Unter Android übernimmt die App die Fenster; dieselben JSON-Zeilen laufen
//! dann über die Brücke in [`crate::android`].

use std::{path::PathBuf, process::Stdio, time::Duration};

use anyhow::{bail, Context, Result};
use remvia_proto::{UiConfig, UiLine as Line, UpdateInfo};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
};
use tracing::{debug, warn};

/// Ereignisse aus den Fenstern.
#[derive(Debug)]
pub enum UiEvent {
    /// Chat-Nachricht des Benutzers am Gerät.
    Chat(String),
    /// Benutzer hat „Sitzung beenden“ gewählt.
    EndSession,
    /// Benutzer möchte ein neues Einmal-Kennwort.
    NewOtp,
    /// Hauptfenster: Einstellungen abfragen/ändern.
    Request(Line),
    /// Infobereich: Hauptfenster öffnen.
    Show,
    /// Infobereich/Hauptfenster: Remvia beenden.
    Quit,
    /// Hauptfenster: jetzt nach Updates suchen.
    CheckUpdate,
    /// Hauptfenster: Update installiert, Agent neu starten.
    Restart,
    /// Fenster wurde geschlossen.
    Closed,
}

/// Windows: `remvia-ui.exe` ist ein Konsolenprogramm. Ohne dieses Flag
/// bekäme es beim Start aus dem Agent (der selbst keine Konsole hat) ein
/// eigenes Konsolenfenster. Die stdin/stdout-Pipes funktionieren trotzdem.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `remvia-ui`, unter Windows ohne Konsolenfenster.
fn ui_command() -> Result<Command> {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ui_binary()?);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    Ok(cmd)
}

fn ui_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("Programmverzeichnis unbekannt")?;
    let name = if cfg!(windows) { "remvia-ui.exe" } else { "remvia-ui" };
    let path = dir.join(name);
    if !path.exists() {
        bail!("{} nicht gefunden", path.display());
    }
    Ok(path)
}

/// Zeile eines Fensters → Ereignis (`None` = nicht relevant).
pub(crate) fn parse_event(line: &str) -> Option<UiEvent> {
    match serde_json::from_str::<Line>(line) {
        Ok(Line::Chat { text }) => Some(UiEvent::Chat(text)),
        Ok(Line::End) => Some(UiEvent::EndSession),
        Ok(Line::NewOtp) => Some(UiEvent::NewOtp),
        Ok(Line::Show) => Some(UiEvent::Show),
        Ok(Line::Quit) => Some(UiEvent::Quit),
        Ok(Line::CheckUpdate) => Some(UiEvent::CheckUpdate),
        Ok(Line::Restart) => Some(UiEvent::Restart),
        Ok(l @ (Line::GetConfig
        | Line::SetOptions { .. }
        | Line::SetPassword { .. }
        | Line::SetServer { .. }
        | Line::Claim { .. })) => Some(UiEvent::Request(l)),
        Ok(_) => None,
        Err(e) => {
            debug!("remvia-ui: {e}: {line}");
            None
        }
    }
}

/// Zeigt den Bestätigungsdialog. `Ok(true)` = zugelassen.
pub async fn confirm(viewer: &str, code: &str, timeout: Duration) -> Result<bool> {
    #[cfg(target_os = "android")]
    {
        return Ok(crate::android::confirm(viewer, code, timeout).await);
    }
    #[allow(unreachable_code)]
    let mut child = ui_command()?
        .args(["confirm", "--viewer", viewer, "--code", code])
        .args(["--timeout", &timeout.as_secs().to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Bestätigungsdialog konnte nicht gestartet werden")?;
    // Etwas Puffer über das Dialog-Timeout hinaus.
    let status = tokio::time::timeout(timeout + Duration::from_secs(5), child.wait())
        .await
        .context("Bestätigungsdialog reagiert nicht")??;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        other => bail!("Bestätigungsdialog fehlgeschlagen (Exit-Code {other:?})"),
    }
}

/// Sucht über `remvia-ui check-update` nach einer neuen Version.
/// `Ok(None)` = aktuell.
#[cfg(not(target_os = "android"))]
pub async fn check_update() -> Result<Option<UpdateInfo>> {
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        ui_command()?.arg("check-update").stdin(Stdio::null()).kill_on_drop(true).output(),
    )
    .await
    .context("Update-Prüfung reagiert nicht")??;
    let mut found = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Update(info)) => found = Some(info),
            Ok(Line::Result { ok: false, message }) => bail!("{message}"),
            _ => {}
        }
    }
    if !out.status.success() && found.is_none() {
        bail!("Update-Prüfung fehlgeschlagen (Exit-Code {:?})", out.status.code());
    }
    Ok(found)
}

/// Ein laufendes Fenster (Sitzung oder ID-Fenster).
pub struct Window {
    io: Io,
}

enum Io {
    Process { child: Child, stdin: Option<ChildStdin> },
    /// Android: Fenster der App, über die Brücke angesprochen.
    #[cfg(target_os = "android")]
    Bridge(u64),
}

impl Window {
    fn spawn(args: &[&str], events: mpsc::UnboundedSender<UiEvent>) -> Result<Self> {
        #[cfg(target_os = "android")]
        {
            return Ok(Self { io: Io::Bridge(crate::android::open_window(args, events)) });
        }
        #[allow(unreachable_code)]
        let mut child = ui_command()?
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("Fenster konnte nicht gestartet werden")?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("keine Ausgabe")?;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(ev) = parse_event(&line) else { continue };
                if events.send(ev).is_err() {
                    return;
                }
            }
            let _ = events.send(UiEvent::Closed);
        });
        Ok(Self { io: Io::Process { child, stdin } })
    }

    /// Sitzungsfenster mit Chat.
    pub fn session(viewer: &str, events: mpsc::UnboundedSender<UiEvent>) -> Result<Self> {
        Self::spawn(&["session", "--viewer", viewer], events)
    }

    /// Hauptfenster: ID, Einmal-Kennwort, Verbinden, Adressbuch, Einstellungen.
    pub fn home(device_id: &str, events: mpsc::UnboundedSender<UiEvent>) -> Result<Self> {
        Self::spawn(&["home", "--id", device_id], events)
    }

    /// Symbol im Infobereich (eigener Prozess mit Ereignisschleife).
    #[cfg(not(target_os = "android"))]
    pub fn tray(events: mpsc::UnboundedSender<UiEvent>) -> Result<Self> {
        Self::spawn(&["tray"], events)
    }

    pub async fn set_update(&mut self, info: &UpdateInfo) {
        self.send(&Line::Update(info.clone())).await;
    }

    async fn send(&mut self, line: &Line) {
        let stdin = match &mut self.io {
            Io::Process { stdin, .. } => stdin,
            #[cfg(target_os = "android")]
            Io::Bridge(id) => {
                crate::android::window_line(*id, line);
                return;
            }
        };
        let Some(pipe) = stdin.as_mut() else { return };
        let Ok(mut json) = serde_json::to_string(line) else { return };
        json.push('\n');
        if let Err(e) = pipe.write_all(json.as_bytes()).await {
            warn!("Fenster nicht erreichbar: {e}");
            *stdin = None;
        }
    }

    pub async fn chat(&mut self, text: &str) {
        self.send(&Line::Chat { text: text.to_string() }).await;
    }

    pub async fn set_otp(&mut self, password: &str) {
        self.send(&Line::Otp { password: password.to_string() }).await;
    }

    pub async fn set_online(&mut self, online: bool) {
        self.send(&Line::Status { online }).await;
    }

    pub async fn set_config(&mut self, config: UiConfig) {
        self.send(&Line::Config(config)).await;
    }

    /// Fenster in den Vordergrund holen.
    pub async fn raise(&mut self) {
        self.send(&Line::Raise).await;
    }

    pub async fn result(&mut self, ok: bool, message: impl Into<String>) {
        self.send(&Line::Result { ok, message: message.into() }).await;
    }

    /// Schließt das Fenster (stdin schließen, notfalls beenden).
    pub async fn close(self) {
        match self.io {
            Io::Process { mut child, stdin } => {
                drop(stdin);
                if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            }
            #[cfg(target_os = "android")]
            Io::Bridge(id) => crate::android::close_window(id),
        }
    }
}
