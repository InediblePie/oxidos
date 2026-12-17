//! `malloc` & co.: power-of-two size classes carved from 64 KiB chunks, large blocks mapped
//! directly. Every block has a 16-byte header, so payloads are 16-byte aligned.
//!
//! Freed large blocks are kept for the next request of about their size: programs that make and
//! drop a picture for every frame would otherwise unmap it (which interrupts the other CPUs to
//! forget the pages) and take a page fault on each page of the next one.
use crate::sys::{self, Spin};
use core::ffi::c_void;

const HDR: usize = 16;
const CLASSES: usize = 12; // payloads 16 << 0 ..= 16 << 11 (32 KiB)
const LARGE: u64 = 1 << 63;
/// Header tag of an over-aligned block: the second header word holds the original pointer.
const ALIGNED: u64 = 1 << 62;
const CHUNK: usize = 64 * 1024;

/// Large blocks kept: at most this many, this much in all, and none bigger than `LARGEST_KEPT`.
const KEPT_BLOCKS: usize = 32;
const KEPT_BYTES: usize = 64 << 20;
const LARGEST_KEPT: usize = 16 << 20;

/// The kept blocks, the one freed longest ago first.
struct Kept {
    blocks: [(usize, usize); KEPT_BLOCKS],
    count: usize,
    bytes: usize,
}

impl Kept {
    /// The smallest block of at least `total` bytes that does not waste more than a quarter.
    fn take(&mut self, total: usize) -> Option<(*mut u8, usize)> {
        let fits = |len: usize| len >= total && len - total <= total / 4;
        let i = (0..self.count).filter(|&i| fits(self.blocks[i].1)).min_by_key(|&i| self.blocks[i].1)?;
        Some(self.remove(i))
    }

    fn remove(&mut self, i: usize) -> (*mut u8, usize) {
        let (address, len) = self.blocks[i];
        self.blocks.copy_within(i + 1..self.count, i);
        self.count -= 1;
        self.bytes -= len;
        (address as *mut u8, len)
    }
}

static LOCK: Spin = Spin::new();
static mut KEPT: Kept = Kept { blocks: [(0, 0); KEPT_BLOCKS], count: 0, bytes: 0 };
static mut FREE: [*mut u8; CLASSES] = [core::ptr::null_mut(); CLASSES];

fn class_for(size: usize) -> Option<usize> {
    (0..CLASSES).find(|&i| (16usize << i) >= size)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    let size = size.max(1);
    let Some(c) = class_for(size) else {
        let Some(total) = size.checked_add(HDR).map(|t| t.next_multiple_of(4096)) else {
            sys::set_errno(12);
            return core::ptr::null_mut();
        };
        LOCK.lock();
        // SAFETY: the lock serialises access to KEPT.
        let kept = unsafe { (*&raw mut KEPT).take(total) };
        LOCK.unlock();
        let (p, total) = match kept {
            Some(block) => block,
            None => (sys::map(total), total),
        };
        if p.is_null() {
            sys::set_errno(12);
            return p as *mut c_void;
        }
        // SAFETY: a mapping of `total` bytes that nothing else refers to.
        unsafe { (p as *mut u64).write(total as u64 | LARGE) };
        return unsafe { p.add(HDR) } as *mut c_void;
    };
    LOCK.lock();
    // SAFETY: the lock serialises access to FREE; blocks are inside mappings we own.
    let r = unsafe {
        if FREE[c].is_null() {
            let stride = (16usize << c) + HDR;
            let len = CHUNK.max(stride).next_multiple_of(4096);
            let base = sys::map(len);
            if !base.is_null() {
                for i in 0..len / stride {
                    let blk = base.add(i * stride);
                    (blk as *mut u64).write(c as u64);
                    let payload = blk.add(HDR);
                    (payload as *mut *mut u8).write(FREE[c]);
                    FREE[c] = payload;
                }
            }
        }
        let p = FREE[c];
        if !p.is_null() {
            FREE[c] = (p as *mut *mut u8).read();
        }
        p
    };
    LOCK.unlock();
    if r.is_null() {
        sys::set_errno(12);
    }
    r as *mut c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` came from malloc, so a header precedes it.
    unsafe {
        let hdr = (p as *mut u8).sub(HDR);
        let tag = (hdr as *const u64).read();
        if tag & ALIGNED != 0 {
            free((hdr.add(8) as *const *mut c_void).read());
            return;
        }
        if tag & LARGE != 0 {
            release(hdr, (tag & !LARGE) as usize);
            return;
        }
        LOCK.lock();
        let c = tag as usize;
        (p as *mut *mut u8).write(FREE[c]);
        FREE[c] = p as *mut u8;
        LOCK.unlock();
    }
}

/// Keep a large block for later, making room by unmapping the ones freed longest ago.
///
/// # Safety
/// `block` is a whole mapping of `len` bytes from `malloc` that nothing refers to any more.
unsafe fn release(block: *mut u8, len: usize) {
    if len > LARGEST_KEPT {
        // SAFETY: as promised by the caller.
        unsafe { sys::unmap(block, len) };
        return;
    }
    loop {
        LOCK.lock();
        // SAFETY: the lock serialises access to KEPT.
        let kept = unsafe { &mut *&raw mut KEPT };
        if kept.count < KEPT_BLOCKS && kept.bytes + len <= KEPT_BYTES {
            kept.blocks[kept.count] = (block as usize, len);
            kept.count += 1;
            kept.bytes += len;
            LOCK.unlock();
            return;
        }
        let (old, old_len) = kept.remove(0);
        LOCK.unlock();
        // Not under the lock: unmapping is a system call.
        // SAFETY: it was kept here, so nothing else refers to it.
        unsafe { sys::unmap(old, old_len) };
    }
}

unsafe fn usable(p: *mut c_void) -> usize {
    // SAFETY: header precedes every block.
    let tag = unsafe { ((p as *mut u8).sub(HDR) as *const u64).read() };
    if tag & ALIGNED != 0 {
        // SAFETY: an aligned block's header holds the original pointer.
        let orig = unsafe { (((p as *mut u8).sub(HDR)).add(8) as *const *mut c_void).read() };
        return unsafe { usable(orig) } - (p as usize - orig as usize);
    }
    if tag & LARGE != 0 { (tag & !LARGE) as usize - HDR } else { 16usize << tag }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn calloc(n: usize, size: usize) -> *mut c_void {
    let Some(total) = n.checked_mul(size) else {
        sys::set_errno(12);
        return core::ptr::null_mut();
    };
    // SAFETY: malloc'd block of at least `total` bytes.
    unsafe {
        let p = malloc(total);
        if !p.is_null() {
            core::ptr::write_bytes(p as *mut u8, 0, total);
        }
        p
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: standard realloc contract.
    unsafe {
        if p.is_null() {
            return malloc(size);
        }
        if size == 0 {
            free(p);
            return core::ptr::null_mut();
        }
        let old = usable(p);
        if size <= old {
            return p;
        }
        let n = malloc(size);
        if !n.is_null() {
            core::ptr::copy_nonoverlapping(p as *const u8, n as *mut u8, old);
            free(p);
        }
        n
    }
}

/// Any power-of-two alignment: over-allocates and leaves a header pointing at the original.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_memalign(out: *mut *mut c_void, align: usize, size: usize) -> i32 {
    if !align.is_power_of_two() || align < core::mem::size_of::<usize>() {
        return 22;
    }
    // SAFETY: `out` is a valid pointer per the contract.
    unsafe {
        let p = aligned_alloc(align, size);
        if p.is_null() {
            return 12;
        }
        out.write(p);
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn aligned_alloc(align: usize, size: usize) -> *mut c_void {
    if !align.is_power_of_two() {
        sys::set_errno(22);
        return core::ptr::null_mut();
    }
    // SAFETY: malloc'd blocks; the aligned pointer and its header stay inside the block.
    unsafe {
        if align <= 16 {
            return malloc(size);
        }
        let Some(total) = size.checked_add(align + HDR) else {
            sys::set_errno(12);
            return core::ptr::null_mut();
        };
        let raw = malloc(total);
        if raw.is_null() {
            return raw;
        }
        let aligned = (raw as usize + HDR).next_multiple_of(align) as *mut u8;
        let hdr = aligned.sub(HDR);
        (hdr as *mut u64).write(ALIGNED);
        (hdr.add(8) as *mut *mut c_void).write(raw);
        aligned as *mut c_void
    }
}

/// `fork` support: hold the heap lock across the fork so the child never inherits it locked
/// (or the free lists half-updated by another thread).
pub fn atfork_lock() {
    LOCK.lock();
}
pub fn atfork_unlock() {
    LOCK.unlock();
}
