//! Windows-Dienstmodus: Aufnahme im Helfer (SYSTEM in der Konsolen-Sitzung)
//! per DXGI Desktop Duplication bzw. GDI aus `remvia_win::dxgi`. Folgt dem
//! Eingabe-Desktop, sodass auch Sperrbildschirm, Anmeldung und UAC-Abfragen
//! sichtbar und bedienbar sind.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use tracing::{info, warn};

use remvia_input::Monitor;
use remvia_proto::{MonitorInfo, ALL_MONITORS};
use remvia_win::{desktop, dxgi::Grabber};

use super::{
    composite::Canvas,
    desktop::{input_thread, layout_of, SharedMonitors},
    CaptureEvent, InputReceiver, RawFrame, ScreenCapture,
};
use crate::convert::PixelLayout;

/// Aufnahme eines Bildschirms in einem eigenen Thread (der Thread wird an
/// den Eingabe-Desktop gehängt).
struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Stream {
    fn start(tag: usize, monitor: u64, tx: SyncSender<(usize, RawFrame)>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new().name(format!("remvia-grab-{tag}")).spawn(move || {
            let mut grabber = Grabber::new(monitor);
            while !stop2.load(Ordering::Relaxed) {
                let frame = match grabber.next(Duration::from_millis(100)) {
                    Ok(Some(f)) => f,
                    Ok(None) => continue,
                    Err(e) => {
                        warn!("Aufnahme Bildschirm {tag}: {e:#}");
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                };
                let raw = RawFrame {
                    data: frame.data,
                    width: frame.width,
                    height: frame.height,
                    stride: frame.stride,
                    layout: PixelLayout::BGRA,
                };
                if let Err(TrySendError::Disconnected(_)) = tx.try_send((tag, raw)) {
                    break;
                }
            }
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Warten (höchstens einige 100 ms), damit die alte Duplizierung
        // freigegeben ist, bevor eine neue für denselben Ausgang entsteht.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// So oft nachsehen, ob sich die Bildschirme geändert haben (Anmeldung mit
/// anderer Auflösung, Bildschirm umgesteckt).
const MONITOR_CHECK: Duration = Duration::from_secs(2);

struct Running {
    frames: Receiver<(usize, RawFrame)>,
    _streams: Vec<Stream>,
    canvas: Option<Canvas>,
}

pub struct SystemCapture {
    monitors: SharedMonitors,
    current: Arc<AtomicUsize>,
    running: Option<Running>,
    events: VecDeque<CaptureEvent>,
    last_monitor_check: Instant,
}

impl SystemCapture {
    pub fn open(input: InputReceiver, control: bool) -> Result<Self> {
        if let Err(e) = desktop::attach_input_desktop() {
            warn!("Eingabe-Desktop: {e:#}");
        }
        let monitors = remvia_input::monitors();
        if monitors.is_empty() {
            bail!("Kein Bildschirm gefunden");
        }
        for m in &monitors {
            info!("Bildschirm {}: {}×{} bei {}/{}", m.name, m.width, m.height, m.x, m.y);
        }
        let monitors: SharedMonitors = Arc::new(RwLock::new(monitors));
        let current = Arc::new(AtomicUsize::new(0));
        if control {
            let (m, c) = (monitors.clone(), current.clone());
            std::thread::Builder::new().name("remvia-input".into()).spawn(move || {
                let mut last = Instant::now() - Duration::from_secs(1);
                input_thread(input, m, c, move || {
                    // Vor Eingaben sicherstellen, dass sie auf dem aktiven
                    // Desktop landen (höchstens alle 20 ms prüfen).
                    if last.elapsed() >= Duration::from_millis(20) {
                        last = Instant::now();
                        if desktop::input_desktop_changed() {
                            match desktop::attach_input_desktop() {
                                Ok(name) => info!("Eingaben gehen an Desktop „{name}“"),
                                Err(e) => warn!("Eingabe-Desktop: {e:#}"),
                            }
                        }
                    }
                })
            })?;
        } else {
            drop(input);
        }
        let mut cap =
            Self { monitors, current, running: None, events: VecDeque::new(), last_monitor_check: Instant::now() };
        cap.start(0)?;
        Ok(cap)
    }

    fn screens(&self) -> Vec<Monitor> {
        self.monitors.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Bildschirme neu ermitteln; bei Änderung Aufnahme neu starten.
    fn refresh_monitors(&mut self) -> Result<()> {
        let now = remvia_input::monitors();
        if now.is_empty() || now == self.screens() {
            return Ok(());
        }
        info!("Bildschirme haben sich geändert ({} Stück)", now.len());
        let count = now.len();
        *self.monitors.write().unwrap_or_else(|e| e.into_inner()) = now;
        let index = match self.current.load(Ordering::Relaxed) {
            i if i == ALL_MONITORS as usize && count >= 2 => i,
            i if i < count => i,
            _ => 0,
        };
        self.start(index)?;
        self.events.push_back(CaptureEvent::MonitorsChanged);
        Ok(())
    }

    fn start(&mut self, index: usize) -> Result<()> {
        self.running = None;
        let monitors = self.screens();
        let (tx, frames) = mpsc::sync_channel(2 * monitors.len().max(1));
        let (streams, canvas) = if index == ALL_MONITORS as usize {
            let streams = monitors
                .iter()
                .enumerate()
                .map(|(i, m)| Stream::start(i, m.id, tx.clone()))
                .collect::<Result<Vec<_>>>()?;
            (streams, Some(Canvas::new(layout_of(&monitors))))
        } else {
            let m = monitors.get(index).ok_or_else(|| anyhow!("Bildschirm {index} gibt es nicht"))?;
            (vec![Stream::start(index, m.id, tx)?], None)
        };
        self.running = Some(Running { frames, _streams: streams, canvas });
        self.current.store(index, Ordering::Relaxed);
        Ok(())
    }
}

impl ScreenCapture for SystemCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        if self.last_monitor_check.elapsed() >= MONITOR_CHECK {
            self.last_monitor_check = Instant::now();
            self.refresh_monitors()?;
        }
        let Some(run) = &mut self.running else { bail!("keine Aufnahme") };
        let first = match run.frames.recv_timeout(timeout) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("Bildschirmaufnahme beendet"),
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
