//! The blitter and render engines, driven through execlists: each has one context with a ring
//! of commands. Work is submitted and then waited for, so an engine only ever has one batch in
//! flight.

use super::gtt::{GlobalGtt, Ppgtt};
use super::regs::{Forcewake, Regs};
use crate::dma::DmaBuf;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use igpu::render::{self, pipe};

const RING_BYTES: usize = 16 * 1024;
/// Most command dwords in one submission.
pub const MAX_BATCH: usize = 2048;

/// What tells one engine from another.
pub struct Kind {
    name: &'static str,
    base: u32,
    /// Its bit in the reset register.
    reset: u32,
    context_pages: usize,
    context_id: u32,
    context_state: fn(&mut [u32], u32, u32, [u64; 4]),
    render: bool,
}

pub const BLITTER: Kind = Kind { name: "blitter", base: igpu::BCS_BASE, reset: 1 << 3, context_pages: igpu::CONTEXT_PAGES, context_id: 1, context_state: igpu::context_state, render: false };
pub const RENDER: Kind = Kind { name: "render", base: render::RCS_BASE, reset: 1 << 1, context_pages: render::CONTEXT_PAGES, context_id: 2, context_state: igpu::render_context_state, render: true };

// Registers, from the engine's base.
const HWS_PGA: u32 = 0x80;
const HWSTAM: u32 = 0x98;
const MI_MODE: u32 = 0x9C;
const RESET_CTL: u32 = 0xD0;
const ELSP: u32 = 0x230;
const EXECLIST_STATUS: u32 = 0x234;
const GFX_MODE: u32 = 0x29C;
const GDRST: u32 = 0x941C;
/// Where in the status page the engine reports the number of the batch it finished.
const DONE: usize = 0x800;
/// Frequency request (units of 50/3 MHz, from bit 23), what it is now, and the part's limits
/// (units of 50 MHz: the highest in the low byte, the lowest in the third).
const FREQUENCY_REQUEST: u32 = 0xA008;
const FREQUENCY_NOW: u32 = 0xA01C;
const FREQUENCY_LIMITS: u32 = 0x14_5998;
const SCRATCH: usize = 0x808;

pub struct Engine {
    kind: &'static Kind,
    regs: Regs,
    status: DmaBuf,
    context: DmaBuf,
    ring: DmaBuf,
    status_at: u32,
    context_at: u32,
    tail: usize,
    seq: u32,
    busy_ns: u64,
    /// The hardware has not loaded the context yet.
    fresh: bool,
    /// The registers as they were when a batch did not finish.
    pub hang: String,
}

impl Engine {
    pub fn new(kind: &'static Kind, regs: Regs, global: &mut GlobalGtt, space: &Ppgtt) -> Result<Engine, &'static str> {
        let no_memory = "out of memory";
        let status = DmaBuf::new(1).ok_or(no_memory)?;
        let context = DmaBuf::new(kind.context_pages).ok_or(no_memory)?;
        let ring = DmaBuf::new(RING_BYTES / 4096).ok_or(no_memory)?;
        let status_at = global.map_buf(&status).ok_or("no room in the GTT")?;
        let context_at = global.map_buf(&context).ok_or("no room in the GTT")?;
        let ring_at = global.map_buf(&ring).ok_or("no room in the GTT")?;

        let mut state = [0u32; 1024];
        (kind.context_state)(&mut state, ring_at, RING_BYTES as u32, space.directories());
        for (i, &v) in state.iter().enumerate() {
            context.write(igpu::CONTEXT_STATE_OFFSET + i * 4, v);
        }

        let _awake = Forcewake::get(regs).ok_or("the GPU does not wake up")?;
        // Private page attributes: how `igpu::Cache` is to be understood.
        regs.write(0x40E0, igpu::PAT_LOW);
        regs.write(0x40E4, igpu::PAT_HIGH);
        let engine = Engine { kind, regs, status, context, ring, status_at, context_at, tail: 0, seq: 0, busy_ns: 0, fresh: true, hang: String::new() };
        engine.reset()?;
        // Ask for the highest clock: without a request the GPU stays at its lowest. It still
        // powers down when idle.
        let highest = regs.read(FREQUENCY_LIMITS) & 0xFF;
        regs.write(FREQUENCY_REQUEST, (highest * 3) << 23);
        engine.write(HWSTAM, 0xFFFF_FFFF);
        engine.write(GFX_MODE, 0x8000_8000); // execlists
        engine.write(MI_MODE, 0x0100_0000); // let the ring run
        engine.write(HWS_PGA, status_at);
        engine.read(HWS_PGA);
        Ok(engine)
    }

    fn read(&self, offset: u32) -> u32 {
        self.regs.read(self.kind.base + offset)
    }

    fn write(&self, offset: u32, value: u32) {
        self.regs.write(self.kind.base + offset, value);
    }

    /// Stop the engine and reset it. Call with the GT awake.
    pub fn reset(&self) -> Result<(), &'static str> {
        self.write(MI_MODE, 0x0100_0100); // stop the ring
        self.regs.wait(self.kind.base + MI_MODE, 1 << 9, 1 << 9, 1000);
        self.write(RESET_CTL, 0x0001_0001);
        self.regs.wait(self.kind.base + RESET_CTL, 2, 2, 1000);
        self.regs.write(GDRST, self.kind.reset);
        let done = self.regs.wait(GDRST, self.kind.reset, 0, 5000);
        self.write(RESET_CTL, 0x0001_0000);
        if done { Ok(()) } else { Err("the engine does not reset") }
    }

    /// A global address the engine may write to and nobody reads.
    pub fn scratch(&self) -> u64 {
        u64::from(self.status_at) + SCRATCH as u64
    }

    pub fn batches(&self) -> u32 {
        self.seq
    }

    /// How long batches have taken, all of them together.
    pub fn busy_ns(&self) -> u64 {
        self.busy_ns
    }

    /// (now, asked for, lowest, highest) clock in MHz. Call with the GT awake.
    pub fn clocks(&self) -> (u32, u32, u32, u32) {
        let limits = self.regs.read(FREQUENCY_LIMITS);
        let now = (self.regs.read(FREQUENCY_NOW) >> 23) * 50 / 3;
        let asked = (self.regs.read(FREQUENCY_REQUEST) >> 23) * 50 / 3;
        (now, asked, (limits >> 16 & 0xFF) * 50, (limits & 0xFF) * 50)
    }

    /// Run `commands` (at most `MAX_BATCH` dwords) and wait until they have finished.
    pub fn run(&mut self, commands: &[u32]) -> Result<(), &'static str> {
        assert!(commands.len() <= MAX_BATCH);
        let _awake = Forcewake::get(self.regs).ok_or("the GPU does not wake up")?;
        self.seq = self.seq.wrapping_add(1);
        let mut words = Vec::with_capacity(commands.len() + 16);
        let done = self.status_at + DONE as u32;
        if self.kind.render {
            // The commands drop stale caches themselves (`igpu::render`).
            words.extend_from_slice(commands);
            let flags = pipe::CS_STALL | pipe::TARGET_FLUSH | pipe::DC_FLUSH | pipe::STORE_IMMEDIATE | pipe::GLOBAL_ADDRESS;
            words.extend_from_slice(&render::pipe_control(flags, done.into(), self.seq));
        } else {
            // First drop cached translations: mappings may have changed since the last batch.
            words.extend_from_slice(&igpu::flush_and_store(self.status_at + SCRATCH as u32, self.seq, true));
            words.extend_from_slice(commands);
            words.extend_from_slice(&igpu::flush_and_store(done, self.seq, false));
        }
        if words.len() % 2 != 0 {
            words.push(igpu::MI_NOOP);
        }
        // A batch is not split across the end of the ring: fill the rest with no-ops.
        if self.tail + words.len() * 4 > RING_BYTES {
            for at in (self.tail..RING_BYTES).step_by(4) {
                self.ring.write(at, igpu::MI_NOOP);
            }
            self.tail = 0;
        }
        for &w in &words {
            self.ring.write(self.tail, w);
            self.tail += 4;
        }
        self.tail %= RING_BYTES;
        self.context.write(igpu::CONTEXT_STATE_OFFSET + igpu::CONTEXT_TAIL * 4, self.tail as u32);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        let descriptor = igpu::context_descriptor(self.context_at, self.kind.context_id, self.fresh);
        self.fresh = false;
        // The port takes the second element first; it is empty.
        self.write(ELSP, 0);
        self.write(ELSP, 0);
        self.write(ELSP, (descriptor >> 32) as u32);
        self.write(ELSP, descriptor as u32);

        let start = crate::time::monotonic_ns();
        loop {
            if self.status.read::<u32>(DONE) == self.seq {
                self.busy_ns += crate::time::monotonic_ns() - start;
                return Ok(());
            }
            let waited = crate::time::monotonic_ns() - start;
            if waited > 500_000_000 {
                self.hang = self.registers();
                return Err("the GPU did not finish a batch");
            }
            // Most batches take well under a millisecond, and a sleep lasts a whole timer tick:
            // let others run, and sleep only for something that is clearly stuck.
            if waited > 50_000_000 {
                crate::sched::sleep_ms(1);
            } else if waited > 20_000 {
                crate::sched::yield_now();
            } else {
                core::hint::spin_loop();
            }
        }
    }

    /// The engine's registers, for diagnosis. Call with the GT awake.
    pub fn registers(&self) -> String {
        let r = |o: u32| self.regs.read(o);
        let e = |o: u32| self.read(o);
        let mut out = String::new();
        let _ = writeln!(out, "{}: batch {} done {} tail {:#x}", self.kind.name, self.seq, self.status.read::<u32>(DONE), self.tail);
        let limits = r(FREQUENCY_LIMITS);
        let _ = writeln!(
            out,
            "  clock {} MHz (asked {}, range {}-{}), pat {:#010x} {:#010x}, mocs0 {:#x}",
            (r(FREQUENCY_NOW) >> 23) * 50 / 3,
            (r(FREQUENCY_REQUEST) >> 23) * 50 / 3,
            (limits >> 16 & 0xFF) * 50,
            (limits & 0xFF) * 50,
            r(0x40E0),
            r(0x40E4),
            r(if self.kind.render { 0xC800 } else { 0xCC00 })
        );
        let _ = writeln!(out, "  head {:#x} rtail {:#x} start {:#x} ctl {:#x} acthd {:#x} mi_mode {:#x} gfx_mode {:#x}", e(0x34), e(0x30), e(0x38), e(0x3C), e(0x74), e(MI_MODE), e(GFX_MODE));
        let _ = writeln!(out, "  ipeir {:#x} ipehr {:#x} eir {:#x} execlist {:#x} {:#x} fault {:#x}", e(0x64), e(0x68), e(0xB0), e(EXECLIST_STATUS), e(EXECLIST_STATUS + 4), r(0x4094));
        if self.kind.render {
            // Which units still have work, and the address of a translation fault.
            let _ = writeln!(out, "  instdone {:#x} {:#x} {:#x} {:#x} faultaddr {:#x} {:#x}", e(0x6C), r(0x7100), r(0xE160), r(0xE164), r(0x4B10), r(0x4B14));
        }
        out
    }
}
