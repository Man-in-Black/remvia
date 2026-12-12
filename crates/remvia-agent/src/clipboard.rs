//! Zwischenablage-Synchronisation (Text) über `arboard`.
//!
//! Unter Linux nutzt arboard das Wayland-Data-Control-Protokoll bzw. X11/
//! XWayland; so ist kein Fensterfokus nötig.

use std::sync::mpsc;
#[cfg(not(target_os = "android"))]
use std::{sync::mpsc::RecvTimeoutError, time::Duration};

use tokio::sync::mpsc::UnboundedSender;
#[cfg(not(target_os = "android"))]
use tracing::{debug, warn};

/// Größere Inhalte werden nicht synchronisiert.
const MAX_LEN: usize = 1024 * 1024;

#[cfg_attr(target_os = "android", allow(dead_code))]
enum Cmd {
    Set(String),
    Enable(bool),
}

pub struct ClipboardSync {
    tx: mpsc::Sender<Cmd>,
}

impl ClipboardSync {
    /// `changed` erhält lokale Änderungen, solange die Synchronisation aktiv ist.
    pub fn start(changed: UnboundedSender<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("remvia-clipboard".into())
            .spawn(move || run(rx, changed))
            .expect("Zwischenablage-Thread starten");
        Self { tx }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let _ = self.tx.send(Cmd::Enable(enabled));
    }

    /// Setzt die lokale Zwischenablage (vom Viewer).
    pub fn set(&self, text: String) {
        if text.len() <= MAX_LEN {
            let _ = self.tx.send(Cmd::Set(text));
        }
    }
}

/// Android: Apps im Hintergrund dürfen die Zwischenablage nicht lesen;
/// Text vom Viewer setzt die App.
#[cfg(target_os = "android")]
fn run(rx: mpsc::Receiver<Cmd>, _changed: UnboundedSender<String>) {
    while let Ok(cmd) = rx.recv() {
        if let Cmd::Set(text) = cmd {
            crate::android::set_clipboard(&text);
        }
    }
}

#[cfg(not(target_os = "android"))]
fn run(rx: mpsc::Receiver<Cmd>, changed: UnboundedSender<String>) {
    let mut cb = match arboard::Clipboard::new() {
        Ok(cb) => cb,
        Err(e) => {
            warn!("Zwischenablage nicht verfügbar: {e}");
            return;
        }
    };
    let mut enabled = false;
    let mut last: Option<String> = cb.get_text().ok();

    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Cmd::Set(text)) => {
                if let Err(e) = cb.set_text(text.clone()) {
                    warn!("Zwischenablage setzen: {e}");
                }
                last = Some(text);
            }
            Ok(Cmd::Enable(e)) => {
                enabled = e;
                debug!("Zwischenablage-Synchronisation: {e}");
                if e {
                    // Aktuellen Inhalt einmal übertragen.
                    if let Ok(t) = cb.get_text() {
                        if !t.is_empty() && t.len() <= MAX_LEN && changed.send(t.clone()).is_err() {
                            return;
                        }
                        last = Some(t);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if !enabled {
            continue;
        }
        if let Ok(t) = cb.get_text() {
            if last.as_deref() != Some(t.as_str()) {
                last = Some(t.clone());
                if t.len() <= MAX_LEN && changed.send(t).is_err() {
                    return;
                }
            }
        }
    }
}
