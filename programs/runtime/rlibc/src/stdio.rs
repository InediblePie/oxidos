//! `<stdio.h>`: buffered `FILE` streams over handles and the `printf` family.
//! No floating point (the library is soft-float) and no `scanf`.
use crate::alloc::{calloc, free};
use crate::sys::{self, Spin, call, set_errno};
use abi::sys as nr;
use core::ffi::{VaList, c_char, c_int, c_long, c_void};
use core::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

const BUFSZ: usize = 1024;
const F_EOF: u32 = 1;
const F_ERR: u32 = 2;
const F_LINE: u32 = 4;
const F_UNBUF: u32 = 8;
const F_READ: u32 = 16;
const F_WRITE: u32 = 32;
const F_STATIC: u32 = 64;

#[repr(C)]
pub struct FILE {
    fd: c_int,
    flags: u32,
    /// Bytes waiting to be written.
    wlen: usize,
    /// Read window inside `buf`.
    rpos: usize,
    rlen: usize,
    /// Child process of a `popen` stream (0 = none).
    pub(crate) pid: c_int,
    buf: [u8; BUFSZ],
}

const fn file(fd: c_int, flags: u32) -> FILE {
    FILE { fd, flags: flags | F_STATIC, wlen: 0, rpos: 0, rlen: 0, pid: 0, buf: [0; BUFSZ] }
}

static mut STDIN_F: FILE = file(0, F_READ);
static mut STDOUT_F: FILE = file(1, F_WRITE | F_LINE);
static mut STDERR_F: FILE = file(2, F_WRITE | F_UNBUF);

#[unsafe(no_mangle)]
pub static mut stdin: *mut FILE = &raw mut STDIN_F;
#[unsafe(no_mangle)]
pub static mut stdout: *mut FILE = &raw mut STDOUT_F;
#[unsafe(no_mangle)]
pub static mut stderr: *mut FILE = &raw mut STDERR_F;

const MAX_OPEN: usize = 64;
static OPEN_LOCK: Spin = Spin::new();
static mut OPEN: [*mut FILE; MAX_OPEN] = [core::ptr::null_mut(); MAX_OPEN];

unsafe fn flush(f: *mut FILE) -> c_int {
    // SAFETY: `f` is a live FILE.
    unsafe {
        let f = &mut *f;
        let mut off = 0;
        while off < f.wlen {
            let n = call(nr::WRITE, [f.fd as u64, f.buf.as_ptr().add(off) as u64, (f.wlen - off) as u64, 0, 0, 0]);
            if n <= 0 {
                f.flags |= F_ERR;
                f.wlen = 0;
                return -1;
            }
            off += n as usize;
        }
        f.wlen = 0;
    }
    0
}

pub fn flush_all() {
    // SAFETY: the standard streams and every registered stream are live FILEs.
    unsafe {
        for f in [stdout, stderr] {
            flush(f);
        }
        OPEN_LOCK.lock();
        for &f in OPEN.iter() {
            if !f.is_null() {
                flush(f);
            }
        }
        OPEN_LOCK.unlock();
    }
}

unsafe fn put(f: *mut FILE, mut b: &[u8]) -> usize {
    let total = b.len();
    // SAFETY: `f` is a live FILE.
    unsafe {
        let fr = &mut *f;
        if fr.rlen != 0 {
            fr.rpos = 0;
            fr.rlen = 0;
        }
        if fr.flags & F_UNBUF != 0 {
            if !sys::write_all(fr.fd as u32, b) {
                fr.flags |= F_ERR;
                return 0;
            }
            return total;
        }
        while !b.is_empty() {
            let room = BUFSZ - fr.wlen;
            let k = room.min(b.len());
            fr.buf[fr.wlen..fr.wlen + k].copy_from_slice(&b[..k]);
            fr.wlen += k;
            b = &b[k..];
            if fr.wlen == BUFSZ && flush(f) != 0 {
                return total - b.len();
            }
        }
        if fr.flags & F_LINE != 0 && fr.wlen > 0 && fr.buf[..fr.wlen].contains(&b'\n') && flush(f) != 0 {
            return 0;
        }
    }
    total
}

/// Fill the read buffer; false at end of file or error.
unsafe fn fill(f: *mut FILE) -> bool {
    // SAFETY: `f` is a live FILE.
    unsafe {
        let fr = &mut *f;
        if fr.wlen != 0 {
            flush(f);
        }
        if fr.rpos < fr.rlen {
            return true;
        }
        fr.rpos = 0;
        fr.rlen = 0;
        let n = call(nr::READ, [fr.fd as u64, fr.buf.as_mut_ptr() as u64, BUFSZ as u64, 0, 0, 0]);
        if n < 0 {
            fr.flags |= F_ERR;
            return false;
        }
        if n == 0 {
            fr.flags |= F_EOF;
            return false;
        }
        fr.rlen = n as usize;
        true
    }
}

// ---- opening and closing ---------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE {
    // SAFETY: C strings.
    unsafe {
        let m = core::slice::from_raw_parts(mode as *const u8, dynlink::c_len(mode as *const u8));
        let plus = m.contains(&b'+');
        let (mut flags, fflags) = match m.first() {
            Some(b'r') => (abi::open::READ | if plus { abi::open::WRITE } else { 0 }, F_READ | if plus { F_WRITE } else { 0 }),
            Some(b'w') => (abi::open::WRITE | abi::open::CREATE | abi::open::TRUNC | if plus { abi::open::READ } else { 0 }, F_WRITE | if plus { F_READ } else { 0 }),
            Some(b'a') => (abi::open::WRITE | abi::open::CREATE | abi::open::APPEND | if plus { abi::open::READ } else { 0 }, F_WRITE | if plus { F_READ } else { 0 }),
            _ => {
                set_errno(22);
                return core::ptr::null_mut();
            }
        };
        if m.contains(&b'x') {
            flags |= abi::open::EXCL;
        }
        let l = dynlink::c_len(path as *const u8);
        let fd = call(nr::OPEN, [path as u64, l as u64, flags as u64, 0, 0, 0]);
        if fd < 0 {
            return core::ptr::null_mut();
        }
        let f = calloc(1, core::mem::size_of::<FILE>()) as *mut FILE;
        if f.is_null() {
            call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
            return f;
        }
        (*f).fd = fd as c_int;
        (*f).flags = fflags;
        OPEN_LOCK.lock();
        match OPEN.iter().position(|p| p.is_null()) {
            Some(i) => OPEN[i] = f,
            None => {} // more than MAX_OPEN streams: still works, just not flushed at exit
        }
        OPEN_LOCK.unlock();
        f
    }
}

/// Wrap an existing handle in a stream.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fdopen(fd: c_int, mode: *const c_char) -> *mut FILE {
    // SAFETY: C string.
    unsafe {
        let plus = crate::string::strchr(mode, b'+' as c_int);
        let fflags = match *mode as u8 {
            b'r' => F_READ | if plus.is_null() { 0 } else { F_WRITE },
            b'w' | b'a' => F_WRITE | if plus.is_null() { 0 } else { F_READ },
            _ => {
                set_errno(22);
                return core::ptr::null_mut();
            }
        };
        let f = calloc(1, core::mem::size_of::<FILE>()) as *mut FILE;
        if f.is_null() {
            return f;
        }
        (*f).fd = fd;
        (*f).flags = fflags;
        OPEN_LOCK.lock();
        if let Some(i) = OPEN.iter().position(|p| p.is_null()) {
            OPEN[i] = f;
        }
        OPEN_LOCK.unlock();
        f
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fclose(f: *mut FILE) -> c_int {
    // SAFETY: `f` came from fopen (or is a standard stream).
    unsafe {
        let mut r = flush(f);
        if call(nr::CLOSE, [(*f).fd as u64, 0, 0, 0, 0, 0]) != 0 {
            r = -1;
        }
        OPEN_LOCK.lock();
        for p in OPEN.iter_mut() {
            if *p == f {
                *p = core::ptr::null_mut();
            }
        }
        OPEN_LOCK.unlock();
        if (*f).flags & F_STATIC == 0 {
            free(f as *mut c_void);
        }
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fflush(f: *mut FILE) -> c_int {
    if f.is_null() {
        flush_all();
        return 0;
    }
    // SAFETY: live FILE.
    unsafe { flush(f) }
}

// ---- character and block I/O -----------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fwrite(p: *const c_void, size: usize, n: usize, f: *mut FILE) -> usize {
    let total = size.saturating_mul(n);
    if total == 0 {
        return 0;
    }
    // SAFETY: the caller guarantees `size * n` readable bytes.
    let done = unsafe { put(f, core::slice::from_raw_parts(p as *const u8, total)) };
    done / size
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fread(p: *mut c_void, size: usize, n: usize, f: *mut FILE) -> usize {
    let total = size.saturating_mul(n);
    let mut got = 0;
    // SAFETY: the caller guarantees `size * n` writable bytes.
    unsafe {
        while got < total && fill(f) {
            let fr = &mut *f;
            let k = (fr.rlen - fr.rpos).min(total - got);
            core::ptr::copy_nonoverlapping(fr.buf.as_ptr().add(fr.rpos), (p as *mut u8).add(got), k);
            fr.rpos += k;
            got += k;
        }
    }
    if size == 0 { 0 } else { got / size }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputc(c: c_int, f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    if unsafe { put(f, &[c as u8]) } == 1 { c as u8 as c_int } else { -1 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putc(c: c_int, f: *mut FILE) -> c_int {
    unsafe { fputc(c, f) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putchar(c: c_int) -> c_int {
    unsafe { fputc(c, stdout) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputs(s: *const c_char, f: *mut FILE) -> c_int {
    // SAFETY: C string.
    unsafe { if put(f, core::slice::from_raw_parts(s as *const u8, dynlink::c_len(s as *const u8))) > 0 || *s == 0 { 1 } else { -1 } }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn puts(s: *const c_char) -> c_int {
    // SAFETY: standard output is live.
    unsafe {
        if fputs(s, stdout) < 0 || put(stdout, b"\n") != 1 {
            return -1;
        }
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetc(f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    unsafe {
        if !fill(f) {
            return -1;
        }
        let fr = &mut *f;
        let c = fr.buf[fr.rpos];
        fr.rpos += 1;
        c as c_int
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getc(f: *mut FILE) -> c_int {
    unsafe { fgetc(f) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getchar() -> c_int {
    unsafe { fgetc(stdin) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ungetc(c: c_int, f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    unsafe {
        let fr = &mut *f;
        if c == -1 || fr.rpos == 0 {
            return -1;
        }
        fr.rpos -= 1;
        fr.buf[fr.rpos] = c as u8;
        fr.flags &= !F_EOF;
        c
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgets(s: *mut c_char, n: c_int, f: *mut FILE) -> *mut c_char {
    if n <= 0 {
        return core::ptr::null_mut();
    }
    let mut i = 0usize;
    // SAFETY: writes at most n bytes including the NUL.
    unsafe {
        while i + 1 < n as usize {
            let c = fgetc(f);
            if c < 0 {
                break;
            }
            *s.add(i) = c as c_char;
            i += 1;
            if c == b'\n' as c_int {
                break;
            }
        }
        if i == 0 {
            return core::ptr::null_mut();
        }
        *s.add(i) = 0;
    }
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn feof(f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    unsafe { ((*f).flags & F_EOF != 0) as c_int }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferror(f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    unsafe { ((*f).flags & F_ERR != 0) as c_int }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearerr(f: *mut FILE) {
    // SAFETY: live FILE.
    unsafe { (*f).flags &= !(F_EOF | F_ERR) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fileno(f: *mut FILE) -> c_int {
    // SAFETY: live FILE.
    unsafe { (*f).fd }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setvbuf(_f: *mut FILE, _buf: *mut c_char, _mode: c_int, _size: usize) -> c_int {
    0
}

/// Buffering is fixed (see `setvbuf`), so there is nothing to change.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setbuf(_f: *mut FILE, _buf: *mut c_char) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fseek(f: *mut FILE, off: c_long, whence: c_int) -> c_int {
    // SAFETY: live FILE.
    unsafe {
        flush(f);
        let fr = &mut *f;
        // The kernel's position is ahead of ours by the unread bytes.
        let adj = if whence == 1 { off - (fr.rlen - fr.rpos) as c_long } else { off };
        fr.rpos = 0;
        fr.rlen = 0;
        fr.flags &= !F_EOF;
        if call(nr::SEEK, [fr.fd as u64, adj as u64, whence as u64, 0, 0, 0]) < 0 { -1 } else { 0 }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftell(f: *mut FILE) -> c_long {
    // SAFETY: live FILE.
    unsafe {
        flush(f);
        let fr = &*f;
        let pos = call(nr::SEEK, [fr.fd as u64, 0, 1, 0, 0, 0]);
        if pos < 0 { -1 } else { pos as c_long - (fr.rlen - fr.rpos) as c_long }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fseeko(f: *mut FILE, off: i64, whence: c_int) -> c_int {
    // SAFETY: live FILE.
    unsafe { fseek(f, off as c_long, whence) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftello(f: *mut FILE) -> i64 {
    // SAFETY: live FILE.
    unsafe { ftell(f) as i64 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rewind(f: *mut FILE) {
    unsafe { fseek(f, 0, 0) };
    unsafe { clearerr(f) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    unsafe { crate::unistd::unlink(path) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn perror(s: *const c_char) {
    // SAFETY: C strings; stderr is unbuffered.
    unsafe {
        if !s.is_null() && *s != 0 {
            fputs(s, stderr);
            put(stderr, b": ");
        }
        fputs(crate::string::strerror(sys::errno()), stderr);
        put(stderr, b"\n");
    }
}

/// Write raw bytes to stderr (for library diagnostics).
pub unsafe fn fprintf_str(b: &[u8]) {
    // SAFETY: stderr is live.
    unsafe { put(stderr, b) };
}

// ---- printf ---------------------------------------------------------------------------

fn fill_with(out: &mut dyn FnMut(&[u8]), byte: u8, mut n: usize) {
    let pad = [byte; 16];
    while n > 0 {
        let k = n.min(16);
        out(&pad[..k]);
        n -= k;
    }
}

/// Core formatter: calls `out` with pieces of the result and returns the total length.
///
/// # Safety
/// `fmt` must be a valid C string and `ap` must supply arguments matching it.
pub unsafe fn format(out: &mut dyn FnMut(&[u8]), fmt: *const c_char, ap: &mut VaList<'_>) -> c_int {
    let mut total = 0usize;
    let mut p = fmt as *const u8;
    // SAFETY: the format string is NUL-terminated; arguments follow the conversions.
    unsafe {
        loop {
            if *p == 0 {
                break;
            }
            if *p != b'%' {
                let start = p;
                while *p != 0 && *p != b'%' {
                    p = p.add(1);
                }
                let run = core::slice::from_raw_parts(start, p.offset_from(start) as usize);
                out(run);
                total += run.len();
                continue;
            }
            p = p.add(1);
            let (mut left, mut plus, mut space, mut alt, mut zero) = (false, false, false, false, false);
            loop {
                match *p {
                    b'-' => left = true,
                    b'+' => plus = true,
                    b' ' => space = true,
                    b'#' => alt = true,
                    b'0' => zero = true,
                    _ => break,
                }
                p = p.add(1);
            }
            let mut width = 0usize;
            if *p == b'*' {
                let w: c_int = ap.next_arg();
                if w < 0 {
                    left = true;
                }
                width = w.unsigned_abs() as usize;
                p = p.add(1);
            } else {
                while (*p).is_ascii_digit() {
                    width = width * 10 + (*p - b'0') as usize;
                    p = p.add(1);
                }
            }
            let mut prec: Option<usize> = None;
            if *p == b'.' {
                p = p.add(1);
                let mut v = 0usize;
                if *p == b'*' {
                    let a: c_int = ap.next_arg();
                    prec = if a >= 0 { Some(a as usize) } else { None };
                    p = p.add(1);
                } else {
                    while (*p).is_ascii_digit() {
                        v = v * 10 + (*p - b'0') as usize;
                        p = p.add(1);
                    }
                    prec = Some(v);
                }
            }
            // Length modifier: 0 = int, 1 = 64-bit (l, ll, z, j, t), 2 = short, 3 = char.
            let mut len = 0;
            loop {
                match *p {
                    b'l' | b'z' | b'j' | b't' | b'q' => len = 1,
                    b'h' => len = if len == 2 { 3 } else { 2 },
                    b'L' => {}
                    _ => break,
                }
                p = p.add(1);
            }
            let conv = *p;
            if conv == 0 {
                break;
            }
            p = p.add(1);
            let mut digits = [0u8; 24];
            match conv {
                b'%' => {
                    out(b"%");
                    total += 1;
                }
                b'c' => {
                    let c = ap.next_arg::<c_int>() as u8;
                    let pad = width.saturating_sub(1);
                    if !left {
                        fill_with(out, b' ', pad);
                    }
                    out(&[c]);
                    if left {
                        fill_with(out, b' ', pad);
                    }
                    total += 1 + pad;
                }
                b's' => {
                    let s = ap.next_arg::<*const c_char>();
                    let bytes: &[u8] = if s.is_null() {
                        b"(null)"
                    } else {
                        let l = crate::string::strnlen(s, prec.unwrap_or(usize::MAX));
                        core::slice::from_raw_parts(s as *const u8, l)
                    };
                    let bytes = if s.is_null() { &bytes[..prec.unwrap_or(6).min(6)] } else { bytes };
                    let pad = width.saturating_sub(bytes.len());
                    if !left {
                        fill_with(out, b' ', pad);
                    }
                    out(bytes);
                    if left {
                        fill_with(out, b' ', pad);
                    }
                    total += bytes.len() + pad;
                }
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                    let signed = matches!(conv, b'd' | b'i');
                    let (mag, neg): (u64, bool) = if conv == b'p' {
                        (ap.next_arg::<*const c_void>() as usize as u64, false)
                    } else if signed {
                        let v: i64 = match len {
                            1 => ap.next_arg::<i64>(),
                            2 => ap.next_arg::<c_int>() as i16 as i64,
                            3 => ap.next_arg::<c_int>() as i8 as i64,
                            _ => ap.next_arg::<c_int>() as i64,
                        };
                        (v.unsigned_abs(), v < 0)
                    } else {
                        let v: u64 = match len {
                            1 => ap.next_arg::<u64>(),
                            2 => ap.next_arg::<u32>() as u16 as u64,
                            3 => ap.next_arg::<u32>() as u8 as u64,
                            _ => ap.next_arg::<u32>() as u64,
                        };
                        (v, false)
                    };
                    let (base, upper) = match conv {
                        b'x' | b'p' => (16u64, false),
                        b'X' => (16, true),
                        b'o' => (8, false),
                        _ => (10, false),
                    };
                    let mut i = digits.len();
                    let mut v = mag;
                    while v > 0 {
                        i -= 1;
                        let d = (v % base) as u8;
                        digits[i] = if d < 10 { b'0' + d } else if upper { b'A' + d - 10 } else { b'a' + d - 10 };
                        v /= base;
                    }
                    if mag == 0 {
                        i -= 1;
                        digits[i] = b'0';
                    }
                    let mut ds = &digits[i..];
                    if conv == b'p' && mag == 0 {
                        ds = b"(nil)";
                    }
                    // `0` precision with value 0 prints nothing.
                    if prec == Some(0) && mag == 0 && conv != b'p' {
                        ds = b"";
                    }
                    let zeros_prec = prec.map_or(0, |pr| pr.saturating_sub(ds.len()));
                    let prefix: &[u8] = if conv == b'p' && mag != 0 || (alt && mag != 0 && conv == b'x') {
                        b"0x"
                    } else if alt && mag != 0 && conv == b'X' {
                        b"0X"
                    } else if neg {
                        b"-"
                    } else if signed && plus {
                        b"+"
                    } else if signed && space {
                        b" "
                    } else if alt && conv == b'o' && zeros_prec == 0 && ds.first() != Some(&b'0') {
                        b"0"
                    } else {
                        b""
                    };
                    let body = prefix.len() + zeros_prec + ds.len();
                    let pad = width.saturating_sub(body);
                    let zero_pad = zero && !left && prec.is_none();
                    if !left && !zero_pad {
                        fill_with(out, b' ', pad);
                    }
                    out(prefix);
                    if zero_pad {
                        fill_with(out, b'0', pad);
                    }
                    fill_with(out, b'0', zeros_prec);
                    out(ds);
                    if left {
                        fill_with(out, b' ', pad);
                    }
                    total += body + pad;
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                    let v = ap.next_arg::<f64>();
                    let upper = conv.is_ascii_uppercase();
                    let neg = v.is_sign_negative();
                    let sign: &[u8] = if neg { b"-" } else if plus { b"+" } else if space { b" " } else { b"" };
                    let mut buf = [0u8; cfloat::RENDER_BUF];
                    let (text, numeric): (&[u8], bool) = if v.is_nan() {
                        (if upper { b"NAN" } else { b"nan" }, false)
                    } else if v.is_infinite() {
                        (if upper { b"INF" } else { b"inf" }, false)
                    } else {
                        let n = cfloat::render(&mut buf, conv.to_ascii_lowercase(), v, prec.unwrap_or(6), alt, upper);
                        (&buf[..n], true)
                    };
                    let body = sign.len() + text.len();
                    let pad = width.saturating_sub(body);
                    let zero_pad = zero && !left && numeric;
                    if !left && !zero_pad {
                        fill_with(out, b' ', pad);
                    }
                    out(sign);
                    if zero_pad {
                        fill_with(out, b'0', pad);
                    }
                    out(text);
                    if left {
                        fill_with(out, b' ', pad);
                    }
                    total += body + pad;
                }
                other => {
                    out(&[b'%', other]);
                    total += 2;
                }
            }
        }
    }
    total as c_int
}

struct BufSink {
    buf: *mut u8,
    cap: usize,
    pos: usize,
}

impl BufSink {
    fn push(&mut self, b: &[u8]) {
        for &c in b {
            if self.pos < self.cap {
                // SAFETY: pos < cap, the caller's buffer.
                unsafe { *self.buf.add(self.pos) = c };
            }
            self.pos += 1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsnprintf(buf: *mut c_char, n: usize, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    // Keep one byte for the NUL.
    let mut s = BufSink { buf: buf as *mut u8, cap: n.saturating_sub(1), pos: 0 };
    // SAFETY: per the C contract.
    let r = unsafe { format(&mut |b| s.push(b), fmt, &mut ap) };
    if n > 0 {
        // SAFETY: pos clamped to cap = n - 1.
        unsafe { *buf.add(s.pos.min(n - 1)) = 0 };
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn snprintf(buf: *mut c_char, n: usize, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vsnprintf(buf, n, fmt, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsprintf(buf: *mut c_char, fmt: *const c_char, ap: VaList<'_>) -> c_int {
    unsafe { vsnprintf(buf, usize::MAX, fmt, ap) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sprintf(buf: *mut c_char, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vsnprintf(buf, usize::MAX, fmt, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vfprintf(f: *mut FILE, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    // SAFETY: per the C contract.
    unsafe { format(&mut |b| { put(f, b); }, fmt, &mut ap) }
}

// ---- syslog.h ----------------------------------------------------------------------------------
// There is no system log: a message is one line on standard error.

static LOG_IDENT: AtomicPtr<c_char> = AtomicPtr::new(core::ptr::null_mut());
static LOG_MASKED: AtomicI32 = AtomicI32::new(0xff);

#[unsafe(no_mangle)]
pub extern "C" fn openlog(ident: *const c_char, _option: c_int, _facility: c_int) {
    LOG_IDENT.store(ident as *mut c_char, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn closelog() {
    LOG_IDENT.store(core::ptr::null_mut(), Ordering::Relaxed);
}

/// Returns the old mask; a zero `mask` changes nothing.
#[unsafe(no_mangle)]
pub extern "C" fn setlogmask(mask: c_int) -> c_int {
    if mask == 0 { LOG_MASKED.load(Ordering::Relaxed) } else { LOG_MASKED.swap(mask, Ordering::Relaxed) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsyslog(priority: c_int, fmt: *const c_char, mut ap: VaList<'_>) {
    if LOG_MASKED.load(Ordering::Relaxed) & (1 << (priority & 7)) == 0 {
        return;
    }
    // One buffer and one write, so that lines of different processes do not mix.
    let mut line = [0u8; 1024];
    let mut n = 0;
    let mut add = |bytes: &[u8]| {
        let take = bytes.len().min(line.len() - 1 - n);
        line[n..n + take].copy_from_slice(&bytes[..take]);
        n += take;
    };
    let ident = LOG_IDENT.load(Ordering::Relaxed);
    if !ident.is_null() {
        // SAFETY: the string `openlog` was given, which the caller keeps alive.
        add(unsafe { core::slice::from_raw_parts(ident as *const u8, crate::string::strlen(ident)) });
        add(b": ");
    }
    // SAFETY: per the C contract.
    unsafe { format(&mut add, fmt, &mut ap) };
    if line[..n].last() != Some(&b'\n') {
        line[n] = b'\n';
        n += 1;
    }
    // SAFETY: `n` bytes of the buffer.
    unsafe { crate::unistd::write(2, line.as_ptr() as *const c_void, n) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn syslog(priority: c_int, fmt: *const c_char, args: ...) {
    // SAFETY: per the C contract.
    unsafe { vsyslog(priority, fmt, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fprintf(f: *mut FILE, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vfprintf(f, fmt, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vprintf(fmt: *const c_char, ap: VaList<'_>) -> c_int {
    unsafe { vfprintf(stdout, fmt, ap) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn printf(fmt: *const c_char, args: ...) -> c_int {
    unsafe { vfprintf(stdout, fmt, args) }
}

/// `fork` support, see `alloc::atfork_lock`.
pub fn atfork_lock() {
    OPEN_LOCK.lock();
}
pub fn atfork_unlock() {
    OPEN_LOCK.unlock();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vasprintf(out: *mut *mut c_char, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    // SAFETY: per the C contract; the list is copied so it can be walked twice.
    unsafe {
        let n = vsnprintf(core::ptr::null_mut(), 0, fmt, ap.clone());
        if n < 0 {
            return -1;
        }
        let buf = crate::alloc::malloc(n as usize + 1) as *mut c_char;
        if buf.is_null() {
            return -1;
        }
        vsnprintf(buf, n as usize + 1, fmt, ap);
        *out = buf;
        n
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asprintf(out: *mut *mut c_char, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vasprintf(out, fmt, args) }
}
