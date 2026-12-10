//! „Alle Monitore“: setzt die Bilder mehrerer Bildschirme zu einer Leinwand
//! zusammen und rechnet Mauspositionen auf den richtigen Bildschirm zurück.

use super::RawFrame;
use crate::convert::PixelLayout;

/// Lage eines Bildschirms auf der Leinwand (logische Pixel, ab 0/0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// (Position, Größe) eines Bildschirms in logischen Pixeln, soweit bekannt.
pub type Placement = (Option<(i32, i32)>, Option<(f64, f64)>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub rects: Vec<Rect>,
    pub width: usize,
    pub height: usize,
}

impl Layout {
    /// `monitors`: (Position, Größe) je Bildschirm in logischen Pixeln.
    /// Ohne Position werden Bildschirme nebeneinander gelegt, ohne Größe
    /// mit 1920×1080 angenommen.
    pub fn new(monitors: &[Placement]) -> Self {
        let mut next_x = 0i64;
        let raw: Vec<(i64, i64, usize, usize)> = monitors
            .iter()
            .map(|(pos, size)| {
                let (w, h) = size.map_or((1920, 1080), |(w, h)| (w.max(1.0) as usize, h.max(1.0) as usize));
                let (x, y) = match pos {
                    Some((x, y)) => (*x as i64, *y as i64),
                    None => (next_x, 0),
                };
                next_x = next_x.max(x + w as i64);
                (x, y, w, h)
            })
            .collect();
        let min_x = raw.iter().map(|r| r.0).min().unwrap_or(0);
        let min_y = raw.iter().map(|r| r.1).min().unwrap_or(0);
        let rects: Vec<Rect> = raw
            .iter()
            .map(|&(x, y, w, h)| Rect { x: (x - min_x) as usize, y: (y - min_y) as usize, w, h })
            .collect();
        // Gerade Maße, damit der Encoder (I420) nicht stolpert.
        let width = rects.iter().map(|r| r.x + r.w).max().unwrap_or(2).next_multiple_of(2);
        let height = rects.iter().map(|r| r.y + r.h).max().unwrap_or(2).next_multiple_of(2);
        Self { rects, width, height }
    }

    /// Normierte Position (0..1) auf der Leinwand → (Bildschirm, x, y) in
    /// dessen logischen Koordinaten. Punkte in Lücken zwischen Bildschirmen
    /// werden dem nächstgelegenen Bildschirm zugeordnet.
    pub fn locate(&self, nx: f32, ny: f32) -> Option<(usize, f64, f64)> {
        let px = nx.clamp(0.0, 1.0) as f64 * (self.width as f64 - 1.0);
        let py = ny.clamp(0.0, 1.0) as f64 * (self.height as f64 - 1.0);
        let dist = |r: &Rect| {
            let dx = (r.x as f64 - px).max(0.0).max(px - (r.x + r.w - 1) as f64);
            let dy = (r.y as f64 - py).max(0.0).max(py - (r.y + r.h - 1) as f64);
            dx * dx + dy * dy
        };
        let (idx, r) = self
            .rects
            .iter()
            .enumerate()
            .min_by(|a, b| dist(a.1).total_cmp(&dist(b.1)))?;
        let lx = (px - r.x as f64).clamp(0.0, r.w as f64 - 1.0);
        let ly = (py - r.y as f64).clamp(0.0, r.h as f64 - 1.0);
        Some((idx, lx, ly))
    }
}

/// Die Leinwand im BGRA-Format.
pub struct Canvas {
    pub layout: Layout,
    data: Vec<u8>,
}

impl Canvas {
    pub fn new(layout: Layout) -> Self {
        let data = vec![0; layout.width * layout.height * 4];
        Self { layout, data }
    }

    /// Zeichnet das Bild eines Bildschirms in sein Rechteck (bei abweichender
    /// Größe, z. B. HiDPI-Skalierung, per Nearest-Neighbour).
    pub fn draw(&mut self, index: usize, frame: &RawFrame) {
        let Some(&r) = self.layout.rects.get(index) else { return };
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        let PixelLayout { bytes_per_pixel: bpp, r: ri, g: gi, b: bi } = frame.layout;
        let stride = self.layout.width * 4;
        for y in 0..r.h {
            let sy = y * frame.height / r.h;
            let src = &frame.data[sy * frame.stride..];
            let dst = &mut self.data[(r.y + y) * stride + r.x * 4..][..r.w * 4];
            for (x, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sx = x * frame.width / r.w;
                let s = &src[sx * bpp..sx * bpp + bpp];
                px[0] = s[bi];
                px[1] = s[gi];
                px[2] = s[ri];
                px[3] = 255;
            }
        }
    }

    pub fn frame(&self) -> RawFrame {
        RawFrame {
            data: self.data.clone(),
            width: self.layout.width,
            height: self.layout.height,
            stride: self.layout.width * 4,
            layout: PixelLayout::BGRA,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Layout {
        // Rechter Bildschirm 1280×1024 rechts neben 1920×1080, oben bündig.
        Layout::new(&[
            (Some((0, 0)), Some((1920.0, 1080.0))),
            (Some((1920, 0)), Some((1280.0, 1024.0))),
        ])
    }

    #[test]
    fn layout_bounding_box() {
        let l = two();
        assert_eq!((l.width, l.height), (3200, 1080));
        assert_eq!(l.rects[1], Rect { x: 1920, y: 0, w: 1280, h: 1024 });
        // Negative Positionen werden verschoben.
        let l = Layout::new(&[(Some((-1280, 0)), Some((1280.0, 720.0))), (Some((0, 0)), Some((1920.0, 1080.0)))]);
        assert_eq!(l.rects[0].x, 0);
        assert_eq!(l.rects[1].x, 1280);
        // Ohne Position nebeneinander.
        let l = Layout::new(&[(None, Some((100.0, 100.0))), (None, Some((50.0, 50.0)))]);
        assert_eq!(l.rects[1].x, 100);
    }

    #[test]
    fn locate_maps_to_monitor() {
        let l = two();
        let (i, x, y) = l.locate(0.0, 0.0).unwrap();
        assert_eq!((i, x, y), (0, 0.0, 0.0));
        let (i, x, _) = l.locate(1.0, 0.5).unwrap();
        assert_eq!(i, 1);
        assert_eq!(x, 1279.0);
        // Unten rechts liegt in der Lücke unter dem kleineren Bildschirm → Bildschirm 1, geklemmt.
        let (i, _, y) = l.locate(1.0, 1.0).unwrap();
        assert_eq!((i, y), (1, 1023.0));
    }

    #[test]
    fn draw_converts_and_scales() {
        let l = Layout::new(&[(Some((0, 0)), Some((2.0, 2.0))), (Some((2, 0)), Some((2.0, 2.0)))]);
        let mut c = Canvas::new(l);
        // 1×1 RGBA-Bild (rot) wird auf 2×2 vergrößert.
        let f = RawFrame { data: vec![255, 0, 0, 255], width: 1, height: 1, stride: 4, layout: PixelLayout::RGBA };
        c.draw(1, &f);
        let out = c.frame();
        assert_eq!((out.width, out.height), (4, 2));
        assert_eq!(&out.data[8..12], &[0, 0, 255, 255]); // BGRA rot
        assert_eq!(&out.data[0..4], &[0, 0, 0, 0]);
    }
}
