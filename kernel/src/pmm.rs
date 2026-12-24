//! Physical memory manager: a bitmap over every frame up to the highest usable address.
//!
//! Init order matters: call after ACPI/APIC init so the early bump allocator in
//! `vmm` has handed out its page-table frames, which are then reserved here.
//! From then on `vmm` takes new page-table frames from this allocator.
//!
//! Single frames go through small per-CPU caches (`FrameCache`): allocation and release usually
//! touch only the local cache (an IRQ-safe lock nobody else normally takes) and the global bitmap
//! is visited once per `BATCH` frames. `free_frames()` counts cached frames as free, and
//! contiguous or last-frame allocations drain every cache first, so the caches never change what
//! can be allocated. Before the scheduler is up (no per-CPU data) the bitmap is used directly.
//!
//! The bitmap lock is not IRQ-safe; interrupt handlers must not allocate frames.

use crate::mem::phys_to_virt;
use limine::memory_map::EntryType;
use mm::{FrameBitmap, PAGE_SIZE, align_up};
use alloc::collections::BTreeMap;
use crate::sync::IrqLock;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The frame bitmap. An `IrqLock`: it is taken inside the per-CPU cache locks (interrupts off),
/// so a holder must never be preempted (see `sync::SpinLock`).
static PMM: crate::sync::IrqLock<Option<FrameBitmap<'static>>> = crate::sync::IrqLock::new(None);

/// Frames below 1 MiB are never handed out (legacy BIOS areas, AP trampoline later).
const LOW_RESERVED_FRAMES: usize = 256;

pub fn init() {
    let map = crate::boot::MEMORY_MAP.get_response().expect("no memory map");
    let entries = map.entries();

    let top = entries
        .iter()
        .filter(|e| e.entry_type == EntryType::USABLE)
        .map(|e| e.base + e.length)
        .max()
        .expect("no usable memory");
    let frames = (top / PAGE_SIZE) as usize;
    let bitmap_bytes = align_up(FrameBitmap::words_needed(frames) as u64 * 8, PAGE_SIZE);

    // Place the bitmap at the start of the first usable region (>= 1 MiB) that fits it.
    let home = entries
        .iter()
        .filter(|e| e.entry_type == EntryType::USABLE && e.base >= 0x10_0000 && e.length >= bitmap_bytes)
        .map(|e| e.base)
        .min()
        .expect("no usable region large enough for the frame bitmap");

    // SAFETY: `home..home+bitmap_bytes` is usable RAM mapped in the HHDM; nothing else owns it yet,
    // and it is reserved below so it is never handed out.
    let storage = unsafe {
        core::slice::from_raw_parts_mut(phys_to_virt(home) as *mut u64, (bitmap_bytes / 8) as usize)
    };
    let mut bm = FrameBitmap::new(storage, frames);

    for e in entries.iter().filter(|e| e.entry_type == EntryType::USABLE) {
        bm.mark_free((e.base / PAGE_SIZE) as usize, (e.length / PAGE_SIZE) as usize);
    }
    bm.mark_used(0, LOW_RESERVED_FRAMES);
    bm.mark_used((home / PAGE_SIZE) as usize, (bitmap_bytes / PAGE_SIZE) as usize);
    if let Some((start, count)) = crate::vmm::early_frames_used() {
        bm.mark_used((start / PAGE_SIZE) as usize, count as usize);
    }

    info!(
        "pmm: {} frames tracked, {} free ({} MiB), bitmap {} KiB at {:#x}",
        frames,
        bm.free_frames(),
        bm.free_frames() as u64 * PAGE_SIZE / (1024 * 1024),
        bitmap_bytes / 1024,
        home
    );
    TOTAL.store(bm.free_frames() as u64, Ordering::Relaxed);
    *PMM.lock() = Some(bm);
}

/// Set up the shared zero page. Needs the heap (call after `heap::init`).
pub fn init_zero_page() {
    let f = alloc_frame().expect("no memory for the zero page");
    frame_get(f); // permanent extra reference: it is never freed
    ZERO_PAGE.store(f, Ordering::Relaxed);
}

/// The all-zero frame mapped read-only for first-touch reads of anonymous memory.
pub fn zero_frame() -> u64 {
    ZERO_PAGE.load(Ordering::Relaxed)
}

static ZERO_PAGE: AtomicU64 = AtomicU64::new(0);

/// Extra references to frames shared between mappings (copy-on-write, page cache, zero page).
/// A frame without an entry has exactly one owner. Interrupt handlers must not call these.
static SHARED: crate::sync::SpinLock<BTreeMap<u64, u32>> = crate::sync::SpinLock::new(BTreeMap::new());

/// Add an owner to `phys`.
pub fn frame_get(phys: u64) {
    *SHARED.lock().entry(phys).or_insert(0) += 1;
}

/// Drop one owner of `phys`; the frame is freed when the last owner lets go.
pub fn frame_put(phys: u64) {
    {
        let mut sh = SHARED.lock();
        if let Some(n) = sh.get_mut(&phys) {
            *n -= 1;
            if *n == 0 {
                sh.remove(&phys);
            }
            return;
        }
    }
    free_frame(phys);
}

/// Number of owners of `phys` (1 if unshared).
pub fn frame_refs(phys: u64) -> u32 {
    1 + SHARED.lock().get(&phys).copied().unwrap_or(0)
}

pub fn is_ready() -> bool {
    PMM.lock().is_some()
}

const CACHE_MAX: usize = 64;
const BATCH: usize = 32;

struct FrameCache {
    n: usize,
    frames: [u64; CACHE_MAX],
}

static CACHES: [IrqLock<FrameCache>; crate::percpu::MAX_CPUS] =
    [const { IrqLock::new(FrameCache { n: 0, frames: [0; CACHE_MAX] }) }; crate::percpu::MAX_CPUS];
/// Mirror of each cache's length, so `free_frames` can count without taking the locks.
static CACHED: [AtomicUsize; crate::percpu::MAX_CPUS] = [const { AtomicUsize::new(0) }; crate::percpu::MAX_CPUS];

/// The calling CPU's cache slot (any slot is correct to use; the right one is just faster).
fn slot() -> Option<usize> {
    if !crate::sched::is_ready() {
        return None;
    }
    let _irq = crate::sync::IrqGuard::new();
    Some(crate::percpu::this_cpu().id)
}

/// Return every cached frame to the bitmap.
fn drain_caches() {
    for (i, c) in CACHES.iter().enumerate() {
        if CACHED[i].load(Ordering::Relaxed) == 0 {
            continue;
        }
        let mut g = c.lock();
        let mut pm = PMM.lock();
        let bm = pm.as_mut().expect("pmm not initialised");
        while g.n > 0 {
            g.n -= 1;
            bm.free((g.frames[g.n] / PAGE_SIZE) as usize).expect("cached frame was freed twice");
        }
        CACHED[i].store(0, Ordering::Relaxed);
    }
}

/// A frame, not zeroed.
fn take_frame() -> Option<u64> {
    for attempt in 0..2 {
        let got = match slot() {
            Some(i) => {
                let mut g = CACHES[i].lock();
                if g.n == 0 {
                    let mut pm = PMM.lock();
                    let bm = pm.as_mut()?;
                    while g.n < BATCH {
                        let Some(f) = bm.alloc() else { break };
                        let n = g.n;
                        g.frames[n] = f as u64 * PAGE_SIZE;
                        g.n += 1;
                    }
                }
                let r = (g.n > 0).then(|| {
                    g.n -= 1;
                    g.frames[g.n]
                });
                CACHED[i].store(g.n, Ordering::Relaxed);
                r
            }
            None => PMM.lock().as_mut()?.alloc().map(|f| f as u64 * PAGE_SIZE),
        };
        if got.is_some() || attempt == 1 {
            return got;
        }
        drain_caches(); // other CPUs may be hoarding the last frames
    }
    None
}

/// Allocate one zeroed 4 KiB frame; returns its physical address.
pub fn alloc_frame() -> Option<u64> {
    let f = take_frame()?;
    // SAFETY: the frame is usable RAM in the HHDM and now exclusively owned by the caller.
    unsafe { core::ptr::write_bytes(phys_to_virt(f) as *mut u8, 0, PAGE_SIZE as usize) };
    Some(f)
}

/// Frames user allocations must leave free, so the kernel can still build page tables and stacks
/// (24 frames each: a program that starts threads while memory is full must not find none).
pub const USER_RESERVE: usize = 2048;

/// Like `alloc_frame`, but fails when fewer than `reserve` frames would remain.
pub fn alloc_frame_keeping(reserve: usize) -> Option<u64> {
    if free_frames() <= reserve {
        return None;
    }
    alloc_frame()
}

/// A zeroed frame at or above `min_phys` (tests use it to reach memory above 4 GiB).
pub fn alloc_frame_from(min_phys: u64) -> Option<u64> {
    let f = PMM.lock().as_mut()?.alloc_from((min_phys / PAGE_SIZE) as usize)? as u64 * PAGE_SIZE;
    // SAFETY: the frame is usable RAM in the HHDM and now exclusively owned by the caller.
    unsafe { core::ptr::write_bytes(phys_to_virt(f) as *mut u8, 0, PAGE_SIZE as usize) };
    Some(f)
}

/// Contiguous frames below 4 GiB (for devices that cannot address more), else anywhere.
pub fn alloc_contiguous_dma(count: usize, align: usize) -> Option<u64> {
    let low = PMM.lock().as_mut()?.alloc_contiguous_below(count, align, 1 << 20);
    match low {
        Some(f) => Some(f as u64 * PAGE_SIZE),
        None => alloc_contiguous(count, align),
    }
}

/// Allocate `count` contiguous frames aligned to `align` frames (not zeroed).
pub fn alloc_contiguous(count: usize, align: usize) -> Option<u64> {
    for attempt in 0..2 {
        let r = PMM.lock().as_mut()?.alloc_contiguous(count, align);
        if let Some(f) = r {
            return Some(f as u64 * PAGE_SIZE);
        }
        if attempt == 0 {
            drain_caches();
        }
    }
    None
}

/// Return a frame to the allocator. Panics on double free or a bad address.
pub fn free_frame(phys: u64) {
    assert_eq!(phys % PAGE_SIZE, 0, "unaligned frame address {phys:#x}");
    let Some(i) = slot() else {
        PMM.lock().as_mut().expect("pmm not initialised").free((phys / PAGE_SIZE) as usize).unwrap_or_else(|e| panic!("free_frame({phys:#x}): {e:?}"));
        return;
    };
    let mut g = CACHES[i].lock();
    assert!(!g.frames[..g.n].contains(&phys), "free_frame({phys:#x}): double free (cached)");
    if g.n == CACHE_MAX {
        let mut pm = PMM.lock();
        let bm = pm.as_mut().expect("pmm not initialised");
        for _ in 0..BATCH {
            g.n -= 1;
            let f = g.frames[g.n];
            bm.free((f / PAGE_SIZE) as usize).unwrap_or_else(|e| panic!("free_frame({f:#x}): {e:?}"));
        }
    }
    let n = g.n;
    g.frames[n] = phys;
    g.n += 1;
    CACHED[i].store(g.n, Ordering::Relaxed);
}

/// Frames the allocator manages (usable RAM).
pub fn total_frames() -> usize {
    TOTAL.load(Ordering::Relaxed) as usize
}

static TOTAL: AtomicU64 = AtomicU64::new(0);

/// Free frames, including those parked in per-CPU caches.
pub fn free_frames() -> usize {
    PMM.lock().as_ref().map_or(0, |b| b.free_frames()) + CACHED.iter().map(|c| c.load(Ordering::Relaxed)).sum::<usize>()
}
