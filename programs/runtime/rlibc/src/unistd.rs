//! POSIX-ish file, process and time calls mapped onto the rust_os syscalls.
use crate::sys::{call, set_errno};
use abi::sys as nr;
use core::ffi::{c_char, c_int, c_long, c_uint, c_void};

type ssize_t = isize;
type off_t = i64;

// Linux-compatible `open` flag values, translated to `abi::open`.
const O_WRONLY: c_int = 1;
const O_RDWR: c_int = 2;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;
const O_TRUNC: c_int = 0o1000;
const O_APPEND: c_int = 0o2000;
const O_NONBLOCK: c_int = 0o4000;
const O_DIRECTORY: c_int = 0o200000;

pub unsafe fn path_args(p: *const c_char) -> (u64, u64) {
    // SAFETY: NUL-terminated path.
    (p as u64, unsafe { dynlink::c_len(p as *const u8) } as u64)
}

pub const O_CLOEXEC: c_int = 0o2000000;

/// POSIX `O_*` flags -> `abi::open` flags.
pub fn open_flags(flags: c_int) -> u32 {
    let mut f = match flags & 3 {
        O_WRONLY => abi::open::WRITE,
        O_RDWR => abi::open::READ | abi::open::WRITE,
        _ => abi::open::READ,
    };
    for (c, a) in [(O_CREAT, abi::open::CREATE), (O_EXCL, abi::open::EXCL), (O_TRUNC, abi::open::TRUNC), (O_APPEND, abi::open::APPEND), (O_NONBLOCK, abi::open::NONBLOCK), (O_DIRECTORY, abi::open::DIR)] {
        if flags & c != 0 {
            f |= a;
        }
    }
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn open(path: *const c_char, flags: c_int, mut _args: ...) -> c_int {
    let f = open_flags(flags);
    // SAFETY: path is a valid C string.
    let (p, l) = unsafe { path_args(path) };
    let fd = call(nr::OPEN, [p, l, f as u64, 0, 0, 0]) as c_int;
    if fd >= 0 && flags & O_CLOEXEC != 0 {
        call(nr::FCNTL, [fd as u64, abi::fcntl::SETFD, abi::fcntl::CLOEXEC, 0, 0, 0]);
    }
    fd
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn read(fd: c_int, buf: *mut c_void, n: usize) -> ssize_t {
    call(nr::READ, [fd as u64, buf as u64, n as u64, 0, 0, 0]) as ssize_t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: usize) -> ssize_t {
    call(nr::WRITE, [fd as u64, buf as u64, n as u64, 0, 0, 0]) as ssize_t
}

#[unsafe(no_mangle)]
pub extern "C" fn close(fd: c_int) -> c_int {
    call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn lseek(fd: c_int, off: off_t, whence: c_int) -> off_t {
    call(nr::SEEK, [fd as u64, off as u64, whence as u64, 0, 0, 0])
}

#[unsafe(no_mangle)]
pub extern "C" fn dup(fd: c_int) -> c_int {
    call(nr::DUP, [fd as u64, 0, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn dup2(fd: c_int, to: c_int) -> c_int {
    call(nr::DUP2, [fd as u64, to as u64, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn getpid() -> c_int {
    call(nr::GETPID, [0; 6]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    call(nr::UNLINK, [p, l, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdir(path: *const c_char, _mode: c_uint) -> c_int {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    call(nr::MKDIR, [p, l, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chdir(path: *const c_char) -> c_int {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    call(nr::CHDIR, [p, l, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getcwd(buf: *mut c_char, size: usize) -> *mut c_char {
    // Reserve one byte for the NUL.
    if size == 0 {
        set_errno(22);
        return core::ptr::null_mut();
    }
    let n = call(nr::GETCWD, [buf as u64, (size - 1) as u64, 0, 0, 0, 0]);
    if n < 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: n < size.
    unsafe { *buf.add(n as usize) = 0 };
    buf
}

#[unsafe(no_mangle)]
pub extern "C" fn isatty(fd: c_int) -> c_int {
    let mut st = abi::Stat::default();
    let r = call(nr::FSTAT, [fd as u64, &mut st as *mut _ as u64, 0, 0, 0, 0]);
    if r == 0 && st.kind == abi::FileKind::Tty as u32 {
        1
    } else {
        if r == 0 {
            set_errno(25);
        }
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sched_yield() -> c_int {
    call(nr::YIELD, [0; 6]) as c_int
}

// ---- time -----------------------------------------------------------------------------

#[repr(C)]
pub struct timespec {
    pub tv_sec: i64,
    pub tv_nsec: c_long,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(clock: c_int, ts: *mut timespec) -> c_int {
    // POSIX: CLOCK_REALTIME = 0, CLOCK_MONOTONIC = 1; the kernel numbers them the other way round.
    let which = match clock {
        0 => abi::clock::REALTIME,
        1 => abi::clock::MONOTONIC,
        // CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID: the kernel does not account CPU
        // time, so these read elapsed time (callers only measure intervals).
        2 | 3 => abi::clock::MONOTONIC,
        _ => {
            set_errno(22);
            return -1;
        }
    };
    let ns = call(nr::CLOCK_NS, [which, 0, 0, 0, 0, 0]);
    if ns < 0 {
        return -1;
    }
    // SAFETY: caller's out-pointer.
    unsafe {
        (*ts).tv_sec = ns / 1_000_000_000;
        (*ts).tv_nsec = (ns % 1_000_000_000) as c_long;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn time(out: *mut i64) -> i64 {
    let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: local out-pointer.
    unsafe {
        if clock_gettime(0, &mut ts) != 0 {
            return -1;
        }
        if !out.is_null() {
            *out = ts.tv_sec;
        }
    }
    ts.tv_sec
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn nanosleep(req: *const timespec, _rem: *mut timespec) -> c_int {
    // SAFETY: caller's pointer.
    let ns = unsafe { ((*req).tv_sec as u64).saturating_mul(1_000_000_000).saturating_add((*req).tv_nsec as u64) };
    call(nr::NANOSLEEP, [ns, 0, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn usleep(us: c_uint) -> c_int {
    call(nr::NANOSLEEP, [us as u64 * 1000, 0, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn sleep(s: c_uint) -> c_uint {
    call(nr::NANOSLEEP, [s as u64 * 1_000_000_000, 0, 0, 0, 0, 0]);
    0
}

/// C11: `TIME_UTC` = 1 (wall clock), `TIME_MONOTONIC` = 2.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timespec_get(ts: *mut timespec, base: c_int) -> c_int {
    // SAFETY: caller's out-pointer.
    let ok = unsafe {
        match base {
            1 => clock_gettime(0, ts),
            2 => clock_gettime(1, ts),
            _ => -1,
        }
    };
    if ok == 0 { base } else { 0 }
}
