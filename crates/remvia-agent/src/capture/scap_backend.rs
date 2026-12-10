//! Bildschirmaufnahme für Windows/macOS über `scap`.
//!
//! Noch nicht auf echter Hardware getestet.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, TrySendError},
        Arc,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use scap::{
    capturer::{Capturer, Options, Resolution},
    frame::{Frame, FrameType},
};
use tracing::warn;

use remvia_proto::MonitorInfo;

use super::{RawFrame, ScreenCapture};
use crate::convert::PixelLayout;

pub struct ScapCapture {
    frames: mpsc::Receiver<RawFrame>,
    stop: Arc<AtomicBool>,
}

impl ScapCapture {
    pub fn open(fps: u32) -> Result<Self> {
        if !scap::is_supported() {
            bail!("Bildschirmaufnahme wird auf diesem System nicht unterstützt");
        }
        if !scap::has_permission() {
            scap::request_permission();
            bail!("Berechtigung zur Bildschirmaufnahme fehlt. Bitte erteilen und Agent neu starten.");
        }

        let (tx, frames) = mpsc::sync_channel::<RawFrame>(2);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();

        std::thread::Builder::new()
            .name("remvia-scap".into())
            .spawn(move || {
                let options = Options {
                    fps,
                    show_cursor: true,
                    show_highlight: false,
                    target: None,
                    crop_area: None,
                    output_type: FrameType::BGRAFrame,
                    output_resolution: Resolution::Captured,
                    excluded_targets: None,
                };
                let mut capturer = match Capturer::build(options) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow!("Bildschirmaufnahme: {e}")));
                        return;
                    }
                };
                capturer.start_capture();
                let _ = ready_tx.send(Ok(()));

                while !stop2.load(Ordering::Relaxed) {
                    let Ok(frame) = capturer.get_next_frame() else { break };
                    let (data, w, h, layout) = match frame {
                        Frame::BGRA(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
                        Frame::BGRx(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
                        Frame::BGR0(f) => (f.data, f.width, f.height, PixelLayout::BGRA),
                        Frame::RGBx(f) => (f.data, f.width, f.height, PixelLayout::RGBA),
                        Frame::XBGR(f) => (f.data, f.width, f.height, PixelLayout::XBGR),
                        Frame::RGB(f) => (f.data, f.width, f.height, PixelLayout::RGB),
                        Frame::YUVFrame(_) => {
                            warn!("YUV-Bilder werden noch nicht unterstützt");
                            continue;
                        }
                    };
                    let (width, height) = (w as usize, h as usize);
                    if height == 0 || data.is_empty() {
                        continue;
                    }
                    let stride = data.len() / height;
                    let raw = RawFrame { data, width, height, stride, layout };
                    if let Err(TrySendError::Disconnected(_)) = tx.try_send(raw) {
                        break;
                    }
                }
                capturer.stop_capture();
            })?;

        ready_rx
            .recv()
            .map_err(|_| anyhow!("Aufnahme-Thread unerwartet beendet"))??;
        Ok(Self { frames, stop })
    }
}

impl ScreenCapture for ScapCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        match self.frames.recv_timeout(timeout) {
            Ok(f) => Ok(Some(f)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("Bildschirmaufnahme beendet"),
        }
    }

    fn monitors(&self) -> Vec<MonitorInfo> {
        vec![MonitorInfo { index: 0, name: "Hauptbildschirm".into(), width: 0, height: 0, x: 0, y: 0 }]
    }

    fn current_monitor(&self) -> u32 {
        0
    }

    fn select_monitor(&mut self, _index: u32) -> Result<()> {
        bail!("Monitorwechsel wird unter Windows/macOS noch nicht unterstützt")
    }
}

impl Drop for ScapCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
