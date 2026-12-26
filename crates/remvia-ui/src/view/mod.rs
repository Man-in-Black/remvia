//! Nativer Viewer: dieselben Funktionen wie die Web-App – Bild, Maus und
//! Tastatur, Monitore (inkl. „Alle“), Sondertasten, Qualität,
//! Zwischenablage, Dateien, Chat – per WebRTC oder Relay.

mod keys;

use remvia_client::{decode, net};

use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{BufWriter, Read, Write},
    path::PathBuf,
    sync::{mpsc as stdmpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32};
use remvia_core::auth::{derive_key, password_response, security_code};
use remvia_proto::{
    auth_message, AgentControl, DirEntry, FileMessage, InputEvent, MonitorInfo, MouseButton, ViewerControl,
    ALL_MONITORS, FILE_CHUNK_SIZE,
};

use crate::{
    store::{self, Store},
    theme::{self, Kind},
};
use net::{FileOut, NetCmd, NetEvent};

pub struct Options {
    pub server: String,
    pub token: Option<String>,
    pub device_id: String,
    pub relay: bool,
    pub password: Option<String>,
    pub title: Option<String>,
}

pub fn run(opts: Options) -> i32 {
    let native = eframe::NativeOptions {
        viewport: theme::viewport(&format!("Remvia – {}", store::format_id(&opts.device_id)), [1280.0, 800.0])
            .with_min_inner_size([560.0, 360.0]),
        // Strg+C/X/V nicht von egui-winit abfangen lassen: das verschluckt Strg+V
        // bei leerer/nicht-textueller lokaler Zwischenablage und verliert die
        // exakte Tastenreihenfolge. Lokale Textfelder bekommen die Kürzel gezielt
        // in `forward_local_clipboard_shortcuts`.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let res = eframe::run_native("remvia-viewer", native, Box::new(move |cc| Ok(Box::new(Viewer::new(cc, opts)))));
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Viewer konnte nicht gestartet werden: {e}");
            2
        }
    }
}

// ------------------------------------------------------------------ Zustand

#[derive(PartialEq)]
enum Auth {
    /// Warte auf die Challenge des Geräts.
    Waiting,
    /// Kennwort eingeben (mit optionalem Hinweis).
    Password(Option<String>),
    Checking,
    Confirming,
    Done,
}

#[derive(PartialEq, Clone, Copy)]
enum Panel {
    None,
    Chat,
    Files,
}

struct Challenge {
    nonce: String,
    salt: Option<String>,
    iterations: u32,
    password: bool,
    confirm: bool,
    unattended: bool,
}

struct Download {
    id: u32,
    name: String,
    path: PathBuf,
    out: BufWriter<File>,
    size: u64,
    received: u64,
}

struct Transfer {
    text: String,
    progress: Option<f32>,
    error: bool,
}

struct SessionInfo {
    monitors: Vec<MonitorInfo>,
    monitor: u32,
    control: bool,
    clipboard: bool,
    files: bool,
    codec: remvia_proto::VideoCodec,
    resolution_change: bool,
    audio: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MonitorChoice {
    Single(u32),
    AllOneWindow,
    AllMultiWindow,
}

/// Ausschnitt eines einzelnen Monitors auf der `ALL_MONITORS`-Leinwand.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MonitorSlice {
    index: u32,
    uv: egui::Rect,
    size: egui::Vec2,
}

/// Vollbild- und Leisten-Zustand eines zusätzlichen Monitor-Fensters.
#[derive(Default)]
struct ExtraWindow {
    fullscreen: bool,
    bar_rect: Option<egui::Rect>,
    fullscreen_since: Option<Instant>,
}

const FULL_UV: egui::Rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));

/// Berechnet die UV-Ausschnitte aller Monitore auf der zusammengesetzten
/// `ALL_MONITORS`-Leinwand (identisch zu `remvia_agent::capture::composite::Layout`).
fn composite_slices(monitors: &[MonitorInfo]) -> Vec<MonitorSlice> {
    if monitors.is_empty() {
        return Vec::new();
    }
    let raw: Vec<(u32, i64, i64, i64, i64)> = monitors
        .iter()
        .map(|m| {
            let w = if m.width > 0 { m.width as i64 } else { 1920 };
            let h = if m.height > 0 { m.height as i64 } else { 1080 };
            (m.index, m.x as i64, m.y as i64, w, h)
        })
        .collect();
    let min_x = raw.iter().map(|r| r.1).min().unwrap_or(0);
    let min_y = raw.iter().map(|r| r.2).min().unwrap_or(0);
    let shifted: Vec<(u32, usize, usize, usize, usize)> = raw
        .iter()
        .map(|&(idx, x, y, w, h)| (idx, (x - min_x) as usize, (y - min_y) as usize, w as usize, h as usize))
        .collect();
    let canvas_w = shifted.iter().map(|r| r.1 + r.3).max().unwrap_or(2).max(2).next_multiple_of(2) as f32;
    let canvas_h = shifted.iter().map(|r| r.2 + r.4).max().unwrap_or(2).max(2).next_multiple_of(2) as f32;
    shifted
        .into_iter()
        .map(|(index, x, y, w, h)| MonitorSlice {
            index,
            uv: egui::Rect::from_min_max(
                egui::pos2(x as f32 / canvas_w, y as f32 / canvas_h),
                egui::pos2((x + w) as f32 / canvas_w, (y + h) as f32 / canvas_h),
            ),
            size: egui::vec2(w as f32, h as f32),
        })
        .collect()
}

/// Rechnet normierte Koordinaten (0..1) innerhalb eines Monitor-Ausschnitts
/// in normierte Gesamtkoordinaten (0..1) der `ALL_MONITORS`-Leinwand um.
fn map_uv(uv: egui::Rect, lx: f32, ly: f32) -> (f32, f32) {
    (
        (uv.min.x + lx.clamp(0.0, 1.0) * uv.width()).clamp(0.0, 1.0),
        (uv.min.y + ly.clamp(0.0, 1.0) * uv.height()).clamp(0.0, 1.0),
    )
}

fn monitor_label(m: &MonitorInfo) -> String {
    if m.width > 0 && m.height > 0 {
        format!("{} ({}×{})", m.name, m.width, m.height)
    } else {
        m.name.clone()
    }
}

fn extra_window_size(size: egui::Vec2) -> [f32; 2] {
    let max_w = 1280.0f32;
    let max_h = 800.0f32;
    if size.x <= 0.0 || size.y <= 0.0 {
        return [max_w, max_h];
    }
    let scale = (max_w / size.x).min(max_h / size.y).min(1.0);
    [(size.x * scale).max(480.0), (size.y * scale).max(320.0)]
}

const QUALITY: [(&str, u32, u32); 3] = [("Ausgewogen", 30, 4000), ("Beste Qualität", 30, 10000), ("Niedrige Bandbreite", 15, 800)];
const COMBOS: [(&str, &[&str]); 7] = [
    ("Strg+Alt+Entf", &["ControlLeft", "AltLeft", "Delete"]),
    ("Super / Windows", &["MetaLeft"]),
    ("Alt+Tab", &["AltLeft", "Tab"]),
    ("Alt+F4", &["AltLeft", "F4"]),
    ("Strg+Esc", &["ControlLeft", "Escape"]),
    ("Druck", &["PrintScreen"]),
    ("F11", &["F11"]),
];

/// So lange steht der Hinweis nach dem Wechsel ins Vollbild.
const FULLSCREEN_HINT: Duration = Duration::from_secs(3);

pub struct Viewer {
    ctx: egui::Context,
    opts: Options,
    store: Store,
    net: net::Handle,
    events: stdmpsc::Receiver<NetEvent>,
    // Video
    video_tx: stdmpsc::SyncSender<(remvia_proto::VideoCodec, bytes::Bytes, bool)>,
    frame: Arc<Mutex<Option<decode::Rgba>>>,
    texture: Option<egui::TextureHandle>,
    image_size: [usize; 2],
    fps_frames: u32,
    fps: u32,
    fps_t: Instant,
    // Sitzung
    hostname: String,
    status: String,
    closed: Option<String>,
    fingerprints: Option<(String, String)>,
    secure_how: &'static str,
    code: String,
    challenge: Option<Challenge>,
    auth: Auth,
    password: String,
    remember: bool,
    /// Kennwort, dessen Schlüssel nach erfolgreicher Anmeldung gemerkt wird.
    pending_key: Option<(String, u32, [u8; 32])>,
    key_rx: stdmpsc::Receiver<(String, u32, [u8; 32])>,
    key_tx: stdmpsc::Sender<(String, u32, [u8; 32])>,
    info: Option<SessionInfo>,
    quality: usize,
    realtime: bool,
    audio_on: bool,
    audio_player: Option<remvia_client::audio::AudioPlayer>,
    pointer_lock: bool,
    // Eingaben
    capture: bool,
    /// Ziel ist Android: druckbare Zeichen als Text statt als Tastencode.
    android: bool,
    pressed: HashSet<&'static str>,
    last_pos: Option<(f32, f32)>,
    /// Lokalen Mauszeiger über dem Bild zeigen (sofortige Rückmeldung,
    /// der Zeiger im Bild kommt erst mit dem Video).
    local_cursor: bool,
    // Vollbild
    fullscreen: bool,
    /// Eingeblendete Werkzeugleiste im Vollbild (Fläche des letzten Bildes).
    bar_rect: Option<egui::Rect>,
    fullscreen_since: Option<Instant>,
    // Mehrere Fenster („Alle Monitore (eigene Fenster)“)
    multi_window: bool,
    extra_windows: BTreeMap<u32, ExtraWindow>,
    awaiting_monitor_frame: bool,
    last_title: String,
    // Zwischenablage
    clip_sync: bool,
    clipboard: Option<arboard::Clipboard>,
    clip_last: Option<String>,
    clip_check: Instant,
    // Seitenleiste
    panel: Panel,
    chat: Vec<(bool, String)>,
    chat_input: String,
    unread: usize,
    dir: Option<(String, Option<String>, Vec<DirEntry>)>,
    upload_path: String,
    download: Option<Download>,
    transfers: Vec<Transfer>,
    next_id: u32,
    uploads: Arc<Mutex<Vec<(u32, String)>>>,
}

impl Viewer {
    fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        theme::install(&cc.egui_ctx);
        // Strg+Plus / Strg+Minus / Strg+0 an das ferne Gerät statt an den egui-Zoom.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let ctx = cc.egui_ctx.clone();
        let (ev_tx, events) = stdmpsc::channel();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        let net = net::start(
            net::Params {
                server: opts.server.clone(),
                token: opts.token.clone(),
                device_id: opts.device_id.clone(),
                relay: opts.relay,
            },
            ev_tx,
            notify.clone(),
        );

        // Decoder-Thread (kleine Warteschlange für minimale Latenz)
        let (video_tx, video_rx) = stdmpsc::sync_channel::<(remvia_proto::VideoCodec, bytes::Bytes, bool)>(2);
        let frame = Arc::new(Mutex::new(None));
        {
            let frame = frame.clone();
            let cmds = net.cmds.clone();
            let notify = notify.clone();
            std::thread::Builder::new()
                .name("remvia-decode".into())
                .spawn(move || {
                    let mut dec: Option<decode::VideoDecoder> = None;
                    let mut need_key = true;
                    while let Ok((codec, data, key)) = video_rx.recv() {
                        if dec.as_ref().is_none_or(|d| d.codec() != codec) {
                            match decode::VideoDecoder::new(codec) {
                                Ok(d) => {
                                    dec = Some(d);
                                    need_key = true;
                                }
                                Err(e) => {
                                    eprintln!("{e:#}");
                                    continue;
                                }
                            }
                        }
                        if need_key && !key {
                            let _ = cmds.send(NetCmd::KeyframeRequest);
                            continue;
                        }
                        match dec.as_mut().unwrap().decode(&data) {
                            Ok(Some(img)) => {
                                need_key = false;
                                *frame.lock().unwrap() = Some(img);
                                notify();
                            }
                            Ok(None) => {}
                            Err(_) => {
                                need_key = true;
                                let _ = cmds.send(NetCmd::KeyframeRequest);
                            }
                        }
                    }
                })
                .expect("Decoder-Thread");
        }

        let store = Store::load();
        let (key_tx, key_rx) = stdmpsc::channel();
        Self {
            ctx: cc.egui_ctx.clone(),
            remember: true,
            quality: 0,
            realtime: false,
            audio_on: false,
            audio_player: None,
            pointer_lock: false,
            hostname: opts.title.clone().unwrap_or_default(),
            opts,
            store,
            net,
            events,
            video_tx,
            frame,
            texture: None,
            image_size: [0, 0],
            fps_frames: 0,
            fps: 0,
            fps_t: Instant::now(),
            status: "Verbinde …".into(),
            closed: None,
            fingerprints: None,
            secure_how: "",
            code: String::new(),
            challenge: None,
            auth: Auth::Waiting,
            password: String::new(),
            pending_key: None,
            key_rx,
            key_tx,
            info: None,
            capture: true,
            android: false,
            pressed: HashSet::new(),
            last_pos: None,
            local_cursor: true,
            fullscreen: false,
            bar_rect: None,
            fullscreen_since: None,
            multi_window: false,
            extra_windows: BTreeMap::new(),
            awaiting_monitor_frame: false,
            last_title: String::new(),
            clip_sync: false,
            clipboard: arboard::Clipboard::new().ok(),
            clip_last: None,
            clip_check: Instant::now(),
            panel: Panel::None,
            chat: vec![],
            chat_input: String::new(),
            unread: 0,
            dir: None,
            upload_path: String::new(),
            download: None,
            transfers: vec![],
            next_id: 1,
            uploads: Arc::new(Mutex::new(vec![])),
        }
    }

    fn ctrl(&self, msg: &ViewerControl) {
        if let Ok(t) = serde_json::to_string(msg) {
            let _ = self.net.cmds.send(NetCmd::Control(t));
        }
    }

    fn input(&self, ev: &InputEvent) {
        if self.auth != Auth::Done || !self.info.as_ref().is_some_and(|i| i.control) {
            return;
        }
        if let Ok(t) = serde_json::to_string(ev) {
            let _ = self.net.cmds.send(NetCmd::Input(t));
        }
    }

    fn input_fast(&self, ev: &InputEvent) {
        if self.auth != Auth::Done || !self.info.as_ref().is_some_and(|i| i.control) {
            return;
        }
        if let Ok(t) = serde_json::to_string(ev) {
            let _ = self.net.cmds.send(NetCmd::InputFast(t));
        }
    }

    fn set_audio(&mut self, enabled: bool) {
        if enabled {
            if self.audio_player.is_none() {
                match remvia_client::audio::AudioPlayer::start() {
                    Ok(p) => self.audio_player = Some(p),
                    Err(e) => {
                        eprintln!("[viewer] Audio-Wiedergabe fehlgeschlagen: {e:#}");
                        self.status = format!("Audio nicht verfügbar: {e}");
                        self.audio_on = false;
                        return;
                    }
                }
            }
            self.audio_on = true;
        } else {
            self.audio_on = false;
            self.audio_player = None;
        }
        self.ctrl(&ViewerControl::SetAudio { enabled: self.audio_on });
    }

    fn set_realtime(&mut self, enabled: bool) {
        self.realtime = enabled;
        self.ctrl(&ViewerControl::SetRealtime { enabled });
        if enabled && self.info.as_ref().is_some_and(|i| i.audio) && !self.audio_on {
            self.set_audio(true);
        }
    }

    fn set_pointer_lock(&mut self, ctx: &egui::Context, enabled: bool) {
        if self.pointer_lock == enabled {
            return;
        }
        self.pointer_lock = enabled;
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(if enabled {
            egui::CursorGrab::Locked
        } else {
            egui::CursorGrab::None
        }));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!enabled));
        if enabled {
            self.capture = true;
        }
    }

    fn key(&mut self, code: &'static str, down: bool) {
        if down {
            self.pressed.insert(code);
        } else if !self.pressed.remove(code) {
            return;
        }
        self.input(&InputEvent::Key { code: code.into(), down });
    }

    fn release_all(&mut self) {
        for code in std::mem::take(&mut self.pressed) {
            self.input(&InputEvent::Key { code: code.into(), down: false });
        }
    }

    fn viewer_name(&self) -> String {
        let n = self.store.viewer_name.trim();
        if !n.is_empty() {
            return n.to_string();
        }
        self.store.username.clone().unwrap_or_else(|| "Techniker".into())
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let on = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        self.fullscreen_since = on.then(Instant::now);
        self.bar_rect = None;
    }

    /// Im Vollbild erscheint die Werkzeugleiste, wenn die Maus an den oberen
    /// Rand stößt, und bleibt, solange sie darüber ist oder ein Menü offen ist.
    fn bar_wanted_for(ctx: &egui::Context, bar_rect: Option<egui::Rect>) -> bool {
        let pos = ctx.input(|i| i.pointer.latest_pos());
        let top = ctx.content_rect().top();
        pos.is_some_and(|p| p.y <= top + 2.0 || bar_rect.is_some_and(|r| r.expand(8.0).contains(p)))
            || (bar_rect.is_some() && egui::Popup::is_any_open(ctx))
    }

    fn sync_extra_windows(&mut self, reopen_all: bool) {
        let Some(info) = &self.info else {
            self.multi_window = false;
            self.extra_windows.clear();
            return;
        };
        if info.monitors.len() < 2 {
            self.multi_window = false;
            self.extra_windows.clear();
            return;
        }
        let valid: HashSet<u32> = info.monitors.iter().skip(1).map(|m| m.index).collect();
        self.extra_windows.retain(|idx, _| valid.contains(idx));
        if reopen_all {
            for m in info.monitors.iter().skip(1) {
                self.extra_windows.entry(m.index).or_default();
            }
        }
        if self.extra_windows.is_empty() {
            self.multi_window = false;
        }
    }

    fn enter_multi_window(&mut self) {
        let Some(info) = &self.info else { return };
        if info.monitors.len() < 2 {
            return;
        }
        let need_switch = info.monitor != ALL_MONITORS;
        self.multi_window = true;
        self.sync_extra_windows(true);
        if need_switch {
            self.awaiting_monitor_frame = true;
            self.ctrl(&ViewerControl::SelectMonitor { index: ALL_MONITORS });
        }
    }

    fn exit_multi_window(&mut self) {
        self.multi_window = false;
        self.extra_windows.clear();
    }

    fn update_main_title(&mut self, ctx: &egui::Context) {
        let base = if self.hostname.is_empty() {
            format!("Remvia – {}", store::format_id(&self.opts.device_id))
        } else {
            format!("Remvia – {} ({})", self.hostname, store::format_id(&self.opts.device_id))
        };
        let title = if self.multi_window {
            if let Some(first) = self.info.as_ref().and_then(|i| i.monitors.first()) {
                format!("{base} · {}", first.name)
            } else {
                base
            }
        } else {
            base
        };
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    // -------------------------------------------------------------- Netzwerk-Ereignisse

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                NetEvent::Status(s) => self.status = s,
                NetEvent::Started { hostname, os } => {
                    self.hostname = hostname;
                    self.android = os == remvia_proto::Os::Android;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                        "Remvia – {} ({})",
                        self.hostname,
                        store::format_id(&self.opts.device_id)
                    )));
                }
                NetEvent::Secure { agent_fp, viewer_fp, how } => {
                    self.code = security_code(&agent_fp, &viewer_fp);
                    self.fingerprints = Some((agent_fp, viewer_fp));
                    self.secure_how = how;
                    self.status = "Anmeldung …".into();
                }
                NetEvent::Control(m) => self.on_control(m, ctx),
                NetEvent::FileText(m) => self.on_file_text(m),
                NetEvent::FileData(d) => self.on_file_data(&d),
                NetEvent::Video { codec, data, keyframe } => {
                    if self.video_tx.try_send((codec, data, keyframe)).is_err() {
                        let _ = self.net.cmds.send(NetCmd::KeyframeRequest);
                    }
                }
                NetEvent::Audio(pkt) => {
                    if let Some(p) = &self.audio_player {
                        p.push(pkt);
                    }
                }
                NetEvent::Closed(reason) => {
                    eprintln!("[viewer] Sitzung beendet: {reason}");
                    self.release_all();
                    self.set_pointer_lock(ctx, false);
                    self.audio_player = None;
                    self.audio_on = false;
                    self.exit_multi_window();
                    self.closed = Some(reason);
                }
            }
        }
        // Schlüssel aus der Kennwort-Ableitung (Hintergrund-Thread)
        while let Ok((salt, iterations, key)) = self.key_rx.try_recv() {
            self.send_password_key(&salt, iterations, key);
        }
    }

    fn on_control(&mut self, msg: AgentControl, ctx: &egui::Context) {
        match msg {
            AgentControl::AuthChallenge { nonce, salt, iterations, password, confirm, unattended } => {
                self.challenge = Some(Challenge { nonce, salt, iterations, password, confirm, unattended });
                self.begin_auth();
            }
            AgentControl::AuthResult { ok: true, .. } => {
                self.auth = Auth::Done;
                self.status = "Warte auf Bild …".into();
                if let Some((salt, iterations, key)) = self.pending_key.take() {
                    if self.remember {
                        self.store.keys.insert(
                            self.opts.device_id.clone(),
                            store::SavedKey { salt, iterations, key: hex::encode(key) },
                        );
                    }
                }
                self.store.add_recent(&self.opts.device_id, &self.hostname);
                self.store.save();
            }
            AgentControl::AuthResult { ok: false, message } => {
                // Gemerkter Schlüssel passt nicht mehr → vergessen.
                if self.pending_key.take().is_some() && self.store.keys.remove(&self.opts.device_id).is_some() {
                    self.store.save();
                }
                let can_pw = self.challenge.as_ref().is_some_and(|c| c.password);
                if can_pw {
                    self.auth = Auth::Password(message);
                } else {
                    self.auth = Auth::Waiting;
                    self.closed = Some(message.unwrap_or_else(|| "Zugriff verweigert".into()));
                }
            }
            AgentControl::SessionInfo { monitors, monitor, control, clipboard, files, codec, resolution_change, audio } => {
                let was_multi = self.multi_window;
                self.info = Some(SessionInfo { monitors, monitor, control, clipboard, files, codec, resolution_change, audio });
                if was_multi {
                    self.sync_extra_windows(true);
                }
                let (_, fps, kbps) = QUALITY[self.quality];
                if self.quality != 0 {
                    self.ctrl(&ViewerControl::SetQuality { fps, bitrate_kbps: kbps });
                }
            }
            AgentControl::MonitorChanged { index } => {
                if let Some(i) = &mut self.info {
                    i.monitor = index;
                }
                if index != ALL_MONITORS {
                    self.exit_multi_window();
                }
                self.awaiting_monitor_frame = true;
            }
            AgentControl::Clipboard { text } => {
                if self.clip_sync {
                    if let Some(cb) = &mut self.clipboard {
                        let _ = cb.set_text(text.clone());
                    }
                    self.clip_last = Some(text);
                }
            }
            AgentControl::Chat { text } => {
                self.chat.push((false, text));
                if self.panel != Panel::Chat {
                    self.unread += 1;
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            }
            AgentControl::DirListing { path, parent, entries } => self.dir = Some((path, parent, entries)),
            AgentControl::SessionEnded { reason } => self.closed = Some(reason),
            AgentControl::Error { message } => self.transfers.push(Transfer { text: message, progress: None, error: true }),
        }
    }

    // -------------------------------------------------------------- Anmeldung

    fn begin_auth(&mut self) {
        let Some(c) = &self.challenge else { return };
        if c.password {
            let salt = c.salt.clone().unwrap_or_default();
            if let Some(key) = self.store.key_for(&self.opts.device_id, &salt, c.iterations) {
                self.send_password_key(&salt, c.iterations, key);
                return;
            }
            if let Some(pw) = self.opts.password.take() {
                return self.start_password(pw);
            }
        }
        // Mit dauerhaftem Kennwort nicht ungefragt den Benutzer am Gerät
        // stören: erst Kennwort, Bestätigung nur über den Knopf.
        if c.confirm && !(c.password && c.unattended) {
            self.ctrl(&ViewerControl::AuthConfirm { viewer_name: self.viewer_name() });
            self.auth = Auth::Confirming;
        } else {
            self.auth = Auth::Password(None);
        }
    }

    fn start_password(&mut self, pw: String) {
        let Some(c) = &self.challenge else { return };
        let (salt, iterations) = (c.salt.clone().unwrap_or_default(), c.iterations);
        self.auth = Auth::Checking;
        let tx = self.key_tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            if let Ok(key) = derive_key(&pw, &salt, iterations) {
                let _ = tx.send((salt, iterations, key));
                ctx.request_repaint();
            }
        });
    }

    fn send_password_key(&mut self, salt: &str, iterations: u32, key: [u8; 32]) {
        let (Some(c), Some((a, v))) = (&self.challenge, &self.fingerprints) else { return };
        let response = password_response(&key, &auth_message(&c.nonce, a, v));
        self.pending_key = Some((salt.to_string(), iterations, key));
        self.auth = Auth::Checking;
        self.ctrl(&ViewerControl::AuthPassword { response, viewer_name: Some(self.viewer_name()) });
    }

    // -------------------------------------------------------------- Dateien

    fn on_file_text(&mut self, msg: FileMessage) {
        match msg {
            FileMessage::Start { id, name, size } => {
                let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir).join("Remvia");
                let _ = std::fs::create_dir_all(&dir);
                let safe: String = name.chars().filter(|c| !matches!(c, '/' | '\\') && !c.is_control()).collect();
                let mut path = dir.join(if safe.is_empty() { "datei".into() } else { safe.clone() });
                let mut n = 1;
                while path.exists() {
                    path = dir.join(format!("{n}-{safe}"));
                    n += 1;
                }
                match File::create(&path) {
                    Ok(f) => {
                        self.download = Some(Download { id, name, path, out: BufWriter::new(f), size, received: 0 });
                    }
                    Err(e) => self.transfers.push(Transfer { text: format!("{name}: {e}"), progress: None, error: true }),
                }
            }
            FileMessage::End { id } => {
                if let Some(mut d) = self.download.take().filter(|d| d.id == id) {
                    let _ = d.out.flush();
                    self.transfers.push(Transfer {
                        text: format!("↓ {} → {}", d.name, d.path.display()),
                        progress: None,
                        error: false,
                    });
                }
            }
            FileMessage::Saved { id, path } => {
                self.uploads.lock().unwrap().retain(|(i, _)| *i != id);
                self.transfers.push(Transfer { text: format!("↑ gespeichert: {path}"), progress: None, error: false });
            }
            FileMessage::Error { id, message } => {
                self.uploads.lock().unwrap().retain(|(i, _)| *i != id);
                if self.download.as_ref().is_some_and(|d| d.id == id) {
                    if let Some(d) = self.download.take() {
                        let _ = std::fs::remove_file(&d.path);
                    }
                }
                self.transfers.push(Transfer { text: message, progress: None, error: true });
            }
        }
    }

    fn on_file_data(&mut self, data: &[u8]) {
        if let Some(d) = &mut self.download {
            if d.out.write_all(data).is_err() {
                self.transfers.push(Transfer { text: format!("{}: Schreibfehler", d.name), progress: None, error: true });
                self.download = None;
                return;
            }
            d.received += data.len() as u64;
        }
    }

    fn upload(&mut self, path: PathBuf) {
        let Ok(meta) = std::fs::metadata(&path) else {
            return self.transfers.push(Transfer { text: format!("{} nicht gefunden", path.display()), progress: None, error: true });
        };
        if !meta.is_file() {
            return self.transfers.push(Transfer { text: "Nur Dateien können hochgeladen werden".into(), progress: None, error: true });
        }
        let id = self.next_id;
        self.next_id += 1;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "datei".into());
        self.uploads.lock().unwrap().push((id, name.clone()));
        let files = self.net.files.clone();
        std::thread::spawn(move || {
            let send = |f: FileOut| files.blocking_send(f).is_ok();
            let start = serde_json::to_string(&FileMessage::Start { id, name, size: meta.len() }).unwrap_or_default();
            if !send(FileOut::Text(start)) {
                return;
            }
            let Ok(mut file) = File::open(&path) else { return };
            let mut buf = vec![0u8; FILE_CHUNK_SIZE];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if !send(FileOut::Data(bytes::Bytes::copy_from_slice(&buf[..n]))) {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
            let _ = send(FileOut::Text(serde_json::to_string(&FileMessage::End { id }).unwrap_or_default()));
        });
    }

    // -------------------------------------------------------------- Eingaben

    fn send_move(&mut self, pos: (f32, f32)) {
        if self.last_pos != Some(pos) {
            self.last_pos = Some(pos);
            self.input_fast(&InputEvent::MouseMove { x: pos.0, y: pos.1 });
        }
    }

    /// Verhindert, dass egui bei aktivem Bild-Fokus Tab, Pfeiltasten oder Escape
    /// für den eigenen Fokuswechsel abfängt statt sie an das ferne Gerät zu senden.
    const CANVAS_FOCUS_FILTER: egui::EventFilter = egui::EventFilter {
        tab: true,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: true,
    };

    fn handle_input(
        &mut self,
        ctx: &egui::Context,
        canvas_id: egui::Id,
        rect: egui::Rect,
        hovered: bool,
        uv: egui::Rect,
        bar_rect: Option<egui::Rect>,
    ) {
        let events = ctx.input(|i| i.events.clone());
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let typing_elsewhere = ctx.memory(|m| m.focused().is_some_and(|id| id != canvas_id));
        let keys_active = self.capture && focused && !typing_elsewhere;

        // Fläche der eingeblendeten Werkzeugleiste gehört nicht zum Bild.
        let on_image = |p: egui::Pos2| rect.contains(p) && !bar_rect.is_some_and(|b| b.contains(p));
        let norm = |p: egui::Pos2| {
            let lx = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let ly = ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
            map_uv(uv, lx, ly)
        };
        // Mausbewegungen eines Bildes zur letzten zusammenfassen: eine hochfrequente
        // Maus erzeugt sonst viele Ereignisse, die das Gerät einzeln abarbeitet.
        let mut moved: Option<(f32, f32)> = None;
        let mut rel_move = egui::Vec2::ZERO;
        for ev in events {
            match ev {
                egui::Event::MouseMoved(delta) if self.pointer_lock => {
                    rel_move += delta;
                }
                egui::Event::PointerMoved(p) if !self.pointer_lock && on_image(p) => moved = Some(norm(p)),
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    if pressed && !self.pointer_lock && !on_image(pos) {
                        continue;
                    }
                    if pressed {
                        moved = None;
                        self.capture = true;
                        if !self.pointer_lock {
                            let (x, y) = norm(pos);
                            self.last_pos = Some((x, y));
                            self.input(&InputEvent::MouseMove { x, y });
                        }
                    } else if let Some(m) = moved.take() {
                        self.send_move(m);
                    }
                    let b = match button {
                        egui::PointerButton::Primary => MouseButton::Left,
                        egui::PointerButton::Secondary => MouseButton::Right,
                        egui::PointerButton::Middle => MouseButton::Middle,
                        egui::PointerButton::Extra1 => MouseButton::Back,
                        egui::PointerButton::Extra2 => MouseButton::Forward,
                    };
                    self.input(&InputEvent::MouseButton { button: b, down: pressed });
                }
                egui::Event::MouseWheel { unit, delta, .. } if hovered || self.pointer_lock => {
                    if let Some(m) = moved.take() {
                        self.send_move(m);
                    }
                    let k = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 100.0,
                        egui::MouseWheelUnit::Page => 800.0,
                    };
                    self.input(&InputEvent::Wheel { dx: -delta.x * k, dy: -delta.y * k });
                }
                egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } if self.pointer_lock => {
                    self.set_pointer_lock(ctx, false);
                }
                egui::Event::Key { key, physical_key, pressed, repeat, modifiers: ev_mods } if keys_active || !pressed => {
                    if let Some(code) = keys::code(physical_key.unwrap_or(key)) {
                        if pressed && repeat && keys::is_modifier(code) {
                            continue;
                        }
                        // Vor Strg+V / Cmd+V die lokale Zwischenablage sofort übertragen.
                        if pressed
                            && !repeat
                            && code == "KeyV"
                            && self.clip_sync
                            && (ev_mods.ctrl
                                || ev_mods.mac_cmd
                                || self.pressed.contains("ControlLeft")
                                || self.pressed.contains("ControlRight"))
                        {
                            self.push_local_clipboard();
                        }
                        // Android: Zeichen kommen als Text (Belegung des Viewers).
                        if pressed && self.android && keys::printable(code) && !ev_mods.ctrl && !ev_mods.command {
                            continue;
                        }
                        self.key(code, pressed);
                    }
                }
                egui::Event::Text(text) if keys_active && self.android => {
                    self.input(&InputEvent::Text { text });
                }
                egui::Event::WindowFocused(false) => {
                    self.release_all();
                    self.set_pointer_lock(ctx, false);
                }
                _ => {}
            }
        }
        if rel_move != egui::Vec2::ZERO {
            self.input_fast(&InputEvent::MouseMoveRel { dx: rel_move.x, dy: rel_move.y });
        }
        if let Some(m) = moved {
            self.send_move(m);
        }
    }

    /// Da `clipboard_shortcuts` für den Viewer deaktiviert ist, übersetzen wir
    /// Strg+C/X/V nur dann in egui-Zwischenablage-Ereignisse, wenn ein lokales
    /// Eingabefeld (Kennwort, Chat, Dateipfad) aktiv ist.
    fn forward_local_clipboard_shortcuts(&mut self, ctx: &egui::Context) {
        let typing_local = self.auth != Auth::Done
            || self.closed.is_some()
            || !self.capture
            || ctx.memory(|m| m.focused().is_some_and(|id| id != egui::Id::unique("bild")));
        if !typing_local {
            return;
        }
        let mut extra = Vec::new();
        ctx.input(|i| {
            for ev in &i.events {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = ev else { continue };
                let is_cut = *key == egui::Key::Cut
                    || (modifiers.command_only() && *key == egui::Key::X)
                    || (cfg!(target_os = "windows") && modifiers.shift && *key == egui::Key::Delete);
                let is_copy = *key == egui::Key::Copy
                    || (modifiers.command_only() && *key == egui::Key::C)
                    || (cfg!(target_os = "windows") && modifiers.ctrl && *key == egui::Key::Insert);
                let is_paste = *key == egui::Key::Paste
                    || (modifiers.command_only() && *key == egui::Key::V)
                    || (cfg!(target_os = "windows") && modifiers.shift && *key == egui::Key::Insert);
                if is_cut {
                    extra.push(egui::Event::Cut);
                } else if is_copy {
                    extra.push(egui::Event::Copy);
                } else if is_paste {
                    if let Some(cb) = &mut self.clipboard {
                        if let Ok(text) = cb.get_text() {
                            let text = text.replace("\r\n", "\n");
                            if !text.is_empty() {
                                extra.push(egui::Event::Paste(text));
                            }
                        }
                    }
                }
            }
        });
        if !extra.is_empty() {
            ctx.input_mut(|i| i.events.extend(extra));
        }
    }

    fn push_local_clipboard(&mut self) {
        let Some(cb) = &mut self.clipboard else { return };
        if let Ok(text) = cb.get_text() {
            if self.clip_last.as_deref() != Some(text.as_str()) && text.len() <= 1_000_000 {
                self.clip_last = Some(text.clone());
                self.ctrl(&ViewerControl::Clipboard { text });
            }
        }
    }

    fn combo(&mut self, keys: &[&str]) {
        for k in keys {
            self.input(&InputEvent::Key { code: (*k).into(), down: true });
        }
        for k in keys.iter().rev() {
            self.input(&InputEvent::Key { code: (*k).into(), down: false });
        }
    }

    fn poll_clipboard(&mut self) {
        if !self.clip_sync || self.clip_check.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.clip_check = Instant::now();
        let Some(cb) = &mut self.clipboard else { return };
        if let Ok(text) = cb.get_text() {
            if self.clip_last.as_deref() != Some(text.as_str()) && text.len() <= 1_000_000 {
                self.clip_last = Some(text.clone());
                self.ctrl(&ViewerControl::Clipboard { text });
            }
        }
    }

    // -------------------------------------------------------------- Oberfläche

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            let name = if self.hostname.is_empty() { store::format_id(&self.opts.device_id) } else { self.hostname.clone() };
            theme::avatar(ui, &name, Some(self.auth == Auth::Done && self.closed.is_none()));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(theme::strong(&name));
                let mut meta = store::format_id(&self.opts.device_id);
                if self.auth == Auth::Done && self.image_size[0] > 0 {
                    meta = format!("{meta} · {}×{} · {} fps", self.image_size[0], self.image_size[1], self.fps);
                }
                ui.label(theme::hint(ui, meta));
            });
            if !self.code.is_empty() {
                ui.add_space(4.0);
                theme::pill(ui, p.success, &format!("Verschlüsselt · {}", self.code), false).on_hover_text(format!(
                    "Ende-zu-Ende verschlüsselt ({}). Der Sicherheitscode muss mit dem auf dem Gerät übereinstimmen.",
                    self.secure_how
                ));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::small_button(ui, "Trennen", Kind::Danger).clicked() {
                    let _ = self.net.cmds.send(NetCmd::Close);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let (label, tip) = if self.fullscreen {
                    ("Vollbild beenden", "Zurück zur Fensteransicht (F11)")
                } else {
                    ("Vollbild", "Vollbild (F11) – die Leiste erscheint, wenn die Maus an den oberen Rand stößt")
                };
                if theme::small_button(ui, label, Kind::Secondary).on_hover_text(tip).clicked() {
                    self.toggle_fullscreen(ui.ctx());
                }
                let Some(info) = &self.info else { return };
                let (monitors, current, control, clip, files, codec, res_change, audio) = (
                    info.monitors.clone(),
                    info.monitor,
                    info.control,
                    info.clipboard,
                    info.files,
                    info.codec,
                    info.resolution_change,
                    info.audio,
                );

                let rt_kind = if self.realtime { Kind::Active } else { Kind::Secondary };
                if theme::small_button(ui, "⚡ Echtzeit", rt_kind)
                    .on_hover_text("Echtzeit-Modus wie Parsec (60 fps, hohe Bitrate, minimale Latenz)")
                    .clicked()
                {
                    self.set_realtime(!self.realtime);
                }
                if audio {
                    let a_label = if self.audio_on { "🔊 Audio" } else { "🔇 Audio" };
                    let a_kind = if self.audio_on { Kind::Active } else { Kind::Secondary };
                    if theme::small_button(ui, a_label, a_kind)
                        .on_hover_text("System-Audio vom Gerät wiedergeben")
                        .clicked()
                    {
                        self.set_audio(!self.audio_on);
                    }
                }
                if control {
                    let pl_kind = if self.pointer_lock { Kind::Active } else { Kind::Secondary };
                    if theme::small_button(ui, "🎯 Mausfang", pl_kind)
                        .on_hover_text("Relative Maus für 3D-Apps & Spiele (Esc zum Beenden)")
                        .clicked()
                    {
                        self.set_pointer_lock(ui.ctx(), !self.pointer_lock);
                    }
                }

                let chat = if self.unread > 0 { format!("Chat · {}", self.unread) } else { "Chat".into() };
                let kind = if self.panel == Panel::Chat { Kind::Active } else { Kind::Secondary };
                if theme::small_button(ui, &chat, kind).clicked() {
                    self.panel = if self.panel == Panel::Chat { Panel::None } else { Panel::Chat };
                    self.unread = 0;
                }
                if files {
                    let kind = if self.panel == Panel::Files { Kind::Active } else { Kind::Secondary };
                    if theme::small_button(ui, "Dateien", kind).clicked() {
                        self.panel = if self.panel == Panel::Files { Panel::None } else { Panel::Files };
                        if self.panel == Panel::Files && self.dir.is_none() {
                            self.ctrl(&ViewerControl::ListDir { path: None });
                        }
                    }
                }
                ui.add_space(4.0);

                ui.menu_button(theme::strong("Optionen ▾").size(13.0), |ui| {
                    ui.set_min_width(220.0);
                    theme::section(ui, "Qualität");
                    let mut q = self.quality;
                    for (i, (label, ..)) in QUALITY.iter().enumerate() {
                        ui.radio_value(&mut q, i, *label);
                    }
                    if q != self.quality {
                        self.quality = q;
                        let (_, fps, kbps) = QUALITY[q];
                        self.ctrl(&ViewerControl::SetQuality { fps, bitrate_kbps: kbps });
                    }
                    let codec_label = match codec {
                        remvia_proto::VideoCodec::H264 => "Codec: H.264 (Hardware)",
                        remvia_proto::VideoCodec::Vp8 => "Codec: VP8",
                    };
                    ui.label(theme::muted(ui, codec_label));
                    if res_change {
                        ui.separator();
                        theme::section(ui, "Ziel-Auflösung");
                        if ui.button("Original wiederherstellen").clicked() {
                            self.ctrl(&ViewerControl::SetResolution { width: 0, height: 0, virtual_display: false });
                            ui.close();
                        }
                        ui.label(theme::muted(ui, "Virtuelles Display (wie RDP)"));
                        for (label, w, h) in [
                            ("3840 × 2160 (4K)", 3840u32, 2160u32),
                            ("2560 × 1440 (QHD)", 2560, 1440),
                            ("1920 × 1080 (Full HD)", 1920, 1080),
                        ] {
                            if ui.button(format!("Virtuell: {label}")).clicked() {
                                self.ctrl(&ViewerControl::SetResolution { width: w, height: h, virtual_display: true });
                                ui.close();
                            }
                        }
                        ui.label(theme::muted(ui, "Physischer Monitor"));
                        for (label, w, h) in [
                            ("3840 × 2160 (4K)", 3840u32, 2160u32),
                            ("2560 × 1440 (QHD)", 2560, 1440),
                            ("1920 × 1080 (Full HD)", 1920, 1080),
                        ] {
                            if ui.button(format!("Monitor: {label}")).clicked() {
                                self.ctrl(&ViewerControl::SetResolution { width: w, height: h, virtual_display: false });
                                ui.close();
                            }
                        }
                    }
                    if control {
                        ui.separator();
                        theme::section(ui, "Maus");
                        ui.horizontal(|ui| {
                            theme::toggle(ui, &mut self.local_cursor);
                            ui.label("Lokalen Mauszeiger zeigen");
                        })
                        .response
                        .on_hover_text("Zeigt den eigenen Zeiger ohne Verzögerung zusätzlich zum Zeiger im Bild");
                    }
                    if clip || control {
                        ui.separator();
                        theme::section(ui, "Zwischenablage");
                    }
                    if clip {
                        let before = self.clip_sync;
                        ui.horizontal(|ui| {
                            theme::toggle(ui, &mut self.clip_sync);
                            ui.label("Automatisch abgleichen");
                        });
                        if before != self.clip_sync {
                            self.ctrl(&ViewerControl::SetClipboardSync { enabled: self.clip_sync });
                            self.clip_last = None;
                        }
                    }
                    if control
                        && ui.button("Als Tastatureingabe senden").on_hover_text("Text der lokalen Zwischenablage auf dem Gerät eintippen").clicked()
                    {
                        if let Some(text) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                            self.ctrl(&ViewerControl::TypeText { text });
                        }
                        ui.close();
                    }
                    if control {
                        ui.separator();
                        theme::section(ui, "Tastenkombinationen");
                        for (label, keys) in COMBOS {
                            if ui.button(label).clicked() {
                                self.combo(keys);
                                ui.close();
                            }
                        }
                    }
                });

                if monitors.len() > 1 {
                    let cur_choice = if self.multi_window {
                        MonitorChoice::AllMultiWindow
                    } else if current == ALL_MONITORS {
                        MonitorChoice::AllOneWindow
                    } else {
                        MonitorChoice::Single(current)
                    };
                    let label = |c: MonitorChoice| match c {
                        MonitorChoice::AllOneWindow => "Alle Monitore (ein Fenster)".to_string(),
                        MonitorChoice::AllMultiWindow => "Alle Monitore (eigene Fenster)".to_string(),
                        MonitorChoice::Single(i) => {
                            monitors.iter().find(|m| m.index == i).map(monitor_label).unwrap_or_default()
                        }
                    };
                    let mut sel = cur_choice;
                    let mut reopen_multi = false;
                    egui::ComboBox::from_id_salt("monitor").selected_text(label(cur_choice)).width(230.0).show_ui(ui, |ui| {
                        for m in &monitors {
                            ui.selectable_value(&mut sel, MonitorChoice::Single(m.index), monitor_label(m));
                        }
                        ui.separator();
                        ui.selectable_value(&mut sel, MonitorChoice::AllOneWindow, "Alle Monitore (ein Fenster)");
                        if ui
                            .selectable_value(&mut sel, MonitorChoice::AllMultiWindow, "Alle Monitore (eigene Fenster)")
                            .clicked()
                        {
                            reopen_multi = true;
                        }
                    });
                    if sel != cur_choice {
                        match sel {
                            MonitorChoice::Single(i) => {
                                self.exit_multi_window();
                                self.awaiting_monitor_frame = true;
                                self.ctrl(&ViewerControl::SelectMonitor { index: i });
                            }
                            MonitorChoice::AllOneWindow => {
                                self.exit_multi_window();
                                if current != ALL_MONITORS {
                                    self.awaiting_monitor_frame = true;
                                    self.ctrl(&ViewerControl::SelectMonitor { index: ALL_MONITORS });
                                }
                            }
                            MonitorChoice::AllMultiWindow => {
                                self.enter_multi_window();
                            }
                        }
                    } else if reopen_multi && self.multi_window {
                        // Falls ein einzelnes Zusatzfenster geschlossen wurde, alle wieder öffnen.
                        self.sync_extra_windows(true);
                    }
                }
            });
        });
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        match self.panel {
            Panel::Chat => {
                ui.label(theme::title("Chat", 16.0));
                egui::Panel::bottom("chat-input").frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 0 })).show_separator_line(false).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let r = ui.add(theme::input(&mut self.chat_input).hint_text("Nachricht …").desired_width(ui.available_width() - 84.0));
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (theme::button(ui, "Senden", Kind::Primary).clicked() || enter) && !self.chat_input.trim().is_empty() {
                            let text = std::mem::take(&mut self.chat_input);
                            self.ctrl(&ViewerControl::Chat { text: text.clone() });
                            self.chat.push((true, text));
                            r.request_focus();
                        }
                    });
                });
                if self.chat.is_empty() {
                    ui.add_space(8.0);
                    ui.label(theme::muted(ui, "Noch keine Nachrichten. Der Benutzer am Gerät sieht Ihre Nachrichten in seinem Sitzungsfenster."));
                }
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    for (mine, text) in &self.chat {
                        theme::bubble(ui, *mine, if *mine { "Sie" } else { "Gerät" }, text);
                    }
                });
            }
            Panel::Files => {
                ui.label(theme::title("Dateien", 16.0));
                ui.label(theme::hint(ui, "Dateien auf das Fenster ziehen oder Pfad angeben."));
                ui.horizontal(|ui| {
                    ui.add(theme::input(&mut self.upload_path).hint_text("/pfad/zur/datei").desired_width(ui.available_width() - 110.0));
                    if theme::button(ui, "Hochladen", Kind::Secondary).clicked() && !self.upload_path.trim().is_empty() {
                        let p = PathBuf::from(self.upload_path.trim());
                        self.upload_path.clear();
                        self.upload(p);
                    }
                });
                let open_uploads: Vec<String> = self.uploads.lock().unwrap().iter().map(|(_, n)| n.clone()).collect();
                for n in open_uploads {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(theme::hint(ui, format!("Lade hoch: {n}")));
                    });
                }
                if let Some(d) = &self.download {
                    let frac = if d.size > 0 { d.received as f32 / d.size as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(frac).text(format!("↓ {}", d.name)).corner_radius(6.0));
                }
                for t in self.transfers.iter().rev().take(5) {
                    let color = if t.error { p.danger } else { p.muted };
                    ui.label(egui::RichText::new(&t.text).size(12.5).color(color));
                    if let Some(f) = t.progress {
                        ui.add(egui::ProgressBar::new(f).corner_radius(6.0));
                    }
                }
                if theme::small_button(ui, "Download-Ordner öffnen", Kind::Ghost).clicked() {
                    let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir).join("Remvia");
                    let _ = std::fs::create_dir_all(&dir);
                    store::open_external(&dir.display().to_string());
                }
                ui.add_space(4.0);
                let mut nav: Option<Option<String>> = None;
                let mut download: Option<String> = None;
                if let Some((path, parent, entries)) = &self.dir {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(egui::Stroke::new(1.0, p.border))
                        .corner_radius(10)
                        .inner_margin(8)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(parent.is_some(), |ui| {
                                    if theme::small_button(ui, "↑", Kind::Secondary).on_hover_text("Übergeordneter Ordner").clicked() {
                                        nav = Some(parent.clone());
                                    }
                                });
                                ui.add(egui::Label::new(egui::RichText::new(path).size(12.5).monospace().color(p.muted)).truncate());
                            });
                            theme::divider(ui);
                            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                                for e in entries {
                                    let full = format!("{}/{}", path.trim_end_matches('/'), e.name);
                                    if e.is_dir {
                                        if ui.selectable_label(false, format!("📁  {}", e.name)).clicked() {
                                            nav = Some(Some(full));
                                        }
                                    } else if ui
                                        .selectable_label(false, format!("📄  {}   {}", e.name, human(e.size)))
                                        .on_hover_text("Herunterladen")
                                        .clicked()
                                    {
                                        download = Some(full);
                                    }
                                }
                            });
                        });
                }
                if let Some(p) = nav {
                    self.ctrl(&ViewerControl::ListDir { path: p });
                }
                if let Some(path) = download {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.ctrl(&ViewerControl::Download { id, path });
                }
            }
            Panel::None => {}
        }
    }

    fn auth_overlay(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let (title, text): (&str, String) = match &self.auth {
            Auth::Waiting => ("Verbinde …", self.status.clone()),
            Auth::Checking => ("Anmeldung", "Kennwort wird geprüft …".into()),
            Auth::Confirming => (
                "Warte auf Bestätigung",
                "Der Benutzer am Gerät muss den Zugriff zulassen. Nennen Sie ihm bei Bedarf den Sicherheitscode.".into(),
            ),
            Auth::Password(msg) => ("Kennwort eingeben", msg.clone().unwrap_or_else(|| "Geben Sie das Kennwort des Geräts ein.".into())),
            Auth::Done => return,
        };
        let busy = matches!(self.auth, Auth::Waiting | Auth::Checking | Auth::Confirming);
        egui::Area::new(egui::Id::unique("auth")).pivot(egui::Align2::CENTER_CENTER).fixed_pos(rect.center()).show(ui.ctx(), |ui| {
            let p = theme::pal(ui);
            egui::Frame::new()
                .fill(p.surface)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(14)
                .inner_margin(22)
                .shadow(ui.visuals().popup_shadow)
                .show(ui, |ui| {
                    ui.set_width(360.0);
                    ui.horizontal(|ui| {
                        theme::logo(ui, 36.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(theme::title(title, 17.0));
                            let name = if self.hostname.is_empty() { store::format_id(&self.opts.device_id) } else { self.hostname.clone() };
                            ui.label(theme::hint(ui, name));
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if busy {
                            ui.spinner();
                        }
                        ui.label(theme::muted(ui, text));
                    });
                    if !self.code.is_empty() && matches!(self.auth, Auth::Confirming | Auth::Password(_)) {
                        ui.add_space(4.0);
                        egui::Frame::new().fill(p.subtle).corner_radius(10).inner_margin(10).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                theme::section(ui, "Sicherheitscode");
                                ui.label(theme::digits(&self.code, 24.0).color(p.text));
                            });
                        });
                    }
                    let can_pw = self.challenge.as_ref().is_some_and(|c| c.password);
                    if matches!(self.auth, Auth::Password(_)) || (self.auth == Auth::Confirming && can_pw) {
                        ui.add_space(6.0);
                        let r = ui.add(theme::input(&mut self.password).password(true).hint_text("Kennwort").desired_width(f32::INFINITY));
                        if matches!(self.auth, Auth::Password(_)) && !r.has_focus() && self.password.is_empty() {
                            r.request_focus();
                        }
                        ui.horizontal(|ui| {
                            theme::toggle(ui, &mut self.remember);
                            ui.label("Für dieses Gerät merken");
                        });
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (theme::wide_button(ui, "Anmelden", Kind::Primary).clicked() || enter) && !self.password.is_empty() {
                            let pw = std::mem::take(&mut self.password);
                            self.start_password(pw);
                        }
                    }
                    if matches!(self.auth, Auth::Password(_))
                        && self.challenge.as_ref().is_some_and(|c| c.confirm)
                        && theme::wide_button(ui, "Stattdessen Bestätigung am Gerät anfragen", Kind::Ghost).clicked()
                    {
                        self.ctrl(&ViewerControl::AuthConfirm { viewer_name: self.viewer_name() });
                        self.auth = Auth::Confirming;
                    }
                });
        });
    }

    /// Öffnet und aktualisiert je ein eigenes OS-Fenster für jeden weiteren
    /// aktiven Monitor im Modus „Alle Monitore (eigene Fenster)“.
    fn show_extra_windows(&mut self, ctx: &egui::Context, slices: &[MonitorSlice]) {
        if !self.multi_window || self.auth != Auth::Done || self.closed.is_some() {
            return;
        }
        let Some(info) = &self.info else { return };
        let ready = info.monitor == ALL_MONITORS && !self.awaiting_monitor_frame;
        let host = if self.hostname.is_empty() { store::format_id(&self.opts.device_id) } else { self.hostname.clone() };
        let monitors: Vec<(MonitorInfo, MonitorSlice)> = info
            .monitors
            .iter()
            .skip(1)
            .filter(|m| self.extra_windows.contains_key(&m.index))
            .filter_map(|m| slices.iter().find(|s| s.index == m.index).map(|&s| (m.clone(), s)))
            .collect();

        let mut closed_windows = Vec::new();
        let mut merge_to_single = false;
        let texture_id = self.texture.as_ref().map(|t| t.id());

        for (mon, slice) in monitors {
            let vp_id = egui::ViewportId::from_hash_of(("remvia-monitor", mon.index));
            let title = format!("Remvia – {host} · {}", mon.name);
            let builder = theme::viewport(&title, extra_window_size(slice.size)).with_min_inner_size([420.0, 300.0]);

            ctx.show_viewport_immediate(vp_id, builder, |vp_ui, _class| {
                let vp_ctx = vp_ui.ctx().clone();
                let mut win = self.extra_windows.remove(&mon.index).unwrap_or_default();

                win.fullscreen = vp_ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                if vp_ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11)) {
                    let on = !win.fullscreen;
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                    win.fullscreen_since = on.then(Instant::now);
                    win.bar_rect = None;
                }

                let p = theme::pal(vp_ui);
                let bar_frame = egui::Frame::new().fill(p.surface).inner_margin(egui::Margin::symmetric(12, 6));
                let draw_bar = |ui: &mut egui::Ui, win: &mut ExtraWindow, merge: &mut bool| {
                    ui.horizontal(|ui| {
                        ui.label(theme::strong(&mon.name));
                        if mon.width > 0 && mon.height > 0 {
                            ui.label(theme::hint(ui, format!("{}×{}", mon.width, mon.height)));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (label, tip) = if win.fullscreen {
                                ("Vollbild beenden", "Zurück zur Fensteransicht (F11)")
                            } else {
                                ("Vollbild", "Vollbild (F11) – die Leiste erscheint, wenn die Maus an den oberen Rand stößt")
                            };
                            if theme::small_button(ui, label, Kind::Secondary).on_hover_text(tip).clicked() {
                                let on = !win.fullscreen;
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                                win.fullscreen_since = on.then(Instant::now);
                                win.bar_rect = None;
                            }
                            if theme::small_button(ui, "In ein Fenster", Kind::Ghost)
                                .on_hover_text("Alle Monitore wieder zusammen in einem Fenster anzeigen")
                                .clicked()
                            {
                                *merge = true;
                            }
                        });
                    });
                };

                if !win.fullscreen {
                    win.bar_rect = None;
                    egui::Panel::top(("werkzeuge-extra", mon.index)).frame(bar_frame).show(vp_ui, |ui| {
                        draw_bar(ui, &mut win, &mut merge_to_single);
                    });
                } else if Self::bar_wanted_for(&vp_ctx, win.bar_rect) {
                    let screen = vp_ctx.content_rect();
                    let area = egui::Area::new(egui::Id::unique(("vollbild-leiste-extra", mon.index)))
                        .order(egui::Order::Foreground)
                        .fixed_pos(screen.min)
                        .show(&vp_ctx, |ui| {
                            bar_frame.stroke(egui::Stroke::new(1.0, p.border)).show(ui, |ui| {
                                ui.set_width(screen.width() - 26.0);
                                draw_bar(ui, &mut win, &mut merge_to_single);
                            });
                        });
                    win.bar_rect = Some(area.response.rect);
                } else {
                    win.bar_rect = None;
                }

                egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(10, 11, 13))).show(vp_ui, |ui| {
                    let avail = ui.available_rect_before_wrap();
                    let rect = match texture_id.filter(|_| ready) {
                        Some(tex_id) => {
                            let scale = (avail.width() / slice.size.x).min(avail.height() / slice.size.y);
                            let r = egui::Rect::from_center_size(avail.center(), slice.size * scale);
                            ui.painter().image(tex_id, r, slice.uv, Color32::WHITE);
                            r
                        }
                        None => {
                            ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, "Warte auf Bild …", theme::semibold(15.0), p.muted);
                            avail
                        }
                    };
                    let resp = ui.interact(avail, egui::Id::unique(("bild-extra", mon.index)), egui::Sense::click_and_drag());
                    if resp.clicked() || resp.drag_started() {
                        self.capture = true;
                        vp_ctx.memory_mut(|m| m.request_focus(resp.id));
                    } else if ready && self.capture && vp_ctx.memory(|m| m.focused().is_none()) {
                        vp_ctx.memory_mut(|m| m.request_focus(resp.id));
                    }
                    if vp_ctx.memory(|m| m.has_focus(resp.id)) {
                        vp_ctx.memory_mut(|m| m.set_focus_lock_filter(resp.id, Self::CANVAS_FOCUS_FILTER));
                    }
                    if ready {
                        if resp.hovered() && !self.local_cursor {
                            vp_ctx.set_cursor_icon(egui::CursorIcon::None);
                        }
                        self.handle_input(&vp_ctx, resp.id, rect, resp.hovered(), slice.uv, win.bar_rect);
                    }
                    if let Some(t) = win.fullscreen_since.filter(|_| win.fullscreen && win.bar_rect.is_none()) {
                        if t.elapsed() < FULLSCREEN_HINT {
                            fullscreen_hint(ui, avail);
                            vp_ctx.request_repaint_after(FULLSCREEN_HINT.saturating_sub(t.elapsed()));
                        } else {
                            win.fullscreen_since = None;
                        }
                    }
                });

                if vp_ctx.input(|i| i.viewport().close_requested()) {
                    self.release_all();
                    closed_windows.push(mon.index);
                } else {
                    self.extra_windows.insert(mon.index, win);
                }
            });
        }

        if merge_to_single {
            self.exit_multi_window();
            return;
        }
        for idx in closed_windows {
            self.extra_windows.remove(&idx);
        }
        if self.multi_window && self.extra_windows.is_empty() {
            self.multi_window = false;
        }
    }
}

/// Kurzer Hinweis oben im Bild, wie man das Vollbild wieder verlässt.
fn fullscreen_hint(ui: &egui::Ui, avail: egui::Rect) {
    let text = "Vollbild beenden: F11 – Werkzeugleiste: Maus an den oberen Rand";
    let font = theme::semibold(13.5);
    let galley = ui.painter().layout_no_wrap(text.into(), font, Color32::WHITE);
    let r = egui::Rect::from_center_size(egui::pos2(avail.center().x, avail.top() + 34.0), galley.size() + egui::vec2(28.0, 16.0));
    ui.painter().rect_filled(r, 10.0, Color32::from_black_alpha(190));
    ui.painter().galley(r.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

fn human(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_events(&ctx);
        self.poll_clipboard();
        if self.clip_sync {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Neues Bild in die Textur
        if let Some(img) = self.frame.lock().unwrap().take() {
            let color = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.data);
            self.image_size = [img.width, img.height];
            if self.texture.is_none() {
                self.status = "Verbunden".into();
            }
            match &mut self.texture {
                Some(t) => t.set(color, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("bild", color, egui::TextureOptions::LINEAR)),
            }
            if !self.multi_window || self.info.as_ref().is_some_and(|i| i.monitor == ALL_MONITORS) {
                self.awaiting_monitor_frame = false;
            }
            self.fps_frames += 1;
        }
        self.update_main_title(&ctx);
        if self.fps_t.elapsed() >= Duration::from_secs(1) {
            self.fps = self.fps_frames;
            self.fps_frames = 0;
            self.fps_t = Instant::now();
            if std::env::var_os("REMVIA_DEBUG").is_some() {
                eprintln!(
                    "[viewer] {} · {}×{} · {} fps · {}",
                    self.status, self.image_size[0], self.image_size[1], self.fps, self.secure_how
                );
            }
        }

        // Dateien per Drag & Drop
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if self.info.as_ref().is_some_and(|i| i.files) {
            for p in dropped {
                self.panel = Panel::Files;
                self.upload(p);
            }
        }

        // Vollbild: Zustand vom Fenster, F11 schaltet um (an das Gerät geht F11
        // dann über „Optionen → Tastenkombinationen“).
        self.fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11)) {
            self.toggle_fullscreen(&ctx);
        }
        self.forward_local_clipboard_shortcuts(&ctx);

        let p = theme::pal(ui);
        let bar_frame = egui::Frame::new().fill(p.surface).inner_margin(egui::Margin::symmetric(12, 8));
        if !self.fullscreen {
            self.bar_rect = None;
            egui::Panel::top("werkzeuge").frame(bar_frame).show(ui, |ui| {
                self.toolbar(ui);
            });
        } else if Self::bar_wanted_for(&ctx, self.bar_rect) {
            // Über dem Bild einblenden, damit es nicht springt.
            let screen = ctx.content_rect();
            let area = egui::Area::new(egui::Id::unique("vollbild-leiste"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .show(&ctx, |ui| {
                    bar_frame.stroke(egui::Stroke::new(1.0, p.border)).show(ui, |ui| {
                        ui.set_width(screen.width() - 26.0);
                        self.toolbar(ui);
                    });
                });
            self.bar_rect = Some(area.response.rect);
        } else {
            self.bar_rect = None;
        }
        if self.panel != Panel::None {
            egui::Panel::right("seite").resizable(true).default_size(340.0).frame(egui::Frame::new().fill(p.bg).inner_margin(14)).show(ui, |ui| {
                if ui.input(|i| i.pointer.any_pressed()) && ui.rect_contains_pointer(ui.max_rect()) {
                    self.capture = false;
                }
                self.side_panel(ui);
            });
        }

        let slices = if self.multi_window {
            self.info.as_ref().map(|i| composite_slices(&i.monitors)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let multi_ready = self.multi_window
            && self.info.as_ref().is_some_and(|i| i.monitor == ALL_MONITORS)
            && !self.awaiting_monitor_frame;
        let main_slice = multi_ready.then(|| slices.first().copied()).flatten();
        let main_uv = main_slice.map_or(FULL_UV, |s| s.uv);

        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(10, 11, 13))).show(ui, |ui| {
            let avail = ui.available_rect_before_wrap();
            if let Some(reason) = self.closed.clone() {
                egui::Area::new(egui::Id::unique("beendet")).pivot(egui::Align2::CENTER_CENTER).fixed_pos(avail.center()).show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(egui::Stroke::new(1.0, p.border))
                        .corner_radius(14)
                        .inner_margin(22)
                        .shadow(ui.visuals().popup_shadow)
                        .show(ui, |ui| {
                            ui.set_width(340.0);
                            ui.label(theme::title("Sitzung beendet", 17.0));
                            ui.label(theme::muted(ui, reason));
                            ui.add_space(6.0);
                            if theme::wide_button(ui, "Fenster schließen", Kind::Secondary).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                });
                return;
            }
            let show_image = !self.multi_window || multi_ready;
            let rect = match self.texture.as_ref().filter(|_| show_image) {
                Some(t) => {
                    let size = main_slice.map_or_else(|| t.resolution_vec2(), |s| s.size);
                    let scale = (avail.width() / size.x).min(avail.height() / size.y);
                    let r = egui::Rect::from_center_size(avail.center(), size * scale);
                    ui.painter().image(t.id(), r, main_uv, Color32::WHITE);
                    r
                }
                None => {
                    if self.auth == Auth::Done {
                        let msg = if self.multi_window { "Warte auf Bild …" } else { &self.status };
                        ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, msg, theme::semibold(15.0), p.muted);
                    }
                    avail
                }
            };
            let resp = ui.interact(avail, egui::Id::unique("bild"), egui::Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.capture = true;
                ctx.memory_mut(|m| m.request_focus(resp.id));
            } else if self.auth == Auth::Done && show_image && self.capture && ctx.memory(|m| m.focused().is_none()) {
                ctx.memory_mut(|m| m.request_focus(resp.id));
            }
            if ctx.memory(|m| m.has_focus(resp.id)) {
                ctx.memory_mut(|m| m.set_focus_lock_filter(resp.id, Self::CANVAS_FOCUS_FILTER));
            }
            if self.auth == Auth::Done && show_image {
                if resp.hovered() && !self.local_cursor {
                    ctx.set_cursor_icon(egui::CursorIcon::None);
                }
                self.handle_input(&ctx, resp.id, rect, resp.hovered(), main_uv, self.bar_rect);
            }
            if let Some(t) = self.fullscreen_since.filter(|_| self.fullscreen && self.bar_rect.is_none()) {
                if t.elapsed() < FULLSCREEN_HINT {
                    fullscreen_hint(ui, avail);
                    ctx.request_repaint_after(FULLSCREEN_HINT.saturating_sub(t.elapsed()));
                } else {
                    self.fullscreen_since = None;
                }
            }
            self.auth_overlay(ui);
        });

        self.show_extra_windows(&ctx, &slices);

        if ctx.input(|i| i.viewport().close_requested()) {
            self.release_all();
            self.exit_multi_window();
            let _ = self.net.cmds.send(NetCmd::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(index: u32, x: i32, y: i32, width: u32, height: u32) -> MonitorInfo {
        MonitorInfo { index, name: format!("Bildschirm {}", index + 1), width, height, x, y }
    }

    #[test]
    fn composite_slices_two_monitors() {
        let slices = composite_slices(&[mon(0, 0, 0, 1920, 1080), mon(1, 1920, 0, 1280, 1024)]);
        assert_eq!(slices.len(), 2);
        // Leinwand: 3200×1080
        assert!((slices[0].uv.min.x - 0.0).abs() < 1e-6);
        assert!((slices[0].uv.max.x - 1920.0 / 3200.0).abs() < 1e-6);
        assert!((slices[0].uv.max.y - 1.0).abs() < 1e-6);

        assert!((slices[1].uv.min.x - 1920.0 / 3200.0).abs() < 1e-6);
        assert!((slices[1].uv.max.x - 1.0).abs() < 1e-6);
        assert!((slices[1].uv.max.y - 1024.0 / 1080.0).abs() < 1e-6);
    }

    #[test]
    fn map_uv_maps_secondary_window_to_canvas() {
        let slices = composite_slices(&[mon(0, 0, 0, 1920, 1080), mon(1, 1920, 0, 1920, 1080)]);
        // Mitte des zweiten Monitors → x = 0.75, y = 0.5 auf der Gesamtleinwand
        let (nx, ny) = map_uv(slices[1].uv, 0.5, 0.5);
        assert!((nx - 0.75).abs() < 1e-6);
        assert!((ny - 0.5).abs() < 1e-6);
        // Volles Bild bleibt unverändert
        assert_eq!(map_uv(FULL_UV, 0.25, 0.75), (0.25, 0.75));
    }
}
