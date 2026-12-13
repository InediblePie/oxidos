//! Intel Gen9 graphics (Skylake to Comet Lake; the Latitude 7490's UHD 620 is one): fills and
//! copies on the blitter engine, page flips at vertical blank and the hardware cursor. The
//! display mode is the one the firmware set.

pub mod regs;
mod display;
mod engine;
mod gtt;

pub use display::panic_restore;

use super::surface::Surface;
use super::{Backend, Error, Op, Screen};
use crate::dma::DmaBuf;
use crate::vfs::Inode;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use display::Display;
use engine::Blitter;
use gfxabi::Rect;
use gfxabi::proto::{CURSOR_SIZE, caps};
use gtt::{GlobalGtt, Ppgtt};
use igpu::{Cache, Target};
use regs::Regs;

/// Linear scanout surfaces start on a multiple of this.
const SCANOUT_ALIGN: u64 = 256 * 1024;
/// More damage rectangles than this are drawn as their bounding box.
const MAX_DAMAGE: usize = 32;

/// One of the two buffers the display shows in turn.
struct Scanout {
    global: u32,
    local: u64,
    /// What it lacks compared with the newest frame.
    missing: Vec<Rect>,
}

struct Cursor {
    image: DmaBuf,
    at: u32,
    hot: (i32, i32),
    position: (i32, i32),
    visible: bool,
}

pub struct Intel {
    screen: Screen,
    mmio: u64,
    display: Display,
    space: Ppgtt,
    blitter: Blitter,
    scanouts: [Scanout; 2],
    /// Which one is on screen; `None` while the firmware's surface still is.
    front: Option<usize>,
    cursor: Option<Cursor>,
    /// Why there is no hardware cursor.
    cursor_note: Option<&'static str>,
    /// Per-process address of each attached surface, by its inode.
    attached: BTreeMap<u64, u64>,
    presents: u64,
}

impl Intel {
    /// Set the driver up, and check that the blitter really works.
    pub fn new(dev: &crate::pci::Device, screen: Screen) -> Result<Intel, &'static str> {
        if dev.vendor != 0x8086 || !igpu::is_gen9(dev.device) {
            return Err("no driver for this display controller");
        }
        let (Some(bar0), Some(bar2)) = (dev.bar_mem(0), dev.bar_mem(2)) else {
            return Err("no memory BARs");
        };
        if screen.shifts != (16, 8, 0) || screen.pitch > igpu::MAX_PITCH {
            return Err("unsupported framebuffer format");
        }
        let offset = screen.phys.checked_sub(bar2).ok_or("the framebuffer is not in the graphics aperture")?;
        dev.enable_mem_and_dma();
        let regs = Regs::map(bar0);
        let display = Display::find(regs, &screen, offset)?;
        let mut global = GlobalGtt::new(regs, bar0, igpu::gtt_table_bytes(dev.addr.read16(0x50))).ok_or("the GTT is too small")?;
        let mut space = Ppgtt::new().ok_or("out of memory")?;
        let blitter = Blitter::new(regs, &mut global, &space)?;

        let mut scanout = || -> Option<Scanout> {
            let bytes = u64::from(screen.pitch) * u64::from(screen.height);
            let frames: Vec<u64> = (0..bytes.div_ceil(4096)).map(|_| crate::pmm::alloc_frame()).collect::<Option<_>>()?;
            // Written by the blitter and read by the display only: nothing of it stays in caches.
            let local = space.map(&frames, Cache::Uncached)?;
            let global = global.map(&frames, SCANOUT_ALIGN)?;
            Some(Scanout { global, local, missing: Vec::new() })
        };
        let scanouts = [scanout().ok_or("no memory for the screen")?, scanout().ok_or("no memory for the screen")?];

        let reserved = display.reserve_cursor_buffer();
        let cursor = if reserved.is_ok() {
            let image = DmaBuf::new((CURSOR_SIZE * CURSOR_SIZE * 4).div_ceil(4096) as usize).ok_or("out of memory")?;
            let at = global.map_buf(&image).ok_or("no room in the GTT")?;
            Some(Cursor { image, at, hot: (0, 0), position: (0, 0), visible: false })
        } else {
            None
        };
        let cursor_note = reserved.err();
        let mut intel = Intel { cursor_note, screen, mmio: bar0, display, space, blitter, scanouts, front: None, cursor, attached: BTreeMap::new(), presents: 0 };
        intel.self_test()?;
        Ok(intel)
    }

    /// Fill and copy on two small surfaces and look at the result: a wrong table or a blocked
    /// DMA shows here, before anything depends on it.
    fn self_test(&mut self) -> Result<(), &'static str> {
        let (a, b) = (Surface::new(64, 64).ok_or("out of memory")?, Surface::new(64, 64).ok_or("out of memory")?);
        self.attach(&a).map_err(|_| "cannot map a surface")?;
        self.attach(&b).map_err(|_| "cannot map a surface")?;
        let all = a.bounds();
        let inner = Rect::new(8, 8, 32, 32);
        let result = self.draw(&[
            Op::Fill { dst: &a, rect: all, color: 0xFF11_2233 },
            Op::Fill { dst: &a, rect: inner, color: 0xFF44_5566 },
            Op::Copy { dst: &b, src: &a, rect: Rect::new(1, 2, 40, 40), sx: 0, sy: 0 },
        ]);
        let mut row = [0u32; 64];
        b.read_row(0, 2 + 8, &mut row);
        self.detach(&a);
        self.detach(&b);
        match result {
            Err(Error::Failed(why)) => Err(why),
            Err(_) => Err("the self-test could not run"),
            Ok(()) if row[0] == 0 && row[1] == 0xFF11_2233 && row[9] == 0xFF44_5566 && row[41] == 0 => Ok(()),
            Ok(()) => Err("the blitter's output is wrong"),
        }
    }

    fn target(&self, s: &Surface) -> Result<Target, Error> {
        let address = *self.attached.get(&s.id()).ok_or(Error::Unsupported)?;
        Ok(Target { address, pitch: s.stride })
    }

    fn run(&mut self, commands: &[u32]) -> Result<(), Error> {
        if commands.is_empty() {
            return Ok(());
        }
        self.blitter.run(commands).map_err(Error::Failed)
    }

    fn scanout_target(&self, i: usize) -> Target {
        Target { address: self.scanouts[i].local, pitch: self.screen.pitch }
    }
}

impl Backend for Intel {
    fn name(&self) -> &'static str {
        "intel-gen9"
    }

    fn caps(&self) -> u32 {
        caps::FILL | caps::COPY | caps::FLIP | if self.cursor.is_some() { caps::CURSOR } else { 0 }
    }

    fn attach(&mut self, s: &Surface) -> Result<(), Error> {
        let address = self.space.map(s.frames(), Cache::Coherent).ok_or(Error::NoMemory)?;
        self.attached.insert(s.id(), address);
        Ok(())
    }

    fn detach(&mut self, s: &Surface) {
        if let Some(address) = self.attached.remove(&s.id()) {
            self.space.unmap(address, s.frames().len() as u64);
        }
    }

    fn acquire(&mut self) -> Result<(), Error> {
        // The screen keeps showing the console until the first frame is presented.
        let whole = Rect::new(0, 0, self.screen.width as i32, self.screen.height as i32);
        for s in &mut self.scanouts {
            s.missing = alloc::vec![whole];
        }
        self.display.arm_panic_restore(crate::mem::phys_to_virt(self.mmio));
        Ok(())
    }

    fn release(&mut self) {
        if let Some(c) = &mut self.cursor {
            c.visible = false;
            self.display.cursor_off();
        }
        if self.front.take().is_some() {
            self.display.restore();
        }
    }

    fn draw(&mut self, ops: &[Op<'_>]) -> Result<(), Error> {
        let mut commands: Vec<u32> = Vec::with_capacity(engine::MAX_BATCH);
        for op in ops {
            if commands.len() + 10 > engine::MAX_BATCH {
                self.run(&commands)?;
                commands.clear();
            }
            match *op {
                Op::Fill { dst, rect, color } => commands.extend_from_slice(&igpu::fill(self.target(dst)?, rect, color)),
                // The blitter does not copy between overlapping rectangles: the CPU does, after
                // everything before it.
                Op::Copy { dst, src, rect, sx, sy } if core::ptr::eq(dst, src) && rect.intersects(&Rect::new(sx, sy, rect.w, rect.h)) => {
                    self.run(&commands)?;
                    commands.clear();
                    dst.copy_from(rect, src, sx, sy);
                }
                Op::Copy { dst, src, rect, sx, sy } => {
                    commands.extend_from_slice(&igpu::copy(self.target(dst)?, rect, self.target(src)?, sx, sy));
                }
            }
        }
        self.run(&commands)
    }

    fn present(&mut self, src: &Surface, damage: &[Rect]) -> Result<(), Error> {
        if damage.is_empty() {
            return Ok(());
        }
        let back = self.front.map_or(0, |f| 1 - f);
        let mut rects = core::mem::take(&mut self.scanouts[back].missing);
        rects.extend_from_slice(damage);
        if rects.len() > MAX_DAMAGE {
            rects = alloc::vec![rects.iter().fold(Rect::default(), |a, r| a.union(r))];
        }
        let from = self.target(src)?;
        let to = self.scanout_target(back);
        let mut commands = Vec::with_capacity(rects.len() * 10);
        for r in &rects {
            commands.extend_from_slice(&igpu::copy(to, *r, from, r.x, r.y));
        }
        self.run(&commands)?;
        self.display.flip(self.scanouts[back].global).map_err(Error::Failed)?;
        self.front = Some(back);
        let other = &mut self.scanouts[1 - back].missing;
        other.extend_from_slice(damage);
        if other.len() > MAX_DAMAGE {
            *other = alloc::vec![other.iter().fold(Rect::default(), |a, r| a.union(r))];
        }
        self.presents += 1;
        Ok(())
    }

    fn cursor_image(&mut self, s: &Surface, hot_x: i32, hot_y: i32) -> Result<(), Error> {
        let c = self.cursor.as_mut().ok_or(Error::Unsupported)?;
        let mut row = [0u32; CURSOR_SIZE as usize];
        for y in 0..CURSOR_SIZE as usize {
            s.read_row(0, y as i32, &mut row);
            for (x, &p) in row.iter().enumerate() {
                c.image.write((y * CURSOR_SIZE as usize + x) * 4, p);
            }
        }
        // The display engine does not look in the CPU's caches.
        for line in (0..c.image.len()).step_by(64) {
            // SAFETY: an address inside the buffer.
            unsafe { core::arch::x86_64::_mm_clflush((c.image.virt() + line as u64) as *const u8) };
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        c.hot = (hot_x.clamp(0, 63), hot_y.clamp(0, 63));
        let (x, y, visible) = (c.position.0, c.position.1, c.visible);
        self.cursor_move(x, y, visible);
        Ok(())
    }

    fn cursor_move(&mut self, x: i32, y: i32, visible: bool) {
        let Some(c) = self.cursor.as_mut() else { return };
        // A cursor wholly off the screen must be off.
        let x = x.clamp(0, self.screen.width as i32 - 1);
        let y = y.clamp(0, self.screen.height as i32 - 1);
        c.position = (x, y);
        c.visible = visible;
        self.display.cursor(c.at, x - c.hot.0, y - c.hot.1, visible);
    }

    fn capture(&mut self, dst: &Surface) -> Result<(), Error> {
        match self.front {
            Some(front) => {
                let cmd = igpu::copy(self.target(dst)?, dst.bounds(), self.scanout_target(front), 0, 0);
                self.run(&cmd)
            }
            None => super::soft::Soft::new(self.screen).capture(dst),
        }
    }

    fn stats(&self, out: &mut String) {
        let _ = writeln!(out, "busy_ns {}\nbatches {}\npresents {}\nvblanks {}", self.blitter.busy_ns(), self.blitter.batches(), self.presents, self.display.frames());
        if let Some(_awake) = regs::Forcewake::get(Regs::map(self.mmio)) {
            let (now, asked, low, high) = self.blitter.clocks();
            let _ = writeln!(out, "freq_mhz {now}\nrequest_mhz {asked}\nmin_mhz {low}\nmax_mhz {high}");
        }
        let backlight = self.display.backlight();
        if backlight > 0 {
            let _ = writeln!(out, "backlight {backlight}");
        }
    }

    fn backlight(&mut self, percent: u32) -> u32 {
        if percent != 0 {
            self.display.set_backlight(percent);
        }
        self.display.backlight()
    }

    fn report(&self, out: &mut String) {
        let _ = writeln!(out, "intel-gen9: {} frames presented, {} batches, {} surfaces mapped", self.presents, self.blitter.batches(), self.attached.len());
        if !self.blitter.hang.is_empty() {
            out.push_str(&self.blitter.hang);
        }
        match regs::Forcewake::get(Regs::map(self.mmio)) {
            Some(_awake) => out.push_str(&self.blitter.registers()),
            None => out.push_str("blitter: the GPU does not wake up\n"),
        }
        self.display.report(out);
        if let Some(why) = self.cursor_note {
            let _ = writeln!(out, "  no hardware cursor: {why}");
        }
    }
}
