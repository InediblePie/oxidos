//! Odds and ends LLVM/rustc need: the (C-only) locale API, `getrlimit`/`getrusage`, `getpwnam`
//! & co. over `/etc/passwd`, `alarm`/`getsid` stubs and socket stubs that fail with `ENOSYS`.
use crate::sys::{call, set_errno};
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

// ---- locale (one locale: "C", which is UTF-8 for wide characters) ---------------------------

#[repr(C)]
pub struct Lconv {
    decimal_point: *const c_char,
    thousands_sep: *const c_char,
    grouping: *const c_char,
    int_curr_symbol: *const c_char,
    currency_symbol: *const c_char,
    mon_decimal_point: *const c_char,
    mon_thousands_sep: *const c_char,
    mon_grouping: *const c_char,
    positive_sign: *const c_char,
    negative_sign: *const c_char,
    chars: [c_char; 14],
}
// SAFETY: only points at static string literals.
unsafe impl Sync for Lconv {}

static LCONV: Lconv = Lconv {
    decimal_point: c".".as_ptr(),
    thousands_sep: c"".as_ptr(),
    grouping: c"".as_ptr(),
    int_curr_symbol: c"".as_ptr(),
    currency_symbol: c"".as_ptr(),
    mon_decimal_point: c"".as_ptr(),
    mon_thousands_sep: c"".as_ptr(),
    mon_grouping: c"".as_ptr(),
    positive_sign: c"".as_ptr(),
    negative_sign: c"".as_ptr(),
    chars: [127; 14],
};

fn known_locale(name: *const c_char) -> bool {
    if name.is_null() {
        return true;
    }
    // SAFETY: NUL-terminated C string.
    let n = unsafe { core::ffi::CStr::from_ptr(name) }.to_bytes();
    matches!(n, b"" | b"C" | b"POSIX" | b"C.UTF-8" | b"C.utf8" | b"en_US.UTF-8")
}

#[unsafe(no_mangle)]
pub extern "C" fn setlocale(_cat: c_int, name: *const c_char) -> *const c_char {
    if known_locale(name) { c"C".as_ptr() } else { core::ptr::null() }
}
#[unsafe(no_mangle)]
pub extern "C" fn localeconv() -> *const Lconv {
    &LCONV
}

static LOCALE_OBJ: u8 = 0;
#[unsafe(no_mangle)]
pub extern "C" fn newlocale(_mask: c_int, name: *const c_char, _base: *const c_void) -> *const c_void {
    if known_locale(name) {
        &LOCALE_OBJ as *const u8 as *const c_void
    } else {
        set_errno(2);
        core::ptr::null()
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn freelocale(_l: *const c_void) {}
#[unsafe(no_mangle)]
pub extern "C" fn duplocale(l: *const c_void) -> *const c_void {
    l
}
#[unsafe(no_mangle)]
pub extern "C" fn uselocale(_l: *const c_void) -> *const c_void {
    usize::MAX as *const c_void // LC_GLOBAL_LOCALE
}
#[unsafe(no_mangle)]
pub extern "C" fn nl_langinfo(_item: c_int) -> *const c_char {
    c"UTF-8".as_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcscoll(a: *const i32, b: *const i32) -> c_int {
    // SAFETY: same contract as wcscmp.
    unsafe { crate::wchar::wcscmp(a, b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsxfrm(dst: *mut i32, src: *const i32, n: usize) -> usize {
    // SAFETY: standard contract: copies at most n wide characters including the NUL.
    unsafe {
        let len = crate::wchar::wcslen(src);
        if n > 0 {
            let k = len.min(n - 1);
            core::ptr::copy_nonoverlapping(src, dst, k);
            *dst.add(k) = 0;
        }
        len
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn iswblank(c: u32) -> c_int {
    (c == 0x20 || c == 9) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wctype(name: *const c_char) -> usize {
    // SAFETY: C string.
    let n = unsafe { core::ffi::CStr::from_ptr(name) }.to_bytes();
    match n {
        b"alnum" => 1, b"alpha" => 2, b"blank" => 3, b"cntrl" => 4, b"digit" => 5, b"graph" => 6,
        b"lower" => 7, b"print" => 8, b"punct" => 9, b"space" => 10, b"upper" => 11, b"xdigit" => 12,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn iswctype(c: u32, t: usize) -> c_int {
    let b = if c < 0x80 { c as u8 } else { return 0 };
    (match t {
        1 => b.is_ascii_alphanumeric(), 2 => b.is_ascii_alphabetic(), 3 => b == b' ' || b == b'\t',
        4 => b.is_ascii_control(), 5 => b.is_ascii_digit(), 6 => b.is_ascii_graphic(),
        7 => b.is_ascii_lowercase(), 8 => b.is_ascii_graphic() || b == b' ', 9 => b.is_ascii_punctuation(),
        10 => b == b' ' || (9..=13).contains(&b), 11 => b.is_ascii_uppercase(), 12 => b.is_ascii_hexdigit(),
        _ => false,
    }) as c_int
}

// ---- resource limits and usage ---------------------------------------------------------------

#[repr(C)]
pub struct Rlimit {
    cur: u64,
    max: u64,
}
const RLIM_INFINITY: u64 = !0;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getrlimit(res: c_int, out: *mut Rlimit) -> c_int {
    let (cur, max) = match res {
        3 => (8 << 20, RLIM_INFINITY), // RLIMIT_STACK: the main stack may grow 8 MiB
        7 => (1 << 20, 1 << 20),       // RLIMIT_NOFILE
        0..=9 => (RLIM_INFINITY, RLIM_INFINITY),
        _ => {
            set_errno(22);
            return -1;
        }
    };
    // SAFETY: caller's pointer.
    unsafe { *out = Rlimit { cur, max } };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setrlimit(res: c_int, lim: *const Rlimit) -> c_int {
    if !(0..=9).contains(&res) {
        set_errno(22);
        return -1;
    }
    if res == 9 {
        // RLIMIT_AS maps to the per-process memory limit.
        // SAFETY: caller's pointer.
        let cur = unsafe { (*lim).cur };
        return call(abi::sys::MEM_LIMIT, [cur, 0, 0, 0, 0, 0]) as c_int;
    }
    0 // the other limits are accepted and not enforced
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getrusage(_who: c_int, out: *mut [u64; 18]) -> c_int {
    // SAFETY: caller's struct rusage (18 words); times are not accounted yet.
    unsafe { *out = [0; 18] };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn getpriority(_w: c_int, _id: u32) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn setpriority(_w: c_int, _id: u32, _p: c_int) -> c_int {
    0
}

// ---- passwd ----------------------------------------------------------------------------------

#[repr(C)]
pub struct Passwd {
    name: *mut c_char,
    passwd: *mut c_char,
    uid: u32,
    gid: u32,
    gecos: *mut c_char,
    dir: *mut c_char,
    shell: *mut c_char,
}

/// Read `/etc/passwd` (up to 8 KiB) into `buf`; returns the length.
fn read_passwd(buf: &mut [u8]) -> Option<usize> {
    // SAFETY: plain libc calls on the caller's buffer.
    unsafe {
        let fd = crate::unistd::open(c"/etc/passwd".as_ptr(), 0);
        if fd < 0 {
            return None;
        }
        let mut len = 0;
        while len < buf.len() {
            let n = crate::unistd::read(fd, buf.as_mut_ptr().add(len) as *mut c_void, buf.len() - len);
            if n <= 0 {
                break;
            }
            len += n as usize;
        }
        crate::unistd::close(fd);
        Some(len)
    }
}

fn parse_u32(s: &[u8]) -> Option<u32> {
    core::str::from_utf8(s).ok()?.parse().ok()
}

/// Find the entry for which `pick(name, uid)` is true; copy its strings into `buf`.
unsafe fn lookup(pick: impl Fn(&[u8], u32) -> bool, out: *mut Passwd, buf: *mut c_char, buflen: usize) -> c_int {
    let mut data = [0u8; 8192];
    let Some(n) = read_passwd(&mut data) else { return 2 };
    for line in data[..n].split(|&b| b == b'\n') {
        let mut f: [&[u8]; 7] = [&[]; 7];
        let mut cnt = 0;
        for part in line.split(|&b| b == b':') {
            if cnt < 7 {
                f[cnt] = part;
            }
            cnt += 1;
        }
        if cnt < 7 {
            continue;
        }
        let (uid, gid) = (parse_u32(f[2]).unwrap_or(u32::MAX), parse_u32(f[3]).unwrap_or(0));
        if !pick(f[0], uid) {
            continue;
        }
        let need: usize = [0usize, 1, 4, 5, 6].iter().map(|&i| f[i].len() + 1).sum();
        if need > buflen {
            return 34; // ERANGE
        }
        let mut at = 0usize;
        let mut put = |s: &[u8]| -> *mut c_char {
            // SAFETY: bounds checked against `need <= buflen` above.
            unsafe {
                let p = buf.add(at);
                core::ptr::copy_nonoverlapping(s.as_ptr(), p as *mut u8, s.len());
                *p.add(s.len()) = 0;
                at += s.len() + 1;
                p
            }
        };
        let (name, pw, gecos, dir, shell) = (put(f[0]), put(f[1]), put(f[4]), put(f[5]), put(f[6]));
        // SAFETY: caller's out struct.
        unsafe { *out = Passwd { name, passwd: pw, uid, gid, gecos, dir, shell } };
        return 0;
    }
    2
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwuid_r(uid: u32, pwd: *mut Passwd, buf: *mut c_char, len: usize, res: *mut *mut Passwd) -> c_int {
    // SAFETY: caller's pointers.
    unsafe {
        let r = lookup(|_, u| u == uid, pwd, buf, len);
        *res = if r == 0 { pwd } else { core::ptr::null_mut() };
        if r == 2 { 0 } else { r } // "not found" is success with *res == NULL
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwnam_r(name: *const c_char, pwd: *mut Passwd, buf: *mut c_char, len: usize, res: *mut *mut Passwd) -> c_int {
    // SAFETY: caller's pointers.
    unsafe {
        let n = core::ffi::CStr::from_ptr(name).to_bytes();
        let r = lookup(|nm, _| nm == n, pwd, buf, len);
        *res = if r == 0 { pwd } else { core::ptr::null_mut() };
        if r == 2 { 0 } else { r }
    }
}
static mut PW: Passwd = Passwd { name: core::ptr::null_mut(), passwd: core::ptr::null_mut(), uid: 0, gid: 0, gecos: core::ptr::null_mut(), dir: core::ptr::null_mut(), shell: core::ptr::null_mut() };
static mut PWBUF: [c_char; 1024] = [0; 1024];
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwuid(uid: u32) -> *mut Passwd {
    let mut r = core::ptr::null_mut();
    // SAFETY: not thread-safe by contract (like libc's static result).
    unsafe { getpwuid_r(uid, &raw mut PW, (&raw mut PWBUF) as *mut c_char, 1024, &mut r) };
    r
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwnam(name: *const c_char) -> *mut Passwd {
    let mut r = core::ptr::null_mut();
    // SAFETY: as above.
    unsafe { getpwnam_r(name, &raw mut PW, (&raw mut PWBUF) as *mut c_char, 1024, &mut r) };
    r
}

// ---- stubs -----------------------------------------------------------------------------------

/// No timers yet (see docs/SELFHOST.md 18d-3): `alarm` never fires.
#[unsafe(no_mangle)]
pub extern "C" fn alarm(_secs: u32) -> u32 {
    0
}
/// There is no call to read a session id; the caller's own pid is as good a guess as any.
#[unsafe(no_mangle)]
pub extern "C" fn getsid(pid: c_int) -> c_int {
    if pid == 0 || pid == crate::unistd::getpid() { crate::unistd::getpid() } else { set_errno(3); -1 }
}

static WARNED: AtomicBool = AtomicBool::new(false);
macro_rules! nosys {
    ($($name:ident($($a:ident: $t:ty),*)),* $(,)?) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name($(_: $t),*) -> c_int {
            WARNED.store(true, Ordering::Relaxed);
            set_errno(38);
            -1
        }
    )*};
}
nosys! {
    socket(a: c_int, b: c_int, c: c_int), bind(a: c_int, b: *const c_void, c: u32), listen(a: c_int, b: c_int),
    accept(a: c_int, b: *mut c_void, c: *mut u32), connect(a: c_int, b: *const c_void, c: u32), shutdown(a: c_int, b: c_int),
    setsockopt(a: c_int, b: c_int, c: c_int, d: *const c_void, e: u32), getsockopt(a: c_int, b: c_int, c: c_int, d: *mut c_void, e: *mut u32),
    getsockname(a: c_int, b: *mut c_void, c: *mut u32), socketpair(a: c_int, b: c_int, c: c_int, d: *mut c_int),
}
#[unsafe(no_mangle)]
pub extern "C" fn send(_fd: c_int, _b: *const c_void, _n: usize, _f: c_int) -> isize {
    set_errno(38);
    -1
}
#[unsafe(no_mangle)]
pub extern "C" fn recv(_fd: c_int, _b: *mut c_void, _n: usize, _f: c_int) -> isize {
    set_errno(38);
    -1
}

// ---- fenv flag access --------------------------------------------------------------------------
#[unsafe(no_mangle)]
pub extern "C" fn fegetexceptflag(out: *mut u16, mask: c_int) -> c_int {
    // SAFETY: caller's fexcept_t.
    unsafe { *out = crate::math::fetestexcept(mask) as u16 };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fesetexceptflag(flags: *const u16, mask: c_int) -> c_int {
    // SAFETY: caller's fexcept_t.
    let f = unsafe { *flags } as c_int;
    crate::math::feclearexcept(mask);
    crate::math::feraiseexcept(f & mask)
}

// ---- statvfs, strsignal -------------------------------------------------------------------------

#[repr(C)]
pub struct Statvfs {
    bsize: u64,
    frsize: u64,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    favail: u64,
    fsid: u64,
    flag: u64,
    namemax: u64,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn statvfs(path: *const c_char, out: *mut Statvfs) -> c_int {
    let mut sf = abi::StatFs { block_size: 0, _pad: 0, blocks: 0, free_blocks: 0, files: 0, free_files: 0 };
    // SAFETY: C string + local out struct.
    unsafe {
        let len = crate::string::strlen(path);
        let r = call(abi::sys::STATFS, [path as u64, len as u64, &mut sf as *mut _ as u64, 0, 0, 0]);
        if r < 0 {
            return -1;
        }
        *out = Statvfs {
            bsize: sf.block_size as u64, frsize: sf.block_size as u64, blocks: sf.blocks, bfree: sf.free_blocks,
            bavail: sf.free_blocks, files: sf.files, ffree: sf.free_files, favail: sf.free_files, fsid: 0, flag: 0,
            namemax: 255,
        };
        (*out).flag = 0x1000; // MNT_LOCAL: everything is local
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn fstatvfs(_fd: c_int, _out: *mut Statvfs) -> c_int {
    set_errno(38);
    -1
}
#[unsafe(no_mangle)]
pub extern "C" fn strsignal(sig: c_int) -> *const c_char {
    match sig {
        1 => c"Hangup", 2 => c"Interrupt", 3 => c"Quit", 4 => c"Illegal instruction", 5 => c"Trace/breakpoint trap",
        6 => c"Aborted", 7 => c"Bus error", 8 => c"Floating point exception", 9 => c"Killed",
        10 => c"User defined signal 1", 11 => c"Segmentation fault", 12 => c"User defined signal 2",
        13 => c"Broken pipe", 14 => c"Alarm clock", 15 => c"Terminated", 17 => c"Child exited",
        18 => c"Continued", 19 => c"Stopped (signal)", 20 => c"Stopped", _ => c"Unknown signal",
    }
    .as_ptr()
}

/// Programs started by `crt1.o` get `__dso_handle` from there; this copy serves programs
/// (e.g. Rust ones with C++ objects) that link `libc.a` without it.
#[unsafe(no_mangle)]
pub static __dso_handle: usize = 0;
