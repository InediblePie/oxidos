//! Drawing into pixels (`0xAARRGGBB`). Destinations are opaque: a colour's alpha says how much
//! of what is underneath shows through. Curved edges are anti-aliased.

use gfxabi::Rect;

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// `color` with its alpha scaled by `coverage` (0-255).
pub fn fade(color: u32, coverage: u32) -> u32 {
    let a = (color >> 24) * coverage / 255;
    color & 0x00FF_FFFF | a << 24
}

/// Between `a` (t = 0) and `b` (t = 255), alpha included.
pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    let mut out = 0;
    for shift in [0, 8, 16, 24] {
        let (x, y) = (a >> shift & 0xFF, b >> shift & 0xFF);
        out |= (x * (255 - t) + y * t + 127) / 255 << shift;
    }
    out
}

/// `src` over the opaque pixel `dst`.
pub fn over(dst: u32, src: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    let a = a + (a >> 7); // 0..=256
    let rb = ((src & 0x00FF_00FF) * a + (dst & 0x00FF_00FF) * (256 - a)) >> 8 & 0x00FF_00FF;
    let g = ((src & 0x0000_FF00) * a + (dst & 0x0000_FF00) * (256 - a)) >> 8 & 0x0000_FF00;
    0xFF00_0000 | rb | g
}

pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: i32,
    height: i32,
    stride: usize,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    /// `pixels` holds `height` rows of `stride` pixels, the first `width` of each visible.
    pub fn new(pixels: &'a mut [u32], width: i32, height: i32, stride: usize) -> Canvas<'a> {
        assert!(width >= 0 && height >= 0 && width as usize <= stride && stride * height as usize <= pixels.len());
        Canvas { pixels, width, height, stride, clip: Rect::new(0, 0, width, height) }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    /// Set the clip itself; [`Canvas::clipped`] is the way unless the drawing needs more than
    /// the canvas.
    pub(crate) fn set_clip(&mut self, clip: Rect) {
        self.clip = clip.intersect(&self.bounds());
    }

    /// Draw inside `rect` only (and inside the current clip) while `f` runs.
    pub fn clipped(&mut self, rect: Rect, f: impl FnOnce(&mut Canvas)) {
        let old = self.clip;
        self.clip = old.intersect(&rect);
        f(self);
        self.clip = old;
    }

    fn row(&mut self, y: i32, x: i32, w: i32) -> &mut [u32] {
        let at = y as usize * self.stride + x as usize;
        &mut self.pixels[at..at + w as usize]
    }

    pub fn pixel(&mut self, x: i32, y: i32, color: u32) {
        if self.clip.contains(x, y) {
            let p = &mut self.row(y, x, 1)[0];
            *p = over(*p, color);
        }
    }

    /// The colour at (x, y); transparent black outside the canvas.
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if self.bounds().contains(x, y) { self.pixels[y as usize * self.stride + x as usize] } else { 0 }
    }

    pub fn fill(&mut self, rect: Rect, color: u32) {
        let r = rect.intersect(&self.clip);
        if color >> 24 == 0 || r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let row = self.row(y, r.x, r.w);
            if color >> 24 == 255 {
                row.fill(color);
            } else {
                row.iter_mut().for_each(|p| *p = over(*p, color));
            }
        }
    }

    /// A rectangle with round corners; `top_only` leaves the lower ones square. `paint` gives
    /// the colour of each row.
    fn round_shape(&mut self, rect: Rect, radius: i32, top_only: bool, paint: impl Fn(i32) -> u32) {
        let r = rect.intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        let radius = radius.min(rect.w / 2).min(rect.h / 2).max(0);
        for y in r.y..r.bottom() {
            let color = paint(y);
            // Distance of this row's pixel centres above or below the corner circles' centres.
            let dy = if y < rect.y + radius {
                Some((rect.y + radius) as f32 - (y as f32 + 0.5))
            } else if !top_only && y >= rect.bottom() - radius {
                Some((y as f32 + 0.5) - (rect.bottom() - radius) as f32)
            } else {
                None
            };
            let Some(dy) = dy else {
                self.fill(Rect::new(rect.x, y, rect.w, 1), color);
                continue;
            };
            self.fill(Rect::new(rect.x + radius, y, rect.w - 2 * radius, 1), color);
            for i in 0..radius {
                let dx = radius as f32 - (i as f32 + 0.5);
                let cover = (radius as f32 + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let c = fade(color, (cover * 255.0) as u32);
                    self.pixel(rect.x + i, y, c);
                    self.pixel(rect.right() - 1 - i, y, c);
                }
            }
        }
    }

    pub fn rounded(&mut self, rect: Rect, radius: i32, color: u32) {
        self.round_shape(rect, radius, false, |_| color);
    }

    pub fn rounded_top(&mut self, rect: Rect, radius: i32, color: u32) {
        self.round_shape(rect, radius, true, |_| color);
    }

    /// A vertical gradient from `top` to `bottom` with round corners.
    pub fn gradient(&mut self, rect: Rect, radius: i32, top: u32, bottom: u32) {
        let h = (rect.h - 1).max(1);
        self.round_shape(rect, radius, false, |y| mix(top, bottom, ((y - rect.y) * 255 / h).clamp(0, 255) as u32));
    }

    /// Signed distance from a pixel's centre to the edge of a rounded rectangle (negative
    /// inside).
    fn distance(rect: &Rect, radius: f32, x: i32, y: i32) -> f32 {
        let (hw, hh) = (rect.w as f32 / 2.0, rect.h as f32 / 2.0);
        let qx = (x as f32 + 0.5 - (rect.x as f32 + hw)).abs() - (hw - radius);
        let qy = (y as f32 + 0.5 - (rect.y as f32 + hh)).abs() - (hh - radius);
        let (ox, oy) = (qx.max(0.0), qy.max(0.0));
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius
    }

    /// The one pixel wide outline just inside a rounded rectangle.
    pub fn outline(&mut self, rect: Rect, radius: i32, color: u32) {
        let radius = radius.min(rect.w / 2).min(rect.h / 2).max(0);
        let edge = radius.max(1);
        let bands = [
            Rect::new(rect.x, rect.y, rect.w, edge),
            Rect::new(rect.x, rect.bottom() - edge, rect.w, edge),
            Rect::new(rect.x, rect.y + edge, 1, rect.h - 2 * edge),
            Rect::new(rect.right() - 1, rect.y + edge, 1, rect.h - 2 * edge),
        ];
        for band in bands {
            let b = band.intersect(&self.clip);
            for y in b.y..b.bottom() {
                for x in b.x..b.right() {
                    let d = Self::distance(&rect, radius as f32, x, y);
                    let cover = (1.0 - (d + 0.5).abs()).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        self.pixel(x, y, fade(color, (cover * 255.0) as u32));
                    }
                }
            }
        }
    }

    /// The soft shadow a rounded rectangle casts around itself: `size` pixels wide, `alpha`
    /// dark at the edge, shifted down by `drop`. Nothing is drawn under the rectangle itself.
    pub fn shadow(&mut self, rect: Rect, radius: i32, size: i32, drop: i32, alpha: u8) {
        let cast = rect.translate(0, drop);
        let around = cast.inflate(size).intersect(&self.clip);
        // Rows and columns well inside the rectangle are hidden by it.
        let hidden = Rect::new(rect.x + radius, rect.y + radius, rect.w - 2 * radius, rect.h - 2 * radius);
        for y in around.y..around.bottom() {
            let mut x = around.x;
            while x < around.right() {
                if hidden.contains(x, y) {
                    x = hidden.right();
                    continue;
                }
                let d = Self::distance(&cast, radius as f32, x, y);
                if d < size as f32 && Self::distance(&rect, radius as f32, x, y) > -0.5 {
                    let t = (1.0 - d.max(0.0) / size as f32).clamp(0.0, 1.0);
                    self.pixel(x, y, rgba(0, 0, 0, (f32::from(alpha) * t * t) as u8));
                }
                x += 1;
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: u32) {
        let b = Rect::new((cx - radius - 1.0) as i32, (cy - radius - 1.0) as i32, (radius * 2.0) as i32 + 3, (radius * 2.0) as i32 + 3).intersect(&self.clip);
        for y in b.y..b.bottom() {
            for x in b.x..b.right() {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let cover = (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.pixel(x, y, fade(color, (cover * 255.0) as u32));
                }
            }
        }
    }

    /// A straight line `width` pixels thick with round ends.
    pub fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), width: f32, color: u32) {
        let half = width / 2.0;
        let (lx, ly) = (x0.min(x1) - half - 1.0, y0.min(y1) - half - 1.0);
        let (hx, hy) = (x0.max(x1) + half + 1.0, y0.max(y1) + half + 1.0);
        let b = Rect::new(lx as i32, ly as i32, (hx - lx) as i32 + 1, (hy - ly) as i32 + 1).intersect(&self.clip);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in b.y..b.bottom() {
            for x in b.x..b.right() {
                let (px, py) = (x as f32 + 0.5 - x0, y as f32 + 0.5 - y0);
                let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (px - t * dx, py - t * dy);
                let cover = (half + 0.5 - (ex * ex + ey * ey).sqrt()).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.pixel(x, y, fade(color, (cover * 255.0) as u32));
                }
            }
        }
    }

    /// Paint `color` through a mask of `w` x `h` coverage bytes with its corner at (x, y).
    pub fn mask(&mut self, x: i32, y: i32, w: i32, coverage: &[u8], color: u32) {
        if w <= 0 {
            return;
        }
        let area = Rect::new(x, y, w, coverage.len() as i32 / w).intersect(&self.clip);
        for py in area.y..area.bottom() {
            let from = ((py - y) * w + area.x - x) as usize;
            let row = self.row(py, area.x, area.w);
            for (p, &c) in row.iter_mut().zip(&coverage[from..]) {
                if c != 0 {
                    *p = over(*p, fade(color, u32::from(c)));
                }
            }
        }
    }

    /// Draw a `w` x `h` image (`0xAARRGGBB`) stretched over `to`. Shrinking averages the
    /// pixels that fall on one; enlarging keeps them square-edged.
    pub fn image(&mut self, to: Rect, src: &[u32], w: usize, h: usize) {
        let area = to.intersect(&self.clip);
        if area.is_empty() || w == 0 || h == 0 || src.len() < w * h {
            return;
        }
        // The source pixels behind destination column or row `i` of `len`.
        let span = |i: i32, len: i32, side: usize| {
            let from = (i as usize * side / len as usize).min(side - 1);
            let to = (((i + 1) as usize * side).div_ceil(len as usize)).clamp(from + 1, side);
            // Enough samples for a smooth picture, however far it shrinks.
            (from, to, ((to - from) / 4).max(1))
        };
        for y in area.y..area.bottom() {
            let (y0, y1, ys) = span(y - to.y, to.h, h);
            for x in area.x..area.right() {
                let (x0, x1, xs) = span(x - to.x, to.w, w);
                let color = if x1 - x0 == 1 && y1 - y0 == 1 {
                    src[y0 * w + x0]
                } else {
                    let (mut sum, mut n) = ([0u32; 4], 0u32);
                    for sy in (y0..y1).step_by(ys) {
                        for sx in (x0..x1).step_by(xs) {
                            let p = src[sy * w + sx];
                            for (c, total) in sum.iter_mut().enumerate() {
                                *total += p >> (8 * c) & 0xFF;
                            }
                            n += 1;
                        }
                    }
                    (0..4).fold(0, |out, c| out | (sum[c] / n) << (8 * c))
                };
                let p = &mut self.row(y, x, 1)[0];
                *p = over(*p, color);
            }
        }
    }

    /// Copy a `w` x `h` block of opaque pixels (rows `stride` apart) to (x, y).
    pub fn blit(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32], stride: usize) {
        let area = Rect::new(x, y, w, h).intersect(&self.clip);
        for py in area.y..area.bottom() {
            let from = (py - y) as usize * stride + (area.x - x) as usize;
            self.row(py, area.x, area.w).copy_from_slice(&src[from..from + area.w as usize]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(px: &mut [u32]) -> Canvas<'_> {
        px.fill(rgb(0, 0, 0));
        Canvas::new(px, 20, 10, 24)
    }

    #[test]
    fn blending() {
        assert_eq!(over(rgb(0, 0, 0), rgb(1, 2, 3)), rgb(1, 2, 3));
        assert_eq!(over(rgb(9, 9, 9), rgba(200, 200, 200, 0)), rgb(9, 9, 9));
        let half = over(rgb(0, 0, 0), rgba(255, 255, 255, 128));
        assert!((127..=129).contains(&(half & 0xFF)), "{half:#x}");
        assert_eq!(mix(rgb(0, 0, 0), rgb(255, 255, 255), 255), rgb(255, 255, 255));
    }

    #[test]
    fn fills_are_clipped() {
        let mut px = vec![0; 240];
        let mut c = canvas(&mut px);
        c.fill(Rect::new(-5, -5, 100, 100), rgb(255, 0, 0));
        assert_eq!(c.get(19, 9), rgb(255, 0, 0));
        c.clipped(Rect::new(2, 2, 3, 3), |c| c.fill(Rect::new(0, 0, 20, 10), rgb(0, 255, 0)));
        assert_eq!(c.get(2, 2), rgb(0, 255, 0));
        assert_eq!(c.get(5, 5), rgb(255, 0, 0));
        // Nothing spills into the stride beyond the width.
        assert_eq!(px[20], rgb(0, 0, 0));
    }

    #[test]
    fn round_corners_leave_the_very_corner() {
        let mut px = vec![0; 240];
        let mut c = canvas(&mut px);
        c.rounded(Rect::new(0, 0, 20, 10), 5, rgb(255, 255, 255));
        assert_eq!(c.get(0, 0), rgb(0, 0, 0));
        assert_eq!(c.get(10, 0), rgb(255, 255, 255));
        assert!(c.get(0, 5) & 0xFF > 240, "the middle of a side is almost solid");
        c.rounded_top(Rect::new(0, 0, 20, 10), 5, rgb(0, 0, 255));
        assert_eq!(c.get(0, 9), rgb(0, 0, 255));
    }

    #[test]
    fn shadow_stays_outside() {
        let mut px = vec![0; 240];
        let mut c = canvas(&mut px);
        c.fill(c.bounds(), rgb(200, 200, 200));
        c.shadow(Rect::new(8, 3, 4, 4), 0, 4, 0, 255);
        assert_eq!(c.get(9, 4), rgb(200, 200, 200));
        assert!(c.get(7, 4) & 0xFF < 200);
    }
}
