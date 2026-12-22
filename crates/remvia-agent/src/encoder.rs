//! Video-Encoder: Hardware-H.264 (VA-API, NVENC, QSV, AMF, VideoToolbox,
//! Media Foundation über `ffmpeg`) mit automatischem Fallback auf VP8
//! (Software via `libvpx`).

use std::{
    io::{Read, Write},
    mem::MaybeUninit,
    os::raw::c_int,
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    ptr, slice,
    sync::{mpsc, OnceLock},
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use remvia_proto::VideoCodec;
use tracing::{debug, info};
use vpx_sys::vp8e_enc_control_id::*;
use vpx_sys::vpx_codec_cx_pkt_kind::VPX_CODEC_CX_FRAME_PKT;
use vpx_sys::*;

// ------------------------------------------------------------------ Einheitlicher Encoder

pub enum VideoEncoder {
    Vp8(Vp8Encoder),
    H264(H264HwEncoder),
}

impl VideoEncoder {
    pub fn new(
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        low_latency: bool,
    ) -> Result<Self> {
        match codec {
            VideoCodec::H264 => Ok(Self::H264(H264HwEncoder::new(width, height, fps, bitrate_kbps, low_latency)?)),
            VideoCodec::Vp8 => Ok(Self::Vp8(Vp8Encoder::new(width, height, fps, bitrate_kbps, low_latency)?)),
        }
    }

    pub fn width(&self) -> usize {
        match self {
            Self::Vp8(e) => e.width(),
            Self::H264(e) => e.width(),
        }
    }

    pub fn height(&self) -> usize {
        match self {
            Self::Vp8(e) => e.height(),
            Self::H264(e) => e.height(),
        }
    }

    pub fn encode(&mut self, i420: &[u8], pts_ms: i64, force_keyframe: bool) -> Result<Vec<Bytes>> {
        match self {
            Self::Vp8(e) => e.encode(i420, pts_ms, force_keyframe),
            Self::H264(e) => e.encode(i420),
        }
    }
}

// ------------------------------------------------------------------ Hardware-Erkennung

#[derive(Debug, Clone)]
pub enum HwBackend {
    #[cfg(target_os = "linux")]
    Vaapi { device: PathBuf },
    #[cfg(any(target_os = "linux", windows))]
    Nvenc,
    #[cfg(any(target_os = "linux", windows))]
    Qsv,
    #[cfg(windows)]
    Amf,
    #[cfg(windows)]
    MediaFoundation,
    #[cfg(target_os = "macos")]
    VideoToolbox,
}

impl HwBackend {
    pub fn label(&self) -> String {
        match self {
            #[cfg(target_os = "linux")]
            Self::Vaapi { device } => format!("VA-API ({})", device.display()),
            #[cfg(any(target_os = "linux", windows))]
            Self::Nvenc => "NVENC".into(),
            #[cfg(any(target_os = "linux", windows))]
            Self::Qsv => "Intel QSV".into(),
            #[cfg(windows)]
            Self::Amf => "AMD AMF".into(),
            #[cfg(windows)]
            Self::MediaFoundation => "Media Foundation".into(),
            #[cfg(target_os = "macos")]
            Self::VideoToolbox => "VideoToolbox".into(),
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            _ => unreachable!(),
        }
    }

    fn codec_args(&self, fps: u32, bitrate_kbps: u32, low_latency: bool) -> Vec<String> {
        let gop = (fps.max(1) * if low_latency { 4 } else { 2 }).to_string();
        let br = format!("{bitrate_kbps}k");
        // Im Echtzeit-Modus enger VBV-Puffer (~2 Frames), damit der Encoder
        // keine Latenz aufbaut.
        let buf_kbps = if low_latency {
            ((bitrate_kbps * 2) / fps.max(1)).max(200)
        } else {
            bitrate_kbps.max(500)
        };
        let buf = format!("{buf_kbps}k");
        match self {
            #[cfg(target_os = "linux")]
            Self::Vaapi { device } => vec![
                "-vaapi_device".into(),
                device.to_string_lossy().into_owned(),
                "-vf".into(),
                "format=nv12,hwupload".into(),
                "-c:v".into(),
                "h264_vaapi".into(),
                "-profile:v".into(),
                "constrained_baseline".into(),
                "-rc_mode".into(),
                "CBR".into(),
                "-b:v".into(),
                br.clone(),
                "-maxrate".into(),
                br,
                "-bufsize".into(),
                buf,
                "-g".into(),
                gop,
                "-bf".into(),
                "0".into(),
            ],
            #[cfg(any(target_os = "linux", windows))]
            Self::Nvenc => vec![
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ull".into(),
                "-profile:v".into(),
                "baseline".into(),
                "-rc".into(),
                "cbr".into(),
                "-zerolatency".into(),
                "1".into(),
                "-b:v".into(),
                br.clone(),
                "-maxrate".into(),
                br,
                "-bufsize".into(),
                buf,
                "-g".into(),
                gop,
                "-bf".into(),
                "0".into(),
            ],
            #[cfg(any(target_os = "linux", windows))]
            Self::Qsv => vec![
                "-c:v".into(),
                "h264_qsv".into(),
                "-preset".into(),
                "veryfast".into(),
                "-profile:v".into(),
                "baseline".into(),
                "-b:v".into(),
                br.clone(),
                "-maxrate".into(),
                br,
                "-bufsize".into(),
                buf,
                "-g".into(),
                gop,
                "-bf".into(),
                "0".into(),
            ],
            #[cfg(windows)]
            Self::Amf => vec![
                "-c:v".into(),
                "h264_amf".into(),
                "-usage".into(),
                "ultralowlatency".into(),
                "-profile:v".into(),
                "constrained_baseline".into(),
                "-rc".into(),
                "cbr".into(),
                "-b:v".into(),
                br.clone(),
                "-maxrate".into(),
                br,
                "-bufsize".into(),
                buf,
                "-g".into(),
                gop,
                "-bf".into(),
                "0".into(),
            ],
            #[cfg(windows)]
            Self::MediaFoundation => vec![
                "-c:v".into(),
                "h264_mf".into(),
                "-rate_control".into(),
                "cbr".into(),
                "-scenario".into(),
                "display_remoting".into(),
                "-b:v".into(),
                br,
                "-g".into(),
                gop,
            ],
            #[cfg(target_os = "macos")]
            Self::VideoToolbox => vec![
                "-c:v".into(),
                "h264_videotoolbox".into(),
                "-realtime".into(),
                "1".into(),
                "-allow_frame_reordering".into(),
                "0".into(),
                "-profile:v".into(),
                "baseline".into(),
                "-b:v".into(),
                br.clone(),
                "-maxrate".into(),
                br,
                "-g".into(),
                gop,
            ],
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            _ => unreachable!(),
        }
    }
}

/// Sucht einmalig nach einem funktionierenden Hardware-H.264-Encoder.
pub fn hw_h264_backend() -> Option<&'static HwBackend> {
    static BACKEND: OnceLock<Option<HwBackend>> = OnceLock::new();
    BACKEND.get_or_init(probe_hw_h264).as_ref()
}

/// Bevorzugter Codec: H.264 (Hardware), sonst VP8 (Software).
pub fn preferred_codec(allow_hardware: bool) -> VideoCodec {
    if allow_hardware && hw_h264_backend().is_some() {
        VideoCodec::H264
    } else {
        VideoCodec::Vp8
    }
}

fn probe_hw_h264() -> Option<HwBackend> {
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        return None;
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let mut candidates = Vec::new();
        #[cfg(target_os = "linux")]
        {
            let mut render_nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("renderD"))
                })
                .collect();
            render_nodes.sort();
            for device in render_nodes {
                candidates.push(HwBackend::Vaapi { device });
            }
            candidates.push(HwBackend::Nvenc);
            candidates.push(HwBackend::Qsv);
        }
        #[cfg(target_os = "macos")]
        {
            candidates.push(HwBackend::VideoToolbox);
        }
        #[cfg(windows)]
        {
            candidates.push(HwBackend::Nvenc);
            candidates.push(HwBackend::Amf);
            candidates.push(HwBackend::Qsv);
            candidates.push(HwBackend::MediaFoundation);
        }

        for backend in candidates {
            if test_backend(&backend) {
                info!("Hardware-Encoder erkannt: H.264 ({})", backend.label());
                return Some(backend);
            }
        }
        info!("Kein Hardware-H.264-Encoder verfügbar, verwende VP8 (Software)");
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn test_backend(backend: &HwBackend) -> bool {
    let mut cmd = ffmpeg_cmd();
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=64x64:r=30:d=0.04",
    ]);
    cmd.args(backend.codec_args(30, 500, false));
    cmd.args(["-bsf:v", "h264_metadata=aud=insert", "-f", "h264", "-"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    match cmd.output() {
        Ok(out) => out.status.success() && !out.stdout.is_empty(),
        Err(_) => false,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn ffmpeg_cmd() -> Command {
    #[cfg(target_os = "macos")]
    let bin = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .unwrap_or("ffmpeg");
    #[cfg(not(target_os = "macos"))]
    let bin = "ffmpeg";
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

// ------------------------------------------------------------------ H.264 Hardware-Encoder

pub struct H264HwEncoder {
    width: usize,
    height: usize,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Bytes>,
    child: Child,
    reader: Option<JoinHandle<()>>,
}

impl H264HwEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32, low_latency: bool) -> Result<Self> {
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) || width == 0 || height == 0 {
            bail!("Auflösung {width}x{height} muss gerade und > 0 sein");
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (fps, bitrate_kbps, low_latency);
            bail!("Hardware-H.264 wird auf dieser Plattform nicht unterstützt");
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let backend = hw_h264_backend()
                .context("Kein Hardware-H.264-Encoder verfügbar")?;
            let mut cmd = ffmpeg_cmd();
            cmd.args(["-hide_banner", "-loglevel", "error"]);
            if low_latency {
                cmd.args(["-fflags", "nobuffer", "-flags", "low_delay"]);
            }
            cmd.args([
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                "-s",
                &format!("{width}x{height}"),
                "-r",
                &fps.max(1).to_string(),
                "-i",
                "pipe:0",
            ]);
            cmd.args(backend.codec_args(fps, bitrate_kbps, low_latency));
            cmd.args([
                "-bsf:v",
                "h264_metadata=aud=insert",
                "-flush_packets",
                "1",
                "-f",
                "h264",
                "pipe:1",
            ]);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());

            let mut child = cmd.spawn().context("ffmpeg für H.264-Hardware-Encoding starten")?;
            let stdin = child.stdin.take().context("ffmpeg stdin")?;
            let stdout = child.stdout.take().context("ffmpeg stdout")?;
            let (tx, rx) = mpsc::sync_channel::<Bytes>(8);
            let reader = std::thread::Builder::new()
                .name("remvia-h264-out".into())
                .spawn(move || read_annexb_units(stdout, tx))
                .context("H.264-Lesethread starten")?;

            info!(
                "Hardware-Encoder: H.264 ({}) {width}x{height} @ {fps} fps, {bitrate_kbps} kbit/s",
                backend.label()
            );
            Ok(Self {
                width: width as usize,
                height: height as usize,
                stdin: Some(stdin),
                rx,
                child,
                reader: Some(reader),
            })
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn encode(&mut self, i420: &[u8]) -> Result<Vec<Bytes>> {
        let expected = self.width * self.height * 3 / 2;
        if i420.len() < expected {
            bail!("I420-Puffer zu klein: {} < {expected}", i420.len());
        }
        let stdin = self.stdin.as_mut().context("H.264-Encoder beendet")?;
        stdin
            .write_all(&i420[..expected])
            .context("Bild an Hardware-Encoder schreiben")?;
        stdin.flush().context("Hardware-Encoder flushen")?;

        let mut out = Vec::new();
        while let Ok(au) = self.rx.try_recv() {
            out.push(au);
        }
        if out.is_empty() {
            if let Ok(au) = self.rx.recv_timeout(Duration::from_millis(2)) {
                out.push(au);
                while let Ok(more) = self.rx.try_recv() {
                    out.push(more);
                }
            }
        }
        Ok(out)
    }
}

impl Drop for H264HwEncoder {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

/// Zerlegt einen Annex-B-H.264-Bytestrom anhand von Access-Unit-Delimitern
/// (`00 00 00 01 09` bzw. `00 00 01 09`) in einzelne Bilder.
fn read_annexb_units(mut reader: impl Read, tx: mpsc::SyncSender<Bytes>) {
    let mut splitter = AudSplitter::default();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for au in splitter.push(&chunk[..n]) {
                    if tx.send(au).is_err() {
                        return;
                    }
                }
            }
            Err(e) => {
                debug!("H.264-Lesefehler: {e}");
                break;
            }
        }
    }
    if let Some(last) = splitter.finish() {
        let _ = tx.send(last);
    }
}

#[derive(Default)]
struct AudSplitter {
    buf: Vec<u8>,
}

impl AudSplitter {
    fn push(&mut self, data: &[u8]) -> Vec<Bytes> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        // Suche nach dem zweiten AUD-Startcode: alles davor ist eine fertige Access Unit.
        while let Some(first) = find_aud(&self.buf, 0) {
            if first > 0 {
                self.buf.drain(..first);
            }
            let Some(second) = find_aud(&self.buf, 4) else {
                break;
            };
            let au: Vec<u8> = self.buf.drain(..second).collect();
            if !au.is_empty() {
                out.push(Bytes::from(au));
            }
        }
        out
    }

    fn finish(self) -> Option<Bytes> {
        (!self.buf.is_empty()).then(|| Bytes::from(self.buf))
    }
}

fn find_aud(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 4 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if buf[i + 2] == 0 && buf[i + 3] == 1 && (buf[i + 4] & 0x1f) == 9 {
                return Some(i);
            }
            if buf[i + 2] == 1 && (buf[i + 3] & 0x1f) == 9 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

// ------------------------------------------------------------------ VP8 Software-Encoder

pub struct Vp8Encoder {
    ctx: vpx_codec_ctx_t,
    width: usize,
    height: usize,
    frame_duration_ms: u64,
}

// Der libvpx-Kontext wird nur von einem Thread gleichzeitig benutzt.
unsafe impl Send for Vp8Encoder {}

macro_rules! check {
    ($call:expr, $what:literal) => {{
        let res = unsafe { $call };
        if res != vpx_codec_err_t::VPX_CODEC_OK {
            bail!(concat!($what, " fehlgeschlagen: {:?}"), res);
        }
    }};
}

impl Vp8Encoder {
    /// `bitrate_kbps`: Zielbitrate, `fps`: erwartete Bildrate.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32, low_latency: bool) -> Result<Self> {
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) || width == 0 || height == 0 {
            bail!("Auflösung {width}x{height} muss gerade und > 0 sein");
        }
        let iface = unsafe { vpx_codec_vp8_cx() };
        if iface.is_null() {
            bail!("libvpx ohne VP8-Encoder");
        }

        let mut cfg = unsafe { MaybeUninit::<vpx_codec_enc_cfg_t>::zeroed().assume_init() };
        check!(vpx_codec_enc_config_default(iface, &mut cfg, 0), "Encoder-Konfiguration");

        cfg.g_w = width;
        cfg.g_h = height;
        cfg.g_timebase.num = 1;
        cfg.g_timebase.den = 1000; // Zeitstempel in Millisekunden
        cfg.g_threads = std::thread::available_parallelism()
            .map(|n| n.get().min(8) as u32)
            .unwrap_or(4);
        cfg.g_lag_in_frames = 0; // keine Verzögerung
        cfg.g_pass = vpx_enc_pass::VPX_RC_ONE_PASS;
        cfg.g_error_resilient = VPX_ERROR_RESILIENT_DEFAULT;
        cfg.rc_end_usage = vpx_rc_mode::VPX_CBR;
        cfg.rc_target_bitrate = bitrate_kbps;
        cfg.rc_min_quantizer = 4;
        cfg.rc_max_quantizer = 56;
        cfg.rc_undershoot_pct = 50;
        cfg.rc_overshoot_pct = 50;
        cfg.rc_buf_sz = if low_latency { 120 } else { 1000 };
        cfg.rc_buf_initial_sz = if low_latency { 60 } else { 500 };
        cfg.rc_buf_optimal_sz = if low_latency { 80 } else { 600 };
        cfg.rc_dropframe_thresh = 0;
        // Regelmäßige Keyframes, damit sich ein Bild nach Paketverlust erholt.
        cfg.kf_mode = vpx_kf_mode::VPX_KF_AUTO;
        cfg.kf_max_dist = fps.max(1) * if low_latency { 5 } else { 3 };

        let mut ctx = unsafe { MaybeUninit::<vpx_codec_ctx_t>::zeroed().assume_init() };
        check!(
            vpx_codec_enc_init_ver(&mut ctx, iface, &cfg, 0, VPX_ENCODER_ABI_VERSION as c_int),
            "Encoder-Initialisierung"
        );

        let mut enc = Self {
            ctx,
            width: width as usize,
            height: height as usize,
            frame_duration_ms: (1000 / fps.max(1)).max(1) as u64,
        };
        // Schnellste Echtzeit-Stufe und Modus für Bildschirminhalte.
        enc.control(VP8E_SET_CPUUSED, if low_latency { -10 } else { -8 })?;
        enc.control(VP8E_SET_STATIC_THRESHOLD, 1)?;
        enc.control(VP8E_SET_SCREEN_CONTENT_MODE, 1)?;
        Ok(enc)
    }

    fn control(&mut self, id: vp8e_enc_control_id, value: c_int) -> Result<()> {
        check!(vpx_codec_control_(&mut self.ctx, id as c_int, value), "Encoder-Einstellung");
        Ok(())
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Kodiert ein I420-Bild. `pts_ms`: Zeitstempel in Millisekunden.
    pub fn encode(&mut self, i420: &[u8], pts_ms: i64, force_keyframe: bool) -> Result<Vec<Bytes>> {
        let expected = self.width * self.height * 3 / 2;
        if i420.len() < expected {
            bail!("I420-Puffer zu klein: {} < {expected}", i420.len());
        }

        let mut image = unsafe { MaybeUninit::<vpx_image_t>::zeroed().assume_init() };
        let wrapped = unsafe {
            vpx_img_wrap(
                &mut image,
                vpx_img_fmt::VPX_IMG_FMT_I420,
                self.width as _,
                self.height as _,
                1,
                i420.as_ptr() as *mut _,
            )
        };
        if wrapped.is_null() {
            bail!("vpx_img_wrap fehlgeschlagen");
        }

        let flags = if force_keyframe { VPX_EFLAG_FORCE_KF } else { 0 };
        check!(
            vpx_codec_encode(
                &mut self.ctx,
                &image,
                pts_ms,
                self.frame_duration_ms as _,
                flags as _,
                VPX_DL_REALTIME as _
            ),
            "Kodierung"
        );

        let mut out = Vec::new();
        let mut iter: vpx_codec_iter_t = ptr::null();
        loop {
            let pkt = unsafe { vpx_codec_get_cx_data(&mut self.ctx, &mut iter) };
            if pkt.is_null() {
                break;
            }
            unsafe {
                if (*pkt).kind == VPX_CODEC_CX_FRAME_PKT {
                    let f = &(*pkt).data.frame;
                    out.push(Bytes::copy_from_slice(slice::from_raw_parts(
                        f.buf as *const u8,
                        f.sz as usize,
                    )));
                }
            }
        }
        Ok(out)
    }
}

impl Drop for Vp8Encoder {
    fn drop(&mut self) {
        unsafe {
            vpx_codec_destroy(&mut self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_keyframe() {
        let (w, h) = (64u32, 48u32);
        let mut enc = Vp8Encoder::new(w, h, 30, 500, false).unwrap();
        let frame = vec![128u8; (w * h * 3 / 2) as usize];
        let packets = enc.encode(&frame, 0, true).unwrap();
        assert!(!packets.is_empty());
        // VP8-Keyframes haben im ersten Byte Bit 0 = 0 und den Startcode 9d 01 2a.
        let p = &packets[0];
        assert_eq!(p[0] & 1, 0);
        assert_eq!(&p[3..6], &[0x9d, 0x01, 0x2a]);
    }

    #[test]
    fn aud_splitter_splits_annexb_frames() {
        let mut s = AudSplitter::default();
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x67, 0x42]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9a]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9b]);
        let frames = s.push(&stream);
        assert_eq!(frames.len(), 2);
        assert_eq!(&frames[0][..6], &[0, 0, 0, 1, 0x09, 0x10]);
        assert_eq!(&frames[1][..6], &[0, 0, 0, 1, 0x09, 0x30]);
        let last = s.finish().unwrap();
        assert_eq!(&last[..6], &[0, 0, 0, 1, 0x09, 0x30]);
    }

    #[test]
    fn hw_h264_encodes_if_available() {
        if hw_h264_backend().is_none() {
            return;
        }
        let (w, h) = (128u32, 96u32);
        let mut enc = H264HwEncoder::new(w, h, 30, 1000, false).unwrap();
        let frame = vec![128u8; (w * h * 3 / 2) as usize];
        let mut got = Vec::new();
        for _ in 0..5 {
            got.extend(enc.encode(&frame).unwrap());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!got.is_empty(), "Hardware-H.264 sollte mindestens ein Bild liefern");
        assert!(remvia_core::relay::is_h264_keyframe(&got[0]));
    }
}
