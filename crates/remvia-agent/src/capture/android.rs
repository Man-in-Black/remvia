//! Android: Die App nimmt den Bildschirm per MediaProjection auf und schickt
//! RGBA-Bilder über die Brücke; Eingaben gehen an ihren Bedienungshilfen-Dienst.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use remvia_proto::MonitorInfo;
use tracing::info;

use super::{InputReceiver, RawFrame, ScreenCapture};

/// So lange auf das erste Bild warten (die App muss ggf. erst die Freigabe
/// einholen).
const FIRST_FRAME: Duration = Duration::from_secs(60);

pub struct AndroidCapture {
    frames: Receiver<Result<RawFrame, String>>,
    size: (usize, usize),
    pending: Option<RawFrame>,
}

impl AndroidCapture {
    pub fn open(fps: u32, input: InputReceiver, control: bool) -> Result<Self> {
        let frames = crate::android::start_capture(fps);
        let first = match frames.recv_timeout(FIRST_FRAME) {
            Ok(Ok(f)) => f,
            Ok(Err(msg)) => {
                crate::android::stop_capture();
                bail!("{msg}");
            }
            Err(_) => {
                crate::android::stop_capture();
                bail!("Keine Bildschirmfreigabe – bitte in der Remvia-App „Freigabe starten“ wählen");
            }
        };
        info!("Bildschirmaufnahme: {}×{}", first.width, first.height);
        if control {
            std::thread::Builder::new()
                .name("remvia-input".into())
                .spawn(move || forward_input(input))
                .map_err(|e| anyhow!("Eingabe-Thread: {e}"))?;
        }
        Ok(Self { frames, size: (first.width, first.height), pending: Some(first) })
    }
}

fn forward_input(input: InputReceiver) {
    let mut input = super::InputQueue::new(input);
    while let Some(ev) = input.blocking_recv() {
        crate::android::input(&ev);
    }
}

impl ScreenCapture for AndroidCapture {
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<RawFrame>> {
        if let Some(f) = self.pending.take() {
            return Ok(Some(f));
        }
        match self.frames.recv_timeout(timeout) {
            Ok(Ok(f)) => {
                self.size = (f.width, f.height);
                Ok(Some(f))
            }
            Ok(Err(msg)) => bail!("{msg}"),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("Bildschirmaufnahme beendet"),
        }
    }

    fn monitors(&self) -> Vec<MonitorInfo> {
        vec![MonitorInfo {
            index: 0,
            name: "Bildschirm".into(),
            width: self.size.0 as u32,
            height: self.size.1 as u32,
            x: 0,
            y: 0,
        }]
    }

    fn current_monitor(&self) -> u32 {
        0
    }

    fn select_monitor(&mut self, index: u32) -> Result<()> {
        if index == 0 {
            Ok(())
        } else {
            bail!("Android hat nur einen Bildschirm")
        }
    }
}

impl Drop for AndroidCapture {
    fn drop(&mut self) {
        crate::android::stop_capture();
    }
}
