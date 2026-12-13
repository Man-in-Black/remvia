//! Beobachtet die Konsolen-Sitzung (physischer Bildschirm) und den dort
//! angemeldeten Benutzer.
//!
//! Sperren und Entsperren ändern die Sitzung nicht; Abmelden, Benutzerwechsel
//! und die erste Anmeldung nach dem Start (je nach Windows-Version) schon.

use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::token::{active_console_session, session_user};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Console {
    /// `None` während eines Wechsels.
    pub session: Option<u32>,
    /// Angemeldeter Benutzer; `None` am Anmeldebildschirm.
    pub user: Option<String>,
}

impl Console {
    pub fn current() -> Self {
        let session = active_console_session();
        Self { session, user: session.and_then(session_user) }
    }
}

/// Startet die Beobachtung. `wake` (Sitzungswechsel-Meldungen des Dienstes)
/// beschleunigt die Erkennung; sonst wird alle 2 s nachgesehen.
pub fn watch(mut wake: Option<mpsc::UnboundedReceiver<()>>) -> watch::Receiver<Console> {
    let (tx, rx) = watch::channel(Console::current());
    tokio::spawn(async move {
        loop {
            let notified = async {
                match &mut wake {
                    Some(w) => w.recv().await.is_some(),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                woke = notified => {
                    if !woke {
                        wake = None;
                    }
                    // Windows meldet den Wechsel, bevor er ganz vollzogen ist.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                _ = tx.closed() => return,
            }
            let now = tokio::task::spawn_blocking(Console::current).await.unwrap_or_default();
            tx.send_if_modified(|c| {
                if *c == now {
                    return false;
                }
                tracing::info!("Konsole: Sitzung {:?}, Benutzer {:?}", now.session, now.user);
                *c = now;
                true
            });
        }
    });
    rx
}
