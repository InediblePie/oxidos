//! The pixel arithmetic of scaled copies and video frames (ADR 0029), in integers: what the
//! software backend draws with, and what a test of a hardware backend compares against. A
//! hardware sampler rounds a little differently; the geometry is the same.

use crate::Rect;

/// Where the planes of a 4:2:0 video frame lie inside a surface's bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Size in (luma) pixels. Each chroma plane is half as wide and high, rounded up.
    pub width: u32,
    pub height: u32,
    /// [`I420`] or [`NV12`].
    pub layout: u32,
    /// [`BT709`] and [`FULL_RANGE`], or neither: BT.601, studio range.
    pub colors: u32,
    pub y_offset: u32,
    pub y_stride: u32,
    /// The U plane, or for [`NV12`] the plane of interleaved U and V.
    pub u_offset: u32,
    /// Ignored for [`NV12`].
    pub v_offset: u32,
    pub uv_stride: u32,
}

/// Three planes: Y, U, V.
pub const I420: u32 = 0;
/// Two planes: Y, then U and V byte by byte.
pub const NV12: u32 = 1;

pub const BT709: u32 = 1;
pub const FULL_RANGE: u32 = 2;

/// Planes and their strides start on a multiple of this.
pub const PLANE_ALIGN: u32 = 64;
/// Largest side of a video frame.
pub const MAX_FRAME_SIDE: u32 = 4096;

impl Frame {
    /// Width and height of a chroma plane.
    pub fn chroma_size(&self) -> (u32, u32) {
        (self.width.div_ceil(2), self.height.div_ceil(2))
    }

    /// Bytes of one row of a chroma plane that hold pixels.
    fn chroma_row(&self) -> u32 {
        self.chroma_size().0 * if self.layout == NV12 { 2 } else { 1 }
    }

    /// Whether the planes are aligned and lie inside `bytes` bytes.
    pub fn fits(&self, bytes: u64) -> bool {
        let aligned = |v: u32| v % PLANE_ALIGN == 0;
        let side = |v: u32| (1..=MAX_FRAME_SIDE).contains(&v);
        if self.layout > NV12 || self.colors > (BT709 | FULL_RANGE) || !side(self.width) || !side(self.height) {
            return false;
        }
        let plane = |offset: u32, stride: u32, row: u32, rows: u32| {
            aligned(offset) && aligned(stride) && stride >= row && stride <= 32 * 1024 && u64::from(offset) + u64::from(stride) * u64::from(rows) <= bytes
        };
        let rows = self.chroma_size().1;
        plane(self.y_offset, self.y_stride, self.width, self.height)
            && plane(self.u_offset, self.uv_stride, self.chroma_row(), rows)
            && (self.layout == NV12 || plane(self.v_offset, self.uv_stride, self.chroma_row(), rows))
    }
}

/// Where the pixels of one axis of a scaled copy come from: `to` pixels made of the `len` pixels
/// from `from` of a plane that is `size` long.
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    start: i64,
    step: i64,
    last: i32,
}

impl Axis {
    pub fn new(from: i32, len: i32, to: i32, size: u32) -> Axis {
        let step = (i64::from(len) << 16) / i64::from(to.max(1));
        // The centre of destination pixel 0, as a position between source pixel centres.
        Axis { start: (i64::from(from) << 16) + step / 2 - 0x8000, step, last: size as i32 - 1 }
    }

    /// The same axis over a plane with half as many pixels (the chroma of 4:2:0).
    pub fn halved(&self, size: u32) -> Axis {
        Axis { start: (self.start + 0x8000) / 2 - 0x8000, step: self.step / 2, last: size as i32 - 1 }
    }

    /// The two source pixels for destination pixel `i` and how much of the second, of 256.
    /// Outside the plane the edge is repeated.
    pub fn at(&self, i: i32) -> (usize, usize, u32) {
        let pos = self.start + self.step * i64::from(i);
        let first = (pos >> 16) as i32;
        let clamp = |v: i32| v.clamp(0, self.last) as usize;
        (clamp(first), clamp(first + 1), ((pos >> 8) & 0xFF) as u32)
    }
}

fn lerp(a: u32, b: u32, f: u32) -> u32 {
    (a * (256 - f) + b * f + 128) >> 8
}

/// Between four bytes: `fx` of 256 to the right, `fy` of 256 down.
pub fn blend4(top: (u8, u8), bottom: (u8, u8), fx: u32, fy: u32) -> u8 {
    lerp(lerp(top.0.into(), top.1.into(), fx), lerp(bottom.0.into(), bottom.1.into(), fx), fy) as u8
}

/// The same for four `0xAARRGGBB` pixels, channel by channel.
pub fn blend4_argb(top: (u32, u32), bottom: (u32, u32), fx: u32, fy: u32) -> u32 {
    let channel = |shift: u32| {
        let byte = |p: u32| (p >> shift) as u8;
        u32::from(blend4((byte(top.0), byte(top.1)), (byte(bottom.0), byte(bottom.1)), fx, fy)) << shift
    };
    channel(0) | channel(8) | channel(16) | channel(24)
}

/// A premultiplied pixel over another.
pub fn over(src: u32, dst: u32) -> u32 {
    let through = 255 - (src >> 24);
    let channel = |shift: u32| {
        let under = (dst >> shift & 0xFF) * through;
        // Exactly `under / 255` rounded.
        let under = (under + 128 + ((under + 128) >> 8)) >> 8;
        ((src >> shift & 0xFF) + under).min(255) << shift
    };
    channel(0) | channel(8) | channel(16) | channel(24)
}

/// The colour matrix for [`Frame::colors`], in 1/65536.
#[derive(Clone, Copy, Debug)]
pub struct Matrix {
    pub y_offset: i32,
    pub y: i32,
    pub r_v: i32,
    pub g_u: i32,
    pub g_v: i32,
    pub b_u: i32,
}

impl Matrix {
    pub const fn new(colors: u32) -> Matrix {
        const fn m(y_offset: i32, y: i32, r_v: i32, g_u: i32, g_v: i32, b_u: i32) -> Matrix {
            Matrix { y_offset, y, r_v, g_u, g_v, b_u }
        }
        match (colors & BT709 != 0, colors & FULL_RANGE != 0) {
            (false, false) => m(16, 76284, 104595, -25690, -53281, 132186),
            (true, false) => m(16, 76284, 117506, -13959, -34931, 138412),
            (false, true) => m(0, 65536, 91881, -22554, -46802, 116130),
            (true, true) => m(0, 65536, 103206, -12276, -30679, 121609),
        }
    }

    pub fn argb(&self, y: u8, u: u8, v: u8) -> u32 {
        let y = (i32::from(y) - self.y_offset) * self.y + 32768;
        let (u, v) = (i32::from(u) - 128, i32::from(v) - 128);
        let clamp = |x: i32| (x >> 16).clamp(0, 255) as u32;
        0xFF00_0000 | clamp(y + self.r_v * v) << 16 | clamp(y + self.g_u * u + self.g_v * v) << 8 | clamp(y + self.b_u * u)
    }
}

/// The part of `rect` (where a scaled picture goes) that lies on a `width` x `height` surface,
/// as offsets into `rect`.
pub fn visible(rect: Rect, width: u32, height: u32) -> (core::ops::Range<i32>, core::ops::Range<i32>) {
    let seen = rect.intersect(&Rect::new(0, 0, width as i32, height as i32));
    if seen.is_empty() {
        return (0..0, 0..0);
    }
    (seen.x - rect.x..seen.right() - rect.x, seen.y - rect.y..seen.bottom() - rect.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unscaled_axis_hits_pixel_centres() {
        let a = Axis::new(3, 10, 10, 100);
        for i in 0..10 {
            let (x0, _, f) = a.at(i);
            assert_eq!((x0, f), (3 + i as usize, 0));
        }
    }

    #[test]
    fn doubling_blends_neighbours_and_repeats_the_edge() {
        let a = Axis::new(0, 2, 4, 2);
        assert_eq!(a.at(0), (0, 0, 192)); // a quarter before the first centre
        assert_eq!(a.at(1), (0, 1, 64));
        assert_eq!(a.at(2), (0, 1, 192));
        assert_eq!(a.at(3), (1, 1, 64));
    }

    #[test]
    fn chroma_of_an_unscaled_frame() {
        let c = Axis::new(0, 8, 8, 8).halved(4);
        // Luma 0 is a quarter before chroma sample 0; luma 1 a quarter after.
        assert_eq!(c.at(0), (0, 0, 192));
        assert_eq!(c.at(1), (0, 1, 64));
        assert_eq!(c.at(7), (3, 3, 64));
    }

    #[test]
    fn colors() {
        let m = Matrix::new(0);
        assert_eq!(m.argb(16, 128, 128), 0xFF00_0000);
        assert_eq!(m.argb(235, 128, 128), 0xFFFF_FFFF);
        // Studio-range BT.601 red.
        assert_eq!(m.argb(81, 90, 240), 0xFFFE_0000);
        assert_eq!(Matrix::new(FULL_RANGE).argb(128, 128, 128), 0xFF80_8080);
    }

    #[test]
    fn blending() {
        assert_eq!(blend4_argb((0xFF00_0000, 0xFF00_00FF), (0xFF00_0000, 0xFF00_00FF), 128, 0), 0xFF00_0080);
        assert_eq!(over(0xFF11_2233, 0xFF44_5566), 0xFF11_2233);
        assert_eq!(over(0, 0xFF44_5566), 0xFF44_5566);
        assert_eq!(over(0x8000_0080, 0xFFFF_FFFF), 0xFF7F_7FFF);
    }

    #[test]
    fn frames_are_checked() {
        let f = Frame { width: 100, height: 50, layout: I420, y_stride: 128, u_offset: 6400, v_offset: 8000, uv_stride: 64, ..Frame::default() };
        assert!(f.fits(9600));
        assert!(!f.fits(9599));
        assert!(!Frame { y_stride: 64, ..f }.fits(1 << 20), "rows overlap");
        assert!(!Frame { u_offset: 6401, ..f }.fits(1 << 20));
        assert!(!Frame { width: 0, ..f }.fits(1 << 20));
        assert!(!Frame { layout: NV12, ..f }.fits(1 << 20), "NV12 needs rows twice as long");
        assert!(Frame { layout: NV12, uv_stride: 128, ..f }.fits(9600));
    }

    #[test]
    fn clipping() {
        assert_eq!(visible(Rect::new(-5, 2, 20, 10), 10, 10), (5..15, 0..8));
        assert_eq!(visible(Rect::new(50, 0, 5, 5), 10, 10), (0..0, 0..0));
    }
}
