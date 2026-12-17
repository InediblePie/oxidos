//! Scaled copies and video on the render engine (ADR 0029). `igpu::render` has the commands;
//! here are the pages they refer to and the engine they run on, one rectangle at a time.

use super::Intel;
use super::engine::{self, Engine};
use super::gtt::{GlobalGtt, Ppgtt};
use super::regs::{Forcewake, Regs};
use crate::dma::DmaBuf;
use crate::gpu::surface::Surface;
use crate::gpu::{Backend, Op};
use gfxabi::{Frame, Rect, pixels};
use igpu::render::{self, Image, Places, Source};
use igpu::Cache;

/// What to draw from the source.
#[derive(Clone, Copy)]
pub enum What<'a> {
    Blit { rect: Rect, from: Rect, over: bool },
    Video { rect: Rect, from: Rect, frame: &'a Frame },
}

pub struct Renderer {
    pub engine: Engine,
    /// Surface states, vertices and the rest; rewritten for each draw.
    state: DmaBuf,
    /// The pixel programs; kept alive for the engine.
    _kernels: DmaBuf,
    places: Places,
}

/// Memory object control state 0, what surface states name: cache as the page tables say, in
/// the last-level cache and in the GPU's own L3.
const MOCS: u32 = 0xC800;
const MOCS_AS_PAGES: u32 = 0x38;
const L3_MOCS: u32 = 0xB020;
const L3_WRITE_BACK: u32 = 0x30;

impl Renderer {
    pub fn new(regs: Regs, device: u16, global: &mut GlobalGtt, space: &mut Ppgtt) -> Result<Renderer, &'static str> {
        let engine = Engine::new(&engine::RENDER, regs, global, space)?;
        let state = DmaBuf::new(1).ok_or("out of memory")?;
        let kernels = DmaBuf::new(1).ok_or("out of memory")?;
        for (i, v) in render::kernels().iter().enumerate() {
            kernels.write(i * 4, *v);
        }
        let mut map = |b: &DmaBuf| space.map(&[b.phys()], Cache::Coherent).ok_or("out of memory");
        let places = Places { state: map(&state)?, kernels: map(&kernels)?, scratch: engine.scratch() };
        let _awake = Forcewake::get(regs).ok_or("the GPU does not wake up")?;
        regs.write(MOCS, MOCS_AS_PAGES);
        regs.write(L3_MOCS, regs.read(L3_MOCS) & 0xFFFF_0000 | L3_WRITE_BACK);
        workarounds(regs, device);
        Ok(Renderer { engine, state, _kernels: kernels, places })
    }

    /// Draw onto the surface at `to.1` from the surface at `from.1` (per-process addresses).
    pub fn draw(&mut self, to: (&Surface, u64), from: (&Surface, u64), what: What<'_>) -> Result<(), &'static str> {
        let image = |(s, address): (&Surface, u64)| Image { address, width: s.width, height: s.height, pitch: s.stride };
        let draw = match what {
            What::Blit { rect, from: part, over } => render::Draw { target: image(to), source: Source::Argb(image(from)), rect, from: part, over },
            What::Video { rect, from: part, frame } => render::Draw { target: image(to), source: Source::Video { address: from.1, frame }, rect, from: part, over: false },
        };
        let mut page = [0u32; 1024];
        let surfaces = render::state(&mut page, &draw);
        for (i, &v) in page[..render::STATE_BYTES / 4].iter().enumerate() {
            self.state.write(i * 4, v);
        }
        self.engine.run(&render::commands(self.places, &draw, surfaces))
    }
}

/// The fixes for hardware faults that are set once, outside the context (`i915`'s
/// `gen9_gt_workarounds_init`, `kbl_gt_workarounds_init` and `rcs_engine_wa_init`). Call with
/// the GT awake.
fn workarounds(regs: Regs, device: u16) {
    let or = |register: u32, bits: u32| regs.write(register, regs.read(register) | bits);
    // Skylake and Kaby Lake: the "kill logic".
    if matches!(device & 0xFF00, 0x1900 | 0x5900) {
        or(0x4090, 1 << 8);
    }
    or(0x4090, 1 << 25); // no HDC invalidation
    or(0x4DDC, 1 << 31 | 1 << 27); // compressed memory
    or(0x940C, 1 << 14); // no clock gating of a unit of the EUs
    or(0x4AB0, 1 << 18); // in-place decompression hangs without
    or(0xB004, 1 << 7); // memory arbitration ("gaps TSV credit")
    regs.write(0x20E0, (1 << 14) << 16 | 1 << 14); // preemption set per context
}

/// Whether two pixels look the same: the engine's arithmetic rounds differently.
fn near(a: u32, b: u32) -> bool {
    (0..4).all(|c| (a >> (c * 8) & 0xFF).abs_diff(b >> (c * 8) & 0xFF) <= 3)
}

/// Stretch a colour over part of `target`, blend another over it, and convert a gray frame.
pub fn self_test(gpu: &mut Intel, target: &Surface, source: &Surface) -> Result<(), &'static str> {
    let wrong = "the render engine's output is wrong";
    let ran = |gpu: &mut Intel, ops: &[Op<'_>]| {
        let before = gpu.renderer.as_ref().map(|r| r.engine.batches()).unwrap_or(0);
        gpu.draw(ops).map_err(|_| "the self-test could not run")?;
        // A failure moved the work to the CPU and dropped the engine.
        match &gpu.renderer {
            Ok(r) if r.engine.batches() != before => Ok(()),
            _ => Err("the render engine did not finish"),
        }
    };
    let pixel = |x: i32, y: i32| {
        let mut p = [0];
        target.read_row(x, y, &mut p);
        p[0]
    };
    let all = target.bounds();
    let rect = Rect::new(8, 8, 40, 24);
    source.fill(all, 0xFF20_6080);
    target.fill(all, 0xFF11_2233);
    ran(gpu, &[Op::Blit { dst: target, src: source, rect, from: Rect::new(0, 0, 16, 16), over: false }])?;
    let seen = |what: &str| {
        crate::warn!("gpu: render test, {what}: inside {:#010x} {:#010x}, outside {:#010x} {:#010x}", pixel(8, 8), pixel(47, 31), pixel(7, 8), pixel(48, 8));
        Err(wrong)
    };
    let inside = [(8, 8), (47, 8), (8, 31), (47, 31), (27, 19)];
    let outside = [(7, 8), (48, 8), (8, 7), (8, 32)];
    if !inside.iter().all(|&(x, y)| near(pixel(x, y), 0xFF20_6080)) || !outside.iter().all(|&(x, y)| pixel(x, y) == 0xFF11_2233) {
        return seen("copy");
    }
    // Half-transparent, premultiplied, over what is there.
    source.fill(all, 0x8040_0000);
    ran(gpu, &[Op::Blit { dst: target, src: source, rect, from: all, over: true }])?;
    if !near(pixel(27, 19), pixels::over(0x8040_0000, 0xFF20_6080)) || pixel(7, 8) != 0xFF11_2233 {
        return seen("blend");
    }
    // A 16x16 I420 frame of one colour, a surface row for each of its rows: luma, then the two
    // quarter-size planes.
    let row = source.stride;
    let frame = Frame { width: 16, height: 16, layout: pixels::I420, colors: pixels::BT709, y_offset: 0, y_stride: row, u_offset: 16 * row, v_offset: 24 * row, uv_stride: row };
    for y in 0..16 {
        source.write_row(0, y, &[0x9090_9090; 4]);
    }
    for y in 0..8 {
        source.write_row(0, 16 + y, &[0x5A5A_5A5A; 2]);
        source.write_row(0, 24 + y, &[0xC8C8_C8C8; 2]);
    }
    ran(gpu, &[Op::Video { dst: target, src: source, rect, from: Rect::new(0, 0, 16, 16), frame }])?;
    let expected = pixels::Matrix::new(frame.colors).argb(0x90, 0x5A, 0xC8);
    if !inside.iter().all(|&(x, y)| near(pixel(x, y), expected)) || pixel(48, 8) != 0xFF11_2233 {
        return seen("video");
    }
    Ok(())
}
