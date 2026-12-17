//! The software backend: the CPU draws, and `present` copies to the framebuffer the boot loader
//! set up. It works on any machine with a framebuffer, and is where the system goes when a
//! hardware backend fails.

use super::{Backend, Error, Op, Screen, surface::Surface};
use alloc::string::String;
use core::fmt::Write;
use gfxabi::Rect;

pub struct Soft {
    screen: Screen,
    presents: u64,
}

impl Soft {
    pub fn new(screen: Screen) -> Soft {
        Soft { screen, presents: 0 }
    }
}

impl Screen {
    /// The framebuffer word for an `0x00RRGGBB` pixel.
    fn pack(&self, c: u32) -> u32 {
        ((c >> 16) & 0xFF) << self.shifts.0 | ((c >> 8) & 0xFF) << self.shifts.1 | (c & 0xFF) << self.shifts.2
    }

    fn unpack(&self, c: u32) -> u32 {
        ((c >> self.shifts.0) & 0xFF) << 16 | ((c >> self.shifts.1) & 0xFF) << 8 | ((c >> self.shifts.2) & 0xFF)
    }

    fn row(&self, x: i32, y: i32) -> *mut u32 {
        // Callers keep (x, y) on the screen.
        (self.fb as usize + y as usize * self.pitch as usize + x as usize * 4) as *mut u32
    }
}

impl Backend for Soft {
    fn name(&self) -> &'static str {
        "software"
    }

    fn caps(&self) -> u32 {
        0
    }

    fn acquire(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn release(&mut self) {}

    fn draw(&mut self, ops: &[Op<'_>]) -> Result<(), Error> {
        for op in ops {
            match *op {
                Op::Fill { dst, rect, color } => dst.fill(rect, color),
                Op::Copy { dst, src, rect, sx, sy } => dst.copy_from(rect, src, sx, sy),
                Op::Blit { dst, src, rect, from, over } => dst.blit_from(rect, src, from, over),
                Op::Video { dst, src, rect, from, frame } => dst.video_from(rect, src, from, &frame),
            }
        }
        Ok(())
    }

    fn present(&mut self, src: &Surface, damage: &[Rect]) -> Result<(), Error> {
        let native = self.screen.shifts == (16, 8, 0);
        let mut row = alloc::vec![0u32; self.screen.width as usize];
        for r in damage {
            let row = &mut row[..r.w as usize];
            for y in r.y..r.bottom() {
                src.read_row(r.x, y, row);
                if !native {
                    row.iter_mut().for_each(|p| *p = self.screen.pack(*p));
                }
                // SAFETY: the rectangle is inside the screen (the caller clipped it), so
                // `row.len()` pixels from here are framebuffer memory.
                unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), self.screen.row(r.x, y), row.len()) };
            }
        }
        self.presents += 1;
        Ok(())
    }

    fn capture(&mut self, dst: &Surface) -> Result<(), Error> {
        let native = self.screen.shifts == (16, 8, 0);
        let mut row = alloc::vec![0u32; self.screen.width as usize];
        for y in 0..self.screen.height as i32 {
            for (x, p) in row.iter_mut().enumerate() {
                // SAFETY: inside the framebuffer.
                *p = unsafe { self.screen.row(x as i32, y).read_volatile() };
                if !native {
                    *p = self.screen.unpack(*p);
                }
                *p |= 0xFF00_0000;
            }
            dst.write_row(0, y, &row);
        }
        Ok(())
    }

    fn report(&self, out: &mut String) {
        let _ = writeln!(out, "software: {} frames presented", self.presents);
    }
}
