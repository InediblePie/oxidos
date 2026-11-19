//! `scanf` family: `%d %i %u %x %o %c %s %[set] %f %e %g %p %n %%`, widths, `*`, `h hh l ll z j t`.
use crate::stdio::{FILE, fgetc, ungetc};
use core::ffi::{VaList, c_char, c_double, c_float, c_int, c_void};

/// One character of lookahead over a string or a stream.
trait Src {
    fn peek(&mut self) -> c_int;
    fn bump(&mut self);
}

struct Str {
    p: *const u8,
    pos: usize,
}
impl Src for Str {
    fn peek(&mut self) -> c_int {
        // SAFETY: NUL-terminated input.
        let c = unsafe { *self.p.add(self.pos) };
        if c == 0 { -1 } else { c as c_int }
    }
    fn bump(&mut self) {
        self.pos += 1;
    }
}

struct Stream {
    f: *mut FILE,
    pos: usize,
}
impl Src for Stream {
    fn peek(&mut self) -> c_int {
        // SAFETY: live FILE; push the character back so peek has no side effects.
        unsafe {
            let c = fgetc(self.f);
            if c >= 0 {
                ungetc(c, self.f);
            }
            c
        }
    }
    fn bump(&mut self) {
        // SAFETY: live FILE.
        unsafe { fgetc(self.f) };
        self.pos += 1;
    }
}

fn skip_ws(s: &mut dyn Src) {
    while s.peek() >= 0 && (s.peek() as u8).is_ascii_whitespace() {
        s.bump();
    }
}

/// Collect up to `width` characters accepted by `ok` into `buf`; returns the length.
fn take(s: &mut dyn Src, width: usize, buf: &mut [u8], ok: &mut dyn FnMut(u8, usize) -> bool) -> usize {
    let mut n = 0;
    while n < width && n < buf.len() {
        let c = s.peek();
        if c < 0 || !ok(c as u8, n) {
            break;
        }
        buf[n] = c as u8;
        n += 1;
        s.bump();
    }
    n
}

unsafe fn store_int(ap: &mut VaList<'_>, len: u8, v: i128) {
    // SAFETY: the caller supplied a pointer of the matching type.
    unsafe {
        match len {
            3 => *ap.next_arg::<*mut i8>() = v as i8,
            2 => *ap.next_arg::<*mut i16>() = v as i16,
            1 => *ap.next_arg::<*mut i64>() = v as i64,
            _ => *ap.next_arg::<*mut i32>() = v as i32,
        }
    }
}

unsafe fn scan(s: &mut dyn Src, fmt: *const c_char, ap: &mut VaList<'_>, consumed: &dyn Fn(&mut dyn Src) -> usize) -> c_int {
    let mut p = fmt as *const u8;
    let mut assigned = 0;
    let mut any_input = false;
    // SAFETY: format string and arguments follow the C contract.
    unsafe {
        while *p != 0 {
            let c = *p;
            if c.is_ascii_whitespace() {
                skip_ws(s);
                p = p.add(1);
                continue;
            }
            if c != b'%' {
                if s.peek() != c as c_int {
                    return if s.peek() < 0 && assigned == 0 && !any_input { -1 } else { assigned };
                }
                s.bump();
                any_input = true;
                p = p.add(1);
                continue;
            }
            p = p.add(1);
            let suppress = *p == b'*';
            if suppress {
                p = p.add(1);
            }
            let mut width = 0usize;
            while (*p).is_ascii_digit() {
                width = width * 10 + (*p - b'0') as usize;
                p = p.add(1);
            }
            let width = if width == 0 { usize::MAX } else { width };
            let mut len = 0u8; // 0 int, 1 long/ll/z/j/t, 2 short, 3 char
            loop {
                match *p {
                    b'l' | b'z' | b'j' | b't' | b'q' | b'L' => len = 1,
                    b'h' => len = if len == 2 { 3 } else { 2 },
                    _ => break,
                }
                p = p.add(1);
            }
            let conv = *p;
            if conv == 0 {
                break;
            }
            p = p.add(1);
            if conv == b'%' {
                skip_ws(s);
                if s.peek() != b'%' as c_int {
                    return assigned;
                }
                s.bump();
                continue;
            }
            if conv == b'n' {
                if !suppress {
                    store_int(ap, len, consumed(s) as i128);
                }
                continue;
            }
            if !matches!(conv, b'c' | b'[') {
                skip_ws(s);
            }
            if s.peek() < 0 {
                return if assigned == 0 { -1 } else { assigned };
            }
            any_input = true;
            let mut buf = [0u8; 512];
            match conv {
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                    let mut base = match conv {
                        b'x' | b'X' | b'p' => 16,
                        b'o' => 8,
                        b'i' => 0,
                        _ => 10,
                    };
                    let mut neg = false;
                    let mut w = width;
                    let c0 = s.peek();
                    if c0 == b'-' as c_int || c0 == b'+' as c_int {
                        neg = c0 == b'-' as c_int;
                        s.bump();
                        w = w.saturating_sub(1);
                    }
                    let mut prefix_zero = false;
                    if (base == 0 || base == 16) && s.peek() == b'0' as c_int && w > 0 {
                        s.bump();
                        w -= 1;
                        prefix_zero = true;
                        if (s.peek() == b'x' as c_int || s.peek() == b'X' as c_int) && w > 0 {
                            s.bump();
                            w -= 1;
                            base = 16;
                            prefix_zero = false;
                        } else if base == 0 {
                            base = 8;
                        }
                    }
                    if base == 0 {
                        base = 10;
                    }
                    let n = take(s, w, &mut buf, &mut |c, _| (c as char).to_digit(base).is_some());
                    if n == 0 && !prefix_zero {
                        return assigned;
                    }
                    let mut v: i128 = 0;
                    for &d in &buf[..n] {
                        v = v.wrapping_mul(base as i128).wrapping_add((d as char).to_digit(base).unwrap() as i128);
                    }
                    if neg {
                        v = -v;
                    }
                    if !suppress {
                        if conv == b'p' {
                            *ap.next_arg::<*mut usize>() = v as usize;
                        } else {
                            store_int(ap, len, v);
                        }
                        assigned += 1;
                    }
                }
                b'f' | b'e' | b'E' | b'g' | b'G' | b'a' | b'F' => {
                    let (mut digits, mut dot, mut exp, mut special, mut last) = (false, false, false, false, 0u8);
                    let n = take(s, width.min(buf.len()), &mut buf, &mut |c, i| {
                        let ok = if special {
                            c.is_ascii_alphabetic()
                        } else if matches!(c, b'+' | b'-') {
                            i == 0 || matches!(last, b'e' | b'E')
                        } else if c.is_ascii_digit() {
                            digits = true;
                            true
                        } else if c == b'.' {
                            let ok = !dot && !exp;
                            dot |= ok;
                            ok
                        } else if matches!(c, b'e' | b'E') {
                            let ok = digits && !exp;
                            exp |= ok;
                            ok
                        } else if matches!(c, b'i' | b'I' | b'n' | b'N') && !digits && !dot {
                            special = true;
                            true
                        } else {
                            false
                        };
                        last = c;
                        ok
                    });
                    let (v, used) = cfloat::parse(&buf[..n]);
                    if used == 0 {
                        return assigned;
                    }
                    if !suppress {
                        if len == 1 {
                            *ap.next_arg::<*mut c_double>() = v;
                        } else {
                            *ap.next_arg::<*mut c_float>() = v as c_float;
                        }
                        assigned += 1;
                    }
                }
                b's' => {
                    let dst = if suppress { core::ptr::null_mut() } else { ap.next_arg::<*mut c_char>() };
                    let mut n = 0;
                    while n < width {
                        let ch = s.peek();
                        if ch < 0 || (ch as u8).is_ascii_whitespace() {
                            break;
                        }
                        if !dst.is_null() {
                            *dst.add(n) = ch as c_char;
                        }
                        n += 1;
                        s.bump();
                    }
                    if n == 0 {
                        return assigned;
                    }
                    if !dst.is_null() {
                        *dst.add(n) = 0;
                        assigned += 1;
                    }
                }
                b'c' => {
                    let w = if width == usize::MAX { 1 } else { width };
                    let dst = if suppress { core::ptr::null_mut() } else { ap.next_arg::<*mut c_char>() };
                    for i in 0..w {
                        let ch = s.peek();
                        if ch < 0 {
                            return if assigned == 0 && i == 0 { -1 } else { assigned };
                        }
                        if !dst.is_null() {
                            *dst.add(i) = ch as c_char;
                        }
                        s.bump();
                    }
                    if !dst.is_null() {
                        assigned += 1;
                    }
                }
                b'[' => {
                    let negate = *p == b'^';
                    if negate {
                        p = p.add(1);
                    }
                    let start = p;
                    if *p == b']' {
                        p = p.add(1);
                    }
                    while *p != 0 && *p != b']' {
                        p = p.add(1);
                    }
                    let set = core::slice::from_raw_parts(start, p.offset_from(start) as usize);
                    if *p == b']' {
                        p = p.add(1);
                    }
                    let in_set = |c: u8| -> bool {
                        let mut i = 0;
                        while i < set.len() {
                            if i + 2 < set.len() && set[i + 1] == b'-' {
                                if (set[i]..=set[i + 2]).contains(&c) {
                                    return true;
                                }
                                i += 3;
                            } else {
                                if set[i] == c {
                                    return true;
                                }
                                i += 1;
                            }
                        }
                        false
                    };
                    let dst = if suppress { core::ptr::null_mut() } else { ap.next_arg::<*mut c_char>() };
                    let mut n = 0;
                    while n < width {
                        let ch = s.peek();
                        if ch < 0 || in_set(ch as u8) == negate {
                            break;
                        }
                        if !dst.is_null() {
                            *dst.add(n) = ch as c_char;
                        }
                        n += 1;
                        s.bump();
                    }
                    if n == 0 {
                        return assigned;
                    }
                    if !dst.is_null() {
                        *dst.add(n) = 0;
                        assigned += 1;
                    }
                }
                _ => return assigned,
            }
        }
    }
    assigned
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsscanf(s: *const c_char, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    let mut src = Str { p: s as *const u8, pos: 0 };
    // `%n` needs the position: re-read it through a raw pointer to the source.
    let sp: *const Str = &src;
    // SAFETY: the closure only reads `pos` while `scan` is not mutating it concurrently.
    unsafe { scan(&mut src, fmt, &mut ap, &|_| (*sp).pos) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sscanf(s: *const c_char, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vsscanf(s, fmt, args) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vfscanf(f: *mut FILE, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    let mut src = Stream { f, pos: 0 };
    let sp: *const Stream = &src;
    // SAFETY: as in vsscanf.
    unsafe { scan(&mut src, fmt, &mut ap, &|_| (*sp).pos) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fscanf(f: *mut FILE, fmt: *const c_char, args: ...) -> c_int {
    unsafe { vfscanf(f, fmt, args) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn scanf(fmt: *const c_char, args: ...) -> c_int {
    unsafe { vfscanf(crate::stdio::stdin, fmt, args) }
}
#[allow(dead_code)]
type _V = c_void;
