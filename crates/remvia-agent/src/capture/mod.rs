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

#[cfg(target_os = "android")]
mod android;
#[cfg_attr(target_os = "android", allow(dead_code))]
mod composite;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod desktop;
#[cfg(target_os = "linux")]
mod portal;

/// Ein unkomprimiertes Bild, wie es von der Aufnahme kommt.
pub struct RawFrame {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// Bytes pro Zeile in `data`.
    pub stride: usize,
    pub layout: PixelLayout,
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
}

/// Öffnet die Bildschirmaufnahme. Kann blockieren, bis der Benutzer die
/// Freigabe bestätigt hat. Mit `control` werden die Eingaben aus `input`
/// auf dem Gerät ausgeführt.
pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Box<dyn ScreenCapture>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(portal::PortalCapture::open(fps, input, control)?))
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
