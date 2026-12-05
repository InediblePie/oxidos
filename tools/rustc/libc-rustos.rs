// libc crate support for rustos (M18d-5): the declarations rustc and its dependencies use,
// matching programs/runtime/rlibc/include. Not a general port.
use crate::prelude::*;

pub type size_t = usize;
pub type ssize_t = isize;
pub type off_t = i64;
pub type time_t = c_long;
pub type clockid_t = c_int;
pub type pid_t = c_int;
pub type wchar_t = i32;
pub type mode_t = u32;
pub type nfds_t = c_ulong;
pub type sa_family_t = u16;
pub type socklen_t = u32;
pub type suseconds_t = c_long;
pub type uid_t = u32;
pub type gid_t = u32;
pub type sigset_t = c_ulong;
pub type rlim_t = c_ulong;
pub type sighandler_t = size_t;
pub type intptr_t = isize;
pub type uintptr_t = usize;

s! {
    pub struct iovec {
        pub iov_base: *mut c_void,
        pub iov_len: size_t,
    }
    pub struct timespec {
        pub tv_sec: time_t,
        pub tv_nsec: c_long,
    }
    pub struct timeval {
        pub tv_sec: time_t,
        pub tv_usec: suseconds_t,
    }
    pub struct passwd {
        pub pw_name: *mut c_char,
        pub pw_passwd: *mut c_char,
        pub pw_uid: uid_t,
        pub pw_gid: gid_t,
        pub pw_gecos: *mut c_char,
        pub pw_dir: *mut c_char,
        pub pw_shell: *mut c_char,
    }
    pub struct winsize {
        pub ws_row: c_ushort,
        pub ws_col: c_ushort,
        pub ws_xpixel: c_ushort,
        pub ws_ypixel: c_ushort,
    }
    pub struct stat {
        pub st_dev: c_ulong,
        pub st_ino: c_ulong,
        pub st_mode: mode_t,
        pub st_nlink: c_uint,
        pub st_uid: uid_t,
        pub st_gid: gid_t,
        pub __pad: c_uint,
        pub st_size: off_t,
        pub st_blksize: c_long,
        pub st_blocks: c_long,
        pub st_atime: time_t,
        pub st_atime_nsec: c_long,
        pub st_mtime: time_t,
        pub st_mtime_nsec: c_long,
        pub st_ctime: time_t,
        pub st_ctime_nsec: c_long,
    }
    pub struct sockaddr {
        pub sa_family: sa_family_t,
        pub sa_data: [c_char; 14],
    }
    pub struct fd_set {
        pub fds_bits: [c_ulong; 16],
    }
    pub struct pollfd {
        pub fd: c_int,
        pub events: c_short,
        pub revents: c_short,
    }
    pub struct sigaction {
        pub sa_sigaction: sighandler_t,
        pub sa_mask: sigset_t,
        pub sa_flags: c_int,
        pub sa_restorer: Option<extern "C" fn()>,
    }
    pub struct stack_t {
        pub ss_sp: *mut c_void,
        pub ss_flags: c_int,
        pub ss_size: size_t,
    }
    pub struct flock {
        pub l_type: c_short,
        pub l_whence: c_short,
        pub l_start: off_t,
        pub l_len: off_t,
        pub l_pid: pid_t,
    }
    pub struct rlimit {
        pub rlim_cur: rlim_t,
        pub rlim_max: rlim_t,
    }
}

pub const STDIN_FILENO: c_int = 0;
pub const STDOUT_FILENO: c_int = 1;
pub const STDERR_FILENO: c_int = 2;
pub const SEEK_SET: c_int = 0;
pub const SEEK_CUR: c_int = 1;
pub const SEEK_END: c_int = 2;

pub const PROT_NONE: c_int = 0;
pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const PROT_EXEC: c_int = 4;
pub const MAP_SHARED: c_int = 1;
pub const MAP_PRIVATE: c_int = 2;
pub const MAP_FIXED: c_int = 0x10;
pub const MAP_ANONYMOUS: c_int = 0x20;
pub const MAP_ANON: c_int = 0x20;
pub const MAP_FAILED: *mut c_void = !0 as *mut c_void;

pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGQUIT: c_int = 3;
pub const SIGILL: c_int = 4;
pub const SIGABRT: c_int = 6;
pub const SIGBUS: c_int = 7;
pub const SIGFPE: c_int = 8;
pub const SIGKILL: c_int = 9;
pub const SIGSEGV: c_int = 11;
pub const SIGPIPE: c_int = 13;
pub const SIGTERM: c_int = 15;
pub const SA_SIGINFO: c_int = 4;
pub const SA_ONSTACK: c_int = 0x0800_0000;
pub const SA_RESTART: c_int = 0x1000_0000;
pub const SA_NODEFER: c_int = 0x4000_0000;
pub const SA_RESETHAND: c_int = 0x8000_0000u32 as c_int;
pub const MINSIGSTKSZ: size_t = 2048;
pub const SIGSTKSZ: size_t = 16384;

pub const F_RDLCK: c_short = 0;
pub const F_WRLCK: c_short = 1;
pub const F_UNLCK: c_short = 2;
pub const F_SETLK: c_int = 6;
pub const F_SETLKW: c_int = 7;
pub const F_GETLK: c_int = 5;

pub const UTIME_NOW: c_long = (1 << 30) - 1;
pub const UTIME_OMIT: c_long = (1 << 30) - 2;
pub const AT_FDCWD: c_int = -100;
pub const AT_SYMLINK_NOFOLLOW: c_int = 0x100;
pub const S_IFMT: mode_t = 0o170000;
pub const S_IFREG: mode_t = 0o100000;
pub const S_IFDIR: mode_t = 0o040000;
pub const S_IFCHR: mode_t = 0o020000;
pub const S_IFIFO: mode_t = 0o010000;
pub const S_IFLNK: mode_t = 0o120000;
pub const S_IFBLK: mode_t = 0o060000;
pub const S_IFSOCK: mode_t = 0o140000;
pub const S_IRWXU: mode_t = 0o700;
pub const S_IRWXG: mode_t = 0o070;
pub const S_IRWXO: mode_t = 0o007;
pub const F_GETFL: c_int = 3;
pub const F_SETFL: c_int = 4;
pub const O_NONBLOCK: c_int = 0o4000;
pub const POLLIN: c_short = 1;
pub const POLLPRI: c_short = 2;
pub const POLLOUT: c_short = 4;
pub const POLLERR: c_short = 8;
pub const POLLHUP: c_short = 16;
pub const POLLNVAL: c_short = 32;
pub const TIOCGWINSZ: c_ulong = 0x5413;
pub const SIGTRAP: c_int = 5;
pub const SIGALRM: c_int = 14;
pub const SIGSYS: c_int = 31;
pub const RLIMIT_CORE: c_int = 4;
pub const RLIMIT_STACK: c_int = 3;
pub const RLIMIT_NOFILE: c_int = 7;
pub const _SC_ARG_MAX: c_int = 0;
pub const RTLD_LAZY: c_int = 1;
pub const RTLD_NOW: c_int = 2;
pub const RTLD_LOCAL: c_int = 0;
pub const RTLD_GLOBAL: c_int = 8;

pub const ENOENT: c_int = 2;
pub const EINTR: c_int = 4;
pub const E2BIG: c_int = 7;
pub const EROFS: c_int = 30;
pub const ENOSYS: c_int = 38;
pub const ENOTSUP: c_int = 95;
pub const EOPNOTSUPP: c_int = 95;
pub const ENOMEM: c_int = 12;
pub const EEXIST: c_int = 17;
pub const EINVAL: c_int = 22;

extern "C" {
    pub fn calloc(nobj: size_t, size: size_t) -> *mut c_void;
    pub fn malloc(size: size_t) -> *mut c_void;
    pub fn realloc(p: *mut c_void, size: size_t) -> *mut c_void;
    pub fn free(p: *mut c_void);
    pub fn memalign(align: size_t, size: size_t) -> *mut c_void;
    pub fn posix_memalign(memptr: *mut *mut c_void, align: size_t, size: size_t) -> c_int;
    pub fn write(fd: c_int, buf: *const c_void, count: size_t) -> ssize_t;
    pub fn read(fd: c_int, buf: *mut c_void, count: size_t) -> ssize_t;
    pub fn close(fd: c_int) -> c_int;
    pub fn strlen(cs: *const c_char) -> size_t;
    pub fn printf(fmt: *const c_char, ...) -> c_int;
    pub fn puts(s: *const c_char) -> c_int;
    pub fn exit(code: c_int) -> !;
    pub fn abort() -> !;
    pub fn getpid() -> pid_t;
    pub fn sysconf(name: c_int) -> c_long;
    pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    pub fn mmap(addr: *mut c_void, len: size_t, prot: c_int, flags: c_int, fd: c_int, off: off_t) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: size_t) -> c_int;
    pub fn mprotect(addr: *mut c_void, len: size_t, prot: c_int) -> c_int;
    pub fn sigaction(signum: c_int, act: *const sigaction, oldact: *mut sigaction) -> c_int;
    pub fn sigemptyset(set: *mut sigset_t) -> c_int;
    pub fn sigaltstack(ss: *const stack_t, oss: *mut stack_t) -> c_int;
    pub fn getrlimit(res: c_int, rlim: *mut rlimit) -> c_int;
    pub fn setrlimit(res: c_int, rlim: *const rlimit) -> c_int;
    pub fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    pub fn umask(mask: mode_t) -> mode_t;
    pub fn setsid() -> pid_t;
    pub fn atexit(cb: extern "C" fn()) -> c_int;
    pub fn poll(fds: *mut pollfd, nfds: nfds_t, timeout: c_int) -> c_int;
    pub fn fchown(fd: c_int, uid: uid_t, gid: gid_t) -> c_int;
    pub fn lchown(path: *const c_char, uid: uid_t, gid: gid_t) -> c_int;
    pub fn dup(fd: c_int) -> c_int;
    pub fn dup2(src: c_int, dst: c_int) -> c_int;
    pub fn getuid() -> uid_t;
    pub fn geteuid() -> uid_t;
    pub fn getgid() -> gid_t;
    pub fn getegid() -> gid_t;
    pub fn getpwnam(name: *const c_char) -> *mut passwd;
    pub fn getpwuid(uid: uid_t) -> *mut passwd;
    pub fn getpwuid_r(uid: uid_t, pwd: *mut passwd, buf: *mut c_char, buflen: size_t, result: *mut *mut passwd) -> c_int;
    pub fn utimes(path: *const c_char, times: *const timeval) -> c_int;
    pub fn lutimes(path: *const c_char, times: *const timeval) -> c_int;
    pub fn futimes(fd: c_int, times: *const timeval) -> c_int;
    pub fn futimens(fd: c_int, times: *const timespec) -> c_int;
    pub fn utimensat(dirfd: c_int, path: *const c_char, times: *const timespec, flags: c_int) -> c_int;
    pub fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    pub fn dlclose(handle: *mut c_void) -> c_int;
    pub fn dlerror() -> *mut c_char;
}
