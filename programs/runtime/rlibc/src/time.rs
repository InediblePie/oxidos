//! Calendar time in UTC (there is no time-zone database): `gmtime`, `localtime` (= UTC),
//! `mktime`, `timegm`, `strftime`, `gettimeofday`, `clock`.
use crate::sys::{call, set_errno};
use crate::unistd::{clock_gettime, timespec};
use abi::sys as nr;
use core::ffi::{c_char, c_int, c_long};

#[repr(C)]
pub struct tm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
    tm_gmtoff: c_long,
    tm_zone: *const c_char,
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

unsafe fn fill(t: i64, out: *mut tm) -> *mut tm {
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let yday = days - days_from_civil(y, 1, 1);
    // SAFETY: caller's out-pointer.
    unsafe {
        *out = tm {
            tm_sec: (rem % 60) as c_int,
            tm_min: (rem / 60 % 60) as c_int,
            tm_hour: (rem / 3600) as c_int,
            tm_mday: d as c_int,
            tm_mon: (m - 1) as c_int,
            tm_year: (y - 1900) as c_int,
            tm_wday: (days + 4).rem_euclid(7) as c_int,
            tm_yday: yday as c_int,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: c"UTC".as_ptr(),
        };
    }
    out
}

static mut TM_BUF: tm = tm { tm_sec: 0, tm_min: 0, tm_hour: 0, tm_mday: 0, tm_mon: 0, tm_year: 0, tm_wday: 0, tm_yday: 0, tm_isdst: 0, tm_gmtoff: 0, tm_zone: core::ptr::null() };

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gmtime_r(t: *const i64, out: *mut tm) -> *mut tm {
    unsafe { fill(*t, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn localtime_r(t: *const i64, out: *mut tm) -> *mut tm {
    unsafe { fill(*t, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gmtime(t: *const i64) -> *mut tm {
    unsafe { fill(*t, &raw mut TM_BUF) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn localtime(t: *const i64) -> *mut tm {
    unsafe { fill(*t, &raw mut TM_BUF) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn timegm(t: *mut tm) -> i64 {
    // SAFETY: caller's struct; normalises out-of-range fields like mktime.
    unsafe {
        let t = &mut *t;
        let mon = t.tm_mon as i64;
        let y = t.tm_year as i64 + 1900 + mon.div_euclid(12);
        let m = mon.rem_euclid(12) + 1;
        let days = days_from_civil(y, m, 1) + t.tm_mday as i64 - 1;
        let secs = days * 86400 + t.tm_hour as i64 * 3600 + t.tm_min as i64 * 60 + t.tm_sec as i64;
        fill(secs, t);
        secs
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mktime(t: *mut tm) -> i64 {
    unsafe { timegm(t) }
}
#[unsafe(no_mangle)]
pub extern "C" fn difftime(a: i64, b: i64) -> f64 {
    (a - b) as f64
}

/// Local time is UTC (there is no time-zone database), so these never change.
#[repr(transparent)]
pub struct TzNames([*const core::ffi::c_char; 2]);
// SAFETY: pointers to immutable strings.
unsafe impl Sync for TzNames {}
#[unsafe(no_mangle)]
pub static tzname: TzNames = TzNames([c"UTC".as_ptr(), c"UTC".as_ptr()]);
#[unsafe(no_mangle)]
pub static timezone: core::ffi::c_long = 0;
#[unsafe(no_mangle)]
pub static daylight: core::ffi::c_int = 0;
#[unsafe(no_mangle)]
pub extern "C" fn tzset() {}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

struct Out {
    buf: *mut u8,
    cap: usize,
    n: usize,
    full: bool,
}
impl Out {
    fn put(&mut self, s: &[u8]) {
        for &b in s {
            if self.n + 1 >= self.cap {
                self.full = true;
                return;
            }
            // SAFETY: n < cap - 1.
            unsafe { *self.buf.add(self.n) = b };
            self.n += 1;
        }
    }
    fn num(&mut self, v: i64, width: usize, pad: u8) {
        let mut t = [0u8; 20];
        let mut i = 20;
        let mut x = v.unsigned_abs();
        loop {
            i -= 1;
            t[i] = b'0' + (x % 10) as u8;
            x /= 10;
            if x == 0 {
                break;
            }
        }
        if v < 0 {
            self.put(b"-");
        }
        for _ in (20 - i)..width {
            self.put(&[pad]);
        }
        self.put(&t[i..]);
    }
}

fn format(o: &mut Out, f: &[u8], t: &tm) {
    let mut i = 0;
    while i < f.len() {
        if f[i] != b'%' || i + 1 >= f.len() {
            o.put(&f[i..i + 1]);
            i += 1;
            continue;
        }
        i += 1;
        let c = f[i];
        i += 1;
        let wd = DAYS[t.tm_wday.rem_euclid(7) as usize];
        let mo = MONTHS[t.tm_mon.rem_euclid(12) as usize];
        match c {
            b'Y' => o.num(t.tm_year as i64 + 1900, 1, b'0'),
            b'C' => o.num((t.tm_year as i64 + 1900) / 100, 2, b'0'),
            b'y' => o.num((t.tm_year as i64 + 1900) % 100, 2, b'0'),
            b'm' => o.num(t.tm_mon as i64 + 1, 2, b'0'),
            b'd' => o.num(t.tm_mday as i64, 2, b'0'),
            b'e' => o.num(t.tm_mday as i64, 2, b' '),
            b'H' => o.num(t.tm_hour as i64, 2, b'0'),
            b'I' => o.num(if t.tm_hour % 12 == 0 { 12 } else { t.tm_hour % 12 } as i64, 2, b'0'),
            b'M' => o.num(t.tm_min as i64, 2, b'0'),
            b'S' => o.num(t.tm_sec as i64, 2, b'0'),
            b'j' => o.num(t.tm_yday as i64 + 1, 3, b'0'),
            b'p' => o.put(if t.tm_hour >= 12 { b"PM" } else { b"AM" }),
            b'A' => o.put(wd.as_bytes()),
            b'a' => o.put(&wd.as_bytes()[..3]),
            b'B' => o.put(mo.as_bytes()),
            b'b' | b'h' => o.put(&mo.as_bytes()[..3]),
            b'u' => o.num(if t.tm_wday == 0 { 7 } else { t.tm_wday } as i64, 1, b'0'),
            b'w' => o.num(t.tm_wday as i64, 1, b'0'),
            b'Z' => o.put(b"UTC"),
            b'z' => o.put(b"+0000"),
            b's' => {
                let mut c = tm { ..unsafe { core::ptr::read(t) } };
                // SAFETY: local copy.
                let secs = unsafe { timegm(&mut c) };
                o.num(secs, 1, b'0')
            }
            b'n' => o.put(b"\n"),
            b't' => o.put(b"\t"),
            b'%' => o.put(b"%"),
            b'F' => format(o, b"%Y-%m-%d", t),
            b'T' => format(o, b"%H:%M:%S", t),
            b'R' => format(o, b"%H:%M", t),
            b'D' => format(o, b"%m/%d/%y", t),
            b'c' => format(o, b"%a %b %e %H:%M:%S %Y", t),
            b'x' => format(o, b"%m/%d/%y", t),
            b'X' => format(o, b"%H:%M:%S", t),
            b'r' => format(o, b"%I:%M:%S %p", t),
            other => o.put(&[b'%', other]),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strftime(buf: *mut c_char, cap: usize, fmt: *const c_char, t: *const tm) -> usize {
    if cap == 0 {
        return 0;
    }
    let mut o = Out { buf: buf as *mut u8, cap, n: 0, full: false };
    // SAFETY: C string and struct from the caller.
    unsafe {
        format(&mut o, core::slice::from_raw_parts(fmt as *const u8, crate::string::strlen(fmt)), &*t);
        if o.full {
            return 0;
        }
        *o.buf.add(o.n) = 0;
    }
    o.n
}

static mut ASC_BUF: [u8; 32] = [0; 32];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asctime(t: *const tm) -> *mut c_char {
    // SAFETY: static buffer, like the C original (not thread-safe).
    unsafe {
        let n = strftime((&raw mut ASC_BUF) as *mut c_char, 32, c"%a %b %e %H:%M:%S %Y\n".as_ptr(), t);
        if n == 0 { core::ptr::null_mut() } else { (&raw mut ASC_BUF) as *mut c_char }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ctime(t: *const i64) -> *mut c_char {
    unsafe { asctime(localtime(t)) }
}

#[repr(C)]
pub struct timeval {
    tv_sec: i64,
    tv_usec: c_long,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettimeofday(tv: *mut timeval, _tz: *mut core::ffi::c_void) -> c_int {
    let mut t = timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: local and caller pointers.
    unsafe {
        if clock_gettime(0, &mut t) != 0 {
            return -1;
        }
        if !tv.is_null() {
            *tv = timeval { tv_sec: t.tv_sec, tv_usec: t.tv_nsec / 1000 };
        }
    }
    0
}

/// CPU time is approximated by monotonic time since the first call.
#[unsafe(no_mangle)]
pub extern "C" fn clock() -> c_long {
    let ns = call(nr::CLOCK_NS, [abi::clock::MONOTONIC, 0, 0, 0, 0, 0]);
    if ns < 0 {
        set_errno(38);
        return -1;
    }
    (ns / 1000) as c_long
}

#[allow(dead_code)]
fn _leap(y: i64) -> bool {
    is_leap(y)
}
