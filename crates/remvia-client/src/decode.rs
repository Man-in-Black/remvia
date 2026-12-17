//! Video-Decoder: VP8 (`libvpx`) und H.264 (`ffmpeg`, mit SPS-Auflösungserkennung),
//! Ausgabe als RGBA für die Anzeige.

use std::{
    io::{Read, Write},
    mem::MaybeUninit,
    os::raw::c_int,
    process::{Child, ChildStdin, Command, Stdio},
    ptr,
    sync::mpsc,
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use remvia_proto::VideoCodec;
use vpx_sys::*;

/// Ein dekodiertes Bild im RGBA-Format.
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Einheitlicher Decoder, der je nach Stream VP8 oder H.264 nutzt.
pub enum VideoDecoder {
    Vp8(Vp8Decoder),
    H264(H264Decoder),
}

impl VideoDecoder {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        match codec {
            VideoCodec::Vp8 => Ok(Self::Vp8(Vp8Decoder::new()?)),
            VideoCodec::H264 => Ok(Self::H264(H264Decoder::new())),
        }
    }

    pub fn codec(&self) -> VideoCodec {
        match self {
            Self::Vp8(_) => VideoCodec::Vp8,
            Self::H264(_) => VideoCodec::H264,
        }
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Rgba>> {
        match self {
            Self::Vp8(d) => d.decode(data),
            Self::H264(d) => d.decode(data),
        }
    }
}

// ------------------------------------------------------------------ VP8-Decoder

pub struct Vp8Decoder {
    ctx: vpx_codec_ctx_t,
}

// Der Kontext wird nur im Decoder-Thread benutzt.
unsafe impl Send for Vp8Decoder {}

impl Vp8Decoder {
    pub fn new() -> Result<Self> {
        let iface = unsafe { vpx_codec_vp8_dx() };
        if iface.is_null() {
            bail!("libvpx ohne VP8-Decoder");
        }
        let mut cfg = unsafe { MaybeUninit::<vpx_codec_dec_cfg_t>::zeroed().assume_init() };
        cfg.threads = std::thread::available_parallelism().map(|n| n.get().min(4) as u32).unwrap_or(2);
        let mut ctx = unsafe { MaybeUninit::<vpx_codec_ctx_t>::zeroed().assume_init() };
        let res = unsafe { vpx_codec_dec_init_ver(&mut ctx, iface, &cfg, 0, VPX_DECODER_ABI_VERSION as c_int) };
        if res != vpx_codec_err_t::VPX_CODEC_OK {
            bail!("Decoder-Initialisierung fehlgeschlagen: {res:?}");
        }
        Ok(Self { ctx })
    }

    /// Dekodiert ein VP8-Bild; liefert das letzte fertige Bild.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Rgba>> {
        let res = unsafe { vpx_codec_decode(&mut self.ctx, data.as_ptr(), data.len() as _, ptr::null_mut(), 0) };
        if res != vpx_codec_err_t::VPX_CODEC_OK {
            bail!("Dekodierfehler: {res:?}");
        }
        let mut iter: vpx_codec_iter_t = ptr::null();
        let mut out = None;
        loop {
            let img = unsafe { vpx_codec_get_frame(&mut self.ctx, &mut iter) };
            if img.is_null() {
                break;
            }
            let img = unsafe { &*img };
            if img.fmt != vpx_img_fmt::VPX_IMG_FMT_I420 {
                bail!("Unerwartetes Bildformat {:?}", img.fmt);
            }
            let (w, h) = (img.d_w as usize, img.d_h as usize);
            let plane = |i: usize, rows: usize| unsafe {
                std::slice::from_raw_parts(img.planes[i], img.stride[i] as usize * rows)
            };
            let y = plane(0, h);
            let u = plane(1, h.div_ceil(2));
            let v = plane(2, h.div_ceil(2));
            let mut rgba = vec![0u8; w * h * 4];
            i420_to_rgba(y, u, v, img.stride[0] as usize, img.stride[1] as usize, w, h, &mut rgba);
            out = Some(Rgba { width: w, height: h, data: rgba });
        }
        Ok(out)
    }
}

impl Drop for Vp8Decoder {
    fn drop(&mut self) {
        unsafe {
            vpx_codec_destroy(&mut self.ctx);
        }
    }
}

// ------------------------------------------------------------------ H.264-Decoder

pub struct H264Decoder {
    inner: Option<FfmpegH264>,
}

struct FfmpegH264 {
    width: usize,
    height: usize,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Rgba>,
    child: Child,
    reader: Option<JoinHandle<()>>,
}

impl Drop for FfmpegH264 {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

impl H264Decoder {
    pub fn new() -> Self {
        Self { inner: None }
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Rgba>> {
        if let Some((w, h)) = parse_h264_sps_dimensions(data) {
            let needs_new = self
                .inner
                .as_ref()
                .is_none_or(|d| d.width != w || d.height != h);
            if needs_new {
                self.inner = Some(FfmpegH264::start(w, h)?);
            }
        }
        let Some(dec) = &mut self.inner else {
            // Noch kein SPS gesehen → auf nächstes Schlüsselbild warten.
            return Ok(None);
        };
        let stdin = dec.stdin.as_mut().context("H.264-Decoder beendet")?;
        stdin.write_all(data).context("H.264-Daten an Decoder schreiben")?;
        stdin.flush().context("H.264-Decoder flushen")?;

        let mut last = None;
        while let Ok(img) = dec.rx.try_recv() {
            last = Some(img);
        }
        if last.is_none() {
            if let Ok(img) = dec.rx.recv_timeout(Duration::from_millis(5)) {
                last = Some(img);
                while let Ok(more) = dec.rx.try_recv() {
                    last = Some(more);
                }
            }
        }
        Ok(last)
    }
}

impl Default for H264Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FfmpegH264 {
    fn start(width: usize, height: usize) -> Result<Self> {
        #[cfg(target_os = "macos")]
        let bin = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
            .into_iter()
            .find(|p| std::path::Path::new(p).is_file())
            .unwrap_or("ffmpeg");
        #[cfg(not(target_os = "macos"))]
        let bin = "ffmpeg";
        let mut cmd = Command::new(bin);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-flags",
            "low_delay",
            "-fflags",
            "nobuffer",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &format!("{width}x{height}"),
            "pipe:1",
        ]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().context("ffmpeg für H.264-Dekodierung starten")?;
        let stdin = child.stdin.take().context("ffmpeg stdin")?;
        let mut stdout = child.stdout.take().context("ffmpeg stdout")?;
        let (tx, rx) = mpsc::sync_channel::<Rgba>(4);
        let frame_bytes = width * height * 4;
        let reader = std::thread::Builder::new()
            .name("remvia-h264-dec".into())
            .spawn(move || {
                let mut buf = vec![0u8; frame_bytes];
                while stdout.read_exact(&mut buf).is_ok() {
                    let img = Rgba {
                        width,
                        height,
                        data: buf.clone(),
                    };
                    if tx.send(img).is_err() {
                        break;
                    }
                }
            })
            .context("H.264-Decoder-Thread starten")?;

        Ok(Self {
            width,
            height,
            stdin: Some(stdin),
            rx,
            child,
            reader: Some(reader),
        })
    }
}

/// Extrahiert `(width, height)` aus der ersten H.264-SPS-NAL-Unit (Typ 7) im
/// Annex-B-Bytestrom.
pub fn parse_h264_sps_dimensions(data: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 4 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                3
            } else if data[i + 2] == 0 && data[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };
        if start_len == 0 {
            i += 1;
            continue;
        }
        let nal_start = i + start_len;
        if nal_start >= data.len() {
            break;
        }
        let mut nal_end = data.len();
        let mut j = nal_start + 1;
        while j + 3 < data.len() {
            if data[j] == 0 && data[j + 1] == 0 && (data[j + 2] == 1 || (data[j + 2] == 0 && data[j + 3] == 1)) {
                nal_end = j;
                break;
            }
            j += 1;
        }
        if (data[nal_start] & 0x1f) == 7 && nal_start + 1 < nal_end {
            if let Some(dims) = decode_sps_rbsp(&data[nal_start + 1..nal_end]) {
                return Some(dims);
            }
        }
        i = nal_end;
    }
    None
}

fn decode_sps_rbsp(nal: &[u8]) -> Option<(usize, usize)> {
    // Emulation-Prevention-Bytes (00 00 03 → 00 00) entfernen.
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut i = 0;
    while i < nal.len() {
        if i + 2 < nal.len() && nal[i] == 0 && nal[i + 1] == 0 && nal[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            i += 3;
        } else {
            rbsp.push(nal[i]);
            i += 1;
        }
    }
    let mut br = BitReader::new(&rbsp);
    let profile_idc = br.bits(8)?;
    let _constraint_and_reserved = br.bits(8)?;
    let _level_idc = br.bits(8)?;
    let _sps_id = br.ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = br.ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = br.bits(1)? != 0;
        }
        let _bit_depth_luma = br.ue()?;
        let _bit_depth_chroma = br.ue()?;
        let _qpprime = br.bits(1)?;
        if br.bits(1)? != 0 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for idx in 0..count {
                if br.bits(1)? != 0 {
                    let size = if idx < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            let delta = br.se()?;
                            next = (last + delta + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }

    let _log2_max_frame_num = br.ue()?;
    let pic_order_cnt_type = br.ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_poc = br.ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order = br.bits(1)?;
        let _offset_non_ref = br.se()?;
        let _offset_top_bottom = br.se()?;
        let num_ref = br.ue()?;
        for _ in 0..num_ref {
            let _ = br.se()?;
        }
    }
    let _max_num_ref_frames = br.ue()?;
    let _gaps = br.bits(1)?;
    let pic_width_in_mbs_minus1 = br.ue()? as usize;
    let pic_height_in_map_units_minus1 = br.ue()? as usize;
    let frame_mbs_only_flag = br.bits(1)? as usize;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive = br.bits(1)?;
    }
    let _direct_8x8 = br.bits(1)?;
    let (crop_l, crop_r, crop_t, crop_b) = if br.bits(1)? != 0 {
        (br.ue()? as usize, br.ue()? as usize, br.ue()? as usize, br.ue()? as usize)
    } else {
        (0, 0, 0, 0)
    };

    let (sub_w, sub_h) = if separate_colour_plane || chroma_format_idc == 0 {
        (1, 1)
    } else if chroma_format_idc == 1 {
        (2, 2)
    } else if chroma_format_idc == 2 {
        (2, 1)
    } else {
        (1, 1)
    };
    let crop_unit_x = sub_w;
    let crop_unit_y = sub_h * (2 - frame_mbs_only_flag);
    let width = (pic_width_in_mbs_minus1 + 1) * 16 - (crop_l + crop_r) * crop_unit_x;
    let height = (2 - frame_mbs_only_flag) * (pic_height_in_map_units_minus1 + 1) * 16
        - (crop_t + crop_b) * crop_unit_y;
    (width > 0 && height > 0).then_some((width, height))
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            if self.bit >= self.data.len() * 8 {
                return None;
            }
            let b = (self.data[self.bit / 8] >> (7 - (self.bit % 8))) & 1;
            val = (val << 1) | (b as u32);
            self.bit += 1;
        }
        Some(val)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let suffix = if zeros > 0 { self.bits(zeros)? } else { 0 };
        Some(((1u32 << zeros) - 1) + suffix)
    }

    fn se(&mut self) -> Option<i32> {
        let u = self.ue()?;
        let sign = if u % 2 == 0 { -1 } else { 1 };
        Some(sign * u.div_ceil(2) as i32)
    }
}

/// BT.601, begrenzter Wertebereich (passend zum Encoder im Agent).
#[allow(clippy::too_many_arguments)]
pub fn i420_to_rgba(y: &[u8], u: &[u8], v: &[u8], y_stride: usize, uv_stride: usize, w: usize, h: usize, out: &mut [u8]) {
    for row in 0..h {
        let yr = &y[row * y_stride..];
        let ur = &u[(row / 2) * uv_stride..];
        let vr = &v[(row / 2) * uv_stride..];
        let o = &mut out[row * w * 4..(row + 1) * w * 4];
        for col in 0..w {
            let c = (yr[col] as i32 - 16) * 298;
            let d = ur[col / 2] as i32 - 128;
            let e = vr[col / 2] as i32 - 128;
            let px = &mut o[col * 4..col * 4 + 4];
            px[0] = ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
            px[1] = ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            px[2] = ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
            px[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_and_red() {
        // Mittelgrau: Y=126, U=V=128
        let mut out = vec![0; 4 * 4];
        i420_to_rgba(&[126; 4], &[128], &[128], 2, 1, 2, 2, &mut out);
        assert!((out[0] as i32 - 128).abs() <= 2 && out[0] == out[1] && out[1] == out[2]);
        // Rot (BT.601): Y=82, U=90, V=240
        i420_to_rgba(&[82; 4], &[90], &[240], 2, 1, 2, 2, &mut out);
        assert!(out[0] > 240 && out[1] < 15 && out[2] < 15, "{:?}", &out[..4]);
    }

    #[test]
    fn parses_1920x1080_sps() {
        // Echte H.264 Constrained Baseline SPS für 1920x1080 (mit Crop 1088→1080).
        let sps = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x28, 0xd9, 0x00, 0x78, 0x02, 0x27, 0xe5,
            0xc0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x60,
            0xc6, 0x58,
        ];
        assert_eq!(parse_h264_sps_dimensions(&sps), Some((1920, 1080)));
    }
}
