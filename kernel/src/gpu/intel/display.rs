//! The display engine, changed as little as possible: the firmware's mode stays; only the
//! address the primary plane reads from moves between two buffers of ours (at vertical blank),
//! and the pointer gets the cursor plane.

use super::regs::Regs;
use crate::gpu::Screen;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// Registers of pipe A; pipe B and C follow at 0x1000 steps.
const PLANE_CTL: u32 = 0x70180;
const PLANE_STRIDE: u32 = 0x70188;
const PLANE_SIZE: u32 = 0x70190;
const PLANE_SURF: u32 = 0x7019C;
const PLANE_SURFLIVE: u32 = 0x701AC;
const PLANE_BUF_CFG: u32 = 0x7027C;
const PLANE2_CTL: u32 = 0x70280;
const CUR_CTL: u32 = 0x70080;
const CUR_BASE: u32 = 0x70084;
const CUR_POS: u32 = 0x70088;
const CUR_WM: u32 = 0x70140;
const CUR_WM_TRANS: u32 = 0x70168;
const CUR_BUF_CFG: u32 = 0x7017C;
const FRAME_COUNT: u32 = 0x70040;
/// The panel's backlight PWM in the chipset (not per pipe): enable, then period in the high half
/// and duty cycle in the low half.
const BACKLIGHT_CTL: u32 = 0xC8250;
const BACKLIGHT_PWM: u32 = 0xC8254;
/// The dimmest a program may set, so the screen cannot be turned black.
const BACKLIGHT_FLOOR: u32 = 5;

/// 64x64 cursor, premultiplied ARGB.
const CURSOR_ARGB_64: u32 = 0x27;
/// Display buffer blocks of this generation that planes may use.
const BUFFER_BLOCKS: u32 = 892;
const CURSOR_BLOCKS: u32 = 32;
/// Level 0 watermark of the cursor: enabled, one line, eight blocks.
const CURSOR_WATERMARK: u32 = 1 << 31 | 1 << 14 | 8;

/// For the panic path: the plane's register, what to put there, and the cursor's registers.
static PANIC_REG: AtomicU64 = AtomicU64::new(0);
static PANIC_PIPE: AtomicU32 = AtomicU32::new(0);
static PANIC_SURF: AtomicU32 = AtomicU32::new(0);

pub fn panic_restore() {
    let base = PANIC_REG.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let pipe = PANIC_PIPE.load(Ordering::Acquire);
    // SAFETY: the registers were mapped before `PANIC_REG` was set.
    unsafe {
        ((base + u64::from(pipe + CUR_CTL)) as *mut u32).write_volatile(0);
        ((base + u64::from(pipe + CUR_BASE)) as *mut u32).write_volatile(0);
        ((base + u64::from(pipe + PLANE_SURF)) as *mut u32).write_volatile(PANIC_SURF.load(Ordering::Acquire));
    }
}

#[derive(Clone, Copy)]
pub struct Display {
    regs: Regs,
    /// 0, 0x1000 or 0x2000: the register block of the pipe in use.
    pipe: u32,
    /// The surface the firmware was scanning out.
    firmware: u32,
}

/// A page flip that was asked for.
#[derive(Clone, Copy)]
pub struct Flip {
    regs: Regs,
    /// The register that says what the plane shows now.
    live: u32,
    surface: u32,
}

impl Flip {
    /// Wait until the display shows the surface.
    pub fn wait(&self) -> Result<(), &'static str> {
        let start = crate::time::monotonic_ns();
        while self.regs.read(self.live) & 0xFFFF_F000 != self.surface {
            if crate::time::monotonic_ns() - start > 200_000_000 {
                return Err("a page flip did not happen");
            }
            crate::sched::yield_now();
        }
        Ok(())
    }
}

impl Display {
    /// Find the one plane that shows the boot framebuffer, in a form this driver can take over.
    pub fn find(regs: Regs, screen: &Screen, framebuffer_offset: u64) -> Result<Display, &'static str> {
        for pipe in [0u32, 0x1000, 0x2000] {
            let ctl = regs.read(PLANE_CTL + pipe);
            if ctl & (1 << 31) == 0 {
                continue;
            }
            let surface = regs.read(PLANE_SURF + pipe) & 0xFFFF_F000;
            if u64::from(surface) != framebuffer_offset {
                continue;
            }
            let size = regs.read(PLANE_SIZE + pipe);
            if (size & 0x1FFF) + 1 != screen.width || (size >> 16 & 0xFFF) + 1 != screen.height {
                return Err("the plane is scaled or smaller than the framebuffer");
            }
            // XRGB8888, linear, not rotated, in BGRX byte order.
            if ctl >> 24 & 0xF != 4 || ctl >> 10 & 7 != 0 || ctl & 3 != 0 || ctl & (1 << 20) != 0 {
                return Err("the plane's format is not linear XRGB");
            }
            if (regs.read(PLANE_STRIDE + pipe) & 0x3FF) * 64 != screen.pitch {
                return Err("the plane's stride is not the framebuffer's");
            }
            if regs.read(PLANE2_CTL + pipe) & (1 << 31) != 0 {
                return Err("the firmware uses a second plane");
            }
            let display = Display { regs, pipe, firmware: surface };
            PANIC_PIPE.store(pipe, Ordering::Release);
            PANIC_SURF.store(surface, Ordering::Release);
            return Ok(display);
        }
        Err("no display plane shows the boot framebuffer")
    }

    fn read(&self, reg: u32) -> u32 {
        self.regs.read(reg + self.pipe)
    }

    fn write(&self, reg: u32, v: u32) {
        self.regs.write(reg + self.pipe, v);
    }

    /// Make the panic handler able to bring the firmware's picture back.
    pub fn arm_panic_restore(&self, mmio: u64) {
        PANIC_REG.store(mmio, Ordering::Release);
    }

    /// Wait until the picture being scanned out has changed `frames` times.
    pub fn wait_frames(&self, frames: u32) {
        let from = self.read(FRAME_COUNT);
        let start = crate::time::monotonic_ns();
        while self.read(FRAME_COUNT).wrapping_sub(from) < frames && crate::time::monotonic_ns() - start < 100_000_000 {
            crate::sched::yield_now();
        }
    }

    /// Scan out from global GTT address `surface` from the next vertical blank on, and wait for
    /// that moment.
    pub fn flip(&self, surface: u32) -> Result<(), &'static str> {
        self.start_flip(surface).wait()
    }

    /// Ask for `surface` at the next vertical blank, without waiting for it.
    pub fn start_flip(&self, surface: u32) -> Flip {
        self.write(PLANE_SURF, surface);
        Flip { regs: self.regs, live: PLANE_SURFLIVE + self.pipe, surface }
    }

    pub fn restore(&self) {
        let _ = self.flip(self.firmware);
    }

    /// Give the cursor plane its own part of the display buffer, if the primary plane leaves
    /// room (the running plane's share is not touched). An error: there is no hardware cursor.
    pub fn reserve_cursor_buffer(&self) -> Result<(), &'static str> {
        let start = BUFFER_BLOCKS - CURSOR_BLOCKS;
        for pipe in [0u32, 0x1000, 0x2000] {
            // The registers of a pipe that shows nothing may be powered down and read as junk.
            if pipe != self.pipe && self.regs.read(PLANE_CTL + pipe) & (1 << 31) == 0 {
                continue;
            }
            for reg in [PLANE_BUF_CFG, PLANE_BUF_CFG + 0x100, PLANE_BUF_CFG + 0x200] {
                if igpu::buffer_blocks(self.regs.read(reg + pipe)).is_some_and(|(_, end)| end > start) {
                    return Err("the firmware's planes fill the display buffer");
                }
            }
        }
        // Firmware that does not use the buffer registers at all leaves nothing to go by.
        igpu::buffer_blocks(self.read(PLANE_BUF_CFG)).map(|_| ()).ok_or("the display buffer is not divided up")
    }

    /// Show the cursor picture at global GTT address `image` with its top left corner at
    /// (`x`, `y`), or nothing. All of it takes effect together at the next vertical blank.
    pub fn cursor(&self, image: u32, x: i32, y: i32, visible: bool) {
        if visible {
            self.write(CUR_BUF_CFG, igpu::buffer_config(BUFFER_BLOCKS - CURSOR_BLOCKS, BUFFER_BLOCKS));
            self.write(CUR_WM, CURSOR_WATERMARK);
            for level in 1..8 {
                self.write(CUR_WM + level * 4, 0);
            }
            self.write(CUR_WM_TRANS, 0);
            self.write(CUR_CTL, CURSOR_ARGB_64);
            self.write(CUR_POS, igpu::cursor_position(x, y));
            self.write(CUR_BASE, image);
        } else {
            self.write(CUR_CTL, 0);
            self.write(CUR_BASE, 0);
        }
    }

    /// Turn the cursor off and give its buffer space back.
    pub fn cursor_off(&self) {
        self.cursor(0, 0, 0, false);
        self.wait_frames(2);
        self.write(CUR_BUF_CFG, 0);
        self.write(CUR_BASE, 0);
    }

    /// Frames scanned out so far.
    pub fn frames(&self) -> u32 {
        self.read(FRAME_COUNT)
    }

    /// (period, duty) of the backlight, if the firmware drives it by this PWM.
    fn pwm(&self) -> Option<(u32, u32)> {
        let value = self.regs.read(BACKLIGHT_PWM);
        let (period, duty) = (value >> 16, value & 0xFFFF);
        (self.regs.read(BACKLIGHT_CTL) >> 31 == 1 && period != 0 && duty <= period).then_some((period, duty))
    }

    /// The backlight in percent; 0 if it cannot be controlled.
    pub fn backlight(&self) -> u32 {
        self.pwm().map_or(0, |(period, duty)| ((duty * 100 + period / 2) / period).max(1))
    }

    pub fn set_backlight(&self, percent: u32) {
        if let Some((period, _)) = self.pwm() {
            let duty = period * percent.clamp(BACKLIGHT_FLOOR, 100) / 100;
            self.regs.write(BACKLIGHT_PWM, period << 16 | duty);
        }
    }

    pub fn report(&self, out: &mut alloc::string::String) {
        let _ = core::fmt::Write::write_fmt(out, format_args!("backlight ctl {:#x} pwm {:#x}\n", self.regs.read(BACKLIGHT_CTL), self.regs.read(BACKLIGHT_PWM)));
        use core::fmt::Write;
        let underrun = self.regs.read(0x44408 + self.pipe / 0x100) >> 31;
        let _ = writeln!(
            out,
            "display: pipe {} frame {} surface {:#x} (firmware {:#x}) underrun {}",
            self.pipe / 0x1000,
            self.read(FRAME_COUNT),
            self.read(PLANE_SURFLIVE),
            self.firmware,
            underrun
        );
        let _ = writeln!(out, "  cursor ctl {:#x} base {:#x} buf_cfg {:#x} wm {:#x}", self.read(CUR_CTL), self.read(CUR_BASE), self.read(CUR_BUF_CFG), self.read(CUR_WM));
    }
}
