//! `malloc` & co.: power-of-two size classes carved from 64 KiB chunks, large blocks mapped
//! directly. Every block has a 16-byte header, so payloads are 16-byte aligned.
use crate::sys::{self, Spin};
use core::ffi::c_void;

const HDR: usize = 16;
const CLASSES: usize = 12; // payloads 16 << 0 ..= 16 << 11 (32 KiB)
const LARGE: u64 = 1 << 63;
/// Header tag of an over-aligned block: the second header word holds the original pointer.
const ALIGNED: u64 = 1 << 62;
const CHUNK: usize = 64 * 1024;

static LOCK: Spin = Spin::new();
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
        let p = sys::map(total);
        if p.is_null() {
            sys::set_errno(12);
            return p as *mut c_void;
        }
        // SAFETY: fresh mapping of `total` bytes.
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
            sys::unmap(hdr, (tag & !LARGE) as usize);
            return;
        }
        LOCK.lock();
        let c = tag as usize;
        (p as *mut *mut u8).write(FREE[c]);
        FREE[c] = p as *mut u8;
        LOCK.unlock();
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
