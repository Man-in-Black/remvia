//! Niedriglatenz-Audio-Wiedergabe für empfangene Opus-Pakete (48 kHz Stereo, 20 ms).
//!
//! Verpackt rohe Opus-Pakete in einen Ogg-Opus-Stream (eine Seite je Paket für
//! minimale Verzögerung) und spielt sie über `ffmpeg` + `pw-play`/`paplay`
//! (Linux) bzw. `ffplay` (macOS/Windows) ab.

use std::{
    io::Write,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::JoinHandle,
};

use anyhow::{bail, Context, Result};
use bytes::Bytes;

/// Läuft im Hintergrund, solange Audio im Viewer aktiviert ist.
pub struct AudioPlayer {
    tx: Option<mpsc::SyncSender<Bytes>>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn start() -> Result<Self> {
        #[cfg(target_os = "android")]
        {
            bail!("Audio-Wiedergabe wird unter Android noch nicht unterstützt");
        }
        #[cfg(not(target_os = "android"))]
        {
            let mut proc = spawn_player()?;
            let mut stdin = proc.stdin()?;
            let mut mux = OggOpusMuxer::new();
            // Header-Seiten sofort senden, damit der Decoder startet.
            let _ = stdin.write_all(&mux.header_pages());
            let _ = stdin.flush();

            // Kleine Warteschlange (max. ~160 ms), damit bei Stau kein Verzug entsteht.
            let (tx, rx) = mpsc::sync_channel::<Bytes>(8);
            let thread = std::thread::Builder::new()
                .name("remvia-audio-play".into())
                .spawn(move || {
                    while let Ok(pkt) = rx.recv() {
                        let page = mux.packet_page(&pkt);
                        if stdin.write_all(&page).is_err() || stdin.flush().is_err() {
                            break;
                        }
                    }
                    drop(stdin);
                    proc.kill_and_wait();
                })
                .context("Audio-Wiedergabe-Thread starten")?;

            Ok(Self { tx: Some(tx), thread: Some(thread) })
        }
    }

    /// Reicht ein einzelnes 20-ms-Opus-Paket weiter; bei vollem Puffer wird
    /// es verworfen statt aufgestaut.
    pub fn push(&self, pkt: Bytes) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(pkt);
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(not(target_os = "android"))]
struct PlayerProcess {
    decoder: Child,
    sink: Option<Child>,
}

#[cfg(not(target_os = "android"))]
impl PlayerProcess {
    fn stdin(&mut self) -> Result<std::process::ChildStdin> {
        self.decoder.stdin.take().context("Audio-Prozess ohne stdin")
    }

    fn kill_and_wait(mut self) {
        let _ = self.decoder.kill();
        let _ = self.decoder.wait();
        if let Some(mut s) = self.sink.take() {
            let _ = s.kill();
            let _ = s.wait();
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_player() -> Result<PlayerProcess> {
    // Bevorzugt PipeWire (pw-play), Fallback auf PulseAudio (paplay).
    let sink_candidates: &[(&str, &[&str])] = &[
        ("pw-play", &["--raw", "--rate", "48000", "--channels", "2", "--format", "s16", "--latency", "20ms", "-"]),
        ("paplay", &["--raw", "--rate=48000", "--channels=2", "--format=s16le", "--latency-msec=20"]),
    ];
    for &(bin, args) in sink_candidates {
        let mut dec = Command::new("ffmpeg");
        dec.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-f",
            "ogg",
            "-i",
            "pipe:0",
            "-f",
            "s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let Ok(mut decoder) = dec.spawn() else { continue };
        let Some(dec_out) = decoder.stdout.take() else {
            let _ = decoder.kill();
            let _ = decoder.wait();
            continue;
        };

        let mut sink_cmd = Command::new(bin);
        sink_cmd
            .args(args)
            .stdin(Stdio::from(dec_out))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(sink) = sink_cmd.spawn() {
            return Ok(PlayerProcess { decoder, sink: Some(sink) });
        }
        let _ = decoder.kill();
        let _ = decoder.wait();
    }
    bail!("Audio-Wiedergabe benötigt ffmpeg sowie pw-play oder paplay")
}

#[cfg(any(target_os = "macos", windows))]
fn spawn_player() -> Result<PlayerProcess> {
    #[cfg(target_os = "macos")]
    let bin = ["/opt/homebrew/bin/ffplay", "/usr/local/bin/ffplay"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .unwrap_or("ffplay");
    #[cfg(windows)]
    let bin = "ffplay";

    let mut cmd = Command::new(bin);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nodisp",
        "-autoexit",
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
        "-f",
        "ogg",
        "-i",
        "pipe:0",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let decoder = cmd.spawn().context("ffplay für Audio-Wiedergabe starten")?;
    Ok(PlayerProcess { decoder, sink: None })
}

// ------------------------------------------------------------------ Ogg-Opus-Muxer

#[cfg_attr(target_os = "android", allow(dead_code))]
struct OggOpusMuxer {
    serial: u32,
    seq: u32,
    granule: u64,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl OggOpusMuxer {
    fn new() -> Self {
        Self { serial: 0x5245_4D56, seq: 0, granule: 0 }
    }

    fn header_pages(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        // OpusHead (RFC 7845): 19 Bytes, 48 kHz Stereo
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // Version
        head.push(2); // Kanäle (Stereo)
        head.extend_from_slice(&312u16.to_le_bytes()); // Pre-Skip
        head.extend_from_slice(&48000u32.to_le_bytes()); // Original-Abtastrate
        head.extend_from_slice(&0i16.to_le_bytes()); // Output Gain
        head.push(0); // Channel Mapping Family 0
        out.extend_from_slice(&self.page(0x02, 0, &head));

        // OpusTags
        let mut tags = Vec::with_capacity(24);
        tags.extend_from_slice(b"OpusTags");
        let vendor = b"remvia";
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes()); // keine Kommentare
        out.extend_from_slice(&self.page(0x00, 0, &tags));
        out
    }

    fn packet_page(&mut self, pkt: &[u8]) -> Vec<u8> {
        // 20 ms bei 48 kHz = 960 Samples
        self.granule = self.granule.saturating_add(960);
        self.page(0x00, self.granule, pkt)
    }

    fn page(&mut self, header_type: u8, granule: u64, payload: &[u8]) -> Vec<u8> {
        let mut table = Vec::new();
        let mut rem = payload.len();
        while rem >= 255 {
            table.push(255u8);
            rem -= 255;
        }
        table.push(rem as u8);

        let mut p = Vec::with_capacity(27 + table.len() + payload.len());
        p.extend_from_slice(b"OggS");
        p.push(0); // Version
        p.push(header_type);
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&self.serial.to_le_bytes());
        p.extend_from_slice(&self.seq.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes()); // CRC-Platzhalter
        p.push(table.len() as u8);
        p.extend_from_slice(&table);
        p.extend_from_slice(payload);

        let crc = ogg_crc(&p);
        p[22..26].copy_from_slice(&crc.to_le_bytes());
        self.seq = self.seq.wrapping_add(1);
        p
    }
}

/// Standard-Ogg-CRC-32 (Polynom 0x04c11db7, MSB-first, ohne Reflexion).
#[cfg_attr(target_os = "android", allow(dead_code))]
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04c1_1db7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muxer_produces_valid_ogg_pages() {
        let mut m = OggOpusMuxer::new();
        let headers = m.header_pages();
        assert!(headers.starts_with(b"OggS"));
        assert!(headers.windows(8).any(|w| w == b"OpusHead"));
        assert!(headers.windows(8).any(|w| w == b"OpusTags"));
        let p = m.packet_page(&[0xFC, 0x01, 0x02]);
        assert!(p.starts_with(b"OggS"));
        // Granule position = 960
        assert_eq!(u64::from_le_bytes(p[6..14].try_into().unwrap()), 960);
    }
}
