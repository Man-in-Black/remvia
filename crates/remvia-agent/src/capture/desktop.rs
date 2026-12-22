//! Windows/macOS: Bildschirmaufnahme über `scap` (Windows Graphics Capture
//! bzw. ScreenCaptureKit), Eingaben über `remvia-input` (SendInput bzw.
//! CGEvent).
//!
//! Jeder Bildschirm läuft in einem eigenen Aufnahme-Thread; „Alle Monitore“
//! setzt die Bilder wie unter Linux zu einer Leinwand zusammen.
//!
//! Windows: Während Sperrbildschirm, Anmeldung oder UAC-Abfrage ist der
//! gesicherte Desktop aktiv. Den kann ein Benutzerprozess weder aufnehmen
//! noch bedienen; danach liefert die alte Aufnahme oft nur noch Schwarz.
//! Daher wird der Desktop überwacht und die Aufnahme beim Wechsel zurück
//! zum normalen Desktop neu gestartet.

use std::{
    collections::VecDeque,
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use scap::{
    capturer::{Capturer, Options, Resolution},
    frame::{Frame, FrameType},
    Target,
};
use tracing::{info, warn};

use remvia_input::Monitor;
use remvia_proto::{InputEvent, MonitorInfo, ALL_MONITORS};

use super::{
    composite::{Canvas, Layout},
    CaptureEvent, InputQueue, InputReceiver, RawFrame, ScreenCapture,
};
use crate::convert::PixelLayout;

pub(super) fn layout_of(monitors: &[Monitor]) -> Layout {
    let list: Vec<_> = monitors
        .iter()
        .map(|m| (Some((m.x.round() as i32, m.y.round() as i32)), Some((m.width, m.height))))
        .collect();
    Layout::new(&list)
}

/// scap-Ziel zum Übergeben an den Aufnahme-Thread. Enthält unter Windows
/// ein `HMONITOR`, das nur ein Bezeichner ist und threadübergreifend gilt.
struct SendTarget(Target);
// SAFETY: HMONITOR bzw. CGDisplay sind reine IDs ohne Thread-Bindung.
unsafe impl Send for SendTarget {}

impl SendTarget {
    // Als Methode, damit die Closure das ganze `SendTarget` übernimmt und
    // nicht nur das Feld (disjunktes Capturing).
    fn into_inner(self) -> Target {
        self.0
    }
}

/// Aufnahme eines Bildschirms in einem eigenen Thread.
struct Stream {
    stop: Arc<AtomicBool>,
}

impl Stream {
    fn start(tag: usize, target: Target, fps: u32, tx: SyncSender<(usize, RawFrame)>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let target = SendTarget(target);
        std::thread::Builder::new()
            .name(format!("remvia-capture-{tag}"))
            .spawn(move || {
                let target = target.into_inner();
                let options = Options {
                    fps,
                    show_cursor: true,
                    show_highlight: false,
                    target: Some(target),
                    crop_area: None,
                    output_type: FrameType::BGRAFrame,
                    output_resolution: Resolution::Captured,
                    excluded_targets: None,
                };
                let mut capturer = match Capturer::build(options) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow!("Bildschirmaufnahme: {e:?}")));
                        return;
                    }
                };
                capturer.start_capture();
                let _ = ready_tx.send(Ok(()));

                // Blockiert bis zum nächsten Bild; bei unverändertem Bildschirm
                // endet der Thread daher erst mit dem nächsten Bild.
                while !stop2.load(Ordering::Relaxed) {
                    let Ok(frame) = capturer.get_next_frame() else { break };
                    let Some(raw) = to_raw(frame) else { continue };
                    if let Err(TrySendError::Disconnected(_)) = tx.try_send((tag, raw)) {
                        break;
                    }
                }
                capturer.stop_capture();
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow!("Aufnahme-Thread unerwartet beendet"))??;
        Ok(Self { stop })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn to_raw(frame: Frame) -> Option<RawFrame> {
    let (data, w, h, layout) = match frame {
        Frame::BGRA(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
        Frame::BGRx(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
        Frame::BGR0(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
        Frame::RGBx(f) => (f.data, f.width, f.height, PixelLayout::RGBA),
        Frame::XBGR(f) => (f.data, f.width, f.height, PixelLayout::XBGR),
        Frame::RGB(f) => (f.data, f.width, f.height, PixelLayout::RGB),
        Frame::YUVFrame(_) => {
            warn!("YUV-Bilder werden nicht unterstützt");
            return None;
        }
    };
    let (width, height) = (w.max(0) as usize, h.max(0) as usize);
    if width == 0 || height == 0 || data.is_empty() {
        return None;
    }
    let stride = data.len() / height;
    if stride < width * layout.bytes_per_pixel {
        return None;
    }
    Some(RawFrame { data, width, height, stride, layout })
}

/// Bildschirme von scap, passend zur Reihenfolge von `monitors`.
fn scap_targets(monitors: &[Monitor]) -> Result<Vec<Target>> {
    // scap zählt unter Windows auch alle Fenster auf und kann dabei paniken.
    let all = std::panic::catch_unwind(AssertUnwindSafe(scap::get_all_targets))
        .map_err(|_| anyhow!("Bildschirme konnten nicht ermittelt werden"))?;
    let displays: Vec<Target> = all.into_iter().filter(|t| matches!(t, Target::Display(_))).collect();
    if displays.is_empty() {
        bail!("Kein Bildschirm gefunden");
    }
    let id_of = |t: &Target| match t {
        Target::Display(d) => d.id,
        Target::Window(w) => w.id,
    };
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            displays
                .iter()
                .find(|t| id_of(t) == m.id as u32)
                .or_else(|| displays.get(i))
                .unwrap_or(&displays[0])
                .clone()
        })
        .collect())
}

struct Running {
    frames: Receiver<(usize, RawFrame)>,
    _streams: Vec<Stream>,
    canvas: Option<Canvas>,
}

/// Bildschirme, geteilt mit dem Eingabe-Thread (ändern sich nach dem
/// Entsperren, falls inzwischen ein Bildschirm umgesteckt wurde).
pub(super) type SharedMonitors = Arc<RwLock<Vec<Monitor>>>;

/// Neustart nach unerwartetem Ende der Aufnahme höchstens so oft.
const RESTART_INTERVAL: Duration = Duration::from_secs(5);
/// So lange darf der Neustart nach dem Entsperren scheitern.
const REOPEN_GRACE: Duration = Duration::from_secs(15);

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub struct DesktopCapture {
    monitors: SharedMonitors,
    targets: Vec<Target>,
    fps: u32,
    control: bool,
    /// Index des übertragenen Bildschirms oder [`ALL_MONITORS`]; wird vom
    /// Eingabe-Thread gelesen.
    current: Arc<AtomicUsize>,
    /// `None`, solange die Aufnahme pausiert (gesicherter Desktop) oder ein
    /// Neustart aussteht.
    running: Option<Running>,
    events: VecDeque<CaptureEvent>,
    /// Gesicherter Desktop aktiv (nur Windows).
    secure: bool,
    last_check: Option<Instant>,
    last_restart: Option<Instant>,
    /// Seit wann der Neustart scheitert.
    reopen_failing: Option<Instant>,
    /// Neustart erst ab hier (Windows braucht nach dem Entsperren einen
    /// Moment, bis sich der Desktop wieder aufnehmen lässt).
    resume_at: Option<Instant>,
}

impl DesktopCapture {
    pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Self> {
        if !scap::is_supported() {
            bail!("Bildschirmaufnahme wird auf diesem System nicht unterstützt");
        }
        if !scap::has_permission() {
            scap::request_permission();
            bail!(
                "Berechtigung zur Bildschirmaufnahme fehlt. Bitte unter Systemeinstellungen → Datenschutz & \
                 Sicherheit → Bildschirmaufnahme erlauben und Remvia neu starten."
            );
        }
        let (monitors, targets) = enumerate()?;
        for m in &monitors {
            info!("Bildschirm {}: {}×{} bei {}/{}", m.name, m.width, m.height, m.x, m.y);
        }
        let monitors: SharedMonitors = Arc::new(RwLock::new(monitors));

        let current = Arc::new(AtomicUsize::new(0));
        if control {
            if !remvia_input::control_permission(true) {
                warn!(
                    "Fernsteuerung nicht erlaubt: Bitte Remvia unter Systemeinstellungen → Datenschutz & Sicherheit → \
                     Bedienungshilfen freigeben. Bis dahin nur Ansehen."
                );
            }
            let (m, c) = (monitors.clone(), current.clone());
            std::thread::Builder::new()
                .name("remvia-input".into())
                .spawn(move || input_thread(input, m, c, || {}))?;
        } else {
            drop(input);
        }

        let mut cap = Self {
            monitors,
            targets,
            fps,
            control,
            current,
            running: None,
            events: VecDeque::new(),
            secure: false,
            last_check: None,
            last_restart: None,
            reopen_failing: None,
            resume_at: None,
        };
        cap.check_desktop();
        if cap.secure {
            // Aufnahme trotzdem starten: zeigt je nach Windows-Version das
            // Sperrbild oder das letzte Bild des Desktops.
            if let Err(e) = cap.start(0) {
                warn!("Aufnahme bei gesperrtem Gerät nicht möglich, warte auf Anmeldung: {e:#}");
            }
        } else {
            cap.start(0)?;
        }
        Ok(cap)
    }

    fn screens(&self) -> Vec<Monitor> {
        self.monitors.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn start(&mut self, index: usize) -> Result<()> {
        self.running = None;
        let monitors = self.screens();
        let (tx, frames) = mpsc::sync_channel(2 * monitors.len().max(1));
        let (streams, canvas) = if index == ALL_MONITORS as usize {
            let streams = self
                .targets
                .iter()
                .enumerate()
                .map(|(i, t)| Stream::start(i, t.clone(), self.fps, tx.clone()))
                .collect::<Result<Vec<_>>>()?;
            (streams, Some(Canvas::new(layout_of(&monitors))))
        } else {
            let t = self.targets.get(index).ok_or_else(|| anyhow!("Bildschirm {index} gibt es nicht"))?;
            (vec![Stream::start(index, t.clone(), self.fps, tx)?], None)
        };
        self.running = Some(Running { frames, _streams: streams, canvas });
        self.current.store(index, Ordering::Relaxed);
        Ok(())
    }

    /// Bildschirme neu ermitteln und die Aufnahme neu starten.
    fn reopen(&mut self) -> Result<()> {
        self.running = None;
        let (monitors, targets) = enumerate()?;
        let count = monitors.len();
        {
            let mut shared = self.monitors.write().unwrap_or_else(|e| e.into_inner());
            if *shared != monitors {
                info!("Bildschirme haben sich geändert ({count} Stück)");
                *shared = monitors;
                self.events.push_back(CaptureEvent::MonitorsChanged);
            }
        }
        self.targets = targets;
        let index = match self.current.load(Ordering::Relaxed) {
            i if i == ALL_MONITORS as usize && count >= 2 => i,
            i if i < count => i,
            _ => 0,
        };
        self.start(index)?;
        self.last_restart = Some(Instant::now());
        Ok(())
    }

    /// Prüft höchstens zweimal pro Sekunde, ob der gesicherte Desktop
    /// (Sperrbildschirm, Anmeldung, UAC) aktiv ist, und startet die
    /// Aufnahme nach der Rückkehr zum normalen Desktop neu.
    fn check_desktop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            if self.last_check.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
                return;
            }
            self.last_check = Some(Instant::now());
            let secure = remvia_input::secure_desktop_active();
            if secure == self.secure {
                return;
            }
            self.secure = secure;
            if secure {
                info!("Gesicherter Desktop aktiv (Sperrbildschirm, Anmeldung oder UAC-Abfrage)");
                if self.control {
                    self.events.push_back(CaptureEvent::Notice(
                        "Das Gerät ist gesperrt oder zeigt eine Sicherheitsabfrage. Remvia kann diesen Bildschirm \
                         nicht bedienen – Eingaben wirken erst wieder, wenn sich jemand am Gerät angemeldet hat."
                            .into(),
                    ));
                }
            } else {
                info!("Normaler Desktop wieder aktiv, starte Bildschirmaufnahme neu");
                // Erst nach dem Umschalten lässt sich der Desktop aufnehmen.
                self.running = None;
                self.reopen_failing = None;
                self.resume_at = Some(Instant::now() + Duration::from_millis(700));
            }
        }
    }
}

impl ScreenCapture for DesktopCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        self.check_desktop();
        if self.running.is_none() {
            // Pausiert: auf dem gesicherten Desktop warten, sonst neu starten.
            let wait = timeout.min(Duration::from_millis(250));
            if self.secure || self.resume_at.is_some_and(|t| Instant::now() < t) {
                std::thread::sleep(wait);
                return Ok(None);
            }
            if let Err(e) = self.reopen() {
                let since = *self.reopen_failing.get_or_insert_with(Instant::now);
                if since.elapsed() > REOPEN_GRACE {
                    return Err(e.context("Bildschirmaufnahme lässt sich nicht neu starten"));
                }
                warn!("Neustart der Bildschirmaufnahme: {e:#}");
                std::thread::sleep(wait);
                return Ok(None);
            }
            self.reopen_failing = None;
        }
        let Some(run) = &mut self.running else { return Ok(None) };
        let first = match run.frames.recv_timeout(timeout) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                // Z. B. beim Umschalten auf den gesicherten Desktop: auf dem
                // normalen Desktop neu starten, aber nicht in Dauerschleife.
                if self.secure || self.last_restart.is_none_or(|t| t.elapsed() > RESTART_INTERVAL) {
                    warn!("Bildschirmaufnahme unerwartet beendet, starte neu");
                    self.running = None;
                    self.last_restart = Some(Instant::now());
                    return Ok(None);
                }
                bail!("Bildschirmaufnahme beendet");
            }
        };
        let Some(canvas) = &mut run.canvas else { return Ok(Some(first.1)) };
        canvas.draw(first.0, &first.1);
        while let Ok((i, f)) = run.frames.try_recv() {
            canvas.draw(i, &f);
        }
        Ok(Some(canvas.frame()))
    }

    fn monitors(&self) -> Vec<MonitorInfo> {
        let monitors = self.screens();
        let layout = layout_of(&monitors);
        monitors
            .iter()
            .zip(&layout.rects)
            .enumerate()
            .map(|(i, (m, r))| MonitorInfo {
                index: i as u32,
                name: m.name.clone(),
                width: m.width as u32,
                height: m.height as u32,
                x: r.x as i32,
                y: r.y as i32,
            })
            .collect()
    }

    fn current_monitor(&self) -> u32 {
        let c = self.current.load(Ordering::Relaxed);
        if c == ALL_MONITORS as usize { ALL_MONITORS } else { c as u32 }
    }

    fn select_monitor(&mut self, index: u32) -> Result<()> {
        let count = self.screens().len();
        if index == ALL_MONITORS {
            if count < 2 {
                bail!("Nur ein Bildschirm vorhanden");
            }
            self.start(ALL_MONITORS as usize)?;
            info!("Übertrage alle {count} Bildschirme");
            return Ok(());
        }
        if index as usize >= count {
            bail!("Bildschirm {index} gibt es nicht");
        }
        self.start(index as usize)?;
        info!("Wechsel zu Bildschirm {}", index + 1);
        Ok(())
    }

    fn poll_event(&mut self) -> Option<CaptureEvent> {
        self.events.pop_front()
    }
}

/// Bildschirme und passende scap-Ziele.
fn enumerate() -> Result<(Vec<Monitor>, Vec<Target>)> {
    let mut monitors = remvia_input::monitors();
    if monitors.is_empty() {
        bail!("Kein Bildschirm gefunden");
    }
    let targets = scap_targets(&monitors)?;
    monitors.truncate(targets.len());
    Ok((monitors, targets))
}

/// Führt die Eingaben des Viewers aus, bis der Kanal geschlossen wird.
/// `before` läuft vor jeder Eingabe (Helfer: Thread an den Eingabe-Desktop hängen).
pub(super) fn input_thread(
    input: InputReceiver,
    monitors: SharedMonitors,
    current: Arc<AtomicUsize>,
    mut before: impl FnMut(),
) {
    let mut input = InputQueue::new(input);
    let mut inj = remvia_input::Injector::new();
    while let Some(ev) = input.blocking_recv() {
        before();
        match ev {
            InputEvent::MouseMove { x, y } => {
                let idx = current.load(Ordering::Relaxed);
                let monitors = monitors.read().unwrap_or_else(|e| e.into_inner());
                let point = if idx == ALL_MONITORS as usize {
                    layout_of(&monitors)
                        .locate(x, y)
                        .and_then(|(i, lx, ly)| monitors.get(i).map(|m| (m.x + lx, m.y + ly)))
                } else {
                    monitors.get(idx).map(|m| m.point(x, y))
                };
                if let Some((px, py)) = point {
                    inj.move_to(px, py);
                }
            }
            InputEvent::MouseMoveRel { dx, dy } => inj.move_rel(dx as f64, dy as f64),
            InputEvent::MouseButton { button, down } => inj.button(button, down),
            InputEvent::Wheel { dx, dy } => inj.wheel(dx, dy),
            InputEvent::Key { code, down } => inj.key(&code, down),
            InputEvent::Text { text } => inj.text(&text),
        }
    }
    inj.release_all();
}
