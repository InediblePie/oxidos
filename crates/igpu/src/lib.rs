//! The bytes Intel Gen9 graphics (Skylake to Comet Lake) reads: blitter commands, page-table
//! entries, the execlist context image and descriptor. Pure logic for the kernel's driver
//! (`kernel/src/gpu/intel`), tested on the host. Names follow Intel's public programmer's
//! reference manuals and Linux's `i915`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod render;
mod shaders;

use gfxabi::Rect;

/// PCI device ids of the graphics this driver is for: generation 9 and 9.5.
pub fn is_gen9(device: u16) -> bool {
    matches!(
        device & 0xFF00,
        0x1900  // Skylake
            | 0x5900  // Kaby Lake, Amber Lake
            | 0x3E00  // Coffee Lake, Whiskey Lake
            | 0x9B00 // Comet Lake
    ) || matches!(device, 0x87C0 | 0x87CA)
}

/// The blitter engine's registers start here.
pub const BCS_BASE: u32 = 0x22000;

/// Bytes of global GTT (the table itself), from the PCI register GMCH control.
pub fn gtt_table_bytes(gmch_ctl: u16) -> u64 {
    match (gmch_ctl >> 6) & 3 {
        0 => 0,
        n => (1u64 << n) << 20,
    }
}

/// An entry of the global GTT.
pub fn ggtt_entry(phys: u64) -> u64 {
    phys & 0x0000_007F_FFFF_F000 | 1
}

/// How the GPU caches a page of the per-process GTT: an index into the private PAT
/// ([`PAT_LOW`]/[`PAT_HIGH`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cache {
    /// Shared with the CPU's caches: for memory programs draw into.
    Coherent,
    /// Straight to memory: for what the display engine reads, which does not look in caches.
    Uncached,
}

/// PAT entry 0 is write-back in the last-level cache, entry 3 uncached; 1, 2 and 4-7 are
/// `i915`'s values, unused here.
pub const PAT_LOW: u32 = 0x0003_0907;
pub const PAT_HIGH: u32 = 0x3B2B_1B0B;

/// An entry of a per-process page table: present and writable.
pub fn ppgtt_entry(phys: u64, cache: Cache) -> u64 {
    // PAT index bits 0 and 1 live where the CPU keeps PWT and PCD.
    let pat = match cache {
        Cache::Coherent => 0,
        Cache::Uncached => 1 << 3 | 1 << 4,
    };
    phys & 0x0000_007F_FFFF_F000 | pat | 3
}

/// An entry of a page directory, pointing at a page table.
pub fn page_directory_entry(table_phys: u64) -> u64 {
    table_phys & 0x0000_007F_FFFF_F000 | 3
}

// ---- commands -----------------------------------------------------------------------------------

pub const MI_NOOP: u32 = 0;
const MI_BATCH_BUFFER_END: u32 = 0x0A << 23;
const MI_LOAD_REGISTER_IMM: u32 = 0x22 << 23;
const MI_LRI_FORCE_POSTED: u32 = 1 << 12;
const MI_FLUSH_DW: u32 = 0x26 << 23;
const FLUSH_STORE_DWORD: u32 = 1 << 14;
const FLUSH_INVALIDATE_TLB: u32 = 1 << 18;
const FLUSH_ADDRESS_GLOBAL: u32 = 1 << 2;

const BLT_CLIENT: u32 = 2 << 29;
const BLT_WRITE_RGBA: u32 = 3 << 20;
const BLT_32BPP: u32 = 3 << 24;
const ROP_COPY_SOURCE: u32 = 0xCC << 16;
const ROP_COPY_PATTERN: u32 = 0xF0 << 16;
/// Largest row length the blitter takes, in bytes.
pub const MAX_PITCH: u32 = 32764;

fn point(x: i32, y: i32) -> u32 {
    (y as u32 & 0xFFFF) << 16 | (x as u32 & 0xFFFF)
}

/// Where a surface is in the per-process address space.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub address: u64,
    pub pitch: u32,
}

/// `XY_COLOR_BLT`: fill `rect` (inside the surface, and not empty) with `color`.
pub fn fill(dst: Target, rect: Rect, color: u32) -> [u32; 7] {
    [
        BLT_CLIENT | 0x50 << 22 | BLT_WRITE_RGBA | (7 - 2),
        BLT_32BPP | ROP_COPY_PATTERN | dst.pitch,
        point(rect.x, rect.y),
        point(rect.right(), rect.bottom()),
        dst.address as u32,
        (dst.address >> 32) as u32,
        color,
    ]
}

/// `XY_SRC_COPY_BLT`: copy the pixels at (`sx`, `sy`) of `src` to `rect` of `dst`. The two must
/// not overlap.
pub fn copy(dst: Target, rect: Rect, src: Target, sx: i32, sy: i32) -> [u32; 10] {
    [
        BLT_CLIENT | 0x53 << 22 | BLT_WRITE_RGBA | (10 - 2),
        BLT_32BPP | ROP_COPY_SOURCE | dst.pitch,
        point(rect.x, rect.y),
        point(rect.right(), rect.bottom()),
        dst.address as u32,
        (dst.address >> 32) as u32,
        point(sx, sy),
        src.pitch,
        src.address as u32,
        (src.address >> 32) as u32,
    ]
}

/// `MI_FLUSH_DW`: once everything before it is done and written out, store `value` at the
/// global GTT address `address` (8-byte aligned). With `invalidate` it also drops the engine's
/// cached address translations.
pub fn flush_and_store(address: u32, value: u32, invalidate: bool) -> [u32; 4] {
    let tlb = if invalidate { FLUSH_INVALIDATE_TLB } else { 0 };
    [MI_FLUSH_DW | FLUSH_STORE_DWORD | tlb | 2, address | FLUSH_ADDRESS_GLOBAL, 0, value]
}

// ---- execlists ----------------------------------------------------------------------------------

/// Byte offset of the register state inside a context image (the first page is the context's
/// status page).
pub const CONTEXT_STATE_OFFSET: usize = 4096;
/// Pages of a blitter context image.
pub const CONTEXT_PAGES: usize = 3;
/// Index (in dwords, within the register state) of the ring tail.
pub const CONTEXT_TAIL: usize = 7;

/// Fill in the register state of a new blitter context. `state` is the zeroed second page of
/// the image; `ring` the ring's global GTT address and size; `directories` the four page
/// directories of the 32-bit per-process address space.
pub fn context_state(state: &mut [u32], ring: u32, ring_bytes: u32, directories: [u64; 4]) {
    engine_context(state, BCS_BASE, 0x200, ring, ring_bytes, directories);
}

/// The same for the render engine, whose last register asks for slices (0: the usual).
pub fn render_context_state(state: &mut [u32], ring: u32, ring_bytes: u32, directories: [u64; 4]) {
    engine_context(state, render::RCS_BASE, 0x0C8, ring, ring_bytes, directories);
}

fn engine_context(state: &mut [u32], base: u32, last: u32, ring: u32, ring_bytes: u32, directories: [u64; 4]) {
    let reg = |r: u32| base + r;
    let mut at = 0;
    let mut put = |v: u32| {
        state[at] = v;
        at += 1;
    };
    put(MI_NOOP);
    put(MI_LOAD_REGISTER_IMM | MI_LRI_FORCE_POSTED | (2 * 14 - 1));
    // Context control: do not restore engine state from this (empty) image, do not switch away
    // on a semaphore wait. A masked register: the high half says which bits are meant.
    let control_mask = 1 << 3 | 1 << 2 | 1 << 1 | 1 << 0;
    for (r, v) in [
        (0x244, control_mask << 16 | 1 << 3 | 1 << 0),
        (0x034, 0), // head
        (0x030, 0), // tail
        (0x038, ring),
        (0x03C, (ring_bytes - 4096) & 0x001F_F000 | 1), // length and "valid"
        (0x168, 0),                                     // batch buffer head, upper half
        (0x140, 0),                                     // batch buffer head
        (0x110, 1 << 5),                                // batch buffer state: per-process GTT
        (0x11C, 0),
        (0x114, 0),
        (0x118, 0),
        (0x1C0, 0),
        (0x1C4, 0),
        (0x1C8, 0),
    ] {
        put(reg(r));
        put(v);
    }
    for _ in 0..3 {
        put(MI_NOOP);
    }
    put(MI_LOAD_REGISTER_IMM | MI_LRI_FORCE_POSTED | (2 * 9 - 1));
    put(reg(0x3A8)); // timestamp
    put(0);
    for n in (0..4).rev() {
        put(reg(0x270 + n as u32 * 8 + 4));
        put((directories[n] >> 32) as u32);
        put(reg(0x270 + n as u32 * 8));
        put(directories[n] as u32);
    }
    for _ in 0..13 {
        put(MI_NOOP);
    }
    put(MI_LOAD_REGISTER_IMM | MI_LRI_FORCE_POSTED | 1);
    put(reg(last));
    put(0);
    put(MI_BATCH_BUFFER_END);
}

/// What goes into the submission port for the context image at global GTT address `image`.
pub fn context_descriptor(image: u32, id: u32, force_restore: bool) -> u64 {
    let valid = 1;
    let force = u64::from(force_restore) << 2;
    let legacy_32bit = 1 << 3;
    let privileged = 1 << 8;
    u64::from(image & 0xFFFF_F000) | valid | force | legacy_32bit | privileged | u64::from(id) << 32
}

// ---- display ------------------------------------------------------------------------------------

/// A display-buffer allocation register (`PLANE_BUF_CFG`, `CUR_BUF_CFG`): blocks
/// `start..end`, or `None` for an empty one.
pub fn buffer_blocks(value: u32) -> Option<(u32, u32)> {
    (value != 0).then_some((value & 0x3FF, ((value >> 16) & 0x3FF) + 1))
}

pub fn buffer_config(start: u32, end: u32) -> u32 {
    start | (end - 1) << 16
}

/// `CUR_POS`: sign and magnitude, not two's complement.
pub fn cursor_position(x: i32, y: i32) -> u32 {
    let half = |v: i32| v.unsigned_abs().min(0x7FFF) | u32::from(v < 0) << 15;
    half(y) << 16 | half(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_ids() {
        assert!(is_gen9(0x5917)); // UHD 620 (Latitude 7490)
        assert!(is_gen9(0x3EA0));
        assert!(!is_gen9(0x9A49)); // Tiger Lake is generation 12
        assert!(!is_gen9(0x0166)); // Ivy Bridge
    }

    #[test]
    fn gtt_size() {
        assert_eq!(gtt_table_bytes(0x01C1), 8 << 20); // the Latitude's
        assert_eq!(gtt_table_bytes(0), 0);
    }

    #[test]
    fn commands() {
        let t = Target { address: 0x1_0000_2000, pitch: 7680 };
        let f = fill(t, Rect::new(1, 2, 3, 4), 0xff123456);
        assert_eq!(f, [0x5430_0005, 0x03F0_1E00, 0x0002_0001, 0x0006_0004, 0x2000, 1, 0xff123456]);
        let c = copy(t, Rect::new(0, 0, 10, 20), Target { address: 0x3000, pitch: 64 }, 5, 6);
        assert_eq!(c, [0x54F0_0008, 0x03CC_1E00, 0, 0x0014_000A, 0x2000, 1, 0x0006_0005, 64, 0x3000, 0]);
        assert_eq!(flush_and_store(0x1000, 7, false), [0x1300_4002, 0x1004, 0, 7]);
        assert_eq!(flush_and_store(0x1000, 7, true)[0], 0x1304_4002);
    }

    #[test]
    fn context_image_has_the_registers_where_the_hardware_reads_them() {
        let mut s = [0u32; 1024];
        context_state(&mut s, 0xF800_0000, 16384, [0x1000, 0x2000, 0x3000, 0x4000]);
        assert_eq!(s[1], 0x1100_101B);
        assert_eq!((s[2], s[3]), (0x22244, 0x000F_0009));
        assert_eq!((s[6], CONTEXT_TAIL), (0x22030, 7));
        assert_eq!((s[8], s[9]), (0x22038, 0xF800_0000));
        assert_eq!((s[10], s[11]), (0x2203C, 0x3001));
        assert_eq!(s[33], 0x1100_1011);
        assert_eq!(s[34], 0x223A8);
        assert_eq!((s[36], s[38]), (0x2228C, 0x22288)); // PDP3 first
        assert_eq!((s[50], s[51]), (0x22270, 0x1000)); // PDP0 last
        assert_eq!(s[65], 0x1100_1001);
        assert_eq!(s[68], 0x0500_0000);
    }

    #[test]
    fn render_context_image() {
        let mut s = [0u32; 1024];
        render_context_state(&mut s, 0xF800_0000, 16384, [0x1000, 0x2000, 0x3000, 0x4000]);
        assert_eq!((s[2], s[34]), (0x2244, 0x23A8));
        assert_eq!((s[65], s[66]), (0x1100_1001, 0x20C8));
    }

    #[test]
    fn descriptor_and_entries() {
        assert_eq!(context_descriptor(0xF800_1000, 1, false), 0x1_F800_1109);
        assert_eq!(context_descriptor(0xF800_1000, 1, true) & 0xFF, 0x0D);
        assert_eq!(ggtt_entry(0x1234_5000), 0x1234_5001);
        assert_eq!(ppgtt_entry(0x5000, Cache::Coherent), 0x5003);
        assert_eq!(ppgtt_entry(0x5000, Cache::Uncached), 0x501B);
    }

    #[test]
    fn display_values() {
        assert_eq!(buffer_blocks(0x01BD_0000), Some((0, 446))); // the Latitude's primary plane
        assert_eq!(buffer_blocks(0), None);
        assert_eq!(buffer_config(860, 892), 0x037B_035C);
        assert_eq!(cursor_position(-3, 5), 0x0005_8003);
    }
}
