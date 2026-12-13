//! Remvia-Oberfläche.
//!
//! Wird vom Agent als eigener Prozess gestartet (JSON-Zeilen über
//! stdin/stdout, siehe [`remvia_proto::UiLine`]):
//!
//! - `remvia-ui confirm --viewer NAME --code "123 456"` – Bestätigungsdialog.
//!   Exit-Code 0 = zugelassen, 1 = abgelehnt/Zeit abgelaufen.
//! - `remvia-ui session --viewer NAME` – Sitzungsfenster mit Chat.
//! - `remvia-ui home --id 123456789` – Hauptfenster: dieses Gerät,
//!   Verbinden, Adressbuch, Einstellungen.
//! - `remvia-ui tray` – Symbol im Infobereich.
//! - `remvia-ui check-update` – neueste Version auf GitHub prüfen.
//!
//! Und vom Hauptfenster:
//!
//! - `remvia-ui view --id 123456789 --server wss://…` – Viewer für ein
//!   anderes Gerät (WebRTC, Relay oder direkt im LAN).

mod dialogs;
mod home;
mod http;
mod store;
mod theme;
mod tray;
mod update;
mod view;

use std::{io::BufRead, time::Duration};

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "remvia-ui", version, about = "Remvia: Oberfläche")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Fragt, ob ein Fernzugriff zugelassen wird.
    Confirm {
        #[arg(long)]
        viewer: String,
        #[arg(long)]
        code: String,
        /// Sekunden bis zur automatischen Ablehnung.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Zeigt eine laufende Sitzung mit Chat an.
    Session {
        #[arg(long)]
        viewer: String,
    },
    /// Hauptfenster.
    Home {
        #[arg(long)]
        id: String,
    },
    /// Symbol im Infobereich.
    Tray,
    /// Nach einer neuen Version suchen (JSON-Zeile auf stdout).
    CheckUpdate,
    /// Mit einem anderen Gerät verbinden.
    View {
        /// Geräte-ID.
        #[arg(long)]
        id: String,
        /// Server (ws://, wss://, http://, https://) oder Gerät im LAN.
        #[arg(long)]
        server: String,
        /// Sofort über das Relay verbinden.
        #[arg(long)]
        relay: bool,
        /// Kennwort aus der ersten Zeile der Standardeingabe lesen.
        #[arg(long)]
        password_stdin: bool,
        /// Fenstertitel (Gerätename).
        #[arg(long)]
        title: Option<String>,
    },
}

fn main() {
    // TLS für den HTTP-Client (ring, wie im Agent).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args = Args::parse();
    let code = match args.cmd {
        Cmd::Confirm { viewer, code, timeout } => dialogs::run_confirm(viewer, code, Duration::from_secs(timeout)),
        Cmd::Session { viewer } => dialogs::run_session(viewer),
        Cmd::Home { id } => home::run(id),
        Cmd::Tray => tray::run(),
        Cmd::CheckUpdate => update::run_check(),
        Cmd::View { id, server, relay, password_stdin, title } => {
            let password = password_stdin.then(|| {
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                line.trim_end_matches(['\r', '\n']).to_string()
            });
            let server = store::ws_base(&server);
            let st = store::Store::load();
            let token = (st.api_base == store::http_base(&server)).then_some(st.token).flatten();
            view::run(view::Options {
                server,
                token,
                device_id: id.chars().filter(char::is_ascii_digit).collect(),
                relay,
                password: password.filter(|p| !p.is_empty()),
                title,
            })
        }
    };
    std::process::exit(code);
}
