//! Remvia Agent.
//!
//! Verbindet sich mit dem Signaling-Server, wartet auf Sitzungsanfragen und
//! streamt den Bildschirm per WebRTC zum Viewer.
//!
//! Unterbefehle verwalten Kennwort und Einstellungen, siehe `--help`.

// Windows: kein Konsolenfenster beim Start per Doppelklick. Aus einer
// Konsole gestartet, gehen Ausgaben weiterhin dorthin (AttachConsole).
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use anyhow::{bail, Result};
#[cfg(windows)]
use anyhow::Context;
use clap::{Parser, Subcommand};
use remvia_agent::{
    auth::PasswordVerifier,
    config,
    service::{self, format_id, DEFAULT_SERVER},
    video::{SourceKind, VideoSettings},
};
use tracing_subscriber::EnvFilter;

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
        /// Server-Adresse, z. B. https://remote.example.org.
        #[arg(long)]
        server: Option<String>,
        /// Schließen des Hauptfensters minimiert in den Infobereich.
        #[arg(long)]
        close_to_tray: Option<bool>,
        /// Beim Start nur das Symbol im Infobereich anzeigen.
        #[arg(long)]
        start_minimized: Option<bool>,
        /// Regelmäßig nach neuen Versionen suchen.
        #[arg(long)]
        auto_update: Option<bool>,
        /// Bei der Anmeldung automatisch starten.
        #[arg(long)]
        autostart: Option<bool>,
    },
    /// Aktuelle Einstellungen anzeigen.
    Status,
    /// Windows-Dienst für unbeaufsichtigten Zugriff verwalten
    /// (Administratorrechte nötig).
    #[cfg(windows)]
    Service {
        #[command(subcommand)]
        action: ServiceCmd,
    },
    /// Intern: Helfer des Dienstes in der Konsolen-Sitzung.
    #[cfg(windows)]
    #[command(hide = true)]
    Helper,
}

#[cfg(windows)]
#[derive(Subcommand, Debug)]
enum ServiceCmd {
    /// Dienst einrichten und starten; übernimmt die Konfiguration dieses Benutzers.
    Install,
    /// Dienst stoppen und entfernen.
    Uninstall,
    /// Intern: wird vom Dienst-Steuermanager aufgerufen.
    #[command(hide = true)]
    Run,
}

#[derive(clap::Args, Debug)]
struct Args {
    /// Adresse des Servers, wie im Browser (z. B. https://remote.example.org;
    /// wss:// und ws:// gehen auch). Wird gespeichert und lässt sich danach
    /// im Hauptfenster ändern.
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

    /// Hardware-Encoder (H.264) deaktivieren und immer VP8 (Software) nutzen.
    #[arg(long)]
    software_encoder: bool,
}

fn main() -> Result<()> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    remvia_input::prepare_process();
    // Dienst und Helfer: stdin/stdout sind die Pipe bzw. ungenutzt, keine
    // Konsole anhängen. Sonst Ausgaben in die Konsole des Aufrufers.
    #[cfg(windows)]
    {
        let args: Vec<_> = std::env::args_os().skip(1).take(2).collect();
        let internal = args.first().is_some_and(|a| a == "helper")
            || (args.first().is_some_and(|a| a == "service") && args.get(1).is_some_and(|a| a == "run"));
        if !internal {
            remvia_input::attach_parent_console();
        }
    }
    // macOS hängt beim Start aus dem Finder teils `-psn_…` an.
    let cli = Cli::parse_from(std::env::args_os().filter(|a| !a.to_string_lossy().starts_with("-psn_")));

    #[cfg(windows)]
    match &cli.cmd {
        Some(Cmd::Service { action: ServiceCmd::Run }) => {
            // Erst die Ordner absichern, dann hineinschreiben.
            let dirs = remvia_agent::winsvc::prepare_dirs();
            init_logging(Some(remvia_agent::winsvc::log_dir().join("agent.log")));
            if let Err(e) = dirs {
                tracing::error!("{e:#}");
                return Err(e);
            }
            return remvia_agent::winsvc::run_dispatcher(windows_service_main);
        }
        Some(Cmd::Helper) => {
            init_logging(Some(remvia_agent::winsvc::log_dir().join("helper.log")));
            let rt = tokio::runtime::Runtime::new()?;
            let res = rt.block_on(remvia_agent::helper::run_process());
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
            return res;
        }
        _ => {}
    }
    init_logging(None);
    tokio::runtime::Runtime::new()?.block_on(async_main(cli))
}

const LOG_FILTER: &str = "info,webrtc=warn,rtc=warn,rtc_dtls=error,rtc_mdns=error";

/// Log nach stderr oder (Dienst, Helfer) in eine Datei; die vorige bleibt als `.1`.
fn init_logging(file: Option<PathBuf>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(LOG_FILTER));
    let file = file.and_then(|path| {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
        std::fs::File::create(&path).ok()
    });
    match file {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .init(),
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
}

/// Der Windows-Dienst: Konfiguration aus `%ProgramData%\Remvia`, Fenster
/// als angemeldeter Benutzer, Aufnahme über den Helfer.
#[cfg(windows)]
fn windows_service_main(ctx: remvia_win::service::ServiceContext) -> Result<()> {
    remvia_agent::winsvc::use_machine_config()?;
    let rt = tokio::runtime::Runtime::new()?;
    let remvia_win::service::ServiceContext { mut stop, session_changes } = ctx;
    let res = rt.block_on(async move {
        remvia_agent::winsvc::start(session_changes);
        let raise = std::sync::Arc::new(tokio::sync::Notify::new());
        if let Err(e) = remvia_agent::winsvc::listen_raise(raise.clone()) {
            tracing::warn!("Hauptfenster auf Anfrage zeigen: {e:#}");
        }
        let cfg = config::load_or_create()?;
        let opts = service::Options {
            server: None,
            ca_cert: None,
            video: VideoSettings {
                source: SourceKind::Screen,
                fps: 30,
                bitrate_kbps: 4000,
                max_width: 1920,
                control: true,
                codec: remvia_agent::encoder::preferred_codec(true),
            },
            // Fenster laufen als angemeldeter Benutzer (siehe winsvc).
            show_window: true,
            hostname: None,
            raise: Some(raise),
            force_show: false,
        };
        tokio::select! {
            res = service::run_service(cfg, opts) => res,
            _ = stop.wait_for(|s| *s) => {
                tracing::info!("Dienst wird gestoppt");
                Ok(())
            }
        }
    });
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    res
}

async fn async_main(cli: Cli) -> Result<()> {
    // Dienst einrichten/entfernen braucht keine (womöglich defekte) Konfiguration.
    #[cfg(windows)]
    match &cli.cmd {
        Some(Cmd::Service { action: ServiceCmd::Install }) => return remvia_agent::winsvc::install(),
        Some(Cmd::Service { action: ServiceCmd::Uninstall }) => return remvia_agent::winsvc::uninstall(),
        _ => {}
    }
    #[cfg(windows)]
    if cli.cmd.is_none() && remvia_agent::winsvc::service_running() {
        // Remvia läuft als Dienst; ein zweiter Agent mit derselben Geräte-ID
        // würde sich mit ihm um die Server-Verbindung streiten. Stattdessen
        // zeigt der Dienst sein Hauptfenster.
        tracing::info!("Remvia läuft als Dienst – dessen Hauptfenster wird angezeigt");
        if let Err(e) = remvia_agent::winsvc::signal_raise().await {
            tracing::warn!("{e:#}");
        }
        return Ok(());
    }
    #[cfg(windows)]
    if cli.cmd.is_some() && remvia_agent::winsvc::service_running() {
        // Verwaltungsbefehle wirken auf die Konfiguration des Dienstes.
        remvia_agent::winsvc::use_machine_config()
            .context("Konfiguration des Dienstes (Administratorrechte nötig)")?;
    }
    let mut cfg = config::load_or_create()?;
    if let Some(cmd) = cli.cmd {
        return manage(cmd, &mut cfg);
    }
    // Neustart nach einem Update: Der alte Agent beendet sich gerade, seine
    // Sperre kann noch kurz bestehen.
    let restarted = std::env::var_os(service::RESTART_ENV).is_some();
    if restarted {
        std::env::remove_var(service::RESTART_ENV);
    }
    // Nur ein Agent pro Benutzer; ein weiterer Start holt dessen Fenster nach vorn.
    let acquired = if restarted {
        remvia_agent::instance::acquire_wait(&cfg.device_id, std::time::Duration::from_secs(15)).await?
    } else {
        remvia_agent::instance::acquire(&cfg.device_id).await?
    };
    let instance = match acquired {
        Some(i) => i,
        None => {
            tracing::info!("Remvia läuft bereits – dessen Hauptfenster wird angezeigt");
            return Ok(());
        }
    };
    let args = cli.run;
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
        codec: remvia_agent::encoder::preferred_codec(!args.software_encoder),
    };
    let opts = service::Options {
        server: args.server,
        ca_cert: args.ca_cert,
        video,
        show_window: !args.no_window && service::has_display(),
        hostname: None,
        raise: Some(instance.raise.clone()),
        force_show: restarted,
    };
    let res = service::run_service(cfg, opts).await;
    drop(instance);
    res
}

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
        Cmd::Configure { confirm, clipboard, files, upload_dir, lan, server, close_to_tray, start_minimized, auto_update, autostart } => {
            if let Some(v) = autostart {
                remvia_agent::autostart::set_enabled(v)?;
            }
            let server_changed = match server {
                Some(s) => {
                    let s = service::normalize_server(&s)?;
                    let changed = cfg.server.as_deref() != Some(s.as_str());
                    cfg.server = Some(s);
                    changed
                }
                None => false,
            };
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
            if let Some(v) = close_to_tray {
                cfg.close_to_tray = v;
            }
            if let Some(v) = start_minimized {
                cfg.start_minimized = v;
            }
            if let Some(v) = auto_update {
                cfg.auto_update = v;
            }
            cfg.save()?;
            print_status(cfg);
            if server_changed {
                println!("Ein laufender Agent übernimmt den neuen Server erst nach einem Neustart.");
            }
        }
        Cmd::Status => print_status(cfg),
        #[cfg(windows)]
        Cmd::Service { .. } | Cmd::Helper => unreachable!("vorher behandelt"),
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
    println!("In Infobereich:       {}", yn(cfg.close_to_tray));
    println!("Minimiert starten:    {}", yn(cfg.start_minimized));
    println!("Nach Updates suchen:  {}", yn(cfg.auto_update));
    println!("Autostart:            {}", yn(remvia_agent::autostart::is_enabled()));
    println!("Server:               {}", service::server_display(cfg.server.as_deref().unwrap_or(DEFAULT_SERVER)));
    if let Ok(p) = config::config_path() {
        println!("Konfiguration:        {}", p.display());
    }
}

