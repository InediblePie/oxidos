//! The few C-library symbols LLVM's `libunwind.a` (linked for `panic=unwind`) references.
//! std on rustos has no libc, so they are provided here: allocation over the Rust allocator,
//! no-op stdio/getenv, and `dl_iterate_phdr`/`dladdr` (forwarded to the interpreter when one ran).
#![allow(non_upper_case_globals)]

use crate::alloc::{Layout, alloc, dealloc};
use super::abi;
use crate::ffi::{c_char, c_int, c_void};

const HDR: usize = 16;

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    let Ok(layout) = Layout::from_size_align(size + HDR, 16) else { return crate::ptr::null_mut() };
    // SAFETY: non-zero size; the header stores the total size for `free`.
    unsafe {
        let p = alloc(layout);
        if p.is_null() {
            return p as *mut c_void;
        }
        (p as *mut usize).write(size + HDR);
        p.add(HDR) as *mut c_void
    }
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` came from `malloc` above, so a size header precedes it.
    unsafe {
        let base = (p as *mut u8).sub(HDR);
        let total = (base as *const usize).read();
        dealloc(base, Layout::from_size_align_unchecked(total, 16));
    }
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub extern "C" fn abort() -> ! {
    super::abort_internal()
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub extern "C" fn getenv(_name: *const c_char) -> *const c_char {
    crate::ptr::null()
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub static mut stderr: *mut c_void = crate::ptr::null_mut();

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub extern "C" fn fprintf(_f: *mut c_void, _fmt: *const c_char) -> c_int {
    0
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub extern "C" fn fflush(_f: *mut c_void) -> c_int {
    0
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub extern "C" fn snprintf(_buf: *mut c_char, _n: usize, _fmt: *const c_char) -> c_int {
    0
}

/// For unwinders: every loaded object (the interpreter's list when one ran, else this program).
#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn dl_iterate_phdr(cb: super::dynlink::DlIterateCallback, data: *mut u8) -> c_int {
    // SAFETY: forwarded; the view describes this process.
    unsafe { super::dynlink::iterate_phdr(&super::call::start_view(), cb, data) }
}

/// `dladdr`: the interpreter's when one ran (static programs have no symbol tables to search).
#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn dladdr(addr: *const c_void, info: *mut super::dynlink::DlInfo) -> c_int {
    // SAFETY: the interpreter stays mapped; the arguments are forwarded unchanged.
    unsafe {
        match super::dynlink::interp_symbol(&super::call::start_view(), b"dladdr") {
            Some(f) => {
                let f: unsafe extern "C" fn(*const c_void, *mut super::dynlink::DlInfo) -> c_int = crate::mem::transmute(f);
                f(addr, info)
            }
            None => 0,
        }
    }
}

// ---- pthread_rwlock for libunwind's FDE cache (it is built thread-safe) ----------------------
// Same layout as rlibc's `pthread_rwlock_t` (`{ unsigned state; unsigned pad; }`, initialiser
// all zero), so either implementation may serve a program that links both; rlibc's strong
// definitions win when `libc.a` is linked. `state`: bit 31 = writer, low bits = reader count.

#[repr(C)]
pub struct RwLock {
    state: crate::sync::atomic::AtomicU32,
    _pad: u32,
}

const WRITER: u32 = 1 << 31;

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn pthread_rwlock_rdlock(l: *mut RwLock) -> c_int {
    use crate::sync::atomic::Ordering::*;
    // SAFETY: the caller passes a valid lock.
    let st = unsafe { &(*l).state };
    loop {
        let s = st.load(Relaxed);
        if s & WRITER == 0 {
            if st.compare_exchange_weak(s, s + 1, Acquire, Relaxed).is_ok() {
                return 0;
            }
        } else {
            let _ = super::call::futex_wait(st.as_ptr(), s, abi::FUTEX_NO_TIMEOUT);
        }
    }
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn pthread_rwlock_wrlock(l: *mut RwLock) -> c_int {
    use crate::sync::atomic::Ordering::*;
    // SAFETY: the caller passes a valid lock.
    let st = unsafe { &(*l).state };
    loop {
        match st.compare_exchange_weak(0, WRITER, Acquire, Relaxed) {
            Ok(_) => return 0,
            Err(0) => {}
            Err(s) => {
                let _ = super::call::futex_wait(st.as_ptr(), s, abi::FUTEX_NO_TIMEOUT);
            }
        }
    }
}

#[unsafe(no_mangle)]
#[linkage = "weak"]
pub unsafe extern "C" fn pthread_rwlock_unlock(l: *mut RwLock) -> c_int {
    use crate::sync::atomic::Ordering::*;
    // SAFETY: the caller holds the lock.
    let st = unsafe { &(*l).state };
    if st.load(Relaxed) & WRITER != 0 {
        st.store(0, Release);
    } else {
        st.fetch_sub(1, Release);
    }
    super::call::futex_wake(st.as_ptr(), u64::MAX);
    0
}
