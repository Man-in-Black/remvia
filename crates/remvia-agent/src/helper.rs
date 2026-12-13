//! Helfer im Windows-Dienstmodus: läuft als SYSTEM in der Konsolen-Sitzung,
//! nimmt den Bildschirm auf (auch Sperr- und Anmeldebildschirm), führt
//! Eingaben aus und synchronisiert die Zwischenablage. Der Dienst startet
//! ihn je Viewer-Sitzung und spricht über stdin/stdout mit ihm
//! ([`crate::ipc`]); endet die Verbindung, beendet sich der Helfer.

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use anyhow::Result;
use remvia_proto::InputEvent;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
};
use tracing::{debug, info, warn};

use crate::{
    clipboard::ClipboardSync,
    ipc::{self, FromHelper, Incoming, ToHelper},
    video::{Channels, ClipboardCommand, EncodedFrame, VideoCommand, VideoEvent, VideoPipeline},
};

pub struct Options {
    /// Strg+Alt+Entf abfangen und dem Dienst melden statt einzuspeisen.
    pub sas: bool,
}

enum Outgoing {
    Message(FromHelper),
    Frame(EncodedFrame),
}

/// Bedient eine Verbindung zum Dienst, bis sie endet.
pub async fn serve<R, W>(mut reader: R, mut writer: W, opts: Options) -> Result<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(8);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let res = match &msg {
                Outgoing::Message(m) => ipc::write_message(&mut writer, m).await,
                Outgoing::Frame(f) => ipc::write_frame(&mut writer, f).await,
            };
            if let Err(e) = res {
                debug!("Verbindung zum Dienst: {e}");
                return;
            }
        }
    });

    let settings = loop {
        match ipc::read::<_, ToHelper>(&mut reader).await? {
            Some(Incoming::Message(ToHelper::Start { settings })) => break settings,
            Some(_) => continue,
            None => return Ok(()),
        }
    };
    info!("Helfer: Aufnahme mit {} fps, {} kbit/s", settings.fps, settings.bitrate_kbps);

    let (frames_tx, mut frames_rx) = mpsc::channel::<EncodedFrame>(4);
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<VideoEvent>();
    let keyframe = Arc::new(AtomicBool::new(true));
    let _pipeline = VideoPipeline::start_local(
        settings,
        Channels { frames: frames_tx, input: input_rx, commands: cmd_rx, events: ev_tx.clone(), keyframe: keyframe.clone() },
    );

    // Bilder und Meldungen der Pipeline an den Dienst.
    let out = out_tx.clone();
    tokio::spawn(async move {
        while let Some(f) = frames_rx.recv().await {
            if out.send(Outgoing::Frame(f)).await.is_err() {
                return;
            }
        }
    });
    let out = out_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            if out.send(Outgoing::Message(FromHelper::Event(ev))).await.is_err() {
                return;
            }
        }
    });

    let mut clipboard: Option<ClipboardSync> = None;
    let mut sas = SasFilter::default();
    while let Some(msg) = ipc::read::<_, ToHelper>(&mut reader).await? {
        match msg {
            Incoming::Message(ToHelper::Command(VideoCommand::Clipboard(c))) => match c {
                ClipboardCommand::Start => {
                    if clipboard.is_none() {
                        let (tx, mut rx) = mpsc::unbounded_channel();
                        clipboard = Some(ClipboardSync::start(tx));
                        let events = ev_tx.clone();
                        tokio::spawn(async move {
                            while let Some(t) = rx.recv().await {
                                if events.send(VideoEvent::Clipboard(t)).is_err() {
                                    return;
                                }
                            }
                        });
                    }
                }
                ClipboardCommand::Enable(e) => {
                    if let Some(cb) = &clipboard {
                        cb.set_enabled(e);
                    }
                }
                ClipboardCommand::Set(t) => {
                    if let Some(cb) = &clipboard {
                        cb.set(t);
                    }
                }
            },
            Incoming::Message(ToHelper::Command(cmd)) => {
                let _ = cmd_tx.send(cmd);
            }
            Incoming::Message(ToHelper::Input(ev)) => {
                match if opts.sas { sas.check(&ev) } else { Sas::Pass } {
                    Sas::Pass => {
                        let _ = input_tx.send(ev);
                    }
                    Sas::Trigger => {
                        info!("Strg+Alt+Entf angefordert");
                        let _ = out_tx.send(Outgoing::Message(FromHelper::Sas)).await;
                    }
                    Sas::Swallow => {}
                }
            }
            Incoming::Message(ToHelper::Keyframe) => keyframe.store(true, Ordering::Relaxed),
            Incoming::Message(ToHelper::Start { .. }) => warn!("Helfer: Aufnahme läuft schon"),
            Incoming::Frame(_) => warn!("Helfer: unerwartetes Videobild"),
        }
    }
    info!("Helfer: Verbindung zum Dienst beendet");
    drop(out_tx);
    writer_task.abort();
    Ok(())
}

/// Erkennt Strg+Alt+Entf in den Tastenereignissen. Die Entf-Taste (Drücken
/// und Loslassen) wird dann verschluckt, Strg und Alt gehen normal durch.
#[derive(Default)]
struct SasFilter {
    held: HashSet<String>,
    swallow_up: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Sas {
    /// Normal einspeisen.
    Pass,
    /// Strg+Alt+Entf auslösen (Entf nicht einspeisen).
    Trigger,
    /// Loslassen von Entf nach dem Auslösen: verschlucken.
    Swallow,
}

impl SasFilter {
    fn check(&mut self, ev: &InputEvent) -> Sas {
        let InputEvent::Key { code, down } = ev else { return Sas::Pass };
        match code.as_str() {
            "ControlLeft" | "ControlRight" | "AltLeft" | "AltRight" => {
                if *down {
                    self.held.insert(code.clone());
                } else {
                    self.held.remove(code);
                }
                Sas::Pass
            }
            "Delete" if *down => {
                let ctrl = self.held.iter().any(|k| k.starts_with("Control"));
                let alt = self.held.iter().any(|k| k.starts_with("Alt"));
                self.swallow_up = ctrl && alt;
                if self.swallow_up {
                    Sas::Trigger
                } else {
                    Sas::Pass
                }
            }
            "Delete" if std::mem::take(&mut self.swallow_up) => Sas::Swallow,
            _ => Sas::Pass,
        }
    }
}

/// Einstieg für `remvia-agent helper`: stdin/stdout sind die Pipe zum Dienst.
pub async fn run_process() -> Result<()> {
    #[cfg(windows)]
    crate::capture::use_system_capture();
    serve(tokio::io::stdin(), tokio::io::stdout(), Options { sas: cfg!(windows) }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &str, down: bool) -> InputEvent {
        InputEvent::Key { code: code.into(), down }
    }

    #[test]
    fn erkennt_strg_alt_entf() {
        let mut f = SasFilter::default();
        assert_eq!(f.check(&key("ControlLeft", true)), Sas::Pass);
        assert_eq!(f.check(&key("AltLeft", true)), Sas::Pass);
        assert_eq!(f.check(&key("Delete", true)), Sas::Trigger);
        assert_eq!(f.check(&key("Delete", false)), Sas::Swallow);
        assert_eq!(f.check(&key("AltLeft", false)), Sas::Pass);
        assert_eq!(f.check(&key("ControlLeft", false)), Sas::Pass);
        // Entf allein geht durch.
        assert_eq!(f.check(&key("Delete", true)), Sas::Pass);
        assert_eq!(f.check(&key("Delete", false)), Sas::Pass);
        // Nur Strg+Entf auch.
        assert_eq!(f.check(&key("ControlRight", true)), Sas::Pass);
        assert_eq!(f.check(&key("Delete", true)), Sas::Pass);
    }
}
