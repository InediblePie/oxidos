//! User heap: a linked-list allocator that grows by asking the kernel for more pages (`map`).
//! `map` takes a hint (the arena's top), so the arena extends contiguously.

use core::alloc::{GlobalAlloc, Layout};
use linked_list_allocator::Heap;
use spin::Mutex;

struct UserHeap {
    heap: Mutex<Heap>,
}

const CHUNK: usize = 256 * 1024;

#[global_allocator]
static HEAP: UserHeap = UserHeap { heap: Mutex::new(Heap::empty()) };

fn map_chunk(len: usize, hint: usize) -> Option<*mut u8> {
    crate::raw(abi::sys::MAP, [len as u64, (abi::prot::READ | abi::prot::WRITE) as u64, hint as u64, 0, 0, 0])
        .ok()
        .map(|a| a as *mut u8)
}

// SAFETY: access to the inner heap is serialised by the mutex.
unsafe impl GlobalAlloc for UserHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut h = self.heap.lock();
        if let Ok(p) = h.allocate_first_fit(layout) {
            return p.as_ptr();
        }
        // Grow: at least the request (plus slack for alignment/headers), rounded to chunks.
        let want = (layout.size() + layout.align() + 256).max(CHUNK).next_multiple_of(4096);
        let Some(base) = map_chunk(want, if h.size() == 0 { 0 } else { h.top() as usize }) else { return core::ptr::null_mut() };
        if h.size() == 0 {
            // SAFETY: freshly mapped, exclusively ours.
            unsafe { h.init(base, want) };
        } else if h.top() == base {
            // SAFETY: contiguous with the current arena.
            unsafe { h.extend(want) };
        } else {
            return core::ptr::null_mut(); // not contiguous (something else mapped in between)
        }
        h.allocate_first_fit(layout).map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { self.heap.lock().deallocate(core::ptr::NonNull::new_unchecked(ptr), layout) };
    }
}
