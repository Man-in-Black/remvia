//! System-Audio-Aufnahme und Opus-Encoding (48 kHz Stereo, 20 ms Frames)
//! über `ffmpeg`, ohne zusätzliche C-Bibliotheken.
//!
//! Läuft nur, wenn der Viewer Audio aktiviert. Unter Linux wird der Monitor
//! des Standard-Ausgabegeräts (PipeWire/PulseAudio) aufgenommen.

use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::Result;
#[cfg(target_os = "linux")]
use anyhow::Context;
use bytes::Bytes;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Dauer eines einzelnen Opus-Pakets (20 ms bei 48 kHz).
pub const FRAME_DURATION: Duration = Duration::from_millis(20);

pub struct EncodedAudio {
    pub data: Bytes,
    pub duration: Duration,
}

/// Prüft einmalig, ob System-Audio-Aufnahme + Opus-Encoding verfügbar sind.
pub fn is_available() -> bool {
    static AVAIL: OnceLock<bool> = OnceLock::new();
    *AVAIL.get_or_init(probe_audio)
}

#[cfg(target_os = "linux")]
fn linux_monitor_source() -> Option<String> {
    let out = Command::new("pactl")
        .args(["get-default-sink"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sink.is_empty() {
        None
    } else {
        Some(format!("{sink}.monitor"))
    }
}

fn probe_audio() -> bool {
    #[cfg(target_os = "linux")]
    {
        // Prüfen, ob ffmpeg libopus und pulse unterstützt und ein Sink existiert.
        let ok_opus = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-h", "encoder=libopus"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
        if !ok_opus {
            return false;
        }
        let ok_pulse = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-h", "demuxer=pulse"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
        if ok_pulse && linux_monitor_source().is_some() {
            info!("System-Audio verfügbar (PulseAudio/PipeWire Monitor → Opus)");
            return true;
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Laufende Audio-Pipeline; beim Verwerfen wird `ffmpeg` sofort beendet.
pub struct AudioPipeline {
    stop: Arc<AtomicBool>,
    child_kill: Arc<std::sync::Mutex<Option<Child>>>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPipeline {
    pub fn start(tx: mpsc::Sender<EncodedAudio>) -> Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = tx;
            anyhow::bail!("System-Audio wird auf dieser Plattform noch nicht unterstützt");
        }
        #[cfg(target_os = "linux")]
        {
            let source = linux_monitor_source()
                .context("Kein Standard-Audioausgang (PulseAudio/PipeWire) gefunden")?;
            info!("Audio-Aufnahme gestartet: {source}");
            let mut cmd = Command::new("ffmpeg");
            cmd.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-f",
                "pulse",
                "-i",
                &source,
                "-ac",
                "2",
                "-ar",
                "48000",
                "-c:a",
                "libopus",
                "-application",
                "lowdelay",
                "-frame_duration",
                "20",
                "-b:a",
                "128k",
                "-vbr",
                "off",
                "-flush_packets",
                "1",
                "-f",
                "ogg",
                "pipe:1",
            ]);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());

            let mut child = cmd.spawn().context("ffmpeg für Audio-Aufnahme starten")?;
            let stdout = child.stdout.take().context("ffmpeg stdout")?;
            let stop = Arc::new(AtomicBool::new(false));
            let stop2 = Arc::clone(&stop);
            let child_kill = Arc::new(std::sync::Mutex::new(Some(child)));
            let child_kill2 = Arc::clone(&child_kill);

            let thread = std::thread::Builder::new()
                .name("remvia-audio".into())
                .spawn(move || {
                    read_ogg_opus(stdout, tx, &stop2);
                    if let Ok(mut guard) = child_kill2.lock() {
                        if let Some(mut c) = guard.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                    }
                    debug!("Audio-Aufnahme beendet");
                })
                .context("Audio-Thread starten")?;

            Ok(Self { stop, child_kill, thread: Some(thread) })
        }
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.child_kill.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Extrahiert rohe Opus-Pakete aus einem Ogg-Opus-Stream (überspringt
/// `OpusHead` und `OpusTags`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct OggOpusDemuxer {
    buf: Vec<u8>,
    packet: Vec<u8>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl OggOpusDemuxer {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(8192), packet: Vec::with_capacity(1024) }
    }

    fn push(&mut self, data: &[u8]) -> Vec<Bytes> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            // Suche nach Ogg-Seiten-Signatur "OggS"
            let Some(pos) = self.buf.windows(4).position(|w| w == b"OggS") else {
                // Behalte höchstens die letzten 3 Bytes für eine gesplittete Signatur
                if self.buf.len() > 3 {
                    let keep = self.buf.len() - 3;
                    self.buf.drain(..keep);
                }
                break;
            };
            if pos > 0 {
                self.buf.drain(..pos);
            }
            if self.buf.len() < 27 {
                break;
            }
            let num_segments = self.buf[26] as usize;
            let header_len = 27 + num_segments;
            if self.buf.len() < header_len {
                break;
            }
            let body_len: usize = self.buf[27..header_len].iter().map(|&b| b as usize).sum();
            let page_len = header_len + body_len;
            if self.buf.len() < page_len {
                break;
            }
            // Segmente zu Paketen zusammensetzen
            let mut offset = header_len;
            for seg_idx in 0..num_segments {
                let seg_len = self.buf[27 + seg_idx] as usize;
                self.packet.extend_from_slice(&self.buf[offset..offset + seg_len]);
                offset += seg_len;
                if seg_len < 255 {
                    let pkt = std::mem::take(&mut self.packet);
                    if !pkt.is_empty()
                        && !pkt.starts_with(b"OpusHead")
                        && !pkt.starts_with(b"OpusTags")
                    {
                        out.push(Bytes::from(pkt));
                    }
                }
            }
            self.buf.drain(..page_len);
        }
        out
    }
}

#[cfg(target_os = "linux")]
fn read_ogg_opus(mut r: impl Read, tx: mpsc::Sender<EncodedAudio>, stop: &AtomicBool) {
    let mut demux = OggOpusDemuxer::new();
    let mut buf = [0u8; 4096];
    while !stop.load(Ordering::Relaxed) {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for pkt in demux.push(&buf[..n]) {
                    match tx.try_send(EncodedAudio { data: pkt, duration: FRAME_DURATION }) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            // Netz zu langsam → altes Audio-Paket verwerfen statt aufstauen
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
            }
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    warn!("Audio-Stream Lesefehler: {e}");
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ogg_page(segments: &[&[u8]]) -> Vec<u8> {
        let mut page = Vec::new();
        page.extend_from_slice(b"OggS");
        page.extend_from_slice(&[0u8; 22]); // version..crc
        let mut table = Vec::new();
        for seg in segments {
            let mut rem = seg.len();
            while rem >= 255 {
                table.push(255u8);
                rem -= 255;
            }
            table.push(rem as u8);
        }
        page.push(table.len() as u8);
        page.extend_from_slice(&table);
        for seg in segments {
            page.extend_from_slice(seg);
        }
        page
    }

    #[test]
    fn demuxes_ogg_opus_and_skips_headers() {
        let mut d = OggOpusDemuxer::new();
        let mut stream = Vec::new();
        stream.extend_from_slice(&ogg_page(&[b"OpusHead\x01\x02"]));
        stream.extend_from_slice(&ogg_page(&[b"OpusTags\x00\x00"]));
        let big = vec![0xABu8; 300];
        stream.extend_from_slice(&ogg_page(&[b"\xfc\x01\x02", &big]));

        // Stückweise einspeisen
        let mut packets = Vec::new();
        for chunk in stream.chunks(17) {
            packets.extend(d.push(chunk));
        }
        assert_eq!(packets.len(), 2);
        assert_eq!(&packets[0][..], b"\xfc\x01\x02");
        assert_eq!(&packets[1][..], &big[..]);
    }
}
