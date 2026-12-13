//! The pointer: acceleration and its picture.

use gui::Rect;

/// Where the pointer is, with the fraction that acceleration leaves over.
pub struct Pointer {
    x: f32,
    y: f32,
    screen: Rect,
    /// The user's speed setting as a factor.
    scale: f32,
}

impl Pointer {
    pub fn new(screen: Rect) -> Pointer {
        Pointer { x: screen.w as f32 / 2.0, y: screen.h as f32 / 2.0, screen, scale: 1.0 }
    }

    pub fn at(&self) -> (i32, i32) {
        (self.x as i32, self.y as i32)
    }

    pub fn place(&mut self, x: i32, y: i32) {
        self.x = x.clamp(0, self.screen.w - 1) as f32;
        self.y = y.clamp(0, self.screen.h - 1) as f32;
    }

    /// The speed setting, 1 to 5 (3 is as the device reports).
    pub fn set_speed(&mut self, speed: u8) {
        self.scale = [0.5, 0.75, 1.0, 1.4, 1.8][usize::from(speed.clamp(1, 5)) - 1];
    }

    /// Movement as the device reports it: faster movements go further than slow ones.
    pub fn moved(&mut self, dx: i32, dy: i32) {
        let speed = ((dx * dx + dy * dy) as f32).sqrt();
        let gain = (1.0 + ((speed - 3.0) / 12.0).clamp(0.0, 1.5)) * self.scale;
        self.x = (self.x + dx as f32 * gain).clamp(0.0, (self.screen.w - 1) as f32);
        self.y = (self.y + dy as f32 * gain).clamp(0.0, (self.screen.h - 1) as f32);
    }
}

/// The arrow's corners; the first is the pixel that points.
const ARROW: [(f32, f32); 7] = [(0.0, 0.0), (0.0, 19.0), (4.5, 14.8), (7.8, 22.0), (11.0, 20.6), (7.8, 13.6), (13.8, 13.6)];
/// Room left around the tip for the outline.
pub const HOT: i32 = 2;
pub const SHAPE: i32 = 26;

/// Signed distance from a point to the arrow's edge, negative inside.
fn distance(px: f32, py: f32) -> f32 {
    let mut nearest = f32::MAX;
    let mut inside = false;
    for (i, &(x0, y0)) in ARROW.iter().enumerate() {
        let (x1, y1) = ARROW[(i + 1) % ARROW.len()];
        let (dx, dy) = (x1 - x0, y1 - y0);
        let t = (((px - x0) * dx + (py - y0) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (ex, ey) = (px - x0 - t * dx, py - y0 - t * dy);
        nearest = nearest.min((ex * ex + ey * ey).sqrt());
        if (y0 > py) != (y1 > py) && px < x0 + (py - y0) / dy * dx {
            inside = !inside;
        }
    }
    if inside { -nearest } else { nearest }
}

/// The pixel (x, y) of the pointer's picture, premultiplied: white with a black edge.
pub fn pixel(x: i32, y: i32) -> u32 {
    let d = distance((x - HOT) as f32 + 0.5, (y - HOT) as f32 + 0.5);
    let alpha = ((1.0 - d).clamp(0.0, 1.0) * 255.0) as u32;
    let white = ((0.2 - d).clamp(0.0, 1.0) * 255.0) as u32;
    alpha << 24 | white.min(alpha) * 0x01_01_01
}

/// Blend the premultiplied `src` over the opaque `dst`.
pub fn blend(dst: u32, src: u32) -> u32 {
    let keep = 255 - (src >> 24);
    let mut out = 0xFF00_0000;
    for shift in [0, 8, 16] {
        let v = (src >> shift & 0xFF) + ((dst >> shift & 0xFF) * keep + 127) / 255;
        out |= v.min(255) << shift;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_and_blend() {
        assert_eq!(pixel(HOT + 2, HOT + 8), 0xFFFF_FFFF, "inside is white");
        assert_eq!(pixel(SHAPE - 1, 0), 0, "outside is clear");
        assert_eq!(pixel(HOT - 1, HOT + 8) & 0xFF_FFFF, 0, "the edge is black");
        assert_eq!(blend(0xFF12_3456, 0), 0xFF12_3456);
        assert_eq!(blend(0xFF12_3456, 0xFFFF_FFFF), 0xFFFF_FFFF);
    }

    #[test]
    fn stays_on_screen() {
        let mut p = Pointer::new(Rect::new(0, 0, 100, 50));
        p.moved(-500, 500);
        assert_eq!(p.at(), (0, 49));
        p.moved(1, -1);
        assert_eq!(p.at(), (1, 48));
    }
}
