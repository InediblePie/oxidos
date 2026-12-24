//! Kernel heap: a fixed virtual window mapped from PMM frames, managed by
//! `linked_list_allocator` (DESIGN.md allows a crate until a slab allocator replaces it).
//! The heap does not grow: `init` sizes it from RAM, and that is the cap. What it holds grows
//! with RAM (cached blocks, tmpfs page indexes, counts of shared frames), so the size does too.

use crate::vmm;
use crate::sync::IrqLock;
use core::alloc::{GlobalAlloc, Layout};
use linked_list_allocator::Heap;
use slab::{PageSource, Slab};
use core::sync::atomic::AtomicU64;
use x86_64::structures::paging::PageTableFlags as F;

pub const HEAP_START: u64 = 0xffff_c000_0000_0000;
/// A sixty-fourth of RAM, within these bounds.
const MIN_SIZE: u64 = 32 * 1024 * 1024;
const MAX_SIZE: u64 = 256 * 1024 * 1024;

/// What `init` mapped.
static SIZE: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap { general: IrqLock::new(Heap::empty()), slab: IrqLock::new(Slab::new(HeapPages)) };

/// Small objects (up to 1 KiB) come from the slab allocator, everything else from the general
/// first-fit heap. Both are IRQ-safe: the scheduler allocates from interrupt context. Lock order:
/// `slab` then `general` (slabs take their pages from the general heap).
struct KernelHeap {
    general: IrqLock<Heap>,
    slab: IrqLock<Slab<HeapPages>>,
}

/// One bit per heap page: set while the page belongs to the slab allocator.
static SLAB_PAGES: [AtomicU64; (MAX_SIZE / 4096 / 64) as usize] = [const { AtomicU64::new(0) }; (MAX_SIZE / 4096 / 64) as usize];

fn mark_slab_page(page: *mut u8, on: bool) {
    let i = (page as u64 - HEAP_START) / 4096;
    let (w, b) = ((i / 64) as usize, 1u64 << (i % 64));
    if on {
        SLAB_PAGES[w].fetch_or(b, core::sync::atomic::Ordering::Relaxed);
    } else {
        SLAB_PAGES[w].fetch_and(!b, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Where slabs get their 4 KiB pages.
struct HeapPages;

// SAFETY: pages are 4096-byte blocks aligned to 4096 from the general heap, owned by the slab until freed.
unsafe impl PageSource for HeapPages {
    fn alloc_page(&mut self) -> *mut u8 {
        let layout = Layout::from_size_align(4096, 4096).unwrap();
        let p = ALLOCATOR.general.lock().allocate_first_fit(layout).map_or(core::ptr::null_mut(), |p| p.as_ptr());
        if !p.is_null() {
            mark_slab_page(p, true);
        }
        p
    }
    fn free_page(&mut self, page: *mut u8) {
        let layout = Layout::from_size_align(4096, 4096).unwrap();
        mark_slab_page(page, false);
        // SAFETY: `page` came from `alloc_page` with this layout.
        unsafe { ALLOCATOR.general.lock().deallocate(core::ptr::NonNull::new_unchecked(page), layout) }
    }
}

// SAFETY: all access to the inner allocators is serialised by IRQ-safe locks.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if Slab::<HeapPages>::handles(layout.size(), layout.align()) {
            // SAFETY: standard contract.
            let p = unsafe { self.slab.lock().alloc(layout.size(), layout.align()) };
            if !p.is_null() {
                return p;
            }
        }
        self.general.lock().allocate_first_fit(layout).map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if Slab::<HeapPages>::handles(layout.size(), layout.align()) && self.owns_slab(ptr) {
            // SAFETY: `ptr` came from `alloc` with the same layout (GlobalAlloc contract).
            unsafe { self.slab.lock().dealloc(ptr, layout.size(), layout.align()) };
            return;
        }
        // SAFETY: as above.
        unsafe { self.general.lock().deallocate(core::ptr::NonNull::new_unchecked(ptr), layout) }
    }
}

impl KernelHeap {
    /// A small allocation can also have come from the general heap (when the slab could not
    /// grow); those are told apart by the slab page header magic.
    fn owns_slab(&self, ptr: *mut u8) -> bool {
        // Slab pages are tracked in `SLAB_PAGES`: a bitmap over the heap window, one bit per page.
        let off = (ptr as u64).wrapping_sub(HEAP_START) / 4096;
        off < SIZE.load(core::sync::atomic::Ordering::Relaxed) / 4096 && SLAB_PAGES[(off / 64) as usize].load(core::sync::atomic::Ordering::Relaxed) & (1 << (off % 64)) != 0
    }
}

pub fn init() {
    let ram = crate::pmm::total_frames() as u64 * 4096;
    let size = (ram / 64).clamp(MIN_SIZE, MAX_SIZE) & !0xF_FFFF;
    SIZE.store(size, core::sync::atomic::Ordering::Relaxed);
    for off in (0..size).step_by(4096) {
        let frame = crate::pmm::alloc_frame().expect("out of memory while mapping kernel heap");
        vmm::map(HEAP_START + off, frame, F::WRITABLE | F::NO_EXECUTE).expect("heap mapping failed");
    }
    // SAFETY: the range was just mapped read/write and is used for nothing else.
    unsafe { ALLOCATOR.general.lock().init(HEAP_START as *mut u8, size as usize) };
    info!("heap: {} MiB at {:#x}", size / (1024 * 1024), HEAP_START);
}

/// Bytes in use by callers: the general heap's usage with the slab pages replaced by the bytes
/// actually allocated from them (so empty slabs kept for reuse do not look like a leak).
pub fn used() -> usize {
    let (pages, allocated) = {
        let s = ALLOCATOR.slab.lock();
        (s.pages(), s.allocated())
    };
    ALLOCATOR.general.lock().used() - pages * 4096 + allocated
}

/// Pages currently owned by the slab allocator.
pub fn slab_pages() -> usize {
    ALLOCATOR.slab.lock().pages()
}
