//! Global allocator: power-of-two size classes carved from `map`ped chunks, with a spinlock.
//! Blocks above `MAX_CLASS` get their own mapping. Small blocks are never returned to the kernel.
use crate::alloc::Layout;
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sys::pal::call;

const MIN_SHIFT: usize = 4; // 16 bytes
const MAX_SHIFT: usize = 15; // 32 KiB
const MAX_CLASS: usize = 1 << MAX_SHIFT;
const PAGE: usize = 4096;
const NCLASS: usize = MAX_SHIFT - MIN_SHIFT + 1;

struct Class {
    free: *mut u8,
    bump: usize,
    end: usize,
}

struct State {
    classes: [Class; NCLASS],
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut STATE: State = State {
    classes: [const { Class { free: crate::ptr::null_mut(), bump: 0, end: 0 } }; NCLASS],
};

fn lock() {
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        call::yield_now();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

/// Size class index for a request, or `None` if it needs a direct mapping.
fn class_of(layout: Layout) -> Option<usize> {
    let want = layout.size().max(layout.align()).max(1 << MIN_SHIFT);
    if want > MAX_CLASS {
        return None;
    }
    Some(want.next_power_of_two().trailing_zeros() as usize - MIN_SHIFT)
}

fn direct_len(layout: Layout) -> usize {
    layout.size().next_multiple_of(PAGE)
}

#[inline]
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    match class_of(layout) {
        Some(c) => unsafe { alloc_class(c) },
        None => {
            if layout.align() > PAGE {
                return crate::ptr::null_mut();
            }
            call::map(direct_len(layout)).unwrap_or(crate::ptr::null_mut())
        }
    }
}

unsafe fn alloc_class(c: usize) -> *mut u8 {
    let size = 1usize << (c + MIN_SHIFT);
    lock();
    // SAFETY: protected by LOCK.
    let st = unsafe { &mut *(&raw mut STATE) };
    let cl = &mut st.classes[c];
    let p = if !cl.free.is_null() {
        let p = cl.free;
        // SAFETY: free blocks store the next pointer in their first word.
        cl.free = unsafe { (p as *mut *mut u8).read() };
        p
    } else {
        if cl.bump + size > cl.end {
            let chunk = (size * 4).max(PAGE);
            match call::map(chunk) {
                Ok(base) => {
                    cl.bump = base as usize;
                    cl.end = cl.bump + chunk;
                }
                Err(_) => {
                    unlock();
                    return crate::ptr::null_mut();
                }
            }
        }
        let p = cl.bump as *mut u8;
        cl.bump += size;
        p
    };
    unlock();
    p
}

#[inline]
pub unsafe fn dealloc(ptr: *mut u8, layout: Layout) {
    match class_of(layout) {
        Some(c) => {
            lock();
            // SAFETY: protected by LOCK; the block is at least 16 bytes.
            unsafe {
                let st = &mut *(&raw mut STATE);
                (ptr as *mut *mut u8).write(st.classes[c].free);
                st.classes[c].free = ptr;
            }
            unlock();
        }
        None => call::unmap(ptr, direct_len(layout)),
    }
}

#[inline]
pub unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees `new_size` with the same alignment is a valid layout.
    let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
    let same = match (class_of(layout), class_of(new_layout)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => direct_len(layout) == direct_len(new_layout),
        _ => false,
    };
    if same {
        return ptr;
    }
    // SAFETY: standard alloc/copy/free sequence.
    unsafe {
        let new = alloc(new_layout);
        if !new.is_null() {
            crate::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
            dealloc(ptr, layout);
        }
        new
    }
}
