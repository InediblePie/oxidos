//! `/dev/gpu`.

use crate::{Frame, Rect};
use alloc::vec::Vec;

/// Capabilities in [`Info::caps`]: what the hardware does itself. Without a bit the kernel still
/// accepts the request and does it on the CPU, except for the cursor.
pub mod caps {
    pub const FILL: u32 = 1;
    pub const COPY: u32 = 2;
    /// `present` shows a finished frame at the next vertical blank (no tearing).
    pub const FLIP: u32 = 4;
    /// The pointer is a plane of its own: `CursorImage`/`CursorMove` work.
    pub const CURSOR: u32 = 8;
    /// [`super::Draw::Blit`] is done by the hardware.
    pub const SCALE: u32 = 16;
    /// [`super::Draw::Video`] is done by the hardware.
    pub const VIDEO: u32 = 32;
}

/// Largest side of a surface.
pub const MAX_SIDE: u32 = 4096;
/// Width and height of a cursor image (premultiplied ARGB).
pub const CURSOR_SIZE: u32 = 64;
/// Most drawing operations, and most damage rectangles, in one request.
pub const MAX_OPS: usize = 512;
/// Longest request in bytes.
pub const MAX_REQUEST: usize = 24 * 1024;

const INFO: u32 = 1;
const ACQUIRE: u32 = 2;
const CREATE: u32 = 3;
const DESTROY: u32 = 4;
const DRAW: u32 = 5;
const PRESENT: u32 = 6;
const CURSOR_IMAGE: u32 = 7;
const CURSOR_MOVE: u32 = 8;
const CAPTURE: u32 = 9;
const BACKLIGHT: u32 = 10;

/// One drawing operation on surfaces (by id). Parts outside a surface are clipped away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Draw {
    /// Set `rect` of `dst` to `color` (`0xAARRGGBB`).
    Fill { dst: u32, rect: Rect, color: u32 },
    /// Copy the `rect.w` x `rect.h` pixels at (`sx`, `sy`) of `src` to `rect` of `dst`.
    Copy { dst: u32, src: u32, rect: Rect, sx: i32, sy: i32 },
    /// Stretch the pixels of `from` (inside `src`) over `rect` of `dst`, filtered. With `over`
    /// they are blended onto what is there (both premultiplied); otherwise they replace it.
    /// `dst` and `src` must differ.
    Blit { dst: u32, src: u32, rect: Rect, from: Rect, over: bool },
    /// Convert the part `from` of a video frame held in `src`'s bytes to RGB and stretch it
    /// over `rect` of `dst`. `dst` and `src` must differ.
    Video { dst: u32, src: u32, rect: Rect, from: Rect, frame: Frame },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Info,
    /// Take over the screen (one owner at a time); closing the handle gives it back.
    Acquire,
    Create { width: u32, height: u32 },
    Destroy { id: u32 },
    Draw(Vec<Draw>),
    /// Show the damaged parts of surface `id` (screen sized) on the screen.
    Present { id: u32, damage: Vec<Rect> },
    /// The cursor's picture: a [`CURSOR_SIZE`] square surface and the pixel that points.
    CursorImage { id: u32, hot_x: i32, hot_y: i32 },
    CursorMove { x: i32, y: i32, visible: bool },
    /// Copy what the screen shows (without the cursor) into the screen-sized surface `id`.
    Capture { id: u32 },
    /// Set the panel's backlight to `percent` (5 to 100), or with 0 only ask for it. The reply
    /// is the percentage as a word, 0 if the backlight cannot be controlled. Needs no
    /// ownership of the screen.
    Backlight { percent: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub caps: u32,
    /// NUL-padded name of the backend.
    pub name: [u8; 24],
}

impl Info {
    pub fn name(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Created {
    pub id: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
    /// What to write to `/dev/gpubuf` to map the surface.
    pub key: u64,
    /// Bytes to map.
    pub size: u64,
}

struct Words<'a>(&'a [u8]);

impl Words<'_> {
    fn u32(&mut self) -> Option<u32> {
        let (word, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*word))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    fn rect(&mut self) -> Option<Rect> {
        Some(Rect::new(self.i32()?, self.i32()?, self.i32()?, self.i32()?))
    }
    fn count(&mut self) -> Option<usize> {
        let n = self.u32()? as usize;
        (n <= MAX_OPS).then_some(n)
    }
}

fn put(out: &mut Vec<u8>, words: &[u32]) {
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

fn put_rect(out: &mut Vec<u8>, r: &Rect) {
    put(out, &[r.x as u32, r.y as u32, r.w as u32, r.h as u32]);
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        match self {
            Request::Info => put(&mut o, &[INFO]),
            Request::Acquire => put(&mut o, &[ACQUIRE]),
            Request::Create { width, height } => put(&mut o, &[CREATE, *width, *height]),
            Request::Destroy { id } => put(&mut o, &[DESTROY, *id]),
            Request::Draw(ops) => {
                put(&mut o, &[DRAW, ops.len() as u32]);
                for op in ops {
                    match op {
                        Draw::Fill { dst, rect, color } => {
                            put(&mut o, &[0, *dst, *color]);
                            put_rect(&mut o, rect);
                        }
                        Draw::Copy { dst, src, rect, sx, sy } => {
                            put(&mut o, &[1, *dst, *src]);
                            put_rect(&mut o, rect);
                            put(&mut o, &[*sx as u32, *sy as u32]);
                        }
                        Draw::Blit { dst, src, rect, from, over } => {
                            put(&mut o, &[2, *dst, *src, u32::from(*over)]);
                            put_rect(&mut o, rect);
                            put_rect(&mut o, from);
                        }
                        Draw::Video { dst, src, rect, from, frame: f } => {
                            put(&mut o, &[3, *dst, *src]);
                            put_rect(&mut o, rect);
                            put_rect(&mut o, from);
                            put(&mut o, &[f.width, f.height, f.layout, f.colors, f.y_offset, f.y_stride, f.u_offset, f.v_offset, f.uv_stride]);
                        }
                    }
                }
            }
            Request::Present { id, damage } => {
                put(&mut o, &[PRESENT, *id, damage.len() as u32]);
                damage.iter().for_each(|r| put_rect(&mut o, r));
            }
            Request::CursorImage { id, hot_x, hot_y } => put(&mut o, &[CURSOR_IMAGE, *id, *hot_x as u32, *hot_y as u32]),
            Request::CursorMove { x, y, visible } => put(&mut o, &[CURSOR_MOVE, *x as u32, *y as u32, u32::from(*visible)]),
            Request::Capture { id } => put(&mut o, &[CAPTURE, *id]),
            Request::Backlight { percent } => put(&mut o, &[BACKLIGHT, *percent]),
        }
        o
    }

    /// `None` for anything that is not exactly one well-formed request.
    pub fn decode(bytes: &[u8]) -> Option<Request> {
        if bytes.len() > MAX_REQUEST {
            return None;
        }
        let mut w = Words(bytes);
        let req = match w.u32()? {
            INFO => Request::Info,
            ACQUIRE => Request::Acquire,
            CREATE => Request::Create { width: w.u32()?, height: w.u32()? },
            DESTROY => Request::Destroy { id: w.u32()? },
            DRAW => {
                let n = w.count()?;
                let mut ops = Vec::with_capacity(n);
                for _ in 0..n {
                    ops.push(match w.u32()? {
                        0 => {
                            let (dst, color) = (w.u32()?, w.u32()?);
                            Draw::Fill { dst, color, rect: w.rect()? }
                        }
                        1 => {
                            let (dst, src) = (w.u32()?, w.u32()?);
                            Draw::Copy { dst, src, rect: w.rect()?, sx: w.i32()?, sy: w.i32()? }
                        }
                        2 => {
                            let (dst, src, over) = (w.u32()?, w.u32()?, w.u32()? != 0);
                            Draw::Blit { dst, src, over, rect: w.rect()?, from: w.rect()? }
                        }
                        3 => {
                            let (dst, src) = (w.u32()?, w.u32()?);
                            let (rect, from) = (w.rect()?, w.rect()?);
                            let frame = Frame {
                                width: w.u32()?,
                                height: w.u32()?,
                                layout: w.u32()?,
                                colors: w.u32()?,
                                y_offset: w.u32()?,
                                y_stride: w.u32()?,
                                u_offset: w.u32()?,
                                v_offset: w.u32()?,
                                uv_stride: w.u32()?,
                            };
                            Draw::Video { dst, src, rect, from, frame }
                        }
                        _ => return None,
                    });
                }
                Request::Draw(ops)
            }
            PRESENT => {
                let id = w.u32()?;
                let n = w.count()?;
                let mut damage = Vec::with_capacity(n);
                for _ in 0..n {
                    damage.push(w.rect()?);
                }
                Request::Present { id, damage }
            }
            CURSOR_IMAGE => Request::CursorImage { id: w.u32()?, hot_x: w.i32()?, hot_y: w.i32()? },
            CURSOR_MOVE => Request::CursorMove { x: w.i32()?, y: w.i32()?, visible: w.u32()? != 0 },
            CAPTURE => Request::Capture { id: w.u32()? },
            BACKLIGHT => Request::Backlight { percent: w.u32()? },
            _ => return None,
        };
        w.0.is_empty().then_some(req)
    }
}

impl Info {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        put(&mut o, &[self.width, self.height, self.caps]);
        o.extend_from_slice(&self.name);
        o
    }

    pub fn decode(bytes: &[u8]) -> Option<Info> {
        let mut w = Words(bytes);
        let (width, height, caps) = (w.u32()?, w.u32()?, w.u32()?);
        Some(Info { width, height, caps, name: w.0.try_into().ok()? })
    }
}

impl Created {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        put(&mut o, &[self.id, self.stride, self.key as u32, (self.key >> 32) as u32, self.size as u32, (self.size >> 32) as u32]);
        o
    }

    pub fn decode(bytes: &[u8]) -> Option<Created> {
        let mut w = Words(bytes);
        let (id, stride) = (w.u32()?, w.u32()?);
        let key = u64::from(w.u32()?) | u64::from(w.u32()?) << 32;
        let size = u64::from(w.u32()?) | u64::from(w.u32()?) << 32;
        Some(Created { id, stride, key, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;
    use alloc::vec;

    #[test]
    fn requests_round_trip() {
        let all = [
            Request::Info,
            Request::Acquire,
            Request::Create { width: 1920, height: 1080 },
            Request::Destroy { id: 7 },
            Request::Draw(vec![
                Draw::Fill { dst: 1, rect: Rect::new(-1, 2, 3, 4), color: 0xff00_1122 },
                Draw::Copy { dst: 1, src: 2, rect: Rect::new(5, 6, 7, 8), sx: -9, sy: 10 },
                Draw::Blit { dst: 1, src: 2, rect: Rect::new(-5, 6, 70, 80), from: Rect::new(1, 2, 3, 4), over: true },
                Draw::Video {
                    dst: 3,
                    src: 4,
                    rect: Rect::new(0, 0, 640, 360),
                    from: Rect::new(0, 0, 320, 180),
                    frame: Frame { width: 320, height: 180, layout: 1, colors: 3, y_offset: 0, y_stride: 320, u_offset: 57600, v_offset: 0, uv_stride: 320 },
                },
            ]),
            Request::Present { id: 1, damage: vec![Rect::new(0, 0, 10, 10)] },
            Request::CursorImage { id: 3, hot_x: 1, hot_y: 1 },
            Request::CursorMove { x: -5, y: 100, visible: true },
            Request::Capture { id: 4 },
            Request::Backlight { percent: 60 },
        ];
        for r in all {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
    }

    #[test]
    fn malformed_requests_are_refused() {
        assert_eq!(Request::decode(&[]), None);
        assert_eq!(Request::decode(&99u32.to_le_bytes()), None);
        let mut long = Request::Info.encode();
        long.push(0);
        assert_eq!(Request::decode(&long), None);
        // A count far beyond the data must not allocate for it.
        let mut bad = Vec::new();
        put(&mut bad, &[DRAW, u32::MAX]);
        assert_eq!(Request::decode(&bad), None);
    }

    #[test]
    fn replies_round_trip() {
        let mut name = [0; 24];
        name[..3].copy_from_slice(b"abc");
        let info = Info { width: 1, height: 2, caps: 3, name };
        assert_eq!(Info::decode(&info.encode()), Some(info));
        assert_eq!(info.name(), "abc");
        let c = Created { id: 1, stride: 7680, key: 0x1122_3344_5566_7788, size: 1 << 33 };
        assert_eq!(Created::decode(&c.encode()), Some(c));
    }
}
