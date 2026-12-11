//! Memory behind the filesystem block cache.
//!
//! `blockcache::BlockCache` keeps each cached disk block in a page supplied by a `PageStore`.
//! Here the pages are physical frames, so the cache and the page cache (`pagecache.rs`) can share
//! them: mapping a file page into a process takes a reference to the very frame that holds the
//! disk block (`share`), and the cache will not evict a block while somebody else holds that
//! reference. File data is therefore cached once, whether it was read with `read` or touched
//! through `mmap`.
//!
//! The cache is sized from RAM (`capacity()`) and gives clean blocks back under memory pressure:
//! volumes register themselves as [`Shrink`]ers and `shrink_all` runs before the OOM killer.

use alloc::{sync::{Arc, Weak}, vec::Vec};
use blockcache::{Block, PageStore};

/// A cached block's frame (physical address). Owns one reference, released by `free`.
pub struct Frame(u64);

/// Frames left for everyone else: the cache never takes the last of them.
const RESERVE: usize = crate::pmm::USER_RESERVE * 2;

pub struct FrameStore;

impl PageStore for FrameStore {
    type Page = Frame;

    fn alloc(&mut self) -> Option<Frame> {
        crate::pmm::alloc_frame_keeping(RESERVE).map(Frame)
    }

    fn free(&mut self, page: Frame) {
        crate::pmm::frame_put(page.0);
    }

    fn bytes<'a>(&self, page: &'a Frame) -> &'a Block {
        // SAFETY: the frame is RAM in the HHDM, kept alive by the reference `Frame` owns, and a
        // `Block` is exactly one frame of bytes.
        unsafe { &*(crate::mem::phys_to_virt(page.0) as *const Block) }
    }

    fn bytes_mut<'a>(&self, page: &'a mut Frame) -> &'a mut Block {
        // SAFETY: as above; `&mut Frame` gives exclusive access from the cache's side (mappings
        // of shared frames are the user's business).
        unsafe { &mut *(crate::mem::phys_to_virt(page.0) as *mut Block) }
    }

    fn is_pinned(&self, page: &Frame) -> bool {
        crate::pmm::frame_refs(page.0) > 1
    }

    fn share(&self, page: &Frame) -> Option<u64> {
        crate::pmm::frame_get(page.0);
        Some(page.0)
    }
}

/// How many blocks a volume's cache may hold: an eighth of RAM, at least 1 MiB, at most 512 MiB.
pub fn capacity() -> usize {
    (crate::pmm::total_frames() / 8).clamp(256, 131_072)
}

/// A cache that can give memory back.
pub trait Shrink: Send + Sync {
    /// Drop up to `want` clean blocks without doing I/O; returns how many went. Must not block
    /// (it may be called with arbitrary locks held by *other* tasks, but not by the caller).
    fn shrink(&self, want: usize) -> usize;
    /// (cached blocks, dirty blocks) if cheaply known.
    fn usage(&self) -> Option<(usize, usize)>;
}

static SHRINKERS: crate::sync::SpinLock<Vec<Weak<dyn Shrink>>> = crate::sync::SpinLock::new(Vec::new());

pub fn register(s: Weak<dyn Shrink>) {
    SHRINKERS.lock().push(s);
}

/// Ask every registered cache to drop clean blocks; returns the number dropped.
pub fn shrink_all(want: usize) -> usize {
    let list: Vec<Arc<dyn Shrink>> = {
        let mut l = SHRINKERS.lock();
        l.retain(|w| w.strong_count() > 0);
        l.iter().filter_map(Weak::upgrade).collect()
    };
    list.iter().map(|s| s.shrink(want)).sum()
}

/// Frames that are free or parked where the kernel can account for them: free frames, pooled
/// kernel stacks, the block caches and tmpfs file data. Leak checks compare this before and
/// after a workload (the caches and tmpfs may grow or shrink behind their back).
#[cfg(any(feature = "selftest", feature = "hwtest"))]
pub fn free_or_held() -> usize {
    // `usage` leaves out a cache that is busy (say, being flushed right now), which would make
    // all of its frames look lost. Wait until every one of them answers.
    let list: Vec<Arc<dyn Shrink>> = SHRINKERS.lock().iter().filter_map(Weak::upgrade).collect();
    let cached = loop {
        if let Some(n) = list.iter().try_fold(0, |n, s| s.usage().map(|u| n + u.0)) {
            break n;
        }
        crate::sched::yield_now();
    };
    crate::pmm::free_frames() + crate::kstack::frames_held() + cached + crate::vfs::tmpfs::frames()
}

/// Total (cached, dirty) blocks over all volumes.
pub fn usage() -> (usize, usize) {
    let list: Vec<Arc<dyn Shrink>> = SHRINKERS.lock().iter().filter_map(Weak::upgrade).collect();
    list.iter().filter_map(|s| s.usage()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
}
