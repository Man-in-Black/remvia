//! Windows-Dienstmodus (Installation „für alle Benutzer“).
//!
//! Der Dienst läuft als LocalSystem in Sitzung 0 und hält Server-Verbindung,
//! LAN und Sitzungen. Was in der Konsolen-Sitzung laufen muss, startet er
//! dort: den Helfer als SYSTEM für Bild, Eingaben und Zwischenablage
//! ([`crate::helper`], auch auf Sperr- und Anmeldebildschirm) und die
//! Fenster als angemeldeter Benutzer ([`crate::ui`]).
//!
//! Konfiguration und Logs liegen unter `%ProgramData%\Remvia`, nur für
//! SYSTEM und Administratoren zugänglich.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{info, warn};

use remvia_win::{console::Console, security, service::ServiceContext, spawn, token};

use crate::{
    config,
    remote::{HelperConn, HelperHost},
};

/// `%ProgramData%\Remvia`.
pub fn data_dir() -> PathBuf {
    remvia_win::folders::program_data().join("Remvia")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// Ordner anlegen bzw. prüfen und auf SYSTEM/Administratoren beschränken
/// (siehe `remvia_win::security::secure_dir`).
fn prepare_dir(dir: &Path) -> Result<()> {
    security::secure_dir(dir, security::ADMIN_ONLY_SDDL)
}

/// Daten- und Log-Ordner absichern – vor dem ersten Log-Eintrag des Dienstes.
pub fn prepare_dirs() -> Result<()> {
    prepare_dir(&data_dir())?;
    prepare_dir(&log_dir())
}

/// Läuft der Dienst? Dann darf kein zweiter Agent als Benutzer starten.
pub fn service_running() -> bool {
    remvia_win::service::is_running()
}

/// `remvia-agent service install`: übernimmt die Konfiguration des
/// aufrufenden Benutzers (Geräte-ID, Schlüssel, Kennwort, Server), falls
/// es noch keine rechnerweite gibt, und richtet den Dienst ein.
pub fn install() -> Result<()> {
    let dir = data_dir();
    prepare_dir(&dir)?;
    prepare_dir(&log_dir())?;
    let target = dir.join("agent.json");
    if !target.exists() {
        match config::config_path() {
            Ok(user) if user.exists() => {
                std::fs::copy(&user, &target)
                    .with_context(|| format!("{} nach {} kopieren", user.display(), target.display()))?;
                println!("Konfiguration übernommen: {}", user.display());
            }
            _ => println!("Keine Konfiguration des Benutzers gefunden – der Dienst legt eine neue an."),
        }
    }
    let exe = std::env::current_exe().context("Programmpfad")?;
    remvia_win::service::install(&exe)?;
    println!("Dienst „{}“ eingerichtet und gestartet.", remvia_win::service::NAME);
    Ok(())
}

pub fn uninstall() -> Result<()> {
    remvia_win::service::uninstall()?;
    println!("Dienst „{}“ entfernt.", remvia_win::service::NAME);
    Ok(())
}

/// Einstieg für `remvia-agent service run` (vom Dienst-Steuermanager).
pub fn run_dispatcher(main: fn(ServiceContext) -> Result<()>) -> Result<()> {
    remvia_win::service::run(main)
}

/// Konfiguration nach `%ProgramData%\Remvia` umlenken (vor dem Laden).
pub fn use_machine_config() -> Result<()> {
    let dir = data_dir();
    prepare_dir(&dir)?;
    config::set_dirs(config::Dirs { config: dir.clone(), upload: dir.join("Uploads"), home: dir });
    Ok(())
}

static CONSOLE: OnceLock<watch::Receiver<Console>> = OnceLock::new();

/// Aktive Konsolen-Sitzung (nur im Dienstmodus gesetzt).
pub fn console() -> Option<watch::Receiver<Console>> {
    CONSOLE.get().cloned()
}

/// Dienstmodus einrichten: Konsole beobachten und Bildschirmaufnahme über
/// den Helfer. Innerhalb der tokio-Laufzeit aufrufen.
pub fn start(ctx_sessions: tokio::sync::mpsc::UnboundedReceiver<()>) {
    let console = remvia_win::console::watch(Some(ctx_sessions));
    let _ = CONSOLE.set(console.clone());
    crate::remote::set_host(Arc::new(WinHost::new(console)));
}

/// Startet Helfer als SYSTEM in der Konsolen-Sitzung.
struct WinHost {
    console: watch::Receiver<Console>,
    generation: watch::Receiver<u64>,
}

impl WinHost {
    fn new(mut console: watch::Receiver<Console>) -> Self {
        // Neue Generation nur bei anderer Sitzung; An-/Abmelden innerhalb
        // derselben Sitzung (Anmeldebildschirm → Desktop) übersteht der Helfer.
        let (tx, generation) = watch::channel(0u64);
        let watched = console.clone();
        tokio::spawn(async move {
            let mut session = console.borrow_and_update().session;
            while console.changed().await.is_ok() {
                let now = console.borrow_and_update().session;
                if now != session {
                    session = now;
                    tx.send_modify(|g| *g += 1);
                }
            }
        });
        Self { console: watched, generation }
    }
}

#[async_trait::async_trait]
impl HelperHost for WinHost {
    async fn spawn(&self) -> Result<HelperConn> {
        let session = self.console.borrow().session.context("keine aktive Konsolen-Sitzung")?;
        let token = token::system_token_for_session(session)?;
        let exe = std::env::current_exe().context("Programmpfad")?;
        let spawned = spawn::spawn_as(&token, &exe, &["helper"], false).await?;
        info!("Helfer in Sitzung {session} gestartet (PID {})", spawned.child.pid);
        Ok(HelperConn {
            reader: Box::new(spawned.stdout),
            writer: Box::new(spawned.stdin),
            guard: Box::new(spawned.child),
        })
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.generation.clone()
    }

    fn available(&self) -> bool {
        self.console.borrow().session.is_some()
    }

    fn send_sas(&self) {
        tokio::task::spawn_blocking(|| match remvia_win::sas::send_sas() {
            Ok(()) => info!("Strg+Alt+Entf ausgelöst"),
            Err(e) => warn!("Strg+Alt+Entf: {e:#}"),
        });
    }
}

// ------------------------------------------------------------------ Fenster

/// Token des an der Konsole angemeldeten Benutzers.
pub fn console_user_token() -> Option<std::os::windows::io::OwnedHandle> {
    let session = console()?.borrow().session?;
    token::user_token(session)
}

/// Darf der Benutzer an der Konsole die Einstellungen des Dienstes ändern?
/// Nur Administratoren – sonst könnte jeder Benutzer ein dauerhaftes
/// Kennwort setzen und hätte Zugriff auf den ganzen Rechner.
pub fn console_user_is_admin() -> bool {
    console_user_token().is_some_and(|t| token::is_admin(&t))
}

/// Startet `remvia-ui args…` als angemeldeter Benutzer in der Konsolen-Sitzung.
pub async fn spawn_user_ui(args: &[&str]) -> Result<spawn::Spawned> {
    let token = console_user_token().context("Niemand am Gerät angemeldet")?;
    let exe = std::env::current_exe().context("Programmpfad")?.with_file_name("remvia-ui.exe");
    spawn::spawn_as(&token, &exe, args, true).await
}

/// Pipe, über die ein vom Benutzer gestarteter `remvia-agent.exe` den Dienst
/// bittet, das Hauptfenster zu zeigen.
const RAISE_PIPE: &str = r"\\.\pipe\remvia-service";
/// SYSTEM voll, interaktiv angemeldete Benutzer lesen/schreiben.
const RAISE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)";

/// Nimmt `raise`-Anfragen an und meldet sie über `raise`.
pub fn listen_raise(raise: Arc<tokio::sync::Notify>) -> Result<()> {
    use tokio::{
        io::AsyncReadExt,
        net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    };
    fn create(first: bool) -> std::io::Result<NamedPipeServer> {
        let mut sa = security::SecurityAttributes::from_sddl(RAISE_SDDL, false).map_err(std::io::Error::other)?;
        // SAFETY: `sa` lebt bis nach dem Aufruf.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .access_outbound(false)
                .create_with_security_attributes_raw(RAISE_PIPE, sa.as_mut_ptr().cast())
        }
    }
    let mut server = create(true).with_context(|| format!("{RAISE_PIPE} anlegen"))?;
    tokio::spawn(async move {
        loop {
            if server.connect().await.is_err() {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
            let mut client = std::mem::replace(
                &mut server,
                match create(false) {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("{RAISE_PIPE}: {e}");
                        return;
                    }
                },
            );
            let raise = raise.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 16];
                let read =
                    tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf)).await;
                if let Ok(Ok(n)) = read {
                    if buf[..n].starts_with(b"raise") {
                        raise.notify_one();
                    }
                }
            });
        }
    });
    Ok(())
}

/// Vom Benutzer gestarteter Agent: Hauptfenster über den Dienst zeigen.
pub async fn signal_raise() -> Result<()> {
    use tokio::{io::AsyncWriteExt, net::windows::named_pipe::ClientOptions};
    let mut client = ClientOptions::new().write(true).read(false).open(RAISE_PIPE).context("Dienst nicht erreichbar")?;
    client.write_all(b"raise\n").await?;
    Ok(())
}
