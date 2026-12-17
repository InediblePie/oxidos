//! Drawing with Gen9's render engine (ADR 0029): one textured rectangle per submission, either a
//! scaled copy of an ARGB surface or a 4:2:0 video frame converted to RGB. The whole 3D pipeline
//! is set up each time, with every stage but the pixel shader turned off. The order and values
//! follow Intel's VA-API driver (`gen9_render.c`) and IGT's `rendercopy_gen9.c`.

use alloc::vec::Vec;
use gfxabi::{Frame, Rect, pixels};

use crate::{MI_LOAD_REGISTER_IMM, MI_NOOP, shaders};

/// The render engine's registers start here.
pub const RCS_BASE: u32 = 0x2000;
/// Pages of a render context image (`i915`'s 22, and a little to spare).
pub const CONTEXT_PAGES: usize = 24;

/// A surface the engine reads or draws: where it is in the per-process address space.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
}

/// What the rectangle is textured with.
#[derive(Clone, Copy, Debug)]
pub enum Source<'a> {
    Argb(Image),
    /// A video frame whose planes start at `address`.
    Video { address: u64, frame: &'a Frame },
}

/// One rectangle to draw.
#[derive(Clone, Copy, Debug)]
pub struct Draw<'a> {
    pub target: Image,
    pub source: Source<'a>,
    /// Where on the target; may reach outside it.
    pub rect: Rect,
    /// The part of the source that is stretched over `rect`.
    pub from: Rect,
    /// Blend onto the target (premultiplied source).
    pub over: bool,
}

// ---- the kernels page ---------------------------------------------------------------------------

/// Where in the page of programs each one starts.
const VIDEO_KERNEL: usize = 0;
const COPY_KERNEL: usize = 2048;
/// The engine reads instructions ahead: nothing may end at the page's end.
const _: () = assert!(shaders::VIDEO.len() * 16 < COPY_KERNEL && COPY_KERNEL + shaders::COPY.len() * 16 < 4096 - 512);

/// The page of programs, as dwords.
pub fn kernels() -> [u32; 1024] {
    let mut page = [0; 1024];
    let mut put = |at: usize, code: &[[u32; 4]]| {
        for (i, word) in code.iter().flatten().enumerate() {
            page[at / 4 + i] = *word;
        }
    };
    put(VIDEO_KERNEL, &shaders::VIDEO);
    put(COPY_KERNEL, &shaders::COPY);
    page
}

// ---- the state page -----------------------------------------------------------------------------

// Byte offsets within the page that both state base addresses point at.
const SURFACE_STATES: usize = 0; // 7 of 64 bytes
const BINDING_TABLE: usize = 0x1C0;
const SAMPLERS: usize = 0x200; // 6 of 16 bytes
const CC_VIEWPORT: usize = 0x280;
const CC_STATE: usize = 0x2C0;
const BLEND_STATE: usize = 0x300;
const CONSTANTS: usize = 0x380; // 128 bytes: what the shader finds in g6-g9
const VERTICES: usize = 0x400; // 3 of (u, v, x, y)
/// Bytes of the page in use.
pub const STATE_BYTES: usize = 0x430;

const FORMAT_B8G8R8A8: u32 = 0x0C0;
const FORMAT_R8G8: u32 = 0x106;
const FORMAT_R8: u32 = 0x140;

/// A `RENDER_SURFACE_STATE` of a linear 2D surface.
fn surface_state(state: &mut [u32; 1024], index: usize, image: Image, format: u32) {
    let at = (SURFACE_STATES + index * 64) / 4;
    let s = &mut state[at..at + 16];
    s.fill(0);
    // 2D, linear, 4x4 alignment.
    s[0] = 1 << 29 | format << 18 | 1 << 16 | 1 << 14;
    s[2] = (image.height - 1) << 16 | (image.width - 1);
    s[3] = image.pitch - 1;
    // Channels as they are: red, green, blue, alpha.
    s[7] = 4 << 25 | 5 << 22 | 6 << 19 | 7 << 16;
    s[8] = image.address as u32;
    s[9] = (image.address >> 32) as u32;
    state[BINDING_TABLE / 4 + index] = (SURFACE_STATES + index * 64) as u32;
}

/// How `matrix` rows look to the colour conversion program: for each of red, green and blue, the
/// factors of luma, U and V, then the number added to luma, U or V.
fn coefficients(colors: u32) -> [f32; 12] {
    let m = pixels::Matrix::new(colors);
    let f = |v: i32| v as f32 / 65536.0;
    let y_off = -(m.y_offset as f32) / 255.0;
    let c_off = -128.0 / 255.0;
    [f(m.y), 0.0, f(m.r_v), y_off, f(m.y), f(m.g_u), f(m.g_v), c_off, f(m.y), f(m.b_u), 0.0, c_off]
}

/// Fill the state page for `draw`. The number of surfaces in the binding table.
pub fn state(state: &mut [u32; 1024], draw: &Draw) -> u32 {
    state.fill(0);
    surface_state(state, 0, draw.target, FORMAT_B8G8R8A8);
    let (surfaces, width, height) = match draw.source {
        Source::Argb(image) => {
            surface_state(state, 1, image, FORMAT_B8G8R8A8);
            // The alpha the program multiplies the source's by.
            state[CONSTANTS / 4] = 1.0f32.to_bits();
            (2, image.width, image.height)
        }
        Source::Video { address, frame } => {
            let plane = |offset: u32, stride: u32, size: (u32, u32)| Image { address: address + u64::from(offset), width: size.0, height: size.1, pitch: stride };
            let chroma = frame.chroma_size();
            let y = plane(frame.y_offset, frame.y_stride, (frame.width, frame.height));
            let nv12 = frame.layout == pixels::NV12;
            let format = if nv12 { FORMAT_R8G8 } else { FORMAT_R8 };
            let u = plane(frame.u_offset, frame.uv_stride, chroma);
            let v = if nv12 { u } else { plane(frame.v_offset, frame.uv_stride, chroma) };
            // The program names these places: Y at 1 (and 2), U at 3 (4), V at 5 (6).
            for (at, image, format) in [(1, y, FORMAT_R8), (2, y, FORMAT_R8), (3, u, format), (4, u, format), (5, v, format), (6, v, format)] {
                surface_state(state, at, image, format);
            }
            // Which layout, and "leave brightness and contrast alone".
            state[CONSTANTS / 4] = u32::from(nv12) | 1 << 16;
            for (i, c) in coefficients(frame.colors).iter().enumerate() {
                state[CONSTANTS / 4 + 8 + i] = c.to_bits();
            }
            (7, frame.width, frame.height)
        }
    };
    // Bilinear, clamped to the edge.
    for i in 0..6 {
        let at = SAMPLERS / 4 + i * 4;
        state[at] = 1 << 17 | 1 << 14;
        state[at + 3] = 2 << 6 | 2 << 3 | 2;
    }
    state[CC_VIEWPORT / 4] = (-1.0e35f32).to_bits();
    state[CC_VIEWPORT / 4 + 1] = 1.0e35f32.to_bits();
    // Colour calculation state stays zero. Blend state: a header word, then the one target.
    let target = BLEND_STATE / 4 + 1;
    if draw.over {
        // Both factors pairs: source one, destination one minus source alpha; write enabled.
        const ONE: u32 = 1;
        const INV_SRC_ALPHA: u32 = 0x13;
        state[target] = 1 << 31 | ONE << 26 | INV_SRC_ALPHA << 21 | ONE << 13 | INV_SRC_ALPHA << 8;
    }
    // Clamp before and after blending.
    state[target + 1] = 1 << 1 | 1;

    let r = draw.rect;
    let u = |x: i32| x as f32 / width as f32;
    let v = |y: i32| y as f32 / height as f32;
    let (left, top, right, bottom) = (r.x as f32, r.y as f32, r.right() as f32, r.bottom() as f32);
    let (u0, v0, u1, v1) = (u(draw.from.x), v(draw.from.y), u(draw.from.right()), v(draw.from.bottom()));
    // A rectangle is three corners: bottom right, bottom left, top left.
    for (i, f) in [u1, v1, right, bottom, u0, v1, left, bottom, u0, v0, left, top].iter().enumerate() {
        state[VERTICES / 4 + i] = f.to_bits();
    }
    surfaces
}

// ---- workarounds --------------------------------------------------------------------------------

const fn set(register: u32, bits: u32) -> (u32, u32) {
    (register, bits << 16 | bits)
}
const fn clear(register: u32, bits: u32) -> (u32, u32) {
    (register, bits << 16)
}

/// What Linux's `i915` puts in every Gen9 render context (`gen9_ctx_workarounds_init` and
/// `kbl_ctx_workarounds_init`): fixes for hardware faults, some of which hang the machine. The
/// upper half of each value says which bits are written.
pub const CONTEXT_WORKAROUNDS: [(u32, u32); 11] = [
    // Display and render engine must hash compressed surfaces alike.
    set(0x7014, 1 << 13 | 1 << 8),
    set(0xE194, 1 << 8 | 1 << 4 | 1 << 2),
    // Flow control; partial instruction shootdown off.
    set(0xE4F0, 1 << 15 | 1 << 8),
    set(0x7004, 1 << 6 | 1 << 1),
    clear(0xE188, 1 << 3),
    // HDC: not coherent, or a TLB invalidation during a pixel shader flush can hang.
    set(0x7300, 1 << 15 | 1 << 5 | 1 << 4),
    set(0xE184, 1 << 1),
    set(0xE180, 1 << 13),
    set(0xE100, 1 << 4),
    // Preempt between commands only.
    clear(0x2580, 1 << 0),
    (0x2580, (1 << 2 | 1 << 1) << 16 | 1 << 2),
];

// ---- commands -----------------------------------------------------------------------------------

/// A 3D command's first dword, without its length.
const fn command(pipeline: u32, opcode: u32, sub: u32) -> u32 {
    3 << 29 | pipeline << 27 | opcode << 24 | sub << 16
}

/// `PIPE_CONTROL` and what it can do.
pub mod pipe {
    pub const DEPTH_CACHE_FLUSH: u32 = 1 << 0;
    pub const STATE_INVALIDATE: u32 = 1 << 2;
    pub const CONSTANT_INVALIDATE: u32 = 1 << 3;
    pub const VF_INVALIDATE: u32 = 1 << 4;
    pub const DC_FLUSH: u32 = 1 << 5;
    pub const TEXTURE_INVALIDATE: u32 = 1 << 10;
    pub const INSTRUCTION_INVALIDATE: u32 = 1 << 11;
    pub const TARGET_FLUSH: u32 = 1 << 12;
    pub const STORE_IMMEDIATE: u32 = 1 << 14;
    pub const TLB_INVALIDATE: u32 = 1 << 18;
    pub const CS_STALL: u32 = 1 << 20;
    pub const GLOBAL_ADDRESS: u32 = 1 << 24;
}

pub fn pipe_control(flags: u32, address: u64, value: u32) -> [u32; 6] {
    [command(3, 2, 0) | (6 - 2), flags, address as u32, (address >> 32) as u32, value, 0]
}

struct Batch(Vec<u32>);

impl Batch {
    /// A command of `length` dwords: its first word, then `values`, then zeros.
    fn put(&mut self, header: u32, length: usize, values: &[u32]) {
        self.0.push(header | (length - 2) as u32);
        self.0.extend_from_slice(values);
        self.0.extend(core::iter::repeat_n(0, length - 1 - values.len()));
    }
}

fn low(v: u64) -> u32 {
    v as u32
}
fn high(v: u64) -> u32 {
    (v >> 32) as u32
}

/// Where the engine finds things, in the per-process address space, and in the global one.
#[derive(Clone, Copy, Debug)]
pub struct Places {
    pub state: u64,
    pub kernels: u64,
    /// A spare global GTT dword that flushes may write to.
    pub scratch: u64,
}

/// The commands that draw what [`state`] described. `surfaces` is what it returned.
pub fn commands(places: Places, draw: &Draw, surfaces: u32) -> Vec<u32> {
    let mut b = Batch(Vec::with_capacity(320));
    let video = surfaces > 2;
    let invalidate = pipe::STATE_INVALIDATE | pipe::CONSTANT_INVALIDATE | pipe::TEXTURE_INVALIDATE | pipe::INSTRUCTION_INVALIDATE;

    // What an earlier batch drew is written out, and stale reads forgotten. Gen9 wants an empty
    // flush before one that invalidates the vertex cache.
    b.0.extend_from_slice(&pipe_control(pipe::CS_STALL | pipe::TARGET_FLUSH | pipe::DC_FLUSH | pipe::DEPTH_CACHE_FLUSH, 0, 0));
    b.0.extend_from_slice(&pipe_control(0, 0, 0));
    let drop_all = invalidate | pipe::VF_INVALIDATE | pipe::TLB_INVALIDATE | pipe::CS_STALL | pipe::STORE_IMMEDIATE | pipe::GLOBAL_ADDRESS;
    b.0.extend_from_slice(&pipe_control(drop_all, places.scratch, 0));
    b.0.push(MI_LOAD_REGISTER_IMM | (2 * CONTEXT_WORKAROUNDS.len() as u32 - 1));
    for (register, value) in CONTEXT_WORKAROUNDS {
        b.0.extend_from_slice(&[register, value]);
    }
    // The 3D pipeline.
    b.0.push(command(1, 1, 4) | 3 << 8);
    b.put(command(3, 0, 0x0D), 2, &[]); // one sample, at the pixel centre
    b.put(command(3, 1, 0x1C), 9, &[]); // sample pattern
    b.put(command(3, 0, 0x18), 2, &[1]); // sample mask
    b.put(command(0, 1, 2), 3, &[]); // no system routine

    // General, surface, dynamic, indirect and instruction bases, then their sizes; bit 0 of
    // each says "take this".
    b.put(
        command(0, 1, 1),
        19,
        &[
            1,
            0,
            0,
            low(places.state) | 1,
            high(places.state),
            low(places.state) | 1,
            high(places.state),
            1,
            0,
            low(places.kernels) | 1,
            high(places.kernels),
            0xFFFF_0001,
            0xFFFF_0001,
            0xFFFF_0001,
            0xFFFF_0001,
            1,
            0,
            0xFFFF_0000,
        ],
    );
    b.0.extend_from_slice(&pipe_control(invalidate | pipe::CS_STALL, 0, 0));

    b.put(command(3, 0, 0x23), 2, &[CC_VIEWPORT as u32]);
    b.put(command(3, 0, 0x21), 2, &[0]); // no viewport transform

    // All of the constant space for the pixel shader, the smallest legal share of the rest.
    for sub in [0x12, 0x13, 0x14, 0x15] {
        b.put(command(3, 1, sub), 2, &[0]);
    }
    b.put(command(3, 1, 0x16), 2, &[8]);
    b.put(command(3, 0, 0x30), 2, &[64 | 3 << 16 | 4 << 25]); // vertex entries
    b.put(command(3, 0, 0x33), 2, &[5 << 25]);
    b.put(command(3, 0, 0x31), 2, &[6 << 25]);
    b.put(command(3, 0, 0x32), 2, &[7 << 25]);

    b.put(command(3, 0, 0x0E), 2, &[CC_STATE as u32 | 1]);
    b.put(command(3, 0, 0x24), 2, &[BLEND_STATE as u32 | 1]);
    b.put(command(3, 0, 0x2F), 2, &[SAMPLERS as u32]);
    b.put(command(3, 0, 0x52), 5, &[]); // no depth clear or resolve

    // Geometry, hull, tessellation, domain shaders and stream output: off.
    b.put(command(3, 0, 0x16), 11, &[]);
    b.put(command(3, 0, 0x11), 10, &[]);
    b.put(command(3, 0, 0x29), 2, &[]);
    b.put(command(3, 0, 0x2E), 2, &[]);
    b.put(command(3, 0, 0x19), 11, &[]);
    b.put(command(3, 0, 0x1B), 9, &[]);
    b.put(command(3, 0, 0x27), 2, &[]);
    b.put(command(3, 0, 0x2C), 2, &[]);
    b.put(command(3, 0, 0x1C), 4, &[]);
    b.put(command(3, 0, 0x1A), 11, &[]);
    b.put(command(3, 0, 0x1D), 11, &[]);
    b.put(command(3, 0, 0x28), 2, &[]);
    b.put(command(3, 0, 0x2D), 2, &[]);
    b.put(command(3, 0, 0x1E), 5, &[]);
    // The vertex shader: off too, so vertices go through as they are.
    b.put(command(3, 0, 0x15), 11, &[]);
    b.put(command(3, 0, 0x10), 9, &[]);
    b.put(command(3, 0, 0x26), 2, &[]);
    b.put(command(3, 0, 0x2B), 2, &[]);

    b.put(command(3, 0, 0x12), 4, &[]); // no clipping
    b.put(command(3, 0, 0x50), 5, &[1 << 16]); // no culling
    // One attribute (the texture coordinates) of four components reaches the pixel shader.
    b.put(command(3, 0, 0x1F), 6, &[1 << 29 | 1 << 28 | 1 << 22 | 1 << 11 | 1 << 5, 0, 0, 3]);
    b.put(command(3, 0, 0x51), 11, &[]);
    b.put(command(3, 0, 0x13), 4, &[0, 0, 2 << 25]);
    b.put(command(3, 0, 0x4E), 3, &[]); // no depth or stencil test
    b.put(command(3, 0, 0x05), 8, &[1 << 18 | 7 << 29]); // no depth buffer
    b.put(command(3, 0, 0x07), 5, &[]);
    b.put(command(3, 0, 0x06), 5, &[]);
    b.put(command(3, 0, 0x04), 3, &[]);
    // Drawing outside the target is cut off here.
    b.put(command(3, 1, 0), 4, &[0, (draw.target.height - 1) << 16 | (draw.target.width - 1), 0]);

    // Vertex elements: a blank header, the position, the texture coordinates. Formats are two
    // floats; the component controls say what fills the rest (source, zero or one).
    let element = |offset: u32| 1 << 25 | 0x085 << 16 | offset;
    let take = |a: u32, b: u32, c: u32, d: u32| a << 28 | b << 24 | c << 20 | d << 16;
    b.put(command(3, 0, 0x09), 7, &[element(0), take(2, 2, 2, 2), element(8), take(1, 1, 3, 3), element(0), take(1, 1, 3, 3)]);
    for index in 0..3 {
        b.put(command(3, 0, 0x49), 3, &[index]); // one per vertex, not per instance
    }

    // The pixel shader.
    b.put(command(3, 0, 0x4F), 2, &[1 << 31 | 1 << 8]);
    let blend = if draw.over {
        // Writable target, blending on: (1, 1 - alpha) for colour and alpha.
        1 << 30 | 1 << 29 | 1 << 24 | 0x13 << 19 | 1 << 14 | 0x13 << 9
    } else {
        1 << 30
    };
    b.put(command(3, 0, 0x4D), 2, &[blend]);
    b.put(command(3, 0, 0x14), 2, &[1 << 11]); // perspective-correct pixel coordinates
    // Four registers of constants.
    b.put(command(3, 0, 0x17), 11, &[4, 0, CONSTANTS as u32, 0]);
    let kernel = if video { VIDEO_KERNEL } else { COPY_KERNEL };
    // Samplers (in fours), surfaces, and the vector mask.
    let counts = (if video { 2 } else { 1 }) << 27 | surfaces << 18 | 1 << 30;
    // 63 threads a slice part (the field is one less), constants pushed, 16 pixels at a time.
    let dispatch = (63 - 1) << 23 | 1 << 11 | 1 << 1;
    b.put(command(3, 0, 0x20), 12, &[kernel as u32, 0, counts, 0, 0, dispatch, 6 << 16]);
    b.put(command(3, 0, 0x2A), 2, &[BINDING_TABLE as u32]);

    // Three vertices of four floats.
    let vertices = places.state + VERTICES as u64;
    b.put(command(3, 0, 0x08), 5, &[1 << 14 | 16, low(vertices), high(vertices), 48]);
    b.put(command(3, 0, 0x4B), 2, &[0x0F]); // rectangle list
    b.put(command(3, 0, 0x0C), 2, &[]);
    b.put(command(3, 0, 0x4A), 2, &[]);
    b.put(command(3, 3, 0), 7, &[0, 3, 0, 1, 0, 0]);

    // Everything drawn goes to memory, where the processor and the other engine see it.
    b.0.extend_from_slice(&pipe_control(pipe::CS_STALL | pipe::TARGET_FLUSH | pipe::DC_FLUSH, 0, 0));
    if b.0.len() % 2 != 0 {
        b.0.push(MI_NOOP);
    }
    b.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Image = Image { address: 0x10_0000, width: 1920, height: 1080, pitch: 7680 };

    /// Walk the batch command by command: each header's length must lead to the next header.
    fn headers(batch: &[u32]) -> Vec<u32> {
        let mut at = 0;
        let mut out = Vec::new();
        while at < batch.len() {
            let h = batch[at];
            if h == MI_NOOP {
                at += 1;
                continue;
            }
            if h & 0xFF80_0000 == MI_LOAD_REGISTER_IMM {
                at += (h & 0xFF) as usize + 2;
                continue;
            }
            assert_eq!(h >> 29, 3, "not a render command at {at}: {h:#x}");
            out.push(h & 0xFFFF_0000);
            // PIPELINE_SELECT is one word without a length.
            at += if h & 0xFFFF_0000 == command(1, 1, 4) { 1 } else { (h & 0xFF) as usize + 2 };
        }
        assert_eq!(at, batch.len());
        out
    }

    #[test]
    fn a_batch_parses_and_ends_with_a_draw_and_a_flush() {
        let draw = Draw { target: TARGET, source: Source::Argb(TARGET), rect: Rect::new(0, 0, 10, 10), from: Rect::new(0, 0, 10, 10), over: false };
        let places = Places { state: 0x1000, kernels: 0x2000, scratch: 0x3000 };
        let batch = commands(places, &draw, 2);
        let h = headers(&batch);
        assert_eq!(h[h.len() - 2..], [command(3, 3, 0), command(3, 2, 0)]);
        assert!(batch.len() < 450 && batch.len() % 2 == 0);
    }

    #[test]
    fn video_state() {
        let frame = Frame { width: 640, height: 360, layout: pixels::I420, colors: pixels::BT709, y_offset: 0, y_stride: 640, u_offset: 230_400, v_offset: 288_000, uv_stride: 320 };
        let draw = Draw { target: TARGET, source: Source::Video { address: 0x40_0000, frame: &frame }, rect: Rect::new(100, 50, 1280, 720), from: Rect::new(0, 0, 640, 360), over: false };
        let mut page = [0u32; 1024];
        assert_eq!(state(&mut page, &draw), 7);
        // Binding table: the target, then each plane twice.
        assert_eq!(page[BINDING_TABLE / 4..BINDING_TABLE / 4 + 7], [0, 64, 128, 192, 256, 320, 384]);
        // The U plane: half size, R8, at its offset.
        let u = &page[3 * 16..4 * 16];
        assert_eq!((u[0] >> 18 & 0x1FF, u[2], u[3], u[8]), (FORMAT_R8, 179 << 16 | 319, 319, 0x40_0000 + 230_400));
        assert_eq!(page[CONSTANTS / 4], 1 << 16);
        assert_eq!(f32::from_bits(page[CONSTANTS / 4 + 8 + 2]), 117506.0 / 65536.0);
        // Vertices: bottom right first, in target pixels and source fractions.
        let v: Vec<f32> = page[VERTICES / 4..VERTICES / 4 + 4].iter().map(|&w| f32::from_bits(w)).collect();
        assert_eq!(v, [1.0, 1.0, 1380.0, 770.0]);
    }

    #[test]
    fn programs_are_placed_on_cache_lines() {
        let page = kernels();
        assert_eq!(page[VIDEO_KERNEL / 4], shaders::VIDEO[0][0]);
        assert_eq!(page[COPY_KERNEL / 4], shaders::COPY[0][0]);
        assert_eq!((VIDEO_KERNEL % 64, COPY_KERNEL % 64), (0, 0));
    }
}
