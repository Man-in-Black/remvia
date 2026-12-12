//! VP8-Decoder (libvpx) und Umwandlung I420 → RGBA für die Anzeige.

use std::{mem::MaybeUninit, os::raw::c_int, ptr};

use anyhow::{bail, Result};
use vpx_sys::*;

pub struct Vp8Decoder {
    ctx: vpx_codec_ctx_t,
}

// Der Kontext wird nur im Decoder-Thread benutzt.
unsafe impl Send for Vp8Decoder {}

/// Ein dekodiertes Bild im RGBA-Format.
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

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
}
