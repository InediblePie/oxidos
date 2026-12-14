//! `<string.h>`. `memcpy`/`memmove`/`memset`/`memcmp`/`bcmp` come from `compiler_builtins`
//! (exported by the same object); everything else is here.
use crate::alloc::malloc;
use core::ffi::{c_char, c_int, c_void};

unsafe extern "C" {
    /// Assembly (mem.rs): a Rust loop would be compiled into a call to itself.
    pub fn strlen(s: *const c_char) -> usize;
}

unsafe fn len(s: *const c_char) -> usize {
    // SAFETY: NUL-terminated per the C contract.
    unsafe { strlen(s) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strnlen(s: *const c_char, max: usize) -> usize {
    let mut n = 0;
    // SAFETY: reads stop at NUL or `max`.
    while n < max && unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcmp(a: *const c_char, b: *const c_char) -> c_int {
    let mut i = 0;
    // SAFETY: NUL-terminated strings.
    unsafe {
        loop {
            let (x, y) = (*a.add(i) as u8, *b.add(i) as u8);
            if x != y || x == 0 {
                return x as c_int - y as c_int;
            }
            i += 1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: reads stop at NUL or `n`.
    unsafe {
        for i in 0..n {
            let (x, y) = (*a.add(i) as u8, *b.add(i) as u8);
            if x != y || x == 0 {
                return x as c_int - y as c_int;
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcpy(d: *mut c_char, s: *const c_char) -> *mut c_char {
    // SAFETY: `d` has room for the string per the C contract.
    unsafe { core::ptr::copy_nonoverlapping(s, d, len(s) + 1) };
    d
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncpy(d: *mut c_char, s: *const c_char, n: usize) -> *mut c_char {
    // SAFETY: writes exactly `n` bytes, padding with NULs.
    unsafe {
        let l = strnlen(s, n);
        core::ptr::copy_nonoverlapping(s, d, l);
        core::ptr::write_bytes(d.add(l), 0, n - l);
    }
    d
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcat(d: *mut c_char, s: *const c_char) -> *mut c_char {
    // SAFETY: `d` has room for both strings.
    unsafe { strcpy(d.add(len(d)), s) };
    d
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncat(d: *mut c_char, s: *const c_char, n: usize) -> *mut c_char {
    // SAFETY: appends at most `n` bytes plus a NUL.
    unsafe {
        let end = d.add(len(d));
        let l = strnlen(s, n);
        core::ptr::copy_nonoverlapping(s, end, l);
        *end.add(l) = 0;
    }
    d
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strchr(s: *const c_char, c: c_int) -> *mut c_char {
    let c = c as c_char;
    let mut p = s;
    // SAFETY: NUL-terminated; the terminator itself can match.
    unsafe {
        loop {
            if *p == c {
                return p as *mut c_char;
            }
            if *p == 0 {
                return core::ptr::null_mut();
            }
            p = p.add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strrchr(s: *const c_char, c: c_int) -> *mut c_char {
    let c = c as c_char;
    let mut found = core::ptr::null_mut();
    let mut p = s;
    // SAFETY: NUL-terminated.
    unsafe {
        loop {
            if *p == c {
                found = p as *mut c_char;
            }
            if *p == 0 {
                return found;
            }
            p = p.add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strstr(h: *const c_char, n: *const c_char) -> *mut c_char {
    // SAFETY: NUL-terminated strings.
    unsafe {
        let nl = len(n);
        if nl == 0 {
            return h as *mut c_char;
        }
        let hl = len(h);
        let mut i = 0;
        while i + nl <= hl {
            if strncmp(h.add(i), n, nl) == 0 {
                return h.add(i) as *mut c_char;
            }
            i += 1;
        }
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strdup(s: *const c_char) -> *mut c_char {
    // SAFETY: allocates and copies len+1 bytes.
    unsafe {
        let l = len(s) + 1;
        let p = malloc(l) as *mut c_char;
        if !p.is_null() {
            core::ptr::copy_nonoverlapping(s, p, l);
        }
        p
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmem(h: *const c_void, hl: usize, n: *const c_void, nl: usize) -> *mut c_void {
    if nl == 0 {
        return h as *mut c_void;
    }
    // SAFETY: the caller's lengths describe both buffers.
    let (hay, needle) = unsafe { (core::slice::from_raw_parts(h as *const u8, hl), core::slice::from_raw_parts(n as *const u8, nl)) };
    hay.windows(nl).position(|w| w == needle).map_or(core::ptr::null_mut(), |i| hay[i..].as_ptr() as *mut c_void)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memchr(s: *const c_void, c: c_int, n: usize) -> *mut c_void {
    // SAFETY: reads at most `n` bytes.
    unsafe {
        for i in 0..n {
            if *(s as *const u8).add(i) == c as u8 {
                return (s as *const u8).add(i) as *mut c_void;
            }
        }
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strspn(s: *const c_char, set: *const c_char) -> usize {
    let mut n = 0;
    // SAFETY: NUL-terminated strings.
    unsafe {
        while *s.add(n) != 0 && !strchr(set, *s.add(n) as c_int).is_null() {
            n += 1;
        }
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcspn(s: *const c_char, set: *const c_char) -> usize {
    let mut n = 0;
    // SAFETY: NUL-terminated strings.
    unsafe {
        while *s.add(n) != 0 && strchr(set, *s.add(n) as c_int).is_null() {
            n += 1;
        }
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strerror(e: c_int) -> *const c_char {
    let s: &'static [u8] = match abi::Errno::from_code(-(e as i64)) {
        Some(abi::Errno::Perm) => b"operation not permitted\0",
        Some(abi::Errno::NoEnt) => b"no such file or directory\0",
        Some(abi::Errno::Intr) => b"interrupted\0",
        Some(abi::Errno::Io) => b"I/O error\0",
        Some(abi::Errno::BadF) => b"bad file descriptor\0",
        Some(abi::Errno::Again) => b"try again\0",
        Some(abi::Errno::NoMem) => b"out of memory\0",
        Some(abi::Errno::Acces) => b"permission denied\0",
        Some(abi::Errno::Exist) => b"file exists\0",
        Some(abi::Errno::NotDir) => b"not a directory\0",
        Some(abi::Errno::IsDir) => b"is a directory\0",
        Some(abi::Errno::Inval) => b"invalid argument\0",
        Some(abi::Errno::NoSpc) => b"no space left on device\0",
        Some(abi::Errno::Pipe) => b"broken pipe\0",
        Some(abi::Errno::Range) => b"result out of range\0",
        Some(abi::Errno::NoSys) => b"function not implemented\0",
        Some(abi::Errno::NotEmpty) => b"directory not empty\0",
        Some(abi::Errno::TimedOut) => b"operation timed out\0",
        Some(abi::Errno::NotSock) => b"not a socket\0",
        Some(abi::Errno::DestAddrReq) => b"destination address required\0",
        Some(abi::Errno::MsgSize) => b"message too long\0",
        Some(abi::Errno::OpNotSupp) => b"operation not supported\0",
        Some(abi::Errno::AddrInUse) => b"address already in use\0",
        Some(abi::Errno::AddrNotAvail) => b"address not available\0",
        Some(abi::Errno::NetUnreach) => b"network is unreachable\0",
        Some(abi::Errno::ConnAborted) => b"connection aborted\0",
        Some(abi::Errno::ConnReset) => b"connection reset by peer\0",
        Some(abi::Errno::IsConn) => b"already connected\0",
        Some(abi::Errno::NotConn) => b"not connected\0",
        Some(abi::Errno::ConnRefused) => b"connection refused\0",
        Some(abi::Errno::HostUnreach) => b"host is unreachable\0",
        Some(abi::Errno::Already) => b"operation already in progress\0",
        Some(abi::Errno::InProgress) => b"operation now in progress\0",
        Some(_) => b"error\0",
        None if e == 0 => b"success\0",
        None => b"unknown error\0",
    };
    s.as_ptr() as *const c_char
}

/// XSI `strerror_r`: copies the message, `ERANGE` if it does not fit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strerror_r(e: c_int, buf: *mut c_char, len: usize) -> c_int {
    // SAFETY: `strerror` returns a NUL-terminated static string; `buf` has `len` bytes.
    unsafe {
        let msg = strerror(e);
        let n = strlen(msg);
        if len == 0 {
            return 34;
        }
        let m = n.min(len - 1);
        core::ptr::copy_nonoverlapping(msg, buf, m);
        *buf.add(m) = 0;
        if m < n { 34 } else { 0 }
    }
}
