//! Kernel stacks with guard pages.
//!
//! Each stack is `PAGES` mapped pages with an unmapped page below it, in a dedicated slice of the
//! kernel half (inside the heap's PML4 entry, so every address space shares the mappings). A
//! stack overflow hits the guard and faults instead of silently corrupting a neighbour; the
//! double-fault IST stack then reports it. Freed stacks stay mapped and go to a pool for reuse,
//! which avoids TLB shootdowns on task exit.

use crate::sync::IrqLock;
use crate::{pmm, vmm};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use x86_64::structures::paging::PageTableFlags as F;

const PAGES: usize = 24; // 96 KiB: the rfs code keeps several 4 KiB block buffers on the stack
pub const SIZE: usize = PAGES * 4096;
const SLOT: u64 = (PAGES as u64 + 1) * 4096; // guard page + stack
const REGION: u64 = crate::heap::HEAP_START + (1 << 30);

/// Next never-used slot (lock-free so the fault reporter can read it).
static NEXT: AtomicU64 = AtomicU64::new(REGION);
static POOL: IrqLock<Vec<u64>> = IrqLock::new(Vec::new());
/// Slots whose frames could not all be had: unmapped, and mapped again when next used.
static EMPTY: IrqLock<Vec<u64>> = IrqLock::new(Vec::new());

/// A guarded kernel stack; returned to the pool on drop.
pub struct KStack {
    /// Lowest usable address (the guard page is the page just below).
    base: u64,
}

impl KStack {
    /// A stack from the pool, or a newly mapped one; `None` if there is no memory for it.
    pub fn new() -> Option<KStack> {
        let reused = POOL.lock().pop();
        if let Some(base) = reused {
            return Some(KStack { base });
        }
        let empty = EMPTY.lock().pop();
        let base = empty.unwrap_or_else(|| NEXT.fetch_add(SLOT, Ordering::Relaxed) + 4096);
        for i in 0..PAGES as u64 {
            if map_page(base + i * 4096).is_none() {
                for page in (0..i).map(|i| base + i * 4096) {
                    if let Ok(frame) = vmm::unmap(page) {
                        pmm::free_frame(frame);
                    }
                }
                EMPTY.lock().push(base);
                return None;
            }
        }
        Some(KStack { base })
    }

    pub fn top(&self) -> u64 {
        self.base + SIZE as u64
    }

    /// Address of the (unmapped) guard page just below the stack.
    #[cfg(any(feature = "selftest", feature = "hwtest"))]
    pub fn guard(&self) -> u64 {
        self.base - 4096
    }
}

/// Map one stack page. The kernel may use the frames user memory has to leave free; cached disk
/// blocks are given up before this fails.
fn map_page(va: u64) -> Option<()> {
    let frame = pmm::alloc_frame().or_else(|| {
        crate::bufcache::shrink_all(64);
        pmm::alloc_frame()
    })?;
    vmm::map(va, frame, F::WRITABLE | F::NO_EXECUTE).map_err(|_| pmm::free_frame(frame)).ok()
}

impl Drop for KStack {
    fn drop(&mut self) {
        POOL.lock().push(self.base);
    }
}

/// If `addr` falls in some kernel stack's guard page, say so (used by the fault reporter).
pub fn is_guard_address(addr: u64) -> bool {
    let end = NEXT.load(Ordering::Relaxed);
    addr >= REGION && addr < end && (addr - REGION) % SLOT < 4096
}

/// The end of the kernel stack `addr` is in, if it is in one of these.
pub fn top_of(addr: u64) -> Option<u64> {
    let end = NEXT.load(Ordering::Relaxed);
    (addr >= REGION && addr < end).then(|| REGION + ((addr - REGION) / SLOT + 1) * SLOT)
}

/// Physical frames currently held by kernel stacks (live or pooled) and the page tables mapping
/// them. Stacks are never given back to the frame allocator, so leak checks add this to
/// `pmm::free_frames()`.
#[cfg(any(feature = "selftest", feature = "hwtest"))]
pub fn frames_held() -> usize {
    let used = NEXT.load(Ordering::Relaxed) - REGION;
    let slots = (used / SLOT) as usize;
    // One 4 KiB page table per 2 MiB of region, plus the page directory for the first GiB.
    (slots - EMPTY.lock().len()) * PAGES + used.div_ceil(2 << 20) as usize + usize::from(slots > 0)
}
