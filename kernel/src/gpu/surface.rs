//! A surface: a rectangle of `0xAARRGGBB` pixels in ordinary (cached) memory, made of page
//! frames that need not be contiguous. Programs map it through `/dev/gpubuf`; backends read and
//! write it by the frames' physical addresses. It is also the CPU implementation of drawing.

use crate::mem::phys_to_virt;
use crate::vfs::{Inode, Result, next_inode_id};
use abi::{Errno, FileKind};
use alloc::vec::Vec;
use gfxabi::pixels::{self, Axis, Matrix};
use gfxabi::{Frame, Rect};

pub struct Surface {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (a multiple of 64).
    pub stride: u32,
    frames: Vec<u64>,
    inode: u64,
}

impl Surface {
    pub fn bytes_for(width: u32, height: u32) -> u64 {
        (u64::from(stride_of(width)) * u64::from(height)).next_multiple_of(4096)
    }

    /// A zeroed (transparent black) surface; `None` when memory runs out.
    pub fn new(width: u32, height: u32) -> Option<Surface> {
        let pages = (Self::bytes_for(width, height) / 4096) as usize;
        let mut s = Surface { width, height, stride: stride_of(width), frames: Vec::new(), inode: next_inode_id() };
        s.frames.try_reserve_exact(pages).ok()?;
        for _ in 0..pages {
            s.frames.push(crate::pmm::alloc_frame_keeping(crate::pmm::USER_RESERVE)?);
        }
        Some(s)
    }

    pub fn size_bytes(&self) -> u64 {
        self.frames.len() as u64 * 4096
    }

    pub fn frames(&self) -> &[u64] {
        &self.frames
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// Kernel address of byte `off`, and how many bytes follow it within its page.
    fn at(&self, off: u64) -> (*mut u8, usize) {
        let in_page = (off % 4096) as usize;
        let frame = self.frames[(off / 4096) as usize];
        ((phys_to_virt(frame) as usize + in_page) as *mut u8, 4096 - in_page)
    }

    /// Call `f(pointer, pixels, pixel offset)` for the contiguous pieces of `w` pixels at
    /// (`x`, `y`). The range must lie inside the surface.
    fn spans(&self, x: i32, y: i32, w: i32, mut f: impl FnMut(*mut u32, usize, usize)) {
        debug_assert!(self.bounds().intersect(&Rect::new(x, y, w, 1)).w == w);
        let mut off = y as u64 * u64::from(self.stride) + x as u64 * 4;
        let mut done = 0;
        while done < w as usize {
            let (ptr, room) = self.at(off);
            let n = (room / 4).min(w as usize - done);
            f(ptr.cast(), n, done);
            done += n;
            off += n as u64 * 4;
        }
    }

    /// Copy row `y` from `x` into `out`.
    pub fn read_row(&self, x: i32, y: i32, out: &mut [u32]) {
        self.spans(x, y, out.len() as i32, |p, n, at| {
            // SAFETY: `n` pixels inside a frame of this surface; `out[at..at + n]` is in bounds.
            // Programs may be writing the surface: the pixels are plain data either way.
            unsafe { core::ptr::copy_nonoverlapping(p, out[at..at + n].as_mut_ptr(), n) };
        });
    }

    pub fn write_row(&self, x: i32, y: i32, row: &[u32]) {
        self.spans(x, y, row.len() as i32, |p, n, at| {
            // SAFETY: as in `read_row`, the other way round.
            unsafe { core::ptr::copy_nonoverlapping(row[at..at + n].as_ptr(), p, n) };
        });
    }

    /// Fill `rect` (already inside the surface) on the CPU.
    pub fn fill(&self, rect: Rect, color: u32) {
        for y in rect.y..rect.bottom() {
            self.spans(rect.x, y, rect.w, |p, n, _| {
                // SAFETY: `n` pixels inside a frame of this surface.
                unsafe { core::slice::from_raw_parts_mut(p, n).fill(color) };
            });
        }
    }

    /// Copy the pixels at (`sx`, `sy`) of `src` to `rect` of this surface on the CPU. Both
    /// rectangles are already inside their surfaces; they may overlap.
    pub fn copy_from(&self, rect: Rect, src: &Surface, sx: i32, sy: i32) {
        let mut row = alloc::vec![0u32; rect.w as usize];
        // Upwards when moving down within one surface, so rows are read before being overwritten.
        let backwards = core::ptr::eq(self, src) && rect.y > sy;
        for i in 0..rect.h {
            let i = if backwards { rect.h - 1 - i } else { i };
            src.read_row(sx, sy + i, &mut row);
            self.write_row(rect.x, rect.y + i, &row);
        }
    }
}

/// Scaled copies and video on the CPU (`gfxabi::pixels` has the arithmetic).
impl Surface {
    /// Copy bytes from `off` on. The range must lie inside the surface.
    fn read_bytes(&self, off: u64, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let (ptr, room) = self.at(off + done as u64);
            let n = room.min(out.len() - done);
            // SAFETY: `n` bytes inside a frame of this surface.
            unsafe { core::ptr::copy_nonoverlapping(ptr, out[done..].as_mut_ptr(), n) };
            done += n;
        }
    }

    /// Stretch `from` of `src` (inside it) over `rect` of this surface, which may reach outside.
    pub fn blit_from(&self, rect: Rect, src: &Surface, from: Rect, over: bool) {
        let (across, down) = pixels::visible(rect, self.width, self.height);
        if across.is_empty() {
            return;
        }
        let x_axis = Axis::new(from.x, from.w, rect.w, src.width);
        let y_axis = Axis::new(from.y, from.h, rect.h, src.height);
        let mut top = alloc::vec![0u32; src.width as usize];
        let mut bottom = alloc::vec![0u32; src.width as usize];
        let mut out = alloc::vec![0u32; across.len()];
        for dy in down {
            let (y0, y1, fy) = y_axis.at(dy);
            src.read_row(0, y0 as i32, &mut top);
            src.read_row(0, y1 as i32, &mut bottom);
            let (x, y) = (rect.x + across.start, rect.y + dy);
            if over {
                self.read_row(x, y, &mut out);
            }
            for (o, dx) in out.iter_mut().zip(across.clone()) {
                let (x0, x1, fx) = x_axis.at(dx);
                let p = pixels::blend4_argb((top[x0], top[x1]), (bottom[x0], bottom[x1]), fx, fy);
                *o = if over { pixels::over(p, *o) } else { p };
            }
            self.write_row(x, y, &out);
        }
    }

    /// Show the part `from` of the video frame in `src` as `rect` of this surface. The frame
    /// has been checked to lie inside `src` (`Frame::fits`).
    pub fn video_from(&self, rect: Rect, src: &Surface, from: Rect, frame: &Frame) {
        let (across, down) = pixels::visible(rect, self.width, self.height);
        if across.is_empty() {
            return;
        }
        let (cw, ch) = frame.chroma_size();
        let x_axis = Axis::new(from.x, from.w, rect.w, frame.width);
        let y_axis = Axis::new(from.y, from.h, rect.h, frame.height);
        let (cx_axis, cy_axis) = (x_axis.halved(cw), y_axis.halved(ch));
        let matrix = Matrix::new(frame.colors);
        let nv12 = frame.layout == pixels::NV12;
        let row = |offset: u32, stride: u32, y: usize, out: &mut [u8]| src.read_bytes(u64::from(offset) + u64::from(stride) * y as u64, out);
        // Two rows of each plane.
        let mut luma = [alloc::vec![0u8; frame.width as usize], alloc::vec![0u8; frame.width as usize]];
        let chroma_bytes = cw as usize * if nv12 { 2 } else { 1 };
        let mut u = [alloc::vec![0u8; chroma_bytes], alloc::vec![0u8; chroma_bytes]];
        let mut v = [alloc::vec![0u8; chroma_bytes], alloc::vec![0u8; chroma_bytes]];
        let mut out = alloc::vec![0u32; across.len()];
        for dy in down {
            let (y0, y1, fy) = y_axis.at(dy);
            let (c0, c1, cf) = cy_axis.at(dy);
            for (i, (l, c)) in [(y0, c0), (y1, c1)].into_iter().enumerate() {
                row(frame.y_offset, frame.y_stride, l, &mut luma[i]);
                row(frame.u_offset, frame.uv_stride, c, &mut u[i]);
                if !nv12 {
                    row(frame.v_offset, frame.uv_stride, c, &mut v[i]);
                }
            }
            for (o, dx) in out.iter_mut().zip(across.clone()) {
                let (x0, x1, fx) = x_axis.at(dx);
                let (a, b, f) = cx_axis.at(dx);
                let y = pixels::blend4((luma[0][x0], luma[0][x1]), (luma[1][x0], luma[1][x1]), fx, fy);
                let sample = |p: &[alloc::vec::Vec<u8>; 2], step: usize, at: usize| {
                    pixels::blend4((p[0][a * step + at], p[0][b * step + at]), (p[1][a * step + at], p[1][b * step + at]), f, cf)
                };
                let (cb, cr) = if nv12 { (sample(&u, 2, 0), sample(&u, 2, 1)) } else { (sample(&u, 1, 0), sample(&v, 1, 0)) };
                *o = matrix.argb(y, cb, cr);
            }
            self.write_row(rect.x + across.start, rect.y + dy, &out);
        }
    }
}

fn stride_of(width: u32) -> u32 {
    (width * 4).next_multiple_of(64)
}

impl Drop for Surface {
    fn drop(&mut self) {
        // Mappings hold their own references: the frames live until the last one goes.
        for &f in &self.frames {
            crate::pmm::frame_put(f);
        }
    }
}

/// What `mmap` on `/dev/gpubuf` sees.
impl Inode for Surface {
    fn id(&self) -> u64 {
        self.inode
    }
    fn kind(&self) -> FileKind {
        FileKind::File
    }
    fn size(&self) -> u64 {
        self.frames.len() as u64 * 4096
    }
    fn mode(&self) -> u32 {
        0o600
    }
    fn cache_page(&self, idx: u64) -> Result<Option<u64>> {
        let frame = *self.frames.get(idx as usize).ok_or(Errno::Inval)?;
        crate::pmm::frame_get(frame);
        Ok(Some(frame))
    }
}
