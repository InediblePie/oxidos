//! `<stdlib.h>`: process exit, number conversion, sorting, environment, `rand`.
use crate::sys::{self, Spin};
use core::ffi::{c_char, c_int, c_long, c_ulong, c_void};
use core::sync::atomic::{AtomicU64, Ordering};

// ---- exit -----------------------------------------------------------------------------

static ATEXIT: Spin = Spin::new();

#[derive(Clone, Copy)]
struct Handler {
    f: extern "C" fn(*mut c_void),
    arg: *mut c_void,
    dso: *mut c_void,
}
const MAX_HANDLERS: usize = 1024;
static mut HANDLERS: [Option<Handler>; MAX_HANDLERS] = [None; MAX_HANDLERS];
static mut NHANDLERS: usize = 0;

/// Registers `f(arg)` to run at exit (or when `dso` is finalised), C++ static destructors.
#[unsafe(no_mangle)]
pub extern "C" fn __cxa_atexit(f: extern "C" fn(*mut c_void), arg: *mut c_void, dso: *mut c_void) -> c_int {
    ATEXIT.lock();
    // SAFETY: serialised by the lock.
    let r = unsafe {
        if NHANDLERS == MAX_HANDLERS {
            -1
        } else {
            HANDLERS[NHANDLERS] = Some(Handler { f, arg, dso });
            NHANDLERS += 1;
            0
        }
    };
    ATEXIT.unlock();
    r
}

/// Runs (last registered first) the handlers of `dso`, or all of them if `dso` is null.
#[unsafe(no_mangle)]
pub extern "C" fn __cxa_finalize(dso: *mut c_void) {
    // SAFETY: handlers are registered functions; each is taken out of the table, then run once.
    unsafe {
        loop {
            ATEXIT.lock();
            let mut found = None;
            let mut i = NHANDLERS;
            while i > 0 {
                i -= 1;
                if let Some(h) = HANDLERS[i] {
                    if dso.is_null() || h.dso == dso {
                        HANDLERS[i] = None;
                        found = Some(h);
                        break;
                    }
                }
            }
            ATEXIT.unlock();
            match found {
                Some(h) => (h.f)(h.arg),
                None => break,
            }
        }
    }
}

extern "C" fn call_plain(f: *mut c_void) {
    // SAFETY: `f` was an `extern "C" fn()` passed to `atexit`.
    let f: extern "C" fn() = unsafe { core::mem::transmute(f) };
    f()
}

#[unsafe(no_mangle)]
pub extern "C" fn atexit(f: extern "C" fn()) -> c_int {
    __cxa_atexit(call_plain, f as *mut c_void, core::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub extern "C" fn exit(code: c_int) -> ! {
    __cxa_finalize(core::ptr::null_mut());
    crate::stdio::flush_all();
    sys::exit(code)
}

#[unsafe(no_mangle)]
pub extern "C" fn _exit(code: c_int) -> ! {
    sys::exit(code)
}

#[unsafe(no_mangle)]
pub extern "C" fn _Exit(code: c_int) -> ! {
    sys::exit(code)
}

#[unsafe(no_mangle)]
pub extern "C" fn abort() -> ! {
    crate::stdio::flush_all();
    // `SIGABRT` first, so a handler can say where the program was. Should it return, or the
    // signal be ignored or blocked, the program ends all the same.
    crate::posix::raise(6);
    crate::posix::signal(6, 0);
    crate::posix::raise(6);
    sys::exit(134)
}

// ---- numbers --------------------------------------------------------------------------

fn digit(c: u8) -> Option<u32> {
    (c as char).to_digit(36)
}

/// Shared by all `strto*`: returns (magnitude, negative, overflow, end).
unsafe fn parse(s: *const c_char, mut base: c_int) -> (u64, bool, bool, *const c_char) {
    let mut p = s as *const u8;
    // SAFETY: NUL-terminated input.
    unsafe {
        while matches!(*p, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
            p = p.add(1);
        }
        let neg = *p == b'-';
        if matches!(*p, b'-' | b'+') {
            p = p.add(1);
        }
        if (base == 0 || base == 16) && *p == b'0' && matches!(*p.add(1), b'x' | b'X') && digit(*p.add(2)).is_some_and(|d| d < 16) {
            p = p.add(2);
            base = 16;
        } else if base == 0 {
            base = if *p == b'0' { 8 } else { 10 };
        }
        let (mut v, mut overflow, mut any) = (0u64, false, false);
        while let Some(d) = digit(*p).filter(|&d| (d as c_int) < base) {
            match v.checked_mul(base as u64).and_then(|x| x.checked_add(d as u64)) {
                Some(x) => v = x,
                None => overflow = true,
            }
            any = true;
            p = p.add(1);
        }
        (v, neg, overflow, if any { p as *const c_char } else { s })
    }
}

unsafe fn finish_signed(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i64 {
    // SAFETY: as for `parse`; `end` may be NULL.
    unsafe {
        let (v, neg, ovf, e) = parse(s, base);
        if !end.is_null() {
            *end = e as *mut c_char;
        }
        if ovf || (!neg && v > i64::MAX as u64) || (neg && v > 1 << 63) {
            sys::set_errno(34);
            return if neg { i64::MIN } else { i64::MAX };
        }
        if neg { (v as i64).wrapping_neg() } else { v as i64 }
    }
}

unsafe fn finish_unsigned(s: *const c_char, end: *mut *mut c_char, base: c_int) -> u64 {
    // SAFETY: as above.
    unsafe {
        let (v, neg, ovf, e) = parse(s, base);
        if !end.is_null() {
            *end = e as *mut c_char;
        }
        if ovf {
            sys::set_errno(34);
            return u64::MAX;
        }
        if neg { v.wrapping_neg() } else { v }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtol(s: *const c_char, end: *mut *mut c_char, base: c_int) -> c_long {
    unsafe { finish_signed(s, end, base) as c_long }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoll(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i64 {
    unsafe { finish_signed(s, end, base) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoul(s: *const c_char, end: *mut *mut c_char, base: c_int) -> c_ulong {
    unsafe { finish_unsigned(s, end, base) as c_ulong }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoull(s: *const c_char, end: *mut *mut c_char, base: c_int) -> u64 {
    unsafe { finish_unsigned(s, end, base) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn atoi(s: *const c_char) -> c_int {
    unsafe { finish_signed(s, core::ptr::null_mut(), 10) as c_int }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn atol(s: *const c_char) -> c_long {
    unsafe { finish_signed(s, core::ptr::null_mut(), 10) as c_long }
}
#[unsafe(no_mangle)]
pub extern "C" fn abs(x: c_int) -> c_int {
    x.wrapping_abs()
}
#[unsafe(no_mangle)]
pub extern "C" fn labs(x: c_long) -> c_long {
    x.wrapping_abs()
}

// ---- sorting & searching ---------------------------------------------------------------

type Cmp = unsafe extern "C" fn(*const c_void, *const c_void) -> c_int;

unsafe fn swap(a: *mut u8, b: *mut u8, size: usize) {
    for i in 0..size {
        // SAFETY: both elements have `size` bytes.
        unsafe { core::ptr::swap(a.add(i), b.add(i)) };
    }
}

/// Heapsort: in place, no recursion, O(n log n) worst case.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn qsort(base: *mut c_void, n: usize, size: usize, cmp: Cmp) {
    if n < 2 || size == 0 {
        return;
    }
    let b = base as *mut u8;
    // SAFETY: indices stay below `n`.
    unsafe {
        let sift = |mut root: usize, end: usize| {
            loop {
                let mut child = 2 * root + 1;
                if child >= end {
                    break;
                }
                if child + 1 < end && cmp(b.add(child * size) as _, b.add((child + 1) * size) as _) < 0 {
                    child += 1;
                }
                if cmp(b.add(root * size) as _, b.add(child * size) as _) >= 0 {
                    break;
                }
                swap(b.add(root * size), b.add(child * size), size);
                root = child;
            }
        };
        for i in (0..n / 2).rev() {
            sift(i, n);
        }
        for end in (1..n).rev() {
            swap(b, b.add(end * size), size);
            sift(0, end);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bsearch(key: *const c_void, base: *const c_void, n: usize, size: usize, cmp: Cmp) -> *mut c_void {
    let (mut lo, mut hi) = (0usize, n);
    // SAFETY: indices stay below `n`.
    unsafe {
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = (base as *const u8).add(mid * size);
            let c = cmp(key, p as _);
            if c == 0 {
                return p as *mut c_void;
            }
            if c < 0 { hi = mid } else { lo = mid + 1 }
        }
    }
    core::ptr::null_mut()
}

// ---- environment ----------------------------------------------------------------------

#[unsafe(no_mangle)]
pub static mut environ: *mut *mut c_char = core::ptr::null_mut();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getenv(name: *const c_char) -> *mut c_char {
    crate::thread::start_info(); // initialises `environ` if our start-up code did not run
    // SAFETY: `environ` is the NULL-terminated array the kernel passed at start-up.
    unsafe {
        let n = crate::string::strlen(name);
        let mut e = environ;
        while !e.is_null() && !(*e).is_null() {
            if crate::string::strncmp(*e, name, n) == 0 && *(*e).add(n) == b'=' as c_char {
                return (*e).add(n + 1);
            }
            e = e.add(1);
        }
    }
    core::ptr::null_mut()
}

// ---- random numbers ---------------------------------------------------------------------

static SEED: AtomicU64 = AtomicU64::new(1);

#[unsafe(no_mangle)]
pub extern "C" fn srand(seed: u32) {
    SEED.store(seed as u64, Ordering::Relaxed);
}

/// 31-bit result of a 64-bit LCG (Knuth's constants).
#[unsafe(no_mangle)]
pub extern "C" fn rand() -> c_int {
    let x = SEED.load(Ordering::Relaxed).wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    SEED.store(x, Ordering::Relaxed);
    (x >> 33) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoimax(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i64 {
    unsafe { finish_signed(s, end, base) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoumax(s: *const c_char, end: *mut *mut c_char, base: c_int) -> u64 {
    unsafe { finish_unsigned(s, end, base) }
}
#[unsafe(no_mangle)]
pub extern "C" fn imaxabs(v: i64) -> i64 {
    v.wrapping_abs()
}
#[repr(C)]
pub struct ImaxDiv {
    quot: i64,
    rem: i64,
}
#[unsafe(no_mangle)]
pub extern "C" fn imaxdiv(a: i64, b: i64) -> ImaxDiv {
    ImaxDiv { quot: a.wrapping_div(b), rem: a.wrapping_rem(b) }
}

#[repr(C)]
pub struct DivT {
    quot: c_int,
    rem: c_int,
}
#[repr(C)]
pub struct LDivT {
    quot: c_long,
    rem: c_long,
}
#[unsafe(no_mangle)]
pub extern "C" fn div(a: c_int, b: c_int) -> DivT {
    DivT { quot: a.wrapping_div(b), rem: a.wrapping_rem(b) }
}
#[unsafe(no_mangle)]
pub extern "C" fn ldiv(a: c_long, b: c_long) -> LDivT {
    LDivT { quot: a.wrapping_div(b), rem: a.wrapping_rem(b) }
}
#[unsafe(no_mangle)]
pub extern "C" fn lldiv(a: i64, b: i64) -> LDivT {
    LDivT { quot: a.wrapping_div(b), rem: a.wrapping_rem(b) }
}
#[unsafe(no_mangle)]
pub extern "C" fn llabs(x: i64) -> i64 {
    x.wrapping_abs()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn atoll(s: *const c_char) -> i64 {
    unsafe { finish_signed(s, core::ptr::null_mut(), 10) }
}
/// Multibyte characters are UTF-8 (the only locale there is).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mblen(s: *const c_char, n: usize) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller provides `n` readable bytes.
    unsafe { crate::wchar::utf8_len(core::slice::from_raw_parts(s as *const u8, n)).map_or(-1, |(_, l)| if *s == 0 { 0 } else { l as c_int }) }
}
