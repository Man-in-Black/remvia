//! Linux-Bildschirmaufnahme und Fernsteuerung über xdg-desktop-portal und
//! PipeWire.
//!
//! Ablauf:
//! 1. Portal-Thread: RemoteDesktop-Sitzung mit eingebettetem ScreenCast anlegen
//!    (bzw. nur ScreenCast im Nur-Ansehen-Modus), Freigabe bestätigen lassen,
//!    PipeWire-Dateideskriptor holen. Mit gespeichertem Restore-Token erscheint
//!    kein Dialog. Danach speist der Thread Eingabe-Events ins System ein.
//! 2. PipeWire-Thread: Stream auf dem Knoten öffnen, Bilder kopieren und über
//!    einen Kanal weitergeben.
//!
//! Beide Threads laufen, bis [`PortalCapture`] gedroppt wird.

use std::{
    collections::HashSet,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc,
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use ashpd::desktop::{
    remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions},
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream},
    PersistMode, Session,
};
use pipewire as pw;
use pw::{
    properties::properties,
    spa::{
        self,
        param::{
            format::{FormatProperties, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
            ParamType,
        },
        pod::Pod,
        utils::Direction,
    },
    stream::{StreamFlags, StreamState},
};
use remvia_proto::{InputEvent, MonitorInfo, ALL_MONITORS};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use super::{
    composite::{Canvas, Layout},
    InputQueue, InputReceiver, RawFrame, ScreenCapture,
};
use crate::{
    convert::PixelLayout,
    keymap::{code_to_evdev, mouse_button_to_evdev},
};

/// Ein freigegebener Bildschirm.
#[derive(Debug, Clone)]
struct Monitor {
    node_id: u32,
    /// Lage im Desktop (logische Pixel), falls das Portal sie meldet.
    position: Option<(i32, i32)>,
    /// Logische Größe (Koordinatenraum für absolute Mausbewegungen).
    size: Option<(f64, f64)>,
}

fn layout_of_monitors(monitors: &[Monitor]) -> Layout {
    let list: Vec<_> = monitors.iter().map(|m| (m.position, m.size)).collect();
    Layout::new(&list)
}

/// Befehl an den gemeinsamen PipeWire-Thread.
enum PwCmd {
    /// Streams auf die angegebenen `(tag, node_id)`-Paare umschalten.
    Select { gen: u64, nodes: Vec<(usize, u32)> },
    Stop,
}

/// Ein einzelner PipeWire-Thread mit genau einer `Core`-Verbindung auf dem
/// Portal-Dateideskriptor. Alle aktiven Monitor-Streams teilen sich diese
/// Verbindung (Klonen des Sockets per `dup()` würde das PipeWire-Protokoll
/// korrumpieren).
struct PwClient {
    cmd_tx: mpsc::Sender<PwCmd>,
    thread: Option<JoinHandle<()>>,
}

impl PwClient {
    fn start(fd: OwnedFd, fps: u32, tx: SyncSender<(u64, usize, RawFrame)>) -> Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let thread = std::thread::Builder::new()
            .name("remvia-pipewire".into())
            .spawn(move || {
                if let Err(e) = pipewire_thread(fd, fps, cmd_rx, tx, ready_tx) {
                    warn!("PipeWire: {e:#}");
                }
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow!("PipeWire-Thread unerwartet beendet"))??;
        Ok(Self { cmd_tx, thread: Some(thread) })
    }

    fn select(&self, gen: u64, nodes: Vec<(usize, u32)>) -> Result<()> {
        self.cmd_tx
            .send(PwCmd::Select { gen, nodes })
            .map_err(|_| anyhow!("PipeWire-Thread beendet"))
    }
}

impl Drop for PwClient {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(PwCmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct PortalCapture {
    monitors: Vec<Monitor>,
    /// Index des übertragenen Bildschirms oder [`ALL_MONITORS`].
    current: Arc<AtomicUsize>,
    generation: u64,
    frames: Receiver<(u64, usize, RawFrame)>,
    canvas: Option<Canvas>,
    pw: Option<PwClient>,
    portal_stop: Option<oneshot::Sender<()>>,
    portal_thread: Option<JoinHandle<()>>,
}

impl PortalCapture {
    /// `control`: Fernsteuerung anfragen (RemoteDesktop) statt nur Ansehen.
    pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(Vec<Monitor>, OwnedFd)>>(1);
        let (portal_stop, stop_rx) = oneshot::channel();
        let current = Arc::new(AtomicUsize::new(0));

        let cur = current.clone();
        let portal_thread = std::thread::Builder::new()
            .name("remvia-portal".into())
            .spawn(move || portal_thread(control, ready_tx, stop_rx, input, cur))?;

        // Wartet ohne Zeitlimit: Der Benutzer muss die Freigabe bestätigen.
        let (monitors, fd) = ready_rx
            .recv()
            .map_err(|_| anyhow!("Portal-Thread unerwartet beendet"))??;
        info!("Freigabe erteilt: {} Bildschirm(e)", monitors.len());

        let (tx, frames) = mpsc::sync_channel(2 * monitors.len().max(1));
        let pw = PwClient::start(fd, fps, tx)?;

        let mut cap = Self {
            monitors,
            current,
            generation: 0,
            frames,
            canvas: None,
            pw: Some(pw),
            portal_stop: Some(portal_stop),
            portal_thread: Some(portal_thread),
        };
        cap.start(0)?;
        Ok(cap)
    }

    fn start(&mut self, index: usize) -> Result<()> {
        let Some(pw) = &self.pw else { bail!("kein PipeWire-Client") };
        self.generation += 1;
        while self.frames.try_recv().is_ok() {}
        let (nodes, canvas) = if index == ALL_MONITORS as usize {
            let nodes = self.monitors.iter().enumerate().map(|(i, m)| (i, m.node_id)).collect();
            (nodes, Some(Canvas::new(layout_of_monitors(&self.monitors))))
        } else {
            let m = &self.monitors[index];
            (vec![(index, m.node_id)], None)
        };
        pw.select(self.generation, nodes)?;
        self.canvas = canvas;
        self.current.store(index, Ordering::Relaxed);
        Ok(())
    }
}

impl ScreenCapture for PortalCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        let deadline = std::time::Instant::now() + timeout;
        let first = loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            match self.frames.recv_timeout(rem) {
                Ok((gen, tag, frame)) if gen == self.generation => break (tag, frame),
                Ok(_) => continue, // veraltetes Bild vor Monitorwechsel verwerfen
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => bail!("PipeWire-Stream beendet"),
            }
        };
        let Some(canvas) = &mut self.canvas else { return Ok(Some(first.1)) };
        // Alle bereits vorliegenden Bilder einzeichnen, dann einmal ausgeben.
        canvas.draw(first.0, &first.1);
        while let Ok((gen, i, f)) = self.frames.try_recv() {
            if gen == self.generation {
                canvas.draw(i, &f);
            }
        }
        Ok(Some(canvas.frame()))
    }

    fn monitors(&self) -> Vec<MonitorInfo> {
        let layout = layout_of_monitors(&self.monitors);
        self.monitors
            .iter()
            .zip(&layout.rects)
            .enumerate()
            .map(|(i, (m, r))| {
                let (w, h) = m.size.unwrap_or((0.0, 0.0));
                MonitorInfo {
                    index: i as u32,
                    name: format!("Bildschirm {}", i + 1),
                    width: w as u32,
                    height: h as u32,
                    x: r.x as i32,
                    y: r.y as i32,
                }
            })
            .collect()
    }

    fn current_monitor(&self) -> u32 {
        let c = self.current.load(Ordering::Relaxed);
        if c == ALL_MONITORS as usize { ALL_MONITORS } else { c as u32 }
    }

    fn select_monitor(&mut self, index: u32) -> Result<()> {
        if index == ALL_MONITORS {
            if self.monitors.len() < 2 {
                bail!("Nur ein Bildschirm freigegeben");
            }
            self.start(ALL_MONITORS as usize)?;
            info!("Übertrage alle {} Bildschirme", self.monitors.len());
            return Ok(());
        }
        if self.monitors.get(index as usize).is_none() {
            bail!("Bildschirm {index} gibt es nicht");
        }
        self.start(index as usize)?;
        info!("Wechsel zu Bildschirm {}", index + 1);
        Ok(())
    }
}

impl Drop for PortalCapture {
    fn drop(&mut self) {
        self.pw = None;
        if let Some(tx) = self.portal_stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.portal_thread.take() {
            let _ = t.join();
        }
    }
}

// ------------------------------------------------------------------ Restore-Token

fn token_path(control: bool) -> Option<PathBuf> {
    let name = if control {
        "remotedesktop-restore-token"
    } else {
        "screencast-restore-token"
    };
    dirs::config_dir().map(|d| d.join("remvia").join(name))
}

fn load_token(control: bool) -> Option<String> {
    let t = std::fs::read_to_string(token_path(control)?).ok()?;
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn save_token(control: bool, token: Option<&str>) {
    let Some(path) = token_path(control) else { return };
    let res = match token {
        Some(t) => path
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::write(&path, t)),
        None => std::fs::remove_file(&path).or(Ok(())),
    };
    if let Err(e) = res {
        warn!("Restore-Token nicht gespeichert: {e}");
    }
}

// ------------------------------------------------------------------ Portal

/// Eine laufende Portal-Sitzung.
enum PortalSession {
    /// Ansehen + Steuern.
    Control {
        rd: RemoteDesktop,
        session: Session<RemoteDesktop>,
        streams: Vec<Stream>,
    },
    /// Nur ansehen.
    View { session: Session<Screencast> },
}

struct Negotiated {
    session: PortalSession,
    monitors: Vec<Monitor>,
    fd: OwnedFd,
    token: Option<String>,
}

fn to_monitors(streams: &[Stream]) -> Vec<Monitor> {
    streams
        .iter()
        .map(|s| Monitor {
            node_id: s.pipe_wire_node_id(),
            position: s.position(),
            size: s.size().map(|(w, h)| (w as f64, h as f64)),
        })
        .collect()
}

/// Laufzeit für alle Portal-Aufrufe, die so lange lebt wie der Prozess.
///
/// ashpd hält eine einzige D-Bus-Verbindung prozessweit vor; deren Lese-Task
/// läuft auf der Laufzeit, auf der sie angelegt wurde. Eine Laufzeit je
/// Sitzung würde diesen Task mit der ersten Sitzung beenden – jede weitere
/// Sitzung wartete dann ewig auf Portal-Antworten („Warte auf Bild“).
fn portal_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    if let Some(rt) = RT.get() {
        return Ok(rt);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("remvia-dbus")
        .enable_all()
        .build()?;
    Ok(RT.get_or_init(|| rt))
}

fn portal_thread(
    control: bool,
    ready: SyncSender<Result<(Vec<Monitor>, OwnedFd)>>,
    stop_rx: oneshot::Receiver<()>,
    input: InputReceiver,
    current: Arc<AtomicUsize>,
) {
    let rt = match portal_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };

    rt.block_on(async move {
        let token = load_token(control);
        if token.is_some() {
            info!("Verwende gespeicherte Freigabe (Restore-Token)");
        } else if control {
            info!("Warte auf Bestätigung der Fernsteuerung am Gerät …");
        } else {
            info!("Warte auf Bestätigung der Bildschirmfreigabe am Gerät …");
        }

        let mut result = negotiate(control, token.as_deref()).await;
        if let (Err(e), Some(_)) = (&result, &token) {
            // Token ungültig (z. B. Monitor gewechselt) → ohne Token erneut.
            warn!("Gespeicherte Freigabe ungültig ({e:#}), frage neu an");
            save_token(control, None);
            result = negotiate(control, None).await;
        }
        let neg = match result {
            Ok(n) => n,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        save_token(control, neg.token.as_deref());
        let _ = ready.send(Ok((neg.monitors, neg.fd)));

        let session = neg.session;
        match &session {
            PortalSession::Control { rd, session, streams } => {
                let mut injector = Injector::new(rd, session, to_monitors(streams), current);
                injector.run(input, stop_rx).await;
                injector.release_all().await;
                let _ = session.close().await;
            }
            PortalSession::View { session } => {
                drop(input);
                let _ = stop_rx.await;
                let _ = session.close().await;
            }
        }
    });
}

async fn negotiate(control: bool, token: Option<&str>) -> Result<Negotiated> {
    let sc = Screencast::new()
        .await
        .context("ScreenCast-Portal nicht verfügbar")?;
    let cursor = match sc.available_cursor_modes().await {
        Ok(m) if m.contains(CursorMode::EMBEDDED) => CursorMode::EMBEDDED,
        _ => CursorMode::HIDDEN,
    };

    if control {
        let rd = RemoteDesktop::new()
            .await
            .context("RemoteDesktop-Portal nicht verfügbar")?;
        let session = rd
            .create_session(Default::default())
            .await
            .context("Portal-Sitzung anlegen")?;
        rd.select_devices(
            &session,
            SelectDevicesOptions::default()
                .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                .set_restore_token(token)
                .set_persist_mode(PersistMode::ExplicitlyRevoked),
        )
        .await
        .context("Geräteauswahl")?
        .response()
        .context("Geräteauswahl abgelehnt")?;
        sc.select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(cursor)
                .set_sources(SourceType::MONITOR)
                .set_multiple(true),
        )
        .await
        .context("Quellenauswahl")?
        .response()
        .context("Quellenauswahl abgelehnt")?;

        let started = rd
            .start(&session, None, Default::default())
            .await
            .context("Freigabe starten")?
            .response()
            .context("Fernsteuerung abgelehnt")?;
        if !started.devices().contains(DeviceType::POINTER | DeviceType::KEYBOARD) {
            warn!("Nicht alle Eingabegeräte freigegeben: {:?}", started.devices());
        }
        let streams = started.streams().to_vec();
        if streams.is_empty() {
            bail!("Kein Bildschirm ausgewählt");
        }
        streams.iter().for_each(log_stream);
        let token = started.restore_token().map(str::to_owned);
        let fd = sc
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .context("PipeWire-Verbindung öffnen")?;
        Ok(Negotiated {
            monitors: to_monitors(&streams),
            session: PortalSession::Control { rd, session, streams },
            fd,
            token,
        })
    } else {
        let session = sc
            .create_session(Default::default())
            .await
            .context("Portal-Sitzung anlegen")?;
        sc.select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(cursor)
                .set_sources(SourceType::MONITOR)
                .set_multiple(true)
                .set_restore_token(token)
                .set_persist_mode(PersistMode::ExplicitlyRevoked),
        )
        .await
        .context("Quellenauswahl")?
        .response()
        .context("Quellenauswahl abgelehnt")?;
        let streams = sc
            .start(&session, None, Default::default())
            .await
            .context("Freigabe starten")?
            .response()
            .context("Bildschirmfreigabe abgelehnt")?;
        let list = streams.streams().to_vec();
        if list.is_empty() {
            bail!("Kein Bildschirm ausgewählt");
        }
        list.iter().for_each(log_stream);
        let token = streams.restore_token().map(str::to_owned);
        let fd = sc
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .context("PipeWire-Verbindung öffnen")?;
        Ok(Negotiated {
            monitors: to_monitors(&list),
            session: PortalSession::View { session },
            fd,
            token,
        })
    }
}

fn log_stream(stream: &Stream) {
    if let Some((w, h)) = stream.size() {
        info!("Freigegebener Bildschirm: {w}x{h}");
    }
}

// ------------------------------------------------------------------ Eingaben

/// Pixel Mausrad-Delta aus dem Browser, die einer Raste entsprechen.
const WHEEL_STEP: f32 = 100.0;

struct Injector<'a> {
    rd: &'a RemoteDesktop,
    session: &'a Session<RemoteDesktop>,
    monitors: Vec<Monitor>,
    layout: Layout,
    /// Index des gerade übertragenen Bildschirms oder [`ALL_MONITORS`].
    current: Arc<AtomicUsize>,
    pressed_keys: HashSet<i32>,
    pressed_buttons: HashSet<i32>,
    wheel: (f32, f32),
}

impl<'a> Injector<'a> {
    fn new(
        rd: &'a RemoteDesktop,
        session: &'a Session<RemoteDesktop>,
        monitors: Vec<Monitor>,
        current: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            rd,
            session,
            layout: layout_of_monitors(&monitors),
            monitors,
            current,
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            wheel: (0.0, 0.0),
        }
    }

    async fn run(&mut self, input: InputReceiver, mut stop_rx: oneshot::Receiver<()>) {
        let mut input = InputQueue::new(input);
        if self.monitors.iter().any(|m| m.size.is_none()) {
            warn!("Bildschirmgröße unbekannt – Mausbewegungen teilweise nicht möglich");
        }
        loop {
            tokio::select! {
                ev = input.recv() => {
                    let Some(ev) = ev else { break };
                    if let Err(e) = self.inject(ev).await {
                        debug!("Eingabe nicht ausgeführt: {e}");
                    }
                }
                _ = &mut stop_rx => break,
            }
        }
    }

    async fn inject(&mut self, ev: InputEvent) -> ashpd::Result<()> {
        match ev {
            InputEvent::MouseMove { x, y } => {
                let idx = self.current.load(Ordering::Relaxed);
                let target = if idx == ALL_MONITORS as usize {
                    self.layout
                        .locate(x, y)
                        .and_then(|(i, lx, ly)| Some((self.monitors.get(i)?.node_id, lx, ly)))
                } else {
                    match self.monitors.get(idx) {
                        Some(Monitor { node_id, size: Some((w, h)), .. }) => Some((
                            *node_id,
                            (x.clamp(0.0, 1.0) as f64) * (w - 1.0),
                            (y.clamp(0.0, 1.0) as f64) * (h - 1.0),
                        )),
                        _ => None,
                    }
                };
                if let Some((node_id, x, y)) = target {
                    self.rd
                        .notify_pointer_motion_absolute(self.session, node_id, x, y, Default::default())
                        .await?;
                }
            }
            InputEvent::MouseButton { button, down } => {
                let code = mouse_button_to_evdev(button);
                if down {
                    self.pressed_buttons.insert(code);
                } else if !self.pressed_buttons.remove(&code) {
                    return Ok(()); // nie gedrückt → ignorieren
                }
                self.rd
                    .notify_pointer_button(self.session, code, key_state(down), Default::default())
                    .await?;
            }
            InputEvent::Wheel { dx, dy } => {
                self.wheel.0 += dx;
                self.wheel.1 += dy;
                for (axis, acc) in [(Axis::Vertical, &mut self.wheel.1), (Axis::Horizontal, &mut self.wheel.0)] {
                    let steps = (*acc / WHEEL_STEP).trunc() as i32;
                    if steps != 0 {
                        *acc -= steps as f32 * WHEEL_STEP;
                        self.rd
                            .notify_pointer_axis_discrete(self.session, axis, steps, Default::default())
                            .await?;
                    }
                }
            }
            InputEvent::Key { code, down } => {
                let Some(key) = code_to_evdev(&code) else {
                    debug!("Unbekannte Taste: {code}");
                    return Ok(());
                };
                if down {
                    self.pressed_keys.insert(key);
                } else if !self.pressed_keys.remove(&key) {
                    return Ok(());
                }
                self.rd
                    .notify_keyboard_keycode(self.session, key, key_state(down), Default::default())
                    .await?;
            }
            InputEvent::Text { text } => {
                for ch in text.chars() {
                    let sym = keysym_for(ch);
                    for state in [KeyState::Pressed, KeyState::Released] {
                        self.rd
                            .notify_keyboard_keysym(self.session, sym, state, Default::default())
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Lässt alle noch gedrückten Tasten los, damit z. B. kein Strg hängen bleibt.
    async fn release_all(&mut self) {
        for key in std::mem::take(&mut self.pressed_keys) {
            let _ = self
                .rd
                .notify_keyboard_keycode(self.session, key, KeyState::Released, Default::default())
                .await;
        }
        for btn in std::mem::take(&mut self.pressed_buttons) {
            let _ = self
                .rd
                .notify_pointer_button(self.session, btn, KeyState::Released, Default::default())
                .await;
        }
    }
}

/// X11-Keysym für ein Zeichen (Latin-1 direkt, sonst Unicode-Keysym).
fn keysym_for(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => 0xff0d, // Return
        '\t' => 0xff09,        // Tab
        c if (' '..='~').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) => c as i32,
        c => 0x0100_0000 + c as i32,
    }
}

fn key_state(down: bool) -> KeyState {
    if down {
        KeyState::Pressed
    } else {
        KeyState::Released
    }
}

// ------------------------------------------------------------------ PipeWire

struct StreamData {
    gen: u64,
    tag: usize,
    format: VideoInfoRaw,
    tx: SyncSender<(u64, usize, RawFrame)>,
    disconnected: Arc<AtomicBool>,
}

struct ActiveStream {
    stream: pw::stream::Stream,
    _listener: pw::stream::StreamListener<StreamData>,
}

impl Drop for ActiveStream {
    fn drop(&mut self) {
        let _ = self.stream.disconnect();
    }
}

fn layout_of(format: VideoFormat) -> Option<PixelLayout> {
    match format {
        VideoFormat::BGRx | VideoFormat::BGRA => Some(PixelLayout::BGRA),
        VideoFormat::RGBx | VideoFormat::RGBA => Some(PixelLayout::RGBA),
        VideoFormat::xBGR | VideoFormat::ABGR => Some(PixelLayout::XBGR),
        VideoFormat::RGB => Some(PixelLayout::RGB),
        _ => None,
    }
}

fn open_stream(
    core: &pw::core::Core,
    gen: u64,
    tag: usize,
    node_id: u32,
    fps: u32,
    tx: SyncSender<(u64, usize, RawFrame)>,
    disconnected: Arc<AtomicBool>,
) -> Result<ActiveStream> {
    let stream = pw::stream::Stream::new(
        core,
        "remvia-agent",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let data = StreamData {
        gen,
        tag,
        format: Default::default(),
        tx,
        disconnected,
    };

    let listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, data, _old, new| {
            debug!("PipeWire-Stream {}: {new:?}", data.tag);
            if let StreamState::Error(e) = new {
                warn!("PipeWire-Fehler (Stream {}): {e}", data.tag);
            }
        })
        .param_changed(|_, data, id, param| {
            let Some(param) = param else { return };
            if id != ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param)
            else {
                return;
            };
            if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
                return;
            }
            if data.format.parse(param).is_ok() {
                let size = data.format.size();
                info!(
                    "PipeWire-Format (Stream {}): {:?} {}x{}",
                    data.tag,
                    data.format.format(),
                    size.width,
                    size.height
                );
            }
        })
        .process(|stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(layout) = layout_of(data.format.format()) else {
                return;
            };
            let size = data.format.size();
            let (width, height) = (size.width as usize, size.height as usize);
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };

            let chunk = d.chunk();
            let (offset, len, stride) = (
                chunk.offset() as usize,
                chunk.size() as usize,
                chunk.stride(),
            );
            // Leere Chunks: keine Bildänderung (z. B. nur Cursor bewegt).
            if len == 0 || width == 0 || height == 0 {
                return;
            }
            let stride = if stride > 0 {
                stride as usize
            } else {
                width * layout.bytes_per_pixel
            };
            let Some(bytes) = d.data() else { return };
            let end = (offset + stride * height).min(bytes.len());
            if end <= offset || (end - offset) < stride * (height - 1) + width * layout.bytes_per_pixel
            {
                return;
            }

            let frame = RawFrame {
                data: bytes[offset..end].to_vec(),
                width,
                height,
                stride,
                layout,
            };
            match data.tx.try_send((data.gen, data.tag, frame)) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => data.disconnected.store(true, Ordering::Relaxed),
            }
        })
        .register()?;

    let format = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
            VideoFormat::xBGR,
            VideoFormat::RGB,
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle { width: 1920, height: 1080 },
            spa::utils::Rectangle { width: 1, height: 1 },
            spa::utils::Rectangle { width: 8192, height: 8192 }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: fps, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 1000, denom: 1 }
        ),
    );
    let bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(format),
    )
    .map_err(|e| anyhow!("Format-Parameter: {e:?}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or_else(|| anyhow!("ungültiger Pod"))?];

    stream.connect(
        Direction::Input,
        Some(node_id),
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    Ok(ActiveStream { stream, _listener: listener })
}

fn pipewire_thread(
    fd: OwnedFd,
    fps: u32,
    cmd_rx: Receiver<PwCmd>,
    tx: SyncSender<(u64, usize, RawFrame)>,
    ready_tx: SyncSender<Result<()>>,
) -> Result<()> {
    pw::init();
    let init = (|| -> Result<_> {
        let mainloop = pw::main_loop::MainLoop::new(None)?;
        let context = pw::context::Context::new(&mainloop)?;
        let core = context.connect_fd(fd, None)?;
        Ok((mainloop, context, core))
    })();
    let (mainloop, _context, core) = match init {
        Ok(v) => {
            let _ = ready_tx.send(Ok(()));
            v
        }
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = ready_tx.send(Err(anyhow!("{msg}")));
            return Err(anyhow!("{msg}"));
        }
    };

    let disconnected = Arc::new(AtomicBool::new(false));
    let mut active: Vec<ActiveStream> = Vec::new();
    let pw_loop = mainloop.loop_();

    loop {
        let mut stop = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(PwCmd::Select { gen, nodes }) => {
                    active.clear();
                    for (tag, node_id) in nodes {
                        match open_stream(&core, gen, tag, node_id, fps, tx.clone(), disconnected.clone()) {
                            Ok(s) => active.push(s),
                            Err(e) => warn!("PipeWire-Stream {tag} (Knoten {node_id}): {e:#}"),
                        }
                    }
                }
                Ok(PwCmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                    stop = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if stop || disconnected.load(Ordering::Relaxed) {
            break;
        }
        pw_loop.iterate(Duration::from_millis(20));
    }
    active.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eine Portal-Abfrage, wie sie jede Sitzung zu Beginn macht.
    async fn query() -> bool {
        let fut = async { Screencast::new().await?.available_cursor_modes().await };
        matches!(tokio::time::timeout(Duration::from_secs(5), fut).await, Ok(Ok(_)))
    }

    /// Braucht eine Sitzung mit D-Bus und xdg-desktop-portal.
    #[test]
    #[ignore]
    fn zweite_sitzung_erreicht_portal() {
        for i in 0..3 {
            let ok = std::thread::spawn(|| portal_runtime().unwrap().block_on(query()))
                .join()
                .unwrap();
            assert!(ok, "Sitzung {} bekam keine Portal-Antwort", i + 1);
        }
    }
}
