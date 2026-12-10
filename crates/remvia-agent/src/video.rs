//! Video-Pipeline: Quelle (Bildschirm oder Testbild) → I420 → VP8.
//!
//! Läuft in einem eigenen Thread, weil Bildschirmaufnahme und Encoding
//! blockierend sind. Kodierte Bilder gehen über einen Kanal an den
//! WebRTC-Track.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Result;
use bytes::Bytes;
use tokio::sync::mpsc;
use tracing::{debug, error, info};

use crate::{
    convert::to_i420,
    encoder::Vp8Encoder,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Screen,
    TestPattern,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoSettings {
    pub source: SourceKind,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Bilder breiter als das werden um einen ganzzahligen Faktor verkleinert
    /// (0 = nie verkleinern).
    pub max_width: u32,
    /// Eingaben des Viewers ausführen (sonst nur ansehen).
    pub control: bool,
}

pub struct EncodedFrame {
    pub data: Bytes,
    pub duration: Duration,
}

/// Läuft, bis sie gedroppt wird oder der Empfänger verschwindet.
pub struct VideoPipeline {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VideoPipeline {
    pub fn start(
        settings: VideoSettings,
        tx: mpsc::Sender<EncodedFrame>,
        input: crate::capture::InputReceiver,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("remvia-video".into())
            .spawn(move || {
                let res = match settings.source {
                    SourceKind::TestPattern => {
                        drop(input);
                        run_test_pattern(settings, &tx, &stop2)
                    }
                    SourceKind::Screen => run_screen(settings, &tx, &stop2, input),
                };
                if let Err(e) = res {
                    error!("Video-Pipeline beendet: {e:#}");
                }
            })
            .expect("Video-Thread starten");
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Nicht joinen: Die Bildschirmaufnahme kann bis zum nächsten Bild
        // blockieren; der Thread beendet sich danach selbst.
        self.thread.take();
    }
}

/// Kodiert Bilder und reicht sie weiter; legt den Encoder bei
/// Auflösungswechsel neu an.
struct Sink<'a> {
    settings: VideoSettings,
    tx: &'a mpsc::Sender<EncodedFrame>,
    encoder: Option<Vp8Encoder>,
    started: Instant,
    last: Option<Instant>,
    frames: u64,
}

impl<'a> Sink<'a> {
    fn new(settings: VideoSettings, tx: &'a mpsc::Sender<EncodedFrame>) -> Self {
        Self {
            settings,
            tx,
            encoder: None,
            started: Instant::now(),
            last: None,
            frames: 0,
        }
    }

    /// Gibt `false` zurück, wenn der Empfänger weg ist.
    fn push(&mut self, i420: &[u8], width: usize, height: usize) -> Result<bool> {
        let needs_new = self
            .encoder
            .as_ref()
            .is_none_or(|e| e.width() != width || e.height() != height);
        if needs_new {
            info!("Encoder: {width}x{height} @ {} fps, {} kbit/s", self.settings.fps, self.settings.bitrate_kbps);
            self.encoder = Some(Vp8Encoder::new(
                width as u32,
                height as u32,
                self.settings.fps,
                self.settings.bitrate_kbps,
            )?);
        }
        let enc = self.encoder.as_mut().expect("Encoder vorhanden");

        let now = Instant::now();
        let duration = self
            .last
            .map(|l| now - l)
            .unwrap_or(Duration::from_millis(1000 / self.settings.fps.max(1) as u64));
        self.last = Some(now);
        let pts = (now - self.started).as_millis() as i64;

        for data in enc.encode(i420, pts, needs_new)? {
            match self.tx.try_send(EncodedFrame { data, duration }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => debug!("Bild verworfen (Netz zu langsam)"),
                Err(mpsc::error::TrySendError::Closed(_)) => return Ok(false),
            }
        }
        self.frames += 1;
        Ok(true)
    }
}

// ------------------------------------------------------------------ Testbild

fn run_test_pattern(
    settings: VideoSettings,
    tx: &mpsc::Sender<EncodedFrame>,
    stop: &AtomicBool,
) -> Result<()> {
    const W: usize = 1280;
    const H: usize = 720;
    let mut sink = Sink::new(settings, tx);
    let mut i420 = vec![0u8; W * H * 3 / 2];
    let frame_time = Duration::from_secs(1) / settings.fps.max(1);
    let mut next = Instant::now();
    let mut t: usize = 0;

    while !stop.load(Ordering::Relaxed) {
        draw_test_pattern(&mut i420, W, H, t);
        if !sink.push(&i420, W, H)? {
            break;
        }
        t += 1;
        next += frame_time;
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    info!("Testbild beendet nach {} Bildern", sink.frames);
    Ok(())
}

/// Farbverlauf mit wanderndem Balken – zeigt sofort, ob Bewegung ankommt.
fn draw_test_pattern(buf: &mut [u8], w: usize, h: usize, t: usize) {
    let (y, uv) = buf.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let bar = (t * 8) % w;
    for row in 0..h {
        for col in 0..w {
            let in_bar = col >= bar && col < bar + 40;
            y[row * w + col] = if in_bar { 235 } else { (16 + (col * 200 / w)) as u8 };
        }
    }
    for row in 0..h / 2 {
        for col in 0..w / 2 {
            u[row * w / 2 + col] = (64 + row * 128 / (h / 2)) as u8;
            v[row * w / 2 + col] = (64 + col * 128 / (w / 2)) as u8;
        }
    }
}

// ------------------------------------------------------------------ Bildschirm

fn run_screen(
    settings: VideoSettings,
    tx: &mpsc::Sender<EncodedFrame>,
    stop: &AtomicBool,
    input: crate::capture::InputReceiver,
) -> Result<()> {
    let mut capture = crate::capture::open(settings.fps, input, settings.control)?;
    info!("Bildschirmaufnahme gestartet");

    let mut sink = Sink::new(settings, tx);
    let mut i420 = Vec::new();
    let mut dims: Option<(usize, usize)> = None;
    let min_interval = Duration::from_secs(1) / settings.fps.max(1);
    let mut last_sent: Option<Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        // Bei unverändertem Bildschirm kommen keine Bilder. Dann jede Sekunde
        // das letzte Bild erneut senden, damit der Stream nicht einschläft.
        let frame = match capture.next_frame(Duration::from_secs(1))? {
            Some(f) => f,
            None => {
                if let Some((w, h)) = dims {
                    last_sent = Some(Instant::now());
                    if !sink.push(&i420, w, h)? {
                        break;
                    }
                }
                continue;
            }
        };
        // Bildrate begrenzen.
        if last_sent.is_some_and(|t| t.elapsed() < min_interval) {
            continue;
        }
        if frame.width < 2 || frame.height < 2 {
            continue;
        }

        let factor = match settings.max_width as usize {
            0 => 1,
            max => (frame.width / max).max(1),
        };
        let (w, h) = to_i420(
            &frame.data,
            frame.width,
            frame.height,
            frame.stride,
            frame.layout,
            factor,
            &mut i420,
        );
        dims = Some((w, h));
        last_sent = Some(Instant::now());
        if !sink.push(&i420, w, h)? {
            break;
        }
    }

    info!("Bildschirmaufnahme beendet nach {} Bildern", sink.frames);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::PixelLayout;

    /// Misst Konvertierung + Encoding für ein 4K-Bild (Verkleinerung auf 1080p).
    /// Ausführen mit: cargo test --release -p remvia-agent -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_4k_to_1080p() {
        let (w, h) = (3840usize, 2160usize);
        let mut frames: Vec<Vec<u8>> = (0..2u8)
            .map(|k| (0..w * h * 4).map(|i| (i as u8).wrapping_mul(7).wrapping_add(k * 31)).collect())
            .collect();
        let mut i420 = Vec::new();
        let mut enc = Vp8Encoder::new(1920, 1080, 30, 4000).unwrap();
        let n = 30;
        let (mut t_conv, mut t_enc) = (Duration::ZERO, Duration::ZERO);
        for i in 0..n {
            frames.swap(0, 1);
            let t0 = Instant::now();
            to_i420(&frames[0], w, h, w * 4, PixelLayout::BGRA, 2, &mut i420);
            let t1 = Instant::now();
            enc.encode(&i420, i as i64 * 33, i == 0).unwrap();
            t_conv += t1 - t0;
            t_enc += t1.elapsed();
        }
        println!(
            "Konvertierung: {:.1} ms/Bild, Encoding: {:.1} ms/Bild → max. {:.0} fps",
            t_conv.as_secs_f64() * 1000.0 / n as f64,
            t_enc.as_secs_f64() * 1000.0 / n as f64,
            n as f64 / (t_conv + t_enc).as_secs_f64()
        );
    }
}
