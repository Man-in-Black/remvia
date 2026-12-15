//! Brücke zur Android-App.
//!
//! Die App holt Nachrichten mit [`poll`] (JSON, ein Objekt je Nachricht) und
//! schickt Antworten mit [`send`]. Bilder der Bildschirmaufnahme
//! (MediaProjection) kommen über [`push_frame`].
//!
//! Nachrichten an die App (`t` = Typ):
//! - `open` `{id, args}`: Fenster öffnen; `args` wie bei `remvia-ui`
//!   (`["home", "--id", …]`, `["session", "--viewer", …]`)
//! - `line` `{id, line}`: Zeile an ein Fenster ([`remvia_proto::UiLine`])
//! - `close` `{id}`: Fenster schließen
//! - `confirm` `{id, viewer, code, timeout}`: Zugriff bestätigen lassen
//! - `capture_start` `{fps}` / `capture_stop`: Bildschirmaufnahme
//! - `input` `{ev}`: Eingabe ausführen ([`remvia_proto::InputEvent`])
//! - `clipboard` `{text}`: Zwischenablage setzen
//!
//! Nachrichten von der App:
//! - `line` `{id, line}`, `closed` `{id}`, `confirm` `{id, ok}`,
//!   `capture_error` `{message}`

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self as stdmpsc, Receiver, SyncSender, TrySendError},
        Condvar, LazyLock, Mutex,
    },
    time::Duration,
};

use remvia_proto::{InputEvent, UiLine};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use crate::{capture::RawFrame, convert::PixelLayout, ui::UiEvent};

/// Höchstens so viele Nachrichten puffern, falls die App nicht abholt.
const MAX_QUEUE: usize = 4096;

#[derive(Default)]
struct Bridge {
    queue: Mutex<VecDeque<String>>,
    ready: Condvar,
    windows: Mutex<HashMap<u64, mpsc::UnboundedSender<String>>>,
    confirms: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    /// Empfänger der Bilder der laufenden Aufnahme.
    frames: Mutex<Option<SyncSender<Result<RawFrame, String>>>>,
    next_id: AtomicU64,
}

static BRIDGE: LazyLock<Bridge> = LazyLock::new(Bridge::default);

fn emit(msg: Value) {
    let mut q = BRIDGE.queue.lock().unwrap();
    if q.len() >= MAX_QUEUE {
        q.pop_front();
    }
    q.push_back(msg.to_string());
    BRIDGE.ready.notify_one();
}

fn next_id() -> u64 {
    BRIDGE.next_id.fetch_add(1, Ordering::Relaxed) + 1
}

/// Nächste Nachricht an die App; wartet höchstens `timeout`.
pub fn poll(timeout: Duration) -> Option<String> {
    let q = BRIDGE.queue.lock().unwrap();
    let (mut q, _) = BRIDGE.ready.wait_timeout_while(q, timeout, |q| q.is_empty()).unwrap();
    q.pop_front()
}

/// Nachricht der App verarbeiten.
pub fn send(json: &str) {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        warn!("Ungültige Nachricht der App: {json}");
        return;
    };
    let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
    match v.get("t").and_then(Value::as_str).unwrap_or("") {
        "line" => {
            let Some(line) = v.get("line") else { return };
            if let Some(tx) = BRIDGE.windows.lock().unwrap().get(&id) {
                let _ = tx.send(line.to_string());
            }
        }
        "closed" => {
            BRIDGE.windows.lock().unwrap().remove(&id);
        }
        "confirm" => {
            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if let Some(tx) = BRIDGE.confirms.lock().unwrap().remove(&id) {
                let _ = tx.send(ok);
            }
        }
        "capture_error" => {
            let msg = v.get("message").and_then(Value::as_str).unwrap_or("Bildschirmaufnahme fehlgeschlagen");
            if let Some(tx) = BRIDGE.frames.lock().unwrap().as_ref() {
                let _ = tx.try_send(Err(msg.to_string()));
            }
        }
        other => debug!("Unbekannte Nachricht der App: {other}"),
    }
}

// ------------------------------------------------------------------ Fenster

pub(crate) fn open_window(args: &[&str], events: mpsc::UnboundedSender<UiEvent>) -> u64 {
    let id = next_id();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    BRIDGE.windows.lock().unwrap().insert(id, tx);
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if let Some(ev) = crate::ui::parse_event(&line) {
                if events.send(ev).is_err() {
                    return;
                }
            }
        }
        let _ = events.send(UiEvent::Closed);
    });
    emit(json!({ "t": "open", "id": id, "args": args }));
    id
}

pub(crate) fn window_line(id: u64, line: &UiLine) {
    emit(json!({ "t": "line", "id": id, "line": line }));
}

pub(crate) fn close_window(id: u64) {
    BRIDGE.windows.lock().unwrap().remove(&id);
    emit(json!({ "t": "close", "id": id }));
}

/// Fragt den Benutzer; ohne Antwort innerhalb von `timeout` abgelehnt.
pub(crate) async fn confirm(viewer: &str, code: &str, timeout: Duration) -> bool {
    let id = next_id();
    let (tx, rx) = oneshot::channel();
    BRIDGE.confirms.lock().unwrap().insert(id, tx);
    emit(json!({ "t": "confirm", "id": id, "viewer": viewer, "code": code, "timeout": timeout.as_secs() }));
    // Schließt die Anfrage in der App auch dann, wenn der Agent nicht mehr
    // auf die Antwort wartet (Future abgebrochen, z. B. Anmeldung per Kennwort).
    struct Close(u64);
    impl Drop for Close {
        fn drop(&mut self) {
            if BRIDGE.confirms.lock().unwrap().remove(&self.0).is_some() {
                emit(json!({ "t": "close", "id": self.0 }));
            }
        }
    }
    let _close = Close(id);
    matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(true)))
}

// ------------------------------------------------------------------ Aufnahme

/// Startet die Aufnahme in der App; Bilder kommen über den Empfänger.
pub(crate) fn start_capture(fps: u32) -> Receiver<Result<RawFrame, String>> {
    let (tx, rx) = stdmpsc::sync_channel(2);
    *BRIDGE.frames.lock().unwrap() = Some(tx);
    emit(json!({ "t": "capture_start", "fps": fps }));
    rx
}

pub(crate) fn stop_capture() {
    if BRIDGE.frames.lock().unwrap().take().is_some() {
        emit(json!({ "t": "capture_stop" }));
    }
}

/// Bild der App (RGBA, `stride` Bytes je Zeile). `false` = niemand nimmt
/// gerade Bilder an (die App kann die Aufnahme pausieren).
pub fn push_frame(data: &[u8], width: usize, height: usize, stride: usize) -> bool {
    let guard = BRIDGE.frames.lock().unwrap();
    let Some(tx) = guard.as_ref() else { return false };
    if width < 2 || height < 2 || stride < width * 4 || data.len() < stride * (height - 1) + width * 4 {
        return true;
    }
    // Mit Zeilen-Padding übernehmen (ImageReader hat oft breitere Zeilen).
    let frame = RawFrame { data: data.to_vec(), width, height, stride, layout: PixelLayout::RGBA };
    match tx.try_send(Ok(frame)) {
        Ok(()) | Err(TrySendError::Full(_)) => true,
        Err(TrySendError::Disconnected(_)) => false,
    }
}

pub(crate) fn input(ev: &InputEvent) {
    emit(json!({ "t": "input", "ev": ev }));
}

pub(crate) fn set_clipboard(text: &str) {
    emit(json!({ "t": "clipboard", "text": text }));
}

// ------------------------------------------------------------------ Start

/// Start-Optionen aus der App.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct StartOptions {
    /// Verzeichnis für `agent.json`.
    pub config_dir: String,
    /// Standard-Zielordner für hochgeladene Dateien.
    pub upload_dir: String,
    /// Startverzeichnis des Dateibrowsers.
    pub home_dir: String,
    /// Gerätename (z. B. „Pixel 8“).
    pub device_name: String,
    /// Server, falls noch keiner gespeichert ist.
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_bitrate")]
    pub bitrate_kbps: u32,
}

fn default_fps() -> u32 {
    20
}

fn default_bitrate() -> u32 {
    2500
}

static STARTED: std::sync::Once = std::sync::Once::new();

/// Startet den Agent-Dienst in einem eigenen Thread (nur einmal je Prozess).
pub fn start(opts: StartOptions) {
    STARTED.call_once(move || {
        std::thread::Builder::new()
            .name("remvia-agent".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => return warn!("Laufzeit: {e}"),
                };
                rt.block_on(async move {
                    crate::config::set_dirs(crate::config::Dirs {
                        config: opts.config_dir.into(),
                        upload: opts.upload_dir.into(),
                        home: opts.home_dir.into(),
                    });
                    let cfg = match crate::config::load_or_create() {
                        Ok(c) => c,
                        Err(e) => return warn!("Konfiguration: {e:#}"),
                    };
                    let video = crate::video::VideoSettings {
                        source: crate::video::SourceKind::Screen,
                        fps: opts.fps,
                        bitrate_kbps: opts.bitrate_kbps,
                        max_width: 0,
                        control: true,
                        codec: remvia_proto::VideoCodec::Vp8,
                    };
                    let service = crate::service::Options {
                        server: if cfg.server.is_none() { opts.server } else { None },
                        ca_cert: None,
                        video,
                        show_window: true,
                        hostname: Some(opts.device_name),
                        raise: None,
                        force_show: false,
                    };
                    if let Err(e) = crate::service::run_service(cfg, service).await {
                        warn!("Agent beendet: {e:#}");
                    }
                });
            })
            .expect("Agent-Thread starten");
    });
}
