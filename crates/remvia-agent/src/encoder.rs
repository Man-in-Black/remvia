//! VP8-Encoder auf Basis von libvpx, eingestellt auf Echtzeit und
//! Bildschirminhalte.

use std::{mem::MaybeUninit, os::raw::c_int, ptr, slice};

use anyhow::{bail, Result};
use bytes::Bytes;
use vpx_sys::vp8e_enc_control_id::*;
use vpx_sys::vpx_codec_cx_pkt_kind::VPX_CODEC_CX_FRAME_PKT;
use vpx_sys::*;

pub struct Vp8Encoder {
    ctx: vpx_codec_ctx_t,
    width: usize,
    height: usize,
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
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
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
        cfg.rc_buf_sz = 1000;
        cfg.rc_buf_initial_sz = 500;
        cfg.rc_buf_optimal_sz = 600;
        cfg.rc_dropframe_thresh = 0;
        // Regelmäßige Keyframes, damit sich ein Bild nach Paketverlust erholt.
        cfg.kf_mode = vpx_kf_mode::VPX_KF_AUTO;
        cfg.kf_max_dist = fps.max(1) * 3;

        let mut ctx = unsafe { MaybeUninit::<vpx_codec_ctx_t>::zeroed().assume_init() };
        check!(
            vpx_codec_enc_init_ver(&mut ctx, iface, &cfg, 0, VPX_ENCODER_ABI_VERSION as c_int),
            "Encoder-Initialisierung"
        );

        let mut enc = Self {
            ctx,
            width: width as usize,
            height: height as usize,
        };
        // Schnellste Echtzeit-Stufe und Modus für Bildschirminhalte.
        enc.control(VP8E_SET_CPUUSED, -8)?;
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
            vpx_codec_encode(&mut self.ctx, &image, pts_ms, 1, flags as _, VPX_DL_REALTIME as _),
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
        let mut enc = Vp8Encoder::new(w, h, 30, 500).unwrap();
        let frame = vec![128u8; (w * h * 3 / 2) as usize];
        let packets = enc.encode(&frame, 0, true).unwrap();
        assert!(!packets.is_empty());
        // VP8-Keyframes haben im ersten Byte Bit 0 = 0 und den Startcode 9d 01 2a.
        let p = &packets[0];
        assert_eq!(p[0] & 1, 0);
        assert_eq!(&p[3..6], &[0x9d, 0x01, 0x2a]);
    }
}
