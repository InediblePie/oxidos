//! POSIX file-system, process-id, signal-stub, mmap and wait wrappers over the rust_os syscalls.
use crate::alloc::{calloc, free};
use crate::sys::{call, set_errno};
use crate::unistd::{path_args, timespec};
use abi::sys as nr;
use core::ffi::{c_char, c_int, c_long, c_uint, c_void};
use core::sync::atomic::{AtomicU32, Ordering};

// ---- stat -----------------------------------------------------------------------------

#[repr(C)]
pub struct stat {
    st_dev: u64,
    st_ino: u64,
    st_mode: u32,
    st_nlink: u32,
    st_uid: u32,
    st_gid: u32,
    st_rdev: u32,
    st_size: i64,
    st_blksize: i64,
    st_blocks: i64,
    st_atim: timespec,
    st_mtim: timespec,
    st_ctim: timespec,
}

fn ts(ns: u64) -> timespec {
    timespec { tv_sec: (ns / 1_000_000_000) as i64, tv_nsec: (ns % 1_000_000_000) as c_long }
}

fn mode_of(st: &abi::Stat) -> u32 {
    use abi::FileKind::*;
    let ty = match st.kind {
        k if k == File as u32 => 0o100000,
        k if k == Dir as u32 => 0o040000,
        k if k == Char as u32 || k == Tty as u32 => 0o020000,
        k if k == Pipe as u32 => 0o010000,
        k if k == Symlink as u32 => 0o120000,
        _ => 0,
    };
    ty | (st.mode & 0o7777)
}

unsafe fn fill_stat(st: &abi::Stat, out: *mut stat) {
    // SAFETY: caller's out-pointer.
    unsafe {
        *out = stat {
            st_dev: st.volume,
            st_ino: st.inode,
            st_mode: mode_of(st),
            st_nlink: st.nlink,
            st_uid: st.uid,
            st_gid: st.gid,
            st_rdev: if st.kind == abi::FileKind::Char as u32 { st.inode as u32 } else { 0 },
            st_size: st.size as i64,
            st_blksize: 4096,
            st_blocks: st.size.div_ceil(512) as i64,
            st_atim: ts(st.atime_ns),
            st_mtim: ts(st.mtime_ns),
            st_ctim: ts(st.ctime_ns),
        };
    }
}

unsafe fn stat_path(nr_: u64, path: *const c_char, out: *mut stat) -> c_int {
    let mut st = abi::Stat::default();
    // SAFETY: valid C string; local out-struct.
    let (p, l) = unsafe { path_args(path) };
    if call(nr_, [p, l, &mut st as *mut _ as u64, 0, 0, 0]) < 0 {
        return -1;
    }
    unsafe { fill_stat(&st, out) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn stat(path: *const c_char, out: *mut stat) -> c_int {
    unsafe { stat_path(nr::STAT, path, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lstat(path: *const c_char, out: *mut stat) -> c_int {
    unsafe { stat_path(nr::LSTAT, path, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fstat(fd: c_int, out: *mut stat) -> c_int {
    let mut st = abi::Stat::default();
    if call(nr::FSTAT, [fd as u64, &mut st as *mut _ as u64, 0, 0, 0, 0]) < 0 {
        return -1;
    }
    unsafe { fill_stat(&st, out) };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn getuid() -> c_uint {
    call(nr::GETUID, [0; 6]) as c_uint
}
#[unsafe(no_mangle)]
pub extern "C" fn geteuid() -> c_uint {
    getuid()
}
#[unsafe(no_mangle)]
pub extern "C" fn getgid() -> c_uint {
    call(nr::GETGID, [0; 6]) as c_uint
}
#[unsafe(no_mangle)]
pub extern "C" fn getegid() -> c_uint {
    getgid()
}
#[unsafe(no_mangle)]
pub extern "C" fn setuid(id: c_uint) -> c_int {
    call(nr::SETUID, [id as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn setgid(id: c_uint) -> c_int {
    call(nr::SETGID, [id as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn getppid() -> c_int {
    call(nr::GETPPID, [0; 6]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn getpgid(pid: c_int) -> c_int {
    call(nr::GETPGID, [pid as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn getpgrp() -> c_int {
    getpgid(0)
}
#[unsafe(no_mangle)]
pub extern "C" fn setpgid(pid: c_int, pgid: c_int) -> c_int {
    call(nr::SETPGID, [pid as u64, pgid as u64, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn setsid() -> c_int {
    call(nr::SETSID, [0; 6]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn tcgetpgrp(fd: c_int) -> c_int {
    call(nr::TCGETPGRP, [fd as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn tcsetpgrp(fd: c_int, pgid: c_int) -> c_int {
    call(nr::TCSETPGRP, [fd as u64, pgid as u64, 0, 0, 0, 0]) as c_int
}

static UMASK: AtomicU32 = AtomicU32::new(0o022);
/// Recorded and returned, but not applied: the kernel has no per-process mask.
#[unsafe(no_mangle)]
pub extern "C" fn umask(m: c_uint) -> c_uint {
    UMASK.swap(m & 0o777, Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn access(path: *const c_char, mode: c_int) -> c_int {
    let mut st = abi::Stat::default();
    // SAFETY: valid C string; local out-struct.
    let (p, l) = unsafe { path_args(path) };
    if call(nr::STAT, [p, l, &mut st as *mut _ as u64, 0, 0, 0]) < 0 {
        return -1;
    }
    let cred = abi::perm::Cred { uid: getuid(), gid: getgid() };
    if mode & 7 == 0 || abi::perm::allowed(cred, st.mode, st.uid, st.gid, st.kind == abi::FileKind::Dir as u32, mode as u32) {
        0
    } else {
        set_errno(13);
        -1
    }
}

// ---- file-system calls ----------------------------------------------------------------

macro_rules! path2 {
    ($name:ident, $nr:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(a: *const c_char, b: *const c_char) -> c_int {
            // SAFETY: valid C strings.
            let ((p, pl), (q, ql)) = unsafe { (path_args(a), path_args(b)) };
            call($nr, [p, pl, q, ql, 0, 0]) as c_int
        }
    };
}
path2!(rename, nr::RENAME);
path2!(link, nr::LINK);

/// POSIX argument order is (target, linkpath), the same as the kernel's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn symlink(target: *const c_char, path: *const c_char) -> c_int {
    // SAFETY: valid C strings.
    let ((p, pl), (q, ql)) = unsafe { (path_args(target), path_args(path)) };
    call(nr::SYMLINK, [p, pl, q, ql, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn readlink(path: *const c_char, buf: *mut c_char, n: usize) -> isize {
    // There is no /proc: the one link of it that programs read is answered here.
    // SAFETY: valid C string.
    if unsafe { core::ffi::CStr::from_ptr(path) } == c"/proc/self/exe" {
        return own_path(buf, n);
    }
    // SAFETY: valid C string and caller's buffer.
    let (p, l) = unsafe { path_args(path) };
    call(nr::READLINK, [p, l, buf as u64, n as u64, 0, 0]) as isize
}

/// The path of the running program's file, cut off at `n` bytes as `readlink` does.
fn own_path(buf: *mut c_char, n: usize) -> isize {
    let mut path = [0u8; 1024];
    let len = call(nr::EXE_PATH, [path.as_mut_ptr() as u64, path.len() as u64, 0, 0, 0, 0]);
    if len < 0 {
        return -1;
    }
    let len = (len as usize).min(n).min(path.len());
    // SAFETY: the caller's buffer holds `n` bytes.
    unsafe { core::ptr::copy_nonoverlapping(path.as_ptr(), buf as *mut u8, len) };
    len as isize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    let mut st = abi::Stat::default();
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    if call(nr::LSTAT, [p, l, &mut st as *mut _ as u64, 0, 0, 0]) < 0 {
        return -1;
    }
    if st.kind != abi::FileKind::Dir as u32 {
        set_errno(20);
        return -1;
    }
    call(nr::UNLINK, [p, l, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chmod(path: *const c_char, mode: c_uint) -> c_int {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    call(nr::CHMOD, [p, l, (mode & 0o7777) as u64, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn fchmod(fd: c_int, mode: c_uint) -> c_int {
    call(nr::FCHMOD, [fd as u64, (mode & 0o7777) as u64, 0, 0, 0, 0]) as c_int
}
// ---- timestamps ---------------------------------------------------------------------------------

#[repr(C)]
pub struct CTimeval {
    sec: i64,
    usec: i64,
}
#[repr(C)]
pub struct CTimespec {
    sec: i64,
    nsec: i64,
}

const UTIME_NOW: i64 = (1 << 30) - 1;
const UTIME_OMIT: i64 = (1 << 30) - 2;

fn ts_ns(t: &CTimespec) -> u64 {
    match t.nsec {
        UTIME_NOW => abi::TIME_NOW,
        UTIME_OMIT => abi::TIME_OMIT,
        n => (t.sec as u64).wrapping_mul(1_000_000_000).wrapping_add(n as u64),
    }
}
/// `times == NULL` means "now" for both.
unsafe fn tv_pair(times: *const CTimeval) -> (u64, u64) {
    if times.is_null() {
        return (abi::TIME_NOW, abi::TIME_NOW);
    }
    // SAFETY: caller passes two timevals.
    let (a, m) = unsafe { (&*times, &*times.add(1)) };
    ((a.sec as u64) * 1_000_000_000 + (a.usec as u64) * 1000, (m.sec as u64) * 1_000_000_000 + (m.usec as u64) * 1000)
}
unsafe fn ts_pair(times: *const CTimespec) -> (u64, u64) {
    if times.is_null() {
        return (abi::TIME_NOW, abi::TIME_NOW);
    }
    // SAFETY: caller passes two timespecs.
    unsafe { (ts_ns(&*times), ts_ns(&*times.add(1))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn utimes(path: *const c_char, times: *const CTimeval) -> c_int {
    // SAFETY: valid C string / times.
    let ((p, l), (a, m)) = unsafe { (path_args(path), tv_pair(times)) };
    call(nr::UTIMES, [p, l, a, m, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lutimes(path: *const c_char, times: *const CTimeval) -> c_int {
    // SAFETY: as above.
    let ((p, l), (a, m)) = unsafe { (path_args(path), tv_pair(times)) };
    call(nr::UTIMES, [p, l, a, m, abi::utimes::NOFOLLOW, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimes(fd: c_int, times: *const CTimeval) -> c_int {
    // SAFETY: as above.
    let (a, m) = unsafe { tv_pair(times) };
    call(nr::FUTIMES, [fd as u64, a, m, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimens(fd: c_int, times: *const CTimespec) -> c_int {
    // SAFETY: as above.
    let (a, m) = unsafe { ts_pair(times) };
    call(nr::FUTIMES, [fd as u64, a, m, 0, 0, 0]) as c_int
}
/// Only `AT_FDCWD`-relative (or absolute) paths exist in this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utimensat(_dirfd: c_int, path: *const c_char, times: *const CTimespec, flags: c_int) -> c_int {
    // SAFETY: as above.
    let ((p, l), (a, m)) = unsafe { (path_args(path), ts_pair(times)) };
    let f = if flags & 0x100 != 0 { abi::utimes::NOFOLLOW } else { 0 };
    call(nr::UTIMES, [p, l, a, m, f, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chown(path: *const c_char, uid: c_uint, gid: c_uint) -> c_int {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    call(nr::CHOWN, [p, l, uid as u64, gid as u64, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lchown(path: *const c_char, uid: c_uint, gid: c_uint) -> c_int {
    unsafe { chown(path, uid, gid) }
}
#[unsafe(no_mangle)]
pub extern "C" fn fchown(fd: c_int, uid: c_uint, gid: c_uint) -> c_int {
    call(nr::FCHOWN, [fd as u64, uid as u64, gid as u64, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn ftruncate(fd: c_int, len: i64) -> c_int {
    call(nr::FTRUNCATE, [fd as u64, len as u64, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn truncate(path: *const c_char, len: i64) -> c_int {
    // SAFETY: valid C string.
    unsafe {
        let (p, l) = path_args(path);
        let fd = call(nr::OPEN, [p, l, abi::open::WRITE as u64, 0, 0, 0]);
        if fd < 0 {
            return -1;
        }
        let r = ftruncate(fd as c_int, len);
        call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
        r
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn fsync(fd: c_int) -> c_int {
    call(nr::FSYNC, [fd as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn fdatasync(fd: c_int) -> c_int {
    call(nr::FSYNC, [fd as u64, 1, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn sync() {
    call(nr::SYNC, [0; 6]);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pipe(fds: *mut c_int) -> c_int {
    call(nr::PIPE, [fds as u64, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pipe2(fds: *mut c_int, flags: c_int) -> c_int {
    let nb = if flags & 0o4000 != 0 { abi::open::NONBLOCK } else { 0 };
    if call(nr::PIPE2, [fds as u64, nb as u64, 0, 0, 0, 0]) < 0 {
        return -1;
    }
    if flags & crate::unistd::O_CLOEXEC != 0 {
        // SAFETY: pipe2 filled two ints.
        for i in 0..2 {
            call(nr::FCNTL, [unsafe { *fds.add(i) } as u64, abi::fcntl::SETFD, abi::fcntl::CLOEXEC, 0, 0, 0]);
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fcntl(fd: c_int, cmd: c_int, mut args: ...) -> c_int {
    // SAFETY: the optional argument is an int/long as for POSIX fcntl.
    let arg: u64 = unsafe { args.next_arg::<u64>() };
    // Linux record-lock commands (the kernel's own numbers 5/6 are the pipe-size calls): whole-file
    // locks map onto `flock`; byte ranges are not supported.
    if (5..=7).contains(&cmd) {
        let fl = arg as *mut [i64; 4];
        // SAFETY: the caller passes a `struct flock`.
        unsafe {
            let ty = (*fl)[0] as i16;
            if cmd == 5 {
                (*fl)[0] = (*fl)[0] & !0xffff | 2; // F_UNLCK: nobody else is reported
                return 0;
            }
            let op = match ty {
                0 => abi::flock::SH,
                1 => abi::flock::EX,
                _ => abi::flock::UN,
            } | if cmd == 6 { abi::flock::NB } else { 0 };
            let r = call(nr::FLOCK, [fd as u64, op as u64, 0, 0, 0, 0]) as c_int;
            if r < 0 && crate::sys::errno() == 11 {
                set_errno(13); // POSIX: EACCES or EAGAIN for a failed F_SETLK
            }
            return r;
        }
    }
    match cmd as u64 {
        abi::fcntl::GETFL => {
            let f = call(nr::FCNTL, [fd as u64, cmd as u64, 0, 0, 0, 0]);
            if f < 0 {
                return -1;
            }
            let f = f as u32;
            let mut r = match (f & abi::open::READ != 0, f & abi::open::WRITE != 0) {
                (true, true) => 2,
                (false, true) => 1,
                _ => 0,
            };
            if f & abi::open::NONBLOCK != 0 {
                r |= 0o4000;
            }
            if f & abi::open::APPEND != 0 {
                r |= 0o2000;
            }
            r
        }
        abi::fcntl::SETFL => {
            let mut f = 0;
            if arg & 0o4000 != 0 {
                f |= abi::open::NONBLOCK as u64;
            }
            if arg & 0o2000 != 0 {
                f |= abi::open::APPEND as u64;
            }
            call(nr::FCNTL, [fd as u64, cmd as u64, f, 0, 0, 0]) as c_int
        }
        _ => call(nr::FCNTL, [fd as u64, cmd as u64, arg, 0, 0, 0]) as c_int,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn poll(fds: *mut abi::PollFd, n: u64, timeout_ms: c_int) -> c_int {
    call(nr::POLL, [fds as u64, n, timeout_ms as i64 as u64, 0, 0, 0]) as c_int
}

// ---- directories ----------------------------------------------------------------------

#[repr(C)]
pub struct dirent {
    d_ino: u64,
    d_type: u8,
    d_name: [u8; abi::NAME_MAX + 1],
}

pub struct DIR {
    fd: c_int,
    ent: dirent,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opendir(path: *const c_char) -> *mut DIR {
    // SAFETY: valid C string.
    let (p, l) = unsafe { path_args(path) };
    let fd = call(nr::OPEN, [p, l, (abi::open::READ | abi::open::DIR) as u64, 0, 0, 0]);
    if fd < 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: calloc returns zeroed memory of the right size.
    let d = unsafe { calloc(1, core::mem::size_of::<DIR>()) } as *mut DIR;
    if d.is_null() {
        call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
        return d;
    }
    // SAFETY: fresh allocation.
    unsafe { (*d).fd = fd as c_int };
    d
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn readdir(d: *mut DIR) -> *mut dirent {
    let mut e = abi::DirEntry::empty();
    // SAFETY: `d` came from opendir.
    unsafe {
        if call(nr::READDIR, [(*d).fd as u64, &mut e as *mut _ as u64, 0, 0, 0, 0]) <= 0 {
            return core::ptr::null_mut();
        }
        use abi::FileKind::*;
        let ent = &mut (*d).ent;
        ent.d_ino = e.inode;
        ent.d_type = match e.kind {
            k if k == File as u32 => 8,
            k if k == Dir as u32 => 4,
            k if k == Symlink as u32 => 10,
            k if k == Char as u32 || k == Tty as u32 => 2,
            k if k == Pipe as u32 => 1,
            _ => 0,
        };
        let n = (e.name_len as usize).min(abi::NAME_MAX);
        ent.d_name[..n].copy_from_slice(&e.name[..n]);
        ent.d_name[n] = 0;
        ent as *mut dirent
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn closedir(d: *mut DIR) -> c_int {
    // SAFETY: `d` came from opendir.
    unsafe {
        let r = call(nr::CLOSE, [(*d).fd as u64, 0, 0, 0, 0, 0]) as c_int;
        free(d as *mut c_void);
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dirfd(d: *mut DIR) -> c_int {
    // SAFETY: `d` came from opendir.
    unsafe { (*d).fd }
}

// ---- memory mapping ---------------------------------------------------------------------

const MAP_SHARED: c_int = 1;
const MAP_FIXED: c_int = 0x10;
const MAP_ANONYMOUS: c_int = 0x20;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void {
    // Without MAP_FIXED the address is only a wish; with it, what is there gets replaced.
    let hint = addr as u64;
    let prot = prot as u32 | if flags & MAP_FIXED != 0 { abi::prot::FIXED } else { 0 };
    let r = if flags & MAP_ANONYMOUS != 0 {
        call(nr::MAP, [len as u64, prot as u64, hint, 0, 0, 0])
    } else {
        let sh = if flags & MAP_SHARED != 0 { abi::mmap::SHARED } else { 0 };
        call(nr::MMAP, [fd as u64, off as u64, len as u64, prot as u64, sh as u64, hint])
    };
    if r < 0 { usize::MAX as *mut c_void } else { r as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn munmap(addr: *mut c_void, len: usize) -> c_int {
    call(nr::UNMAP, [addr as u64, len as u64, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int {
    call(nr::MPROTECT, [addr as u64, len as u64, prot as u64, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msync(addr: *mut c_void, len: usize, _flags: c_int) -> c_int {
    call(nr::MSYNC, [addr as u64, len as u64, 0, 0, 0, 0]) as c_int
}

// ---- signals -------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn kill(pid: c_int, sig: c_int) -> c_int {
    call(nr::SIGNAL, [pid as i64 as u64, sig as u64, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn raise(sig: c_int) -> c_int {
    // Thread-directed, like POSIX: the calling thread runs the handler before `raise` returns.
    let tid = call(nr::GETTID, [0; 6]);
    call(nr::TKILL, [tid as u64, sig as u64, 0, 0, 0, 0]) as c_int
}

core::arch::global_asm!(
    ".globl __restore_rt",
    "__restore_rt:",
    "mov eax, {nr}",
    "syscall",
    "ud2",
    nr = const abi::sys::SIGRETURN,
);
unsafe extern "C" {
    fn __restore_rt();
}

#[repr(C)]
pub struct sigaction {
    sa_handler: usize,
    sa_mask: u64,
    sa_flags: c_int,
    sa_restorer: usize,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaction(sig: c_int, act: *const sigaction, old: *mut sigaction) -> c_int {
    // SAFETY: caller's pointers (either may be NULL).
    unsafe {
        let new = if act.is_null() {
            None
        } else {
            Some(abi::SigAction {
                handler: (*act).sa_handler as u64,
                flags: (*act).sa_flags as u32,
                _pad: 0,
                mask: (*act).sa_mask,
                restorer: __restore_rt as *const () as usize as u64,
            })
        };
        let mut prev = abi::SigAction::default();
        let r = call(
            nr::SIGACTION,
            [sig as u64, new.as_ref().map_or(0, |n| n as *const _ as u64), &mut prev as *mut _ as u64, 0, 0, 0],
        ) as c_int;
        if r == 0 && !old.is_null() {
            *old = sigaction { sa_handler: prev.handler as usize, sa_mask: prev.mask, sa_flags: prev.flags as c_int, sa_restorer: 0 };
        }
        r
    }
}

/// BSD semantics: the handler stays installed and the signal is blocked while it runs.
#[unsafe(no_mangle)]
pub extern "C" fn signal(sig: c_int, handler: usize) -> usize {
    let act = sigaction { sa_handler: handler, sa_mask: 0, sa_flags: 0, sa_restorer: 0 };
    let mut old = sigaction { sa_handler: 0, sa_mask: 0, sa_flags: 0, sa_restorer: 0 };
    // SAFETY: both point to locals.
    if unsafe { self::sigaction(sig, &act, &mut old) } < 0 {
        return usize::MAX; // SIG_ERR
    }
    old.sa_handler
}

#[unsafe(no_mangle)]
pub extern "C" fn sigprocmask(how: c_int, set: *const u64, old: *mut u64) -> c_int {
    call(nr::SIGPROCMASK, [how as u64, set as u64, old as u64, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_sigmask(how: c_int, set: *const u64, old: *mut u64) -> c_int {
    // pthread functions return the error number instead of setting errno.
    if sigprocmask(how, set, old) < 0 { crate::sys::errno() } else { 0 }
}
#[unsafe(no_mangle)]
pub extern "C" fn sigsuspend(mask: *const u64) -> c_int {
    // SAFETY: caller's mask.
    call(nr::SIGSUSPEND, [unsafe { *mask }, 0, 0, 0, 0, 0]) as c_int
}
#[unsafe(no_mangle)]
pub extern "C" fn pause() -> c_int {
    let mut cur = 0u64;
    sigprocmask(0, core::ptr::null(), &mut cur);
    sigsuspend(&cur)
}
#[unsafe(no_mangle)]
pub extern "C" fn sigpending(out: *mut u64) -> c_int {
    call(nr::SIGPENDING, [out as u64, 0, 0, 0, 0, 0]) as c_int
}

/// `stack_t` as in Linux: pointer, flags, size.
#[repr(C)]
pub struct stack_t {
    ss_sp: *mut c_void,
    ss_flags: c_int,
    ss_size: usize,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaltstack(new: *const stack_t, old: *mut stack_t) -> c_int {
    // SAFETY: caller's pointers (either may be NULL).
    unsafe {
        let n = if new.is_null() {
            None
        } else {
            Some(abi::StackT { sp: (*new).ss_sp as u64, size: (*new).ss_size as u64, flags: (*new).ss_flags as u32, _pad: 0 })
        };
        let mut o = abi::StackT::default();
        let r = call(nr::SIGALTSTACK, [n.as_ref().map_or(0, |v| v as *const _ as u64), &mut o as *mut _ as u64, 0, 0, 0, 0]) as c_int;
        if r == 0 && !old.is_null() {
            *old = stack_t { ss_sp: o.sp as *mut c_void, ss_flags: o.flags as c_int, ss_size: o.size as usize };
        }
        r
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigemptyset(s: *mut u64) -> c_int {
    unsafe { *s = 0 };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigfillset(s: *mut u64) -> c_int {
    unsafe { *s = !0 };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigaddset(s: *mut u64, sig: c_int) -> c_int {
    if !(1..64).contains(&sig) {
        set_errno(22);
        return -1;
    }
    unsafe { *s |= 1u64 << sig };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigdelset(s: *mut u64, sig: c_int) -> c_int {
    if !(1..64).contains(&sig) {
        set_errno(22);
        return -1;
    }
    unsafe { *s &= !(1u64 << sig) };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sigismember(s: *const u64, sig: c_int) -> c_int {
    if !(1..64).contains(&sig) {
        set_errno(22);
        return -1;
    }
    unsafe { ((*s >> sig) & 1) as c_int }
}

// ---- wait -------------------------------------------------------------------------------

/// Encode a kernel exit status as a POSIX wait status: `exit(n)` -> `n << 8`; SIGKILL's -9 ->
/// "killed by 9". Other signal deaths (128+n) cannot be told apart from `exit(128+n)`.
fn encode_status(code: i32) -> c_int {
    if code == -9 { 9 } else { (code & 0xff) << 8 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int {
    if pid < -1 {
        set_errno(10); // waiting on a process group is not supported
        return -1;
    }
    let mut raw: i32 = 0;
    let r = call(nr::WAIT, [if pid > 0 { pid as u64 } else { 0 }, &mut raw as *mut _ as u64, (options & 1) as u64, 0, 0, 0]);
    if r > 0 && !status.is_null() {
        // SAFETY: caller's pointer.
        unsafe { *status = encode_status(raw) };
    }
    r as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wait(status: *mut c_int) -> c_int {
    unsafe { waitpid(-1, status, 0) }
}

// ---- system information ------------------------------------------------------------------

/// The machine's memory in pages, from the `total_kib` line of `/sys/mem`.
fn phys_pages() -> c_long {
    let path = c"/sys/mem";
    let mut buf = [0u8; 64];
    // SAFETY: a valid path; the buffer is ours.
    let n = unsafe {
        let fd = crate::unistd::open(path.as_ptr(), 0, 0);
        if fd < 0 {
            return -1;
        }
        let n = call(nr::READ, [fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]);
        crate::unistd::close(fd);
        n
    };
    let text = &buf[..n.max(0) as usize];
    let Some(rest) = text.strip_prefix(b"total_kib ") else { return -1 };
    let kib = rest.iter().take_while(|c| c.is_ascii_digit()).fold(0u64, |v, c| v * 10 + (c - b'0') as u64);
    (kib / 4) as c_long
}

#[unsafe(no_mangle)]
pub extern "C" fn sysconf(name: c_int) -> c_long {
    match name {
        0 => 131072,                                  // _SC_ARG_MAX
        69 | 70 => 1024,                              // _SC_GETGR/GETPW_R_SIZE_MAX
        2 => 100,                                     // _SC_CLK_TCK
        4 => 1024,                                    // _SC_OPEN_MAX
        30 => 4096,                                   // _SC_PAGESIZE
        83 | 84 => call(nr::NCPUS, [0; 6]) as c_long, // _SC_NPROCESSORS_CONF/ONLN
        85 => phys_pages(),                            // _SC_PHYS_PAGES
        _ => {
            set_errno(22);
            -1
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn getpagesize() -> c_int {
    4096
}

#[repr(C)]
pub struct utsname {
    sysname: [u8; 32],
    nodename: [u8; 32],
    release: [u8; 32],
    version: [u8; 32],
    machine: [u8; 32],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn uname(u: *mut utsname) -> c_int {
    fn put(dst: &mut [u8; 32], s: &[u8]) {
        *dst = [0; 32];
        dst[..s.len()].copy_from_slice(s);
    }
    // SAFETY: caller's out-pointer.
    unsafe {
        put(&mut (*u).sysname, b"rustos");
        put(&mut (*u).nodename, b"rustos");
        put(&mut (*u).release, b"0.1");
        put(&mut (*u).version, b"M17");
        put(&mut (*u).machine, b"x86_64");
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gethostname(buf: *mut c_char, n: usize) -> c_int {
    let name = b"rustos\0";
    if n < name.len() {
        set_errno(36);
        return -1;
    }
    // SAFETY: n >= 7.
    unsafe { core::ptr::copy_nonoverlapping(name.as_ptr(), buf as *mut u8, name.len()) };
    0
}

/// There is no termios (no raw mode, no window size) yet.
#[unsafe(no_mangle)]
pub extern "C" fn tcgetattr(_fd: c_int, _t: *mut c_void) -> c_int {
    set_errno(25);
    -1
}
#[unsafe(no_mangle)]
pub extern "C" fn tcsetattr(_fd: c_int, _act: c_int, _t: *const c_void) -> c_int {
    set_errno(25);
    -1
}

/// `wait4`: `waitpid` plus a (zeroed) rusage; resource accounting is not available.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wait4(pid: c_int, status: *mut c_int, options: c_int, ru: *mut [u64; 18]) -> c_int {
    // SAFETY: caller's pointers.
    unsafe {
        if !ru.is_null() {
            *ru = [0; 18];
        }
        waitpid(pid, status, options)
    }
}

/// Advice is accepted and ignored.
#[unsafe(no_mangle)]
pub extern "C" fn madvise(_addr: *mut c_void, _len: usize, _advice: c_int) -> c_int {
    0
}

/// No terminal ioctls yet: every request fails with `ENOTTY` (callers fall back to defaults).
/// Declared with a fixed third argument; the x86-64 ABI makes that equivalent to the variadic form.
#[unsafe(no_mangle)]
pub extern "C" fn ioctl(_fd: c_int, _req: u64, _arg: *mut c_void) -> c_int {
    set_errno(25);
    -1
}

// ---- the *at calls ------------------------------------------------------------------------------

const AT_FDCWD: c_int = -100;
const ENOSYS: c_int = 38;

/// Whether `path` means the same without the directory handle `dirfd` (the kernel has no
/// directory-relative calls). Sets `errno` when it does not.
unsafe fn at_ok(dirfd: c_int, path: *const c_char) -> bool {
    // SAFETY: a valid C string has at least its NUL.
    let ok = dirfd == AT_FDCWD || unsafe { *path } as u8 == b'/';
    if !ok {
        set_errno(ENOSYS);
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn openat(dirfd: c_int, path: *const c_char, flags: c_int, mut args: ...) -> c_int {
    // SAFETY: standard contract; the mode is only read by callers that pass `O_CREAT`.
    unsafe {
        if !at_ok(dirfd, path) {
            return -1;
        }
        let mode: c_uint = if flags & 0o100 != 0 { args.next_arg::<c_uint>() } else { 0 };
        crate::unistd::open(path, flags, mode)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    // SAFETY: standard contract.
    unsafe {
        if !at_ok(dirfd, path) {
            -1
        } else if flags & 0x200 != 0 {
            rmdir(path)
        } else {
            crate::unistd::unlink(path)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchmodat(dirfd: c_int, path: *const c_char, mode: c_uint, flags: c_int) -> c_int {
    // SAFETY: standard contract.
    unsafe {
        if !at_ok(dirfd, path) {
            return -1;
        }
        if flags & 0x100 != 0 {
            // AT_SYMLINK_NOFOLLOW: a link's mode cannot be changed.
            set_errno(95); // EOPNOTSUPP
            return -1;
        }
        chmod(path, mode)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pathconf(_path: *const c_char, name: c_int) -> c_long {
    match name {
        3 => 255,   // _PC_NAME_MAX
        4 => 4096,  // _PC_PATH_MAX
        _ => {
            set_errno(22); // EINVAL
            -1
        }
    }
}

/// Whole-file locks; the kernel's operation bits are the usual `LOCK_*` values.
#[unsafe(no_mangle)]
pub extern "C" fn flock(fd: c_int, op: c_int) -> c_int {
    call(nr::FLOCK, [fd as u64, op as u64, 0, 0, 0, 0]) as c_int
}
