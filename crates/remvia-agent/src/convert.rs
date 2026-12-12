//! Farbraumkonvertierung: gepackte RGB-Formate → I420 (BT.601, limited range).

/// Lage der Farbkanäle innerhalb eines Pixels.
#[derive(Debug, Clone, Copy)]
pub struct PixelLayout {
    pub bytes_per_pixel: usize,
    pub r: usize,
    pub g: usize,
    pub b: usize,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl PixelLayout {
    pub const BGRA: Self = Self { bytes_per_pixel: 4, r: 2, g: 1, b: 0 };
    pub const RGBA: Self = Self { bytes_per_pixel: 4, r: 0, g: 1, b: 2 };
    pub const XBGR: Self = Self { bytes_per_pixel: 4, r: 3, g: 2, b: 1 };
    pub const RGB: Self = Self { bytes_per_pixel: 3, r: 0, g: 1, b: 2 };
}

#[inline]
fn y_of(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

#[inline]
fn u_of(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8
}

#[inline]
fn v_of(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8
}

/// Mittelwert der Farbkanäle über einen `f`×`f`-Block ab (`x0`, `y0`).
#[inline]
fn sample(src: &[u8], stride: usize, layout: PixelLayout, x0: usize, y0: usize, f: usize) -> (i32, i32, i32) {
    let bpp = layout.bytes_per_pixel;
    if f == 1 {
        let p = y0 * stride + x0 * bpp;
        return (
            src[p + layout.r] as i32,
            src[p + layout.g] as i32,
            src[p + layout.b] as i32,
        );
    }
    let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
    for y in y0..y0 + f {
        let line = &src[y * stride..];
        for x in x0..x0 + f {
            let p = x * bpp;
            r += line[p + layout.r] as i32;
            g += line[p + layout.g] as i32;
            b += line[p + layout.b] as i32;
        }
    }
    let n = (f * f) as i32;
    (r / n, g / n, b / n)
}

/// Wandelt ein gepacktes Bild in I420 um und verkleinert es dabei um den
/// ganzzahligen Faktor `factor` (1 = Originalgröße; Box-Filter, damit Text
/// lesbar bleibt). Breite und Höhe des Ergebnisses werden auf gerade Werte
/// abgerundet und zurückgegeben.
///
/// `stride` ist die Anzahl Bytes pro Zeile im Quellbild.
pub fn to_i420(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    layout: PixelLayout,
    factor: usize,
    out: &mut Vec<u8>,
) -> (usize, usize) {
    let f = factor.max(1);
    let w = (width / f) & !1;
    let h = (height / f) & !1;
    out.resize(w * h * 3 / 2, 0);
    let (y_plane, uv) = out.split_at_mut(w * h);
    let (u_plane, v_plane) = uv.split_at_mut(w * h / 4);

    for row in (0..h).step_by(2) {
        for col in (0..w).step_by(2) {
            let (mut sr, mut sg, mut sb) = (0, 0, 0);
            for dy in 0..2 {
                for dx in 0..2 {
                    let (r, g, b) = sample(src, stride, layout, (col + dx) * f, (row + dy) * f, f);
                    y_plane[(row + dy) * w + col + dx] = y_of(r, g, b);
                    sr += r;
                    sg += g;
                    sb += b;
                }
            }
            let ci = (row / 2) * (w / 2) + col / 2;
            u_plane[ci] = u_of(sr / 4, sg / 4, sb / 4);
            v_plane[ci] = v_of(sr / 4, sg / 4, sb / 4);
        }
    }
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_and_black() {
        let mut out = Vec::new();
        let white = vec![255u8; 4 * 4 * 4];
        let (w, h) = to_i420(&white, 4, 4, 16, PixelLayout::BGRA, 1, &mut out);
        assert_eq!((w, h), (4, 4));
        assert!(out[..16].iter().all(|&y| y == 235));
        assert!(out[16..].iter().all(|&c| c == 128));

        let black = vec![0u8; 4 * 4 * 4];
        to_i420(&black, 4, 4, 16, PixelLayout::BGRA, 1, &mut out);
        assert!(out[..16].iter().all(|&y| y == 16));
    }

    #[test]
    fn odd_size_is_cropped() {
        let mut out = Vec::new();
        let img = vec![0u8; 5 * 3 * 3];
        let (w, h) = to_i420(&img, 5, 3, 15, PixelLayout::RGB, 1, &mut out);
        assert_eq!((w, h), (4, 2));
        assert_eq!(out.len(), 4 * 2 * 3 / 2);
    }

    #[test]
    fn pure_red_has_high_v() {
        let mut out = Vec::new();
        // BGRA: rot = (0, 0, 255, 255)
        let red: Vec<u8> = std::iter::repeat_n([0, 0, 255, 255], 4).flatten().collect();
        to_i420(&red, 2, 2, 8, PixelLayout::BGRA, 1, &mut out);
        assert_eq!(out[4 + 1], 240); // V
        assert!(out[4] < 128); // U
    }

    #[test]
    fn downscale_by_two_averages_blocks() {
        let mut out = Vec::new();
        // 4x4 BGRA: linke Hälfte weiß, rechte Hälfte schwarz → 2x2: weiß | schwarz
        let mut img = Vec::new();
        for _ in 0..4 {
            img.extend_from_slice(&[255; 8]);
            img.extend_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255]);
        }
        let (w, h) = to_i420(&img, 4, 4, 16, PixelLayout::BGRA, 2, &mut out);
        assert_eq!((w, h), (2, 2));
        assert_eq!(&out[..4], &[235, 16, 235, 16]);
    }
}
