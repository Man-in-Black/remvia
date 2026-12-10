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
        atomic::{AtomicBool, Ordering},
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
use remvia_proto::InputEvent;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use super::{InputReceiver, RawFrame, ScreenCapture};
use crate::{
    convert::PixelLayout,
    keymap::{code_to_evdev, mouse_button_to_evdev},
};

pub struct PortalCapture {
    frames: Receiver<RawFrame>,
    stop: Arc<AtomicBool>,
    portal_stop: Option<oneshot::Sender<()>>,
    portal_thread: Option<JoinHandle<()>>,
    pw_thread: Option<JoinHandle<()>>,
}

impl PortalCapture {
    /// `control`: Fernsteuerung anfragen (RemoteDesktop) statt nur Ansehen.
    pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, OwnedFd)>>(1);
        let (portal_stop, stop_rx) = oneshot::channel();

        let portal_thread = std::thread::Builder::new()
            .name("remvia-portal".into())
            .spawn(move || portal_thread(control, ready_tx, stop_rx, input))?;

        // Wartet ohne Zeitlimit: Der Benutzer muss die Freigabe bestätigen.
        let (node_id, fd) = ready_rx
            .recv()
            .map_err(|_| anyhow!("Portal-Thread unerwartet beendet"))??;
        info!("Freigabe erteilt (PipeWire-Knoten {node_id})");

        let stop = Arc::new(AtomicBool::new(false));
        let (frame_tx, frames) = mpsc::sync_channel::<RawFrame>(2);
        let stop2 = stop.clone();
        let pw_thread = std::thread::Builder::new()
            .name("remvia-pipewire".into())
            .spawn(move || {
                if let Err(e) = pipewire_thread(node_id, fd, fps, frame_tx, &stop2) {
                    warn!("PipeWire: {e:#}");
                }
            })?;

        Ok(Self {
            frames,
            stop,
            portal_stop: Some(portal_stop),
            portal_thread: Some(portal_thread),
            pw_thread: Some(pw_thread),
        })
    }
}

impl ScreenCapture for PortalCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        match self.frames.recv_timeout(timeout) {
            Ok(f) => Ok(Some(f)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("PipeWire-Stream beendet"),
        }
    }
}

impl Drop for PortalCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(tx) = self.portal_stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.pw_thread.take() {
            let _ = t.join();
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
        stream: Stream,
    },
    /// Nur ansehen.
    View { session: Session<Screencast> },
}

struct Negotiated {
    session: PortalSession,
    node_id: u32,
    fd: OwnedFd,
    token: Option<String>,
}

fn portal_thread(
    control: bool,
    ready: SyncSender<Result<(u32, OwnedFd)>>,
    stop_rx: oneshot::Receiver<()>,
    input: InputReceiver,
) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready.send(Err(e.into()));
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
        let _ = ready.send(Ok((neg.node_id, neg.fd)));

        let session = neg.session;
        match &session {
            PortalSession::Control { rd, session, stream } => {
                let mut injector = Injector::new(rd, session, stream);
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
                .set_multiple(false),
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
        let stream = started
            .streams()
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("Kein Bildschirm ausgewählt"))?;
        log_stream(&stream);
        let token = started.restore_token().map(str::to_owned);
        let fd = sc
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .context("PipeWire-Verbindung öffnen")?;
        Ok(Negotiated {
            node_id: stream.pipe_wire_node_id(),
            session: PortalSession::Control { rd, session, stream },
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
                .set_multiple(false)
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
        let stream = streams
            .streams()
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("Kein Bildschirm ausgewählt"))?;
        log_stream(&stream);
        let token = streams.restore_token().map(str::to_owned);
        let fd = sc
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .context("PipeWire-Verbindung öffnen")?;
        Ok(Negotiated {
            node_id: stream.pipe_wire_node_id(),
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
    node_id: u32,
    /// Logische Größe des Bildschirms (Koordinatenraum für absolute Bewegungen).
    size: Option<(f64, f64)>,
    pressed_keys: HashSet<i32>,
    pressed_buttons: HashSet<i32>,
    wheel: (f32, f32),
}

impl<'a> Injector<'a> {
    fn new(rd: &'a RemoteDesktop, session: &'a Session<RemoteDesktop>, stream: &Stream) -> Self {
        Self {
            rd,
            session,
            node_id: stream.pipe_wire_node_id(),
            size: stream.size().map(|(w, h)| (w as f64, h as f64)),
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            wheel: (0.0, 0.0),
        }
    }

    async fn run(&mut self, mut input: InputReceiver, mut stop_rx: oneshot::Receiver<()>) {
        if self.size.is_none() {
            warn!("Bildschirmgröße unbekannt – Mausbewegungen werden ignoriert");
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
                if let Some((w, h)) = self.size {
                    let x = (x.clamp(0.0, 1.0) as f64) * (w - 1.0);
                    let y = (y.clamp(0.0, 1.0) as f64) * (h - 1.0);
                    self.rd
                        .notify_pointer_motion_absolute(self.session, self.node_id, x, y, Default::default())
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
            InputEvent::Text { .. } => {
                debug!("Text-Eingabe noch nicht unterstützt");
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

fn key_state(down: bool) -> KeyState {
    if down {
        KeyState::Pressed
    } else {
        KeyState::Released
    }
}

// ------------------------------------------------------------------ PipeWire

struct StreamData {
    format: VideoInfoRaw,
    tx: SyncSender<RawFrame>,
    failed: Arc<AtomicBool>,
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

fn pipewire_thread(
    node_id: u32,
    fd: OwnedFd,
    fps: u32,
    tx: SyncSender<RawFrame>,
    stop: &AtomicBool,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoop::new(None)?;
    let context = pw::context::Context::new(&mainloop)?;
    let core = context.connect_fd(fd, None)?;

    let stream = pw::stream::Stream::new(
        &core,
        "remvia-agent",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let failed = Arc::new(AtomicBool::new(false));
    let data = StreamData {
        format: Default::default(),
        tx,
        failed: failed.clone(),
    };

    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, data, _old, new| {
            debug!("PipeWire-Stream: {new:?}");
            if let StreamState::Error(e) = new {
                warn!("PipeWire-Fehler: {e}");
                data.failed.store(true, Ordering::Relaxed);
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
                    "PipeWire-Format: {:?} {}x{}",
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
            match data.tx.try_send(frame) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => data.failed.store(true, Ordering::Relaxed),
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

    let pw_loop = mainloop.loop_();
    while !stop.load(Ordering::Relaxed) && !failed.load(Ordering::Relaxed) {
        pw_loop.iterate(Duration::from_millis(50));
    }
    let _ = stream.disconnect();
    Ok(())
}
