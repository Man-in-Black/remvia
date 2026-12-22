//! Plattformunabhängige Schnittstelle zur Bildschirmaufnahme.
//!
//! - Linux (Wayland und X11): xdg-desktop-portal ScreenCast + PipeWire,
//!   mit Restore-Token, damit die Freigabe nur einmal bestätigt werden muss.
//! - Android: MediaProjection in der App, Eingaben über deren
//!   Bedienungshilfen-Dienst (siehe [`crate::android`]).
//! - Windows/macOS: `scap` (Windows Graphics Capture bzw. ScreenCaptureKit),
//!   Eingaben über `remvia-input` (SendInput bzw. CGEvent).

use std::time::Duration;

use anyhow::Result;

use remvia_proto::{InputEvent, MonitorInfo};

use crate::convert::PixelLayout;

/// Eingabe-Events vom Viewer, die die Aufnahme-Sitzung ausführen soll.
pub type InputReceiver = tokio::sync::mpsc::UnboundedReceiver<InputEvent>;

/// Liest Eingaben und fasst aufgestaute Mausbewegungen zur jeweils letzten
/// zusammen. Sonst arbeitet ein langsamer Injektor (z. B. ein D-Bus-Aufruf je
/// Bewegung) eine wachsende Warteschlange ab und der Zeiger hinkt hinterher.
/// Klicks, Tasten und Rad bleiben in ihrer Reihenfolge erhalten.
pub struct InputQueue {
    rx: InputReceiver,
    next: Option<InputEvent>,
}

impl InputQueue {
    pub fn new(rx: InputReceiver) -> Self {
        Self { rx, next: None }
    }

    #[cfg(target_os = "linux")]
    pub async fn recv(&mut self) -> Option<InputEvent> {
        let ev = match self.next.take() {
            Some(ev) => ev,
            None => self.rx.recv().await?,
        };
        Some(self.latest(ev))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn blocking_recv(&mut self) -> Option<InputEvent> {
        let ev = match self.next.take() {
            Some(ev) => ev,
            None => self.rx.blocking_recv()?,
        };
        Some(self.latest(ev))
    }

    fn latest(&mut self, mut ev: InputEvent) -> InputEvent {
        match &mut ev {
            InputEvent::MouseMove { .. } => {
                while let Ok(n) = self.rx.try_recv() {
                    if matches!(n, InputEvent::MouseMove { .. }) {
                        ev = n;
                    } else {
                        self.next = Some(n);
                        break;
                    }
                }
            }
            InputEvent::MouseMoveRel { dx, dy } => {
                // Aufgestaute relative Bewegungen summieren statt verwerfen, damit
                // Kameradrehungen exakt bleiben.
                while let Ok(n) = self.rx.try_recv() {
                    if let InputEvent::MouseMoveRel { dx: ndx, dy: ndy } = n {
                        *dx += ndx;
                        *dy += ndy;
                    } else {
                        self.next = Some(n);
                        break;
                    }
                }
            }
            _ => {}
        }
        ev
    }
}

#[cfg(target_os = "android")]
mod android;
#[cfg_attr(target_os = "android", allow(dead_code))]
mod composite;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod desktop;
#[cfg(target_os = "linux")]
mod kscreen;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(windows)]
mod system;

/// Windows-Helfer: Aufnahme als SYSTEM über DXGI/GDI statt WGC.
#[cfg(windows)]
static SYSTEM_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Im Helfer des Windows-Dienstes einmal beim Start aufrufen.
#[cfg(windows)]
pub fn use_system_capture() {
    SYSTEM_CAPTURE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Ein unkomprimiertes Bild, wie es von der Aufnahme kommt.
pub struct RawFrame {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// Bytes pro Zeile in `data`.
    pub stride: usize,
    pub layout: PixelLayout,
}

/// Meldungen der Aufnahme außer der Reihe.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub enum CaptureEvent {
    /// Hinweis für den Viewer (z. B. Gerät gesperrt).
    Notice(String),
    /// Bildschirme haben sich geändert; [`ScreenCapture::monitors`] und
    /// [`ScreenCapture::current_monitor`] neu abfragen.
    MonitorsChanged,
}

pub trait ScreenCapture {
    /// Wartet höchstens `timeout` auf das nächste Bild.
    /// `Ok(None)` heißt: kein neues Bild (Bildschirm unverändert).
    /// `Err` heißt: Aufnahme beendet.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>>;

    /// Freigegebene Bildschirme.
    fn monitors(&self) -> Vec<MonitorInfo>;

    fn current_monitor(&self) -> u32;

    /// Wechselt den übertragenen Bildschirm; [`remvia_proto::ALL_MONITORS`]
    /// überträgt alle zusammen.
    fn select_monitor(&mut self, index: u32) -> Result<()>;

    /// Nächste angefallene Meldung, nach jedem [`Self::next_frame`] abholen.
    fn poll_event(&mut self) -> Option<CaptureEvent> {
        None
    }

    /// Ob das Zielsystem Auflösungswechsel / virtuelles Display unterstützt.
    fn supports_resolution_change(&self) -> bool {
        false
    }

    /// Ändert die Auflösung des aktiven Monitors oder schaltet auf ein
    /// virtuelles Display um (`0×0` = Originalauflösung wiederherstellen).
    fn set_resolution(&mut self, _width: u32, _height: u32, _virtual_display: bool) -> Result<()> {
        anyhow::bail!("Auflösungswechsel wird auf diesem System nicht unterstützt")
    }
}

/// Öffnet die Bildschirmaufnahme. Kann blockieren, bis der Benutzer die
/// Freigabe bestätigt hat. Mit `control` werden die Eingaben aus `input`
/// auf dem Gerät ausgeführt.
pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Box<dyn ScreenCapture>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(portal::PortalCapture::open(fps, input, control)?))
    }
    #[cfg(windows)]
    if SYSTEM_CAPTURE.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = fps;
        return Ok(Box::new(system::SystemCapture::open(input, control)?));
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        Ok(Box::new(desktop::DesktopCapture::open(fps, input, control)?))
    }
    #[cfg(target_os = "android")]
    {
        Ok(Box::new(android::AndroidCapture::open(fps, input, control)?))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use remvia_proto::MouseButton;

    fn mv(x: f32) -> InputEvent {
        InputEvent::MouseMove { x, y: 0.0 }
    }

    #[tokio::test]
    async fn fasst_mausbewegungen_zusammen() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for ev in [mv(0.1), mv(0.2), mv(0.3), InputEvent::MouseButton { button: MouseButton::Left, down: true }, mv(0.4), mv(0.5)] {
            tx.send(ev).unwrap();
        }
        drop(tx);
        let mut q = InputQueue::new(rx);
        assert!(matches!(q.recv().await, Some(InputEvent::MouseMove { x, .. }) if x == 0.3));
        assert!(matches!(q.recv().await, Some(InputEvent::MouseButton { down: true, .. })));
        assert!(matches!(q.recv().await, Some(InputEvent::MouseMove { x, .. }) if x == 0.5));
        assert!(q.recv().await.is_none());
    }
}
