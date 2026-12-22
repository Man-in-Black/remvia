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
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::{
    capture::CaptureEvent,
    convert::to_i420,
    encoder::VideoEncoder,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    Screen,
    TestPattern,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct VideoSettings {
    pub source: SourceKind,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Bilder breiter als das werden um einen ganzzahligen Faktor verkleinert
    /// (0 = nie verkleinern).
    pub max_width: u32,
    /// Eingaben des Viewers ausführen (sonst nur ansehen).
    pub control: bool,
    /// Video-Codec (Hardware-H.264 oder Software-VP8).
    #[serde(default)]
    pub codec: remvia_proto::VideoCodec,
}

/// Befehle an die laufende Pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VideoCommand {
    SelectMonitor(u32),
    /// Bildrate und Bitrate ändern (Werte bereits begrenzt).
    SetQuality { fps: u32, bitrate_kbps: u32 },
    /// Echtzeit-/Low-Latency-Modus (60 fps, hohe Bitrate, minimaler Puffer) umschalten.
    SetRealtime(bool),
    /// Ziel-Auflösung ändern oder virtuelles Display aktivieren (0×0 = zurücksetzen).
    SetResolution { width: u32, height: u32, virtual_display: bool },
    /// Zwischenablage im Helfer (Dienstmodus); die lokale Pipeline ignoriert
    /// das, dort synchronisiert die Sitzung selbst.
    Clipboard(ClipboardCommand),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClipboardCommand {
    /// Synchronisation bereitstellen (noch ausgeschaltet).
    Start,
    Enable(bool),
    /// Text vom Viewer setzen.
    Set(String),
}

/// Meldungen der Pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VideoEvent {
    /// Aufnahme läuft; verfügbare Bildschirme und der aktuelle.
    Ready {
        monitors: Vec<remvia_proto::MonitorInfo>,
        current: u32,
        #[serde(default)]
        resolution_change: bool,
    },
    MonitorChanged(u32),
    /// Hinweis an den Viewer, die Sitzung läuft weiter.
    Notice(String),
    /// Zwischenablage am Gerät geändert (nur vom Helfer).
    Clipboard(String),
    /// Aufnahme fehlgeschlagen oder beendet.
    Failed(String),
}

pub struct Channels {
    pub frames: mpsc::Sender<EncodedFrame>,
    pub input: crate::capture::InputReceiver,
    pub commands: std::sync::mpsc::Receiver<VideoCommand>,
    pub events: mpsc::UnboundedSender<VideoEvent>,
    /// Wird gesetzt, wenn das nächste Bild ein Schlüsselbild sein muss
    /// (Bild verworfen oder vom Viewer angefordert).
    pub keyframe: Arc<AtomicBool>,
}

pub struct EncodedFrame {
    pub data: Bytes,
    pub duration: Duration,
}

/// Läuft, bis sie gedroppt wird oder der Empfänger verschwindet.
pub struct VideoPipeline {
    inner: Inner,
}

enum Inner {
    Local { stop: Arc<AtomicBool>, thread: Option<JoinHandle<()>> },
    /// Dienstmodus: Aufnahme im Helfer in der Konsolen-Sitzung. Wird nur
    /// gehalten; Verwerfen beendet den Helfer.
    #[allow(dead_code)]
    Remote(crate::remote::RemotePipeline),
}

impl VideoPipeline {
    /// Im Dienstmodus läuft die Bildschirmaufnahme im Helfer, sonst hier.
    pub fn start(settings: VideoSettings, ch: Channels) -> Self {
        if settings.source == SourceKind::Screen {
            if let Some(host) = crate::remote::host() {
                return Self { inner: Inner::Remote(crate::remote::RemotePipeline::start(settings, ch, host)) };
            }
        }
        Self::start_local(settings, ch)
    }

    /// Aufnahme in diesem Prozess.
    pub fn start_local(settings: VideoSettings, ch: Channels) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("remvia-video".into())
            .spawn(move || {
                let events = ch.events.clone();
                let res = match settings.source {
                    SourceKind::TestPattern => {
                        drop(ch.input);
                        let _ = ch.events.send(VideoEvent::Ready {
                            monitors: vec![remvia_proto::MonitorInfo {
                                index: 0,
                                name: "Testbild".into(),
                                width: 1280,
                                height: 720,
                                x: 0,
                                y: 0,
                            }],
                            current: 0,
                            resolution_change: false,
                        });
                        run_test_pattern(settings, &ch.frames, ch.keyframe.clone(), &stop2)
                    }
                    SourceKind::Screen => run_screen(settings, ch, &stop2),
                };
                if let Err(e) = res {
                    error!("Video-Pipeline beendet: {e:#}");
                    let _ = events.send(VideoEvent::Failed(format!("{e:#}")));
                }
            })
            .expect("Video-Thread starten");
        Self { inner: Inner::Local { stop, thread: Some(thread) } }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        if let Inner::Local { stop, thread } = &mut self.inner {
            stop.store(true, Ordering::Relaxed);
            // Nicht joinen: Die Bildschirmaufnahme kann bis zum nächsten Bild
            // blockieren; der Thread beendet sich danach selbst.
            thread.take();
        }
    }
}

/// Kodiert Bilder und reicht sie weiter; legt den Encoder bei
/// Auflösungswechsel neu an.
struct Sink<'a> {
    settings: VideoSettings,
    saved_quality: (u32, u32),
    low_latency: bool,
    tx: &'a mpsc::Sender<EncodedFrame>,
    keyframe: Arc<AtomicBool>,
    encoder: Option<VideoEncoder>,
    encoder_created: Instant,
    started: Instant,
    last: Option<Instant>,
    frames: u64,
}

impl<'a> Sink<'a> {
    fn new(settings: VideoSettings, tx: &'a mpsc::Sender<EncodedFrame>, keyframe: Arc<AtomicBool>) -> Self {
        let now = Instant::now();
        Self {
            saved_quality: (settings.fps, settings.bitrate_kbps),
            low_latency: false,
            settings,
            tx,
            keyframe,
            encoder: None,
            encoder_created: now,
            started: now,
            last: None,
            frames: 0,
        }
    }

    /// Gibt `false` zurück, wenn der Empfänger weg ist.
    fn push(&mut self, i420: &[u8], width: usize, height: usize) -> Result<bool> {
        let kf_req = self.keyframe.swap(false, Ordering::Relaxed);
        let h264_rekey = kf_req
            && self.settings.codec == remvia_proto::VideoCodec::H264
            && self.encoder.is_some()
            && self.encoder_created.elapsed() >= Duration::from_millis(1500);
        let needs_new = h264_rekey
            || self
                .encoder
                .as_ref()
                .is_none_or(|e| e.width() != width || e.height() != height);
        if needs_new {
            info!(
                "Encoder ({:?}{}): {width}x{height} @ {} fps, {} kbit/s",
                self.settings.codec,
                if self.low_latency { ", Echtzeit" } else { "" },
                self.settings.fps,
                self.settings.bitrate_kbps
            );
            self.encoder = Some(VideoEncoder::new(
                self.settings.codec,
                width as u32,
                height as u32,
                self.settings.fps,
                self.settings.bitrate_kbps,
                self.low_latency,
            )?);
            self.encoder_created = Instant::now();
        }
        let enc = self.encoder.as_mut().expect("Encoder vorhanden");

        let now = Instant::now();
        let duration = self
            .last
            .map(|l| now - l)
            .unwrap_or(Duration::from_millis(1000 / self.settings.fps.max(1) as u64));
        self.last = Some(now);
        let pts = (now - self.started).as_millis() as i64;

        let force_key = needs_new | kf_req;
        for data in enc.encode(i420, pts, force_key)? {
            match self.tx.try_send(EncodedFrame { data, duration }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    debug!("Bild verworfen (Netz zu langsam)");
                    self.keyframe.store(true, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return Ok(false),
            }
        }
        self.frames += 1;
        Ok(true)
    }

    /// Neue Qualität; der Encoder wird beim nächsten Bild neu angelegt.
    fn set_quality(&mut self, fps: u32, bitrate_kbps: u32) {
        self.saved_quality = (fps, bitrate_kbps);
        if !self.low_latency {
            self.settings.fps = fps;
            self.settings.bitrate_kbps = bitrate_kbps;
            self.encoder = None;
        }
    }

    /// Echtzeit-/Low-Latency-Modus umschalten; liefert die aktive Ziel-FPS.
    fn set_realtime(&mut self, enabled: bool) -> u32 {
        if self.low_latency == enabled {
            return self.settings.fps;
        }
        self.low_latency = enabled;
        if enabled {
            self.settings.fps = 60;
            self.settings.bitrate_kbps = 16_000;
        } else {
            self.settings.fps = self.saved_quality.0;
            self.settings.bitrate_kbps = self.saved_quality.1;
        }
        self.encoder = None;
        self.settings.fps
    }
}

// ------------------------------------------------------------------ Testbild

fn run_test_pattern(
    settings: VideoSettings,
    tx: &mpsc::Sender<EncodedFrame>,
    keyframe: Arc<AtomicBool>,
    stop: &AtomicBool,
) -> Result<()> {
    const W: usize = 1280;
    const H: usize = 720;
    let mut sink = Sink::new(settings, tx, keyframe);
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

fn max_monitor_width(monitors: &[remvia_proto::MonitorInfo]) -> usize {
    monitors
        .iter()
        .map(|m| if m.width > 0 { m.width as usize } else { 1920 })
        .max()
        .unwrap_or(1920)
}

/// Ganzzahliger Verkleinerungsfaktor für `to_i420`.
///
/// Bei [`remvia_proto::ALL_MONITORS`] gilt `max_width` je Bildschirm statt für
/// die gesamte Leinwand, damit zwei 1080p-Monitore (3840×1080) nicht auf
/// 960×540 je Monitor heruntergerechnet werden.
fn scale_factor(frame_width: usize, max_width: u32, all_monitors: bool, widest_monitor: usize) -> usize {
    let base = match max_width as usize {
        0 => 1,
        max => {
            let ref_width = if all_monitors { widest_monitor.min(frame_width) } else { frame_width };
            (ref_width / max).max(1)
        }
    };
    // VP8-Grenze (16383 px) auch bei extrem breiten Setups nicht überschreiten.
    let vp8_min = (frame_width / 16382).max(1);
    base.max(vp8_min)
}

fn run_screen(settings: VideoSettings, ch: Channels, stop: &AtomicBool) -> Result<()> {
    let mut capture = crate::capture::open(settings.fps, ch.input, settings.control)?;
    info!("Bildschirmaufnahme gestartet");
    let resolution_change = capture.supports_resolution_change();
    let initial_monitors = capture.monitors();
    let mut widest_monitor = max_monitor_width(&initial_monitors);
    let mut current_monitor = capture.current_monitor();
    let _ = ch.events.send(VideoEvent::Ready {
        monitors: initial_monitors,
        current: current_monitor,
        resolution_change,
    });

    let mut sink = Sink::new(settings, &ch.frames, ch.keyframe.clone());
    let mut i420 = Vec::new();
    let mut dims: Option<(usize, usize)> = None;
    let mut min_interval = Duration::from_secs(1) / settings.fps.max(1);
    let mut last_sent: Option<Instant> = None;
    let mut effective_max_width = settings.max_width;

    while !stop.load(Ordering::Relaxed) {
        while let Ok(cmd) = ch.commands.try_recv() {
            match cmd {
                VideoCommand::SelectMonitor(i) => match capture.select_monitor(i) {
                    Ok(()) => {
                        current_monitor = i;
                        dims = None;
                        last_sent = None;
                        let _ = ch.events.send(VideoEvent::MonitorChanged(i));
                    }
                    Err(e) => warn!("Monitorwechsel: {e:#}"),
                },
                VideoCommand::SetQuality { fps, bitrate_kbps } => {
                    sink.set_quality(fps, bitrate_kbps);
                    min_interval = Duration::from_secs(1) / sink.settings.fps.max(1);
                }
                VideoCommand::SetRealtime(enabled) => {
                    let fps = sink.set_realtime(enabled);
                    min_interval = Duration::from_secs(1) / fps.max(1);
                    last_sent = None;
                }
                VideoCommand::SetResolution { width, height, virtual_display } => {
                    match capture.set_resolution(width, height, virtual_display) {
                        Ok(()) => {
                            // Bei expliziter Zielauflösung (z. B. 4K) nicht mehr herunterrechnen.
                            effective_max_width = if width > 0 && height > 0 { 0 } else { settings.max_width };
                            dims = None;
                            last_sent = None;
                            let monitors = capture.monitors();
                            widest_monitor = max_monitor_width(&monitors);
                            current_monitor = capture.current_monitor();
                            let _ = ch.events.send(VideoEvent::Ready {
                                monitors,
                                current: current_monitor,
                                resolution_change,
                            });
                        }
                        Err(e) => {
                            warn!("Auflösungswechsel: {e:#}");
                            let _ = ch.events.send(VideoEvent::Notice(format!("Auflösung: {e:#}")));
                        }
                    }
                }
                VideoCommand::Clipboard(_) => {}
            }
        }
        // Bei unverändertem Bildschirm kommen keine Bilder. Alle 100 ms prüfen,
        // ob ein Schlüsselbild (z. B. per RTCP PLI) angefordert wurde; sonst
        // jede Sekunde das letzte Bild erneut senden, damit der Stream nicht einschläft.
        let wait = if sink.low_latency {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(100)
        };
        let frame = capture.next_frame(wait)?;
        while let Some(ev) = capture.poll_event() {
            match ev {
                CaptureEvent::Notice(text) => {
                    let _ = ch.events.send(VideoEvent::Notice(text));
                }
                CaptureEvent::MonitorsChanged => {
                    dims = None;
                    let monitors = capture.monitors();
                    widest_monitor = max_monitor_width(&monitors);
                    current_monitor = capture.current_monitor();
                    let _ = ch.events.send(VideoEvent::Ready {
                        monitors,
                        current: current_monitor,
                        resolution_change,
                    });
                }
            }
        }
        let frame = match frame {
            Some(f) => f,
            None => {
                let due = last_sent.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
                let kf = sink.keyframe.load(Ordering::Relaxed);
                if due || kf {
                    if let Some((w, h)) = dims {
                        last_sent = Some(Instant::now());
                        if !sink.push(&i420, w, h)? {
                            break;
                        }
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

        let factor = scale_factor(
            frame.width,
            effective_max_width,
            current_monitor == remvia_proto::ALL_MONITORS,
            widest_monitor,
        );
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

    #[test]
    fn scale_factor_preserves_per_monitor_resolution_for_all_monitors() {
        // Einzelner 4K-Monitor wird weiterhin halbiert.
        assert_eq!(scale_factor(3840, 1920, false, 3840), 2);
        // Zwei 1080p-Monitore nebeneinander (3840×1080) behalten volle Auflösung.
        assert_eq!(scale_factor(3840, 1920, true, 1920), 1);
        // Drei 1080p-Monitore (5760×1080) behalten volle Auflösung.
        assert_eq!(scale_factor(5760, 1920, true, 1920), 1);
        // Zwei 4K-Monitore (7680×2160) werden auf 1080p je Monitor halbiert.
        assert_eq!(scale_factor(7680, 1920, true, 3840), 2);
        // Ohne Limit bleibt Faktor 1.
        assert_eq!(scale_factor(3840, 0, false, 3840), 1);
    }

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
        let mut enc = crate::encoder::Vp8Encoder::new(1920, 1080, 30, 4000, false).unwrap();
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
