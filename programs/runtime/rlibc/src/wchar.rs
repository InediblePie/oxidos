//! Wide and multibyte characters. The only locale is "C.UTF-8": `wchar_t` is a Unicode scalar
//! value, multibyte strings are UTF-8, and `isw*` classify ASCII only.
use core::ffi::{c_char, c_int, c_void};

pub type WChar = i32;
pub type WInt = u32;
const WEOF: WInt = u32::MAX;

#[repr(C)]
pub struct MbState {
    state: u32,
    wch: u32,
}

/// Decode one UTF-8 scalar from the start of `b`: `(value, length)`; `None` if invalid.
pub fn utf8_len(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    let (len, min, init) = match first {
        0..=0x7f => return Some((first as u32, 1)),
        0xc2..=0xdf => (2, 0x80, (first & 0x1f) as u32),
        0xe0..=0xef => (3, 0x800, (first & 0x0f) as u32),
        0xf0..=0xf4 => (4, 0x10000, (first & 0x07) as u32),
        _ => return None,
    };
    if b.len() < len {
        return None;
    }
    let mut v = init;
    for &c in &b[1..len] {
        if c & 0xc0 != 0x80 {
            return None;
        }
        v = v << 6 | (c & 0x3f) as u32;
    }
    (v >= min && v <= 0x10ffff && !(0xd800..=0xdfff).contains(&v)).then_some((v, len))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcslen(s: *const WChar) -> usize {
    let mut n = 0;
    // SAFETY: NUL-terminated by contract.
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmemcpy(d: *mut WChar, s: *const WChar, n: usize) -> *mut WChar {
    unsafe { core::ptr::copy_nonoverlapping(s, d, n) };
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmemmove(d: *mut WChar, s: *const WChar, n: usize) -> *mut WChar {
    unsafe { core::ptr::copy(s, d, n) };
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmemset(d: *mut WChar, c: WChar, n: usize) -> *mut WChar {
    for i in 0..n {
        unsafe { *d.add(i) = c };
    }
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmemcmp(a: *const WChar, b: *const WChar, n: usize) -> c_int {
    for i in 0..n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x != y {
            return if x < y { -1 } else { 1 };
        }
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmemchr(s: *const WChar, c: WChar, n: usize) -> *mut WChar {
    for i in 0..n {
        if unsafe { *s.add(i) } == c {
            return unsafe { s.add(i) as *mut WChar };
        }
    }
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsncmp(a: *const WChar, b: *const WChar, n: usize) -> c_int {
    for i in 0..n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x != y {
            return if x < y { -1 } else { 1 };
        }
        if x == 0 {
            break;
        }
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcscmp(a: *const WChar, b: *const WChar) -> c_int {
    unsafe { wcsncmp(a, b, usize::MAX) }
}

#[unsafe(no_mangle)]
pub extern "C" fn mbsinit(st: *const MbState) -> c_int {
    // SAFETY: null or a valid state.
    (st.is_null() || unsafe { (*st).state } == 0) as c_int
}

/// Stateless: a character is only converted when all its bytes are given at once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrtowc(pwc: *mut WChar, s: *const c_char, n: usize, _st: *mut MbState) -> usize {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller provides `n` readable bytes.
    let b = unsafe { core::slice::from_raw_parts(s as *const u8, n.min(4)) };
    match utf8_len(b) {
        Some((v, l)) => {
            if !pwc.is_null() {
                unsafe { *pwc = v as WChar };
            }
            if v == 0 { 0 } else { l }
        }
        None => {
            // Incomplete (all bytes valid so far) vs invalid.
            let incomplete = !b.is_empty() && n < 4 && (b[0] >= 0xc2 && b[0] <= 0xf4) && b[1..].iter().all(|c| c & 0xc0 == 0x80);
            crate::sys::set_errno(if incomplete { 0 } else { 84 }); // EILSEQ
            if incomplete { usize::MAX - 1 } else { usize::MAX }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrlen(s: *const c_char, n: usize, st: *mut MbState) -> usize {
    unsafe { mbrtowc(core::ptr::null_mut(), s, n, st) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcrtomb(s: *mut c_char, wc: WChar, _st: *mut MbState) -> usize {
    if s.is_null() {
        return 1;
    }
    let Some(ch) = char::from_u32(wc as u32) else {
        crate::sys::set_errno(84);
        return usize::MAX;
    };
    let mut tmp = [0u8; 4];
    let enc = ch.encode_utf8(&mut tmp);
    // SAFETY: the caller's buffer holds at least MB_CUR_MAX (4) bytes.
    unsafe { core::ptr::copy_nonoverlapping(enc.as_ptr(), s as *mut u8, enc.len()) };
    enc.len()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbsrtowcs(dst: *mut WChar, src: *mut *const c_char, len: usize, _st: *mut MbState) -> usize {
    // SAFETY: `*src` is a NUL-terminated string.
    unsafe {
        let mut p = *src as *const u8;
        let mut n = 0;
        loop {
            let rest = core::slice::from_raw_parts(p, 4.min(crate::string::strlen(p as *const c_char) + 1));
            let Some((v, l)) = utf8_len(rest) else {
                crate::sys::set_errno(84);
                return usize::MAX;
            };
            if v == 0 {
                if !dst.is_null() {
                    *dst.add(n) = 0;
                    *src = core::ptr::null();
                }
                return n;
            }
            if !dst.is_null() {
                if n == len {
                    *src = p as *const c_char;
                    return n;
                }
                *dst.add(n) = v as WChar;
            }
            n += 1;
            p = p.add(l);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsrtombs(dst: *mut c_char, src: *mut *const WChar, len: usize, _st: *mut MbState) -> usize {
    // SAFETY: `*src` is a NUL-terminated wide string.
    unsafe {
        let mut p = *src;
        let mut n = 0;
        loop {
            let wc = *p;
            let Some(ch) = char::from_u32(wc as u32) else {
                crate::sys::set_errno(84);
                return usize::MAX;
            };
            let mut tmp = [0u8; 4];
            let enc = ch.encode_utf8(&mut tmp);
            if !dst.is_null() {
                if n + enc.len() > len {
                    *src = p;
                    return n;
                }
                core::ptr::copy_nonoverlapping(enc.as_ptr(), dst.add(n) as *mut u8, enc.len());
            }
            if wc == 0 {
                if !dst.is_null() {
                    *src = core::ptr::null();
                }
                return n;
            }
            n += enc.len();
            p = p.add(1);
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn btowc(c: c_int) -> WInt {
    if (0..0x80).contains(&c) { c as WInt } else { WEOF }
}
#[unsafe(no_mangle)]
pub extern "C" fn wctob(c: WInt) -> c_int {
    if c < 0x80 { c as c_int } else { -1 }
}

macro_rules! isw {
    ($($name:ident => $f:expr),*) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(c: WInt) -> c_int {
            (c < 0x80 && ($f)(c as u8)) as c_int
        }
    )*};
}
isw! {
    iswalpha => |c: u8| c.is_ascii_alphabetic(), iswdigit => |c: u8| c.is_ascii_digit(),
    iswspace => |c: u8| c == b' ' || (9..=13).contains(&c), iswupper => |c: u8| c.is_ascii_uppercase(),
    iswlower => |c: u8| c.is_ascii_lowercase(), iswalnum => |c: u8| c.is_ascii_alphanumeric(),
    iswpunct => |c: u8| c.is_ascii_punctuation(), iswprint => |c: u8| (0x20..0x7f).contains(&c),
    iswcntrl => |c: u8| c < 0x20 || c == 0x7f, iswxdigit => |c: u8| c.is_ascii_hexdigit()
}
#[unsafe(no_mangle)]
pub extern "C" fn towupper(c: WInt) -> WInt {
    if c < 0x80 { (c as u8).to_ascii_uppercase() as WInt } else { c }
}
#[unsafe(no_mangle)]
pub extern "C" fn towlower(c: WInt) -> WInt {
    if c < 0x80 { (c as u8).to_ascii_lowercase() as WInt } else { c }
}

// ---- bounded conversions, wide strto*, wcsftime, wide stdio ---------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbsnrtowcs(dst: *mut WChar, src: *mut *const c_char, nms: usize, len: usize, _st: *mut MbState) -> usize {
    // SAFETY: `*src` holds `nms` readable bytes or a NUL-terminated string, whichever is shorter.
    unsafe {
        let mut p = *src as *const u8;
        let end = p.add(nms);
        let mut n = 0;
        loop {
            if p >= end {
                if !dst.is_null() {
                    *src = p as *const c_char;
                }
                return n;
            }
            let avail = ((end as usize) - (p as usize)).min(4);
            let Some((v, l)) = utf8_len(core::slice::from_raw_parts(p, avail)) else {
                crate::sys::set_errno(84);
                return usize::MAX;
            };
            if v == 0 {
                if !dst.is_null() {
                    *dst.add(n) = 0;
                    *src = core::ptr::null();
                }
                return n;
            }
            if !dst.is_null() {
                if n == len {
                    *src = p as *const c_char;
                    return n;
                }
                *dst.add(n) = v as WChar;
            }
            n += 1;
            p = p.add(l);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsnrtombs(dst: *mut c_char, src: *mut *const WChar, nwc: usize, len: usize, _st: *mut MbState) -> usize {
    // SAFETY: `*src` holds `nwc` readable wide characters or a NUL-terminated string.
    unsafe {
        let mut p = *src;
        let mut used = 0usize;
        let mut n = 0;
        loop {
            if used >= nwc {
                if !dst.is_null() {
                    *src = p;
                }
                return n;
            }
            let wc = *p;
            let Some(ch) = char::from_u32(wc as u32) else {
                crate::sys::set_errno(84);
                return usize::MAX;
            };
            let mut tmp = [0u8; 4];
            let enc = ch.encode_utf8(&mut tmp);
            if !dst.is_null() {
                if n + enc.len() > len {
                    *src = p;
                    return n;
                }
                core::ptr::copy_nonoverlapping(enc.as_ptr(), dst.add(n) as *mut u8, enc.len());
            }
            if wc == 0 {
                if !dst.is_null() {
                    *src = core::ptr::null();
                }
                return n;
            }
            n += enc.len();
            p = p.add(1);
            used += 1;
        }
    }
}

/// Copy the ASCII prefix of a wide string (up to 255 chars) into `buf`; returns its length.
unsafe fn ascii_prefix(s: *const WChar, buf: &mut [u8; 256]) -> usize {
    let mut n = 0;
    // SAFETY: NUL-terminated wide string.
    unsafe {
        while n < 255 {
            let c = *s.add(n);
            if c <= 0 || c >= 0x80 {
                break;
            }
            buf[n] = c as u8;
            n += 1;
        }
    }
    buf[n] = 0;
    n
}

macro_rules! wcsto {
    ($($name:ident => $narrow:path, $ret:ty $(, $base:ident)?);* $(;)?) => {$(
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(s: *const WChar, end: *mut *mut WChar $(, $base: c_int)?) -> $ret {
            let mut buf = [0u8; 256];
            // SAFETY: caller's wide string; `buf` is NUL-terminated by `ascii_prefix`.
            unsafe {
                ascii_prefix(s, &mut buf);
                let mut e: *mut c_char = core::ptr::null_mut();
                let v = $narrow(buf.as_ptr() as *const c_char, &mut e $(, $base)?);
                if !end.is_null() {
                    *end = s.add(e as usize - buf.as_ptr() as usize) as *mut WChar;
                }
                v as $ret
            }
        }
    )*};
}
wcsto! {
    wcstod => crate::util::strtod, f64;
    wcstol => crate::stdlib::strtol, i64, base;
    wcstoll => crate::stdlib::strtoll, i64, base;
    wcstoul => crate::stdlib::strtoul, u64, base;
    wcstoull => crate::stdlib::strtoull, u64, base;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcstof(s: *const WChar, end: *mut *mut WChar) -> f32 {
    // SAFETY: as wcstod.
    unsafe { wcstod(s, end) as f32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcstold(s: *const WChar, end: *mut *mut WChar) -> f64 {
    // long double is approximated by double (see docs/SELFHOST.md)
    // SAFETY: as wcstod.
    unsafe { wcstod(s, end) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsftime(out: *mut WChar, cap: usize, fmt: *const WChar, t: *const c_void) -> usize {
    // SAFETY: caller's buffers; conversions go through fixed-size narrow buffers.
    unsafe {
        let mut nf = [0u8; 256];
        let mut src = fmt;
        if wcsrtombs(nf.as_mut_ptr() as *mut c_char, &mut src, 255, core::ptr::null_mut()) == usize::MAX {
            return 0;
        }
        let mut res = [0u8; 1024];
        let n = crate::time::strftime(res.as_mut_ptr() as *mut c_char, 1024, nf.as_ptr() as *const c_char, t as *const _);
        if n == 0 || n + 1 > cap {
            return 0;
        }
        res[n] = 0;
        let mut p = res.as_ptr() as *const c_char;
        mbsrtowcs(out, &mut p, cap - 1, core::ptr::null_mut());
        *out.add(n) = 0;
        n
    }
}

use crate::stdio::{FILE, fgetc, fputc, ungetc};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetwc(f: *mut FILE) -> WInt {
    // SAFETY: live FILE.
    unsafe {
        let b0 = fgetc(f);
        if b0 < 0 {
            return WEOF;
        }
        let need = match b0 as u8 {
            0..=0x7f => 0,
            0xc2..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf4 => 3,
            _ => return WEOF,
        };
        let mut b = [b0 as u8, 0, 0, 0];
        for i in 0..need {
            let c = fgetc(f);
            if c < 0 {
                return WEOF;
            }
            b[1 + i] = c as u8;
        }
        match utf8_len(&b[..need + 1]) {
            Some((v, _)) => v,
            None => WEOF,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getwc(f: *mut FILE) -> WInt {
    unsafe { fgetwc(f) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputwc(wc: WChar, f: *mut FILE) -> WInt {
    let Some(ch) = char::from_u32(wc as u32) else { return WEOF };
    let mut tmp = [0u8; 4];
    for &b in ch.encode_utf8(&mut tmp).as_bytes() {
        // SAFETY: live FILE.
        if unsafe { fputc(b as c_int, f) } < 0 {
            return WEOF;
        }
    }
    wc as WInt
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn putwc(wc: WChar, f: *mut FILE) -> WInt {
    unsafe { fputwc(wc, f) }
}
/// Only ASCII can be pushed back (the stream keeps a single byte of push-back).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ungetwc(wc: WInt, f: *mut FILE) -> WInt {
    // SAFETY: live FILE.
    if wc < 0x80 && unsafe { ungetc(wc as c_int, f) } >= 0 { wc } else { WEOF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbtowc(pwc: *mut WChar, s: *const c_char, n: usize) -> c_int {
    if s.is_null() {
        return 0; // stateless encoding
    }
    // SAFETY: caller's string of at least `n` bytes.
    let r = unsafe { mbrtowc(pwc, s, n, core::ptr::null_mut()) };
    if r == usize::MAX || r == usize::MAX - 1 { -1 } else { r as c_int }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wctomb(s: *mut c_char, wc: WChar) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller's buffer holds MB_CUR_MAX bytes.
    let r = unsafe { wcrtomb(s, wc, core::ptr::null_mut()) };
    if r == usize::MAX { -1 } else { r as c_int }
}

/// `vswprintf`: the format is narrowed (UTF-8) and formatted by `vsnprintf`; `%s` arguments
/// are therefore narrow strings and `%ls` is not interpreted specially.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vswprintf(out: *mut WChar, cap: usize, fmt: *const WChar, ap: core::ffi::VaList<'_>) -> c_int {
    // SAFETY: caller's buffers.
    unsafe {
        let mut nf = [0u8; 256];
        let mut src = fmt;
        if wcsrtombs(nf.as_mut_ptr() as *mut c_char, &mut src, 255, core::ptr::null_mut()) == usize::MAX {
            return -1;
        }
        let mut res = [0u8; 1024];
        let n = crate::stdio::vsnprintf(res.as_mut_ptr() as *mut c_char, 1024, nf.as_ptr() as *const c_char, ap);
        if n < 0 || n as usize + 1 > cap {
            return -1;
        }
        let mut p = res.as_ptr() as *const c_char;
        mbsrtowcs(out, &mut p, cap - 1, core::ptr::null_mut());
        n
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn swprintf(out: *mut WChar, cap: usize, fmt: *const WChar, args: ...) -> c_int {
    unsafe { vswprintf(out, cap, fmt, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbstowcs(dst: *mut WChar, src: *const c_char, len: usize) -> usize {
    let mut p = src;
    // SAFETY: standard contract; `p` is a local copy of the string pointer.
    unsafe { mbsrtowcs(dst, &mut p, len, core::ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcstombs(dst: *mut c_char, src: *const WChar, len: usize) -> usize {
    let mut p = src;
    // SAFETY: standard contract; `p` is a local copy of the string pointer.
    unsafe { wcsrtombs(dst, &mut p, len, core::ptr::null_mut()) }
}
