//! Kernel/user shared ABI: syscall numbers, error codes and plain-data types.
//! See docs/ABI.md for the calling convention and semantics.
#![no_std]

/// Syscall ABI version. v1 was the first stable version (M9). v2 (M10) added users and permissions:
/// `Stat` grew (uid, gid, nlink), `Errno::XDev` and the `SYNC`, `GETUID`..`CHOWN` calls.
/// v3 (M15) grew `Stat` again (timestamps), added `FileKind::Symlink`, `Errno::Loop` and the
/// `SYMLINK`..`LSTAT` calls. Otherwise additions only add new syscall numbers; existing ones
/// never change.
pub const ABI_VERSION: u32 = 12;
// v12 (ADR 0027) added local socket pairs with descriptor passing (`SOCKETPAIR`, `SENDMSG`,
// `RECVMSG`, `IoVec`, `MsgHdr`), anonymous shared memory (`MEMFD`) and event counters
// (`EVENTFD`).
// v11 (ADR 0019) added sockets (`SOCKET`..`GETSOCKOPT`), the network interface calls
// (`NETIF_INFO`, `NETIF_CONFIG`), `FileKind::Socket` and the socket error numbers.
// v10 (ADR 0014) added terminal modes and sizes (`TCGETATTR`..`TCSETWINSIZE`, `Termios`,
// `WinSize`), real and effective ids (`GETEUID`, `GETEGID`; set-user-id programs), and
// `/sys/procs` grew a UID column. Existing calls are unchanged except that `SIGNAL`/`KILL` now
// check that the caller may signal the target.
// v8 (M18f) added `START_INFO` and `EXE_PATH` and appended `interp_phdr`/`interp_phnum` and
// `argc`/`argv`/`envp` to `StartInfo` (readers of the old prefix are unaffected).
// v4 (M16) added file-descriptor operations (`FCHMOD`..`FCNTL`), `POLL`, process groups and
// sessions, a minimal signal model (`SIGNAL`), `SPAWN2` and pseudo-terminals. `open::NONBLOCK`
// was added; nothing existing changed.

/// Clock ids for the `CLOCK_NS` call.
pub mod clock {
    /// Nanoseconds since boot; never goes backwards.
    pub const MONOTONIC: u64 = 0;
    /// Nanoseconds since the Unix epoch (UTC, from the RTC at boot plus the monotonic clock).
    pub const REALTIME: u64 = 1;
}

/// Arguments of the `POWER` call.
pub mod power {
    pub const OFF: u64 = 0;
    pub const REBOOT: u64 = 1;
}

/// Syscall numbers (value in `rax`).
pub mod sys {
    pub const EXIT: u64 = 0;
    pub const YIELD: u64 = 1;
    pub const GETPID: u64 = 2;
    pub const WRITE: u64 = 3;
    pub const READ: u64 = 4;
    pub const OPEN: u64 = 5;
    pub const CLOSE: u64 = 6;
    pub const SEEK: u64 = 7;
    pub const STAT: u64 = 8;
    pub const FSTAT: u64 = 9;
    pub const DUP: u64 = 10;
    pub const DUP2: u64 = 11;
    pub const READDIR: u64 = 12;
    pub const MKDIR: u64 = 13;
    pub const UNLINK: u64 = 14;
    pub const RENAME: u64 = 15;
    pub const PIPE: u64 = 16;
    pub const SPAWN: u64 = 17;
    pub const WAIT: u64 = 18;
    pub const KILL: u64 = 19;
    pub const MAP: u64 = 20;
    pub const UNMAP: u64 = 21;
    pub const GETCWD: u64 = 22;
    pub const CHDIR: u64 = 23;
    pub const SLEEP_MS: u64 = 24;
    pub const UPTIME_MS: u64 = 25;
    pub const THREAD_CREATE: u64 = 26;
    pub const THREAD_EXIT: u64 = 27;
    pub const FUTEX_WAIT: u64 = 28;
    pub const FUTEX_WAKE: u64 = 29;
    pub const SET_FS_BASE: u64 = 30;
    pub const SYNC: u64 = 31;
    pub const GETUID: u64 = 32;
    pub const GETGID: u64 = 33;
    pub const SETUID: u64 = 34;
    pub const SETGID: u64 = 35;
    pub const CHMOD: u64 = 36;
    pub const CHOWN: u64 = 37;
    pub const POWER: u64 = 38;
    pub const REALTIME_MS: u64 = 39;
    /// `clock_ns(clock)` -> nanoseconds on `abi::clock::MONOTONIC` or `REALTIME`.
    pub const CLOCK_NS: u64 = 40;
    /// `nanosleep(ns)`: sleep at least that long (0 on completion, `Intr` if killed).
    pub const NANOSLEEP: u64 = 41;
    /// `mprotect(addr, len, prot)`: change protection of a range that is entirely mapped.
    pub const MPROTECT: u64 = 42;
    /// `mmap(handle, offset, len, prot, flags, hint)`: map a file (`abi::mmap` flags); returns the address.
    pub const MMAP: u64 = 43;
    /// `msync(addr, len)`: write back the shared file mappings in the range.
    pub const MSYNC: u64 = 44;
    /// `mem_limit(bytes)`: cap this process's address space (and its future children's);
    /// `u64::MAX` only queries. Returns the previous limit (`MEM_UNLIMITED` = none).
    pub const MEM_LIMIT: u64 = 45;
    /// `symlink(target, target_len, path, path_len)`: create the symbolic link `path` -> `target`.
    pub const SYMLINK: u64 = 46;
    /// `readlink(path, path_len, buf, buf_len)`: the link's target (not NUL-terminated); returns
    /// its length, or `Range` if `buf` is too small.
    pub const READLINK: u64 = 47;
    /// `link(existing, existing_len, new, new_len)`: add a hard link to a non-directory.
    pub const LINK: u64 = 48;
    /// `fsync(handle, datasync)`: make the file (and its metadata unless `datasync` is non-zero and
    /// nothing but timestamps changed) durable. Flushes the whole volume's journal.
    pub const FSYNC: u64 = 49;
    /// `statfs(path, path_len, *StatFs)`: space and inode accounting of the filesystem holding `path`.
    pub const STATFS: u64 = 50;
    /// `lstat(path, path_len, *Stat)`: like `stat` but does not follow a final symbolic link.
    pub const LSTAT: u64 = 51;
    /// `fchmod(handle, mode)`.
    pub const FCHMOD: u64 = 52;
    /// `fchown(handle, uid, gid)` (`ID_UNCHANGED` keeps a field).
    pub const FCHOWN: u64 = 53;
    /// `ftruncate(handle, size)`: shrink or zero-extend a file opened for writing.
    pub const FTRUNCATE: u64 = 54;
    /// `utimes(path, path_len, atime_ns, mtime_ns, flags)`: `TIME_OMIT`/`TIME_NOW` are special
    /// values; `utimes::NOFOLLOW` acts on a final symlink itself.
    pub const UTIMES: u64 = 55;
    /// `futimes(handle, atime_ns, mtime_ns)`.
    pub const FUTIMES: u64 = 56;
    /// `flock(handle, op)`: advisory lock on the open file's inode (`abi::flock`).
    pub const FLOCK: u64 = 57;
    /// `fcntl(handle, cmd, arg)` (`abi::fcntl`).
    pub const FCNTL: u64 = 58;
    /// `poll(*PollFd, count, timeout_ms)`: number of ready entries.
    pub const POLL: u64 = 59;
    /// `setpgid(pid, pgid)` (0 = the caller / its pid).
    pub const SETPGID: u64 = 60;
    /// `getpgid(pid)` (0 = the caller).
    pub const GETPGID: u64 = 61;
    /// `setsid()`: new session and process group led by the caller; detaches the controlling tty.
    pub const SETSID: u64 = 62;
    /// `tcsetpgrp(handle, pgid)`: set the foreground group of a terminal.
    pub const TCSETPGRP: u64 = 63;
    /// `tcgetpgrp(handle)`.
    pub const TCGETPGRP: u64 = 64;
    /// `pipe2(*[u32; 2], flags, size)`: `open::NONBLOCK` in flags; size 0 = default.
    pub const PIPE2: u64 = 65;
    /// `signal(target, sig)`: `target` > 0 a pid, < 0 (as i64) the group `-target`; sig 0 only
    /// checks existence. Delivery terminates the target (no handlers).
    pub const SIGNAL: u64 = 66;
    /// `spawn2(*SpawnArgs2)`: `spawn` with a working directory and process-group options.
    pub const SPAWN2: u64 = 67;
    /// `openpty(*[u32; 2])`: a new pseudo-terminal; (master, slave) handles. Also `/dev/ptmx`.
    pub const OPENPTY: u64 = 68;
    /// `getppid()`.
    pub const GETPPID: u64 = 69;
    /// `ncpus()`: number of online CPUs.
    pub const NCPUS: u64 = 70;
    /// `sigignore(mask)`: signals (bit n = signal n) this process ignores; returns the old mask.
    /// `SIGKILL` cannot be ignored. Not inherited by children.
    pub const SIGIGNORE: u64 = 71;
    /// `fork()`: duplicate the calling process (copy-on-write); returns the child's pid in the
    /// parent and 0 in the child. Only the calling thread exists in the child.
    pub const FORK: u64 = 72;
    /// `exec(path, path_len, argv, argc, envp, envc)`: replace the program image of the calling
    /// process (`StrRef` arrays as in `SpawnArgs`). Handles marked close-on-exec are closed, other
    /// threads are killed. Returns only on error.
    pub const EXEC: u64 = 73;
    /// `sigaction(sig, *const SigAction, *mut SigAction)`: install/query a handler (either may be
    /// null). ABI v7.
    pub const SIGACTION: u64 = 74;
    /// `sigprocmask(how, *const u64, *mut u64)`: the calling thread's blocked-signal mask.
    pub const SIGPROCMASK: u64 = 75;
    /// `sigreturn()`: leave a signal handler; `rsp` points at the `SigFrame` pushed on delivery.
    /// Never returns to its caller.
    pub const SIGRETURN: u64 = 76;
    /// `sigaltstack(*const StackT, *mut StackT)`: the calling thread's alternate signal stack.
    pub const SIGALTSTACK: u64 = 77;
    /// `sigsuspend(mask)`: replace the mask and sleep until a handler has run; returns `Intr`.
    pub const SIGSUSPEND: u64 = 78;
    /// `sigpending(*mut u64)`: signals that are blocked and pending for the thread or process.
    pub const SIGPENDING: u64 = 79;
    /// `tkill(thread_id, sig)`: send a signal to one thread of the caller's process.
    pub const TKILL: u64 = 80;
    /// `gettid()`: id of the calling thread (what `thread_create` returned; `tkill` takes it).
    pub const GETTID: u64 = 81;
    /// `start_info(*mut StartInfo, size)`: copy (up to `size` bytes of) the `StartInfo` the
    /// running program was started with; returns the full size of the structure. Lets any
    /// runtime in the process (std, the C library, the interpreter) find the program headers
    /// and TLS template without depending on whose start-up code ran. ABI v8.
    pub const START_INFO: u64 = 82;
    /// `exe_path(buf, len)`: absolute path of the running program's file (symbolic links
    /// resolved, as found when it was started); returns its length, `Range` if `buf` is too
    /// small, `NoEnt` for programs the kernel started from memory. ABI v8.
    pub const EXE_PATH: u64 = 83;
    /// `tcgetattr(handle, *mut Termios)`: the terminal's modes. ABI v10.
    pub const TCGETATTR: u64 = 84;
    /// `tcsetattr(handle, *const Termios)`: set the terminal's modes (they belong to the
    /// terminal, not the handle: every process using it sees them).
    pub const TCSETATTR: u64 = 85;
    /// `tcgetwinsize(handle, *mut WinSize)`: rows and columns of the terminal.
    pub const TCGETWINSIZE: u64 = 86;
    /// `tcsetwinsize(handle, *const WinSize)`: record a new size (a pty master's emulator, or
    /// `stty rows N cols M` for a serial console whose real size the kernel cannot know); the
    /// foreground group gets `SIGWINCH`.
    pub const TCSETWINSIZE: u64 = 87;
    /// `geteuid()`: the effective user id (what permission checks use). `GETUID` reports the
    /// real id: the user who started the program, even when it is set-user-id.
    pub const GETEUID: u64 = 88;
    /// `getegid()`.
    pub const GETEGID: u64 = 89;
    /// `socket(type, flags)`: a new handle; `abi::sock::{STREAM, DGRAM, PING}`, flags
    /// `open::NONBLOCK` and `sock::CLOEXEC`. ABI v11.
    pub const SOCKET: u64 = 90;
    /// `bind(handle, *const SockAddr)`.
    pub const BIND: u64 = 91;
    /// `connect(handle, *const SockAddr)`: TCP connects (blocking, or `InProgress`); for UDP and
    /// ping sockets it sets the default destination and filters what is received.
    pub const CONNECT: u64 = 92;
    /// `listen(handle, backlog)`.
    pub const LISTEN: u64 = 93;
    /// `accept(handle, *mut SockAddr or 0, flags)` -> a connected socket's handle.
    pub const ACCEPT: u64 = 94;
    /// `sendto(handle, buf, len, *const SockAddr or 0, flags)` -> bytes sent.
    pub const SENDTO: u64 = 95;
    /// `recvfrom(handle, buf, len, *mut SockAddr or 0, flags)` -> bytes received (`sock::MSG_*`).
    pub const RECVFROM: u64 = 96;
    /// `shutdown(handle, how)`: `sock::SHUT_*`.
    pub const SHUTDOWN: u64 = 97;
    /// `sockname(handle, which, *mut SockAddr)`: `sock::NAME_LOCAL` or `NAME_PEER`.
    pub const SOCKNAME: u64 = 98;
    /// `setsockopt(handle, option, value)` (`sock::OPT_*`).
    pub const SETSOCKOPT: u64 = 99;
    /// `getsockopt(handle, option)` -> value. `OPT_ERROR` returns and clears the pending error.
    pub const GETSOCKOPT: u64 = 100;
    /// `netif_info(*mut NetInfo)`: the wired interface.
    pub const NETIF_INFO: u64 = 101;
    /// `netif_config(*const NetConfig)`: set or remove the interface's address and default
    /// route (root only; what the DHCP client does).
    pub const NETIF_CONFIG: u64 = 102;
    /// `socketpair(type, flags, *[u32; 2])`: two connected local sockets (`sock::STREAM` or
    /// `sock::SEQPACKET`); `flags` are `open::NONBLOCK` and `sock::CLOEXEC`. ABI v12.
    pub const SOCKETPAIR: u64 = 103;
    /// `sendmsg(handle, *const MsgHdr, flags)` -> bytes sent; may carry handles. Local sockets
    /// only (`OpNotSupp` for others).
    pub const SENDMSG: u64 = 104;
    /// `recvmsg(handle, *mut MsgHdr, flags)` -> bytes received (`sock::MSG_*`).
    pub const RECVMSG: u64 = 105;
    /// `memfd(flags)` -> handle of a new, unnamed, empty file in memory (`sock::CLOEXEC`):
    /// `ftruncate` it, `mmap` it shared, pass it to another process.
    pub const MEMFD: u64 = 106;
    /// `eventfd(initial, flags)` -> handle of a counter (`abi::eventfd` flags).
    pub const EVENTFD: u64 = 107;
    pub const COUNT: u64 = 108;
}

/// Flags of `EVENTFD`. `read` returns the 8-byte counter and resets it (with `SEMAPHORE`:
/// returns 1 and subtracts 1), waiting while it is zero; `write` adds the 8-byte value.
pub mod eventfd {
    pub const SEMAPHORE: u64 = 1;
    pub const NONBLOCK: u64 = super::open::NONBLOCK as u64;
    pub const CLOEXEC: u64 = super::sock::CLOEXEC as u64;
}

/// One buffer of a `SENDMSG`/`RECVMSG` call (the layout of C's `struct iovec`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoVec {
    pub base: u64,
    pub len: u64,
}

/// Buffers and handles of one `SENDMSG`/`RECVMSG` call.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MsgHdr {
    /// `*const IoVec`.
    pub iov: u64,
    pub iovlen: u32,
    /// `SENDMSG`: how many handles `fds` holds. `RECVMSG`: how many it has room for; the
    /// kernel stores how many it put there.
    pub nfds: u32,
    /// `*mut i32`.
    pub fds: u64,
    /// Filled by `RECVMSG`: `sock::MSG_TRUNC`, `sock::MSG_CTRUNC`.
    pub flags: u32,
    pub _pad: u32,
}

/// Error numbers. Syscalls return `-(errno as i64)` on failure.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Errno {
    Perm = 1,
    NoEnt = 2,
    Srch = 3,
    Intr = 4,
    Io = 5,
    BadF = 9,
    Child = 10,
    Again = 11,
    NoMem = 12,
    Acces = 13,
    Fault = 14,
    Busy = 16,
    Exist = 17,
    XDev = 18,
    NotDir = 20,
    IsDir = 21,
    Inval = 22,
    MFile = 24,
    NoSpc = 28,
    Pipe = 32,
    Range = 34,
    NameTooLong = 36,
    NoSys = 38,
    NotEmpty = 39,
    /// Too many levels of symbolic links.
    Loop = 40,
    /// The handle is not a terminal (`tcsetpgrp`, `tcgetpgrp`).
    NotTty = 25,
    NoExec = 8,
    TimedOut = 110,
    /// The handle is not a socket.
    NotSock = 88,
    /// A datagram larger than the interface can send, or a destination is missing.
    DestAddrReq = 89,
    MsgSize = 90,
    OpNotSupp = 95,
    AddrInUse = 98,
    AddrNotAvail = 99,
    NetUnreach = 101,
    ConnAborted = 103,
    ConnReset = 104,
    IsConn = 106,
    NotConn = 107,
    ConnRefused = 111,
    HostUnreach = 113,
    Already = 114,
    InProgress = 115,
}

impl Errno {
    pub const fn code(self) -> i64 {
        -(self as i32 as i64)
    }
    pub fn from_code(c: i64) -> Option<Errno> {
        use Errno::*;
        Some(match -c {
            1 => Perm,
            2 => NoEnt,
            3 => Srch,
            4 => Intr,
            5 => Io,
            8 => NoExec,
            9 => BadF,
            10 => Child,
            11 => Again,
            12 => NoMem,
            13 => Acces,
            14 => Fault,
            16 => Busy,
            17 => Exist,
            18 => XDev,
            20 => NotDir,
            21 => IsDir,
            22 => Inval,
            24 => MFile,
            28 => NoSpc,
            32 => Pipe,
            34 => Range,
            36 => NameTooLong,
            38 => NoSys,
            39 => NotEmpty,
            40 => Loop,
            25 => NotTty,
            110 => TimedOut,
            88 => NotSock,
            89 => DestAddrReq,
            90 => MsgSize,
            95 => OpNotSupp,
            98 => AddrInUse,
            99 => AddrNotAvail,
            101 => NetUnreach,
            103 => ConnAborted,
            104 => ConnReset,
            106 => IsConn,
            107 => NotConn,
            111 => ConnRefused,
            113 => HostUnreach,
            114 => Already,
            115 => InProgress,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        use Errno::*;
        match self {
            Perm => "operation not permitted",
            NoEnt => "no such file or directory",
            Srch => "no such process",
            Intr => "interrupted",
            Io => "I/O error",
            NoExec => "exec format error",
            BadF => "bad file handle",
            Child => "no child processes",
            Again => "try again",
            NoMem => "out of memory",
            Acces => "permission denied",
            Fault => "bad address",
            Busy => "resource busy",
            Exist => "already exists",
            XDev => "cross-device link",
            NotDir => "not a directory",
            IsDir => "is a directory",
            Inval => "invalid argument",
            MFile => "too many open handles",
            NoSpc => "no space left",
            Pipe => "broken pipe",
            Range => "out of range",
            NameTooLong => "name too long",
            NoSys => "function not implemented",
            NotEmpty => "directory not empty",
            Loop => "too many levels of symbolic links",
            NotTty => "not a terminal",
            TimedOut => "timed out",
            NotSock => "not a socket",
            DestAddrReq => "destination address required",
            MsgSize => "message too long",
            OpNotSupp => "operation not supported",
            AddrInUse => "address in use",
            AddrNotAvail => "address not available",
            NetUnreach => "network is unreachable",
            ConnAborted => "connection aborted",
            ConnReset => "connection reset by peer",
            IsConn => "already connected",
            NotConn => "not connected",
            ConnRefused => "connection refused",
            HostUnreach => "no route to host",
            Already => "operation already in progress",
            InProgress => "operation in progress",
        }
    }
}

pub type SysResult = Result<u64, Errno>;

/// Largest value a successful syscall may return (so it can't look like an errno).
pub const MAX_RESULT: u64 = i64::MAX as u64;

pub fn encode(r: SysResult) -> i64 {
    match r {
        Ok(v) => v as i64,
        Err(e) => e.code(),
    }
}

pub fn decode(raw: i64) -> SysResult {
    if raw >= 0 {
        Ok(raw as u64)
    } else {
        Err(Errno::from_code(raw).unwrap_or(Errno::Inval))
    }
}

/// `open` flags.
pub mod open {
    pub const READ: u32 = 1 << 0;
    pub const WRITE: u32 = 1 << 1;
    pub const CREATE: u32 = 1 << 2;
    pub const TRUNC: u32 = 1 << 3;
    pub const APPEND: u32 = 1 << 4;
    pub const DIR: u32 = 1 << 5;
    pub const EXCL: u32 = 1 << 6;
    /// Reads/writes fail with `Again` instead of blocking (pipes, ttys). Also a `fcntl` file flag.
    pub const NONBLOCK: u32 = 1 << 7;
}

/// `wait` flags (third argument).
pub mod wait {
    /// Return 0 instead of blocking when no matching child has exited yet.
    pub const NOHANG: u64 = 1;
}

/// Special timestamp arguments of `utimes`/`futimes` (anything else = nanoseconds since the epoch).
pub const TIME_OMIT: u64 = u64::MAX;
pub const TIME_NOW: u64 = u64::MAX - 1;

pub mod utimes {
    /// Do not follow a final symbolic link.
    pub const NOFOLLOW: u64 = 1;
}

/// `flock` operations (Linux values).
pub mod flock {
    pub const SH: u32 = 1;
    pub const EX: u32 = 2;
    pub const NB: u32 = 4;
    pub const UN: u32 = 8;
}

/// `fcntl` commands.
pub mod fcntl {
    /// Duplicate to the lowest free handle >= arg.
    pub const DUPFD: u64 = 0;
    pub const GETFD: u64 = 1;
    pub const SETFD: u64 = 2;
    pub const GETFL: u64 = 3;
    pub const SETFL: u64 = 4;
    pub const SETPIPE_SZ: u64 = 5;
    pub const GETPIPE_SZ: u64 = 6;
    /// Handle flag for `GETFD`/`SETFD`: closed in children (`spawn2` with `INHERIT_ALL`).
    pub const CLOEXEC: u64 = 1;
}

/// Terminal modes (`tcgetattr`/`tcsetattr`). The flag values and `cc` indices are the Linux
/// ones, so C programs written against `<termios.h>` map one to one; only the flags listed in
/// [`termios`] have an effect.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub cc: [u8; termios::NCCS],
}

impl Termios {
    /// What a terminal starts with: canonical (line) input with echo and signal keys.
    pub const fn cooked() -> Termios {
        use termios::*;
        let mut cc = [0u8; NCCS];
        cc[VINTR] = 0x03;
        cc[VERASE] = 0x7f;
        cc[VKILL] = 0x15;
        cc[VEOF] = 0x04;
        cc[VMIN] = 1;
        Termios { iflag: ICRNL, oflag: OPOST | ONLCR, cflag: 0, lflag: ISIG | ICANON | ECHO, cc }
    }
    /// The same terminal in raw mode: bytes are delivered as typed, nothing is echoed and no
    /// key raises a signal.
    pub const fn raw(mut self) -> Termios {
        use termios::*;
        self.iflag &= !ICRNL;
        self.lflag &= !(ISIG | ICANON | ECHO);
        self.cc[VMIN] = 1;
        self.cc[VTIME] = 0;
        self
    }
}

impl Default for Termios {
    fn default() -> Self {
        Termios::cooked()
    }
}

pub mod termios {
    pub const NCCS: usize = 16;
    /// `iflag`: carriage return typed -> newline delivered.
    pub const ICRNL: u32 = 0o400;
    /// `oflag`: output processing; with `ONLCR` a newline is sent as CR LF. (The console always
    /// starts a new line at the left margin; the flags matter for pseudo-terminals.)
    pub const OPOST: u32 = 0o1;
    pub const ONLCR: u32 = 0o4;
    /// `lflag`: Ctrl-C (`cc[VINTR]`) raises `SIGINT` on the foreground group; Ctrl-T reports.
    pub const ISIG: u32 = 0o1;
    /// `lflag`: line input with editing; a read returns whole lines. Without it a read returns
    /// as soon as `cc[VMIN]` bytes arrived (0 = immediately, with whatever is there).
    pub const ICANON: u32 = 0o2;
    /// `lflag`: typed characters are echoed.
    pub const ECHO: u32 = 0o10;
    pub const VINTR: usize = 0;
    pub const VQUIT: usize = 1;
    pub const VERASE: usize = 2;
    pub const VKILL: usize = 3;
    pub const VEOF: usize = 4;
    pub const VTIME: usize = 5;
    pub const VMIN: usize = 6;
}

/// Size of a terminal in character cells.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WinSize {
    pub rows: u16,
    pub cols: u16,
    pub _pad: u32,
}

/// One entry of the `poll` array.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PollFd {
    pub handle: i32,
    pub events: u16,
    pub revents: u16,
}

pub mod poll {
    pub const IN: u16 = 1;
    pub const OUT: u16 = 4;
    pub const ERR: u16 = 8;
    pub const HUP: u16 = 16;
    pub const NVAL: u16 = 32;
}

/// Signals (Linux numbering). Delivery of an unhandled signal terminates the process with status
/// `128 + sig` except for `CHLD`, `URG`, `WINCH` and `CONT` which are ignored by default.
pub mod sig {
    pub const HUP: u32 = 1;
    pub const INT: u32 = 2;
    pub const QUIT: u32 = 3;
    pub const ILL: u32 = 4;
    pub const TRAP: u32 = 5;
    pub const ABRT: u32 = 6;
    pub const BUS: u32 = 7;
    pub const FPE: u32 = 8;
    pub const KILL: u32 = 9;
    pub const USR1: u32 = 10;
    pub const SEGV: u32 = 11;
    pub const USR2: u32 = 12;
    pub const PIPE: u32 = 13;
    pub const ALRM: u32 = 14;
    pub const TERM: u32 = 15;
    pub const CHLD: u32 = 17;
    pub const CONT: u32 = 18;
    pub const STOP: u32 = 19;
    pub const TSTP: u32 = 20;
    pub const URG: u32 = 23;
    pub const WINCH: u32 = 28;
    /// Handler value meaning "default action" / "ignore".
    pub const DFL: u64 = 0;
    pub const IGN: u64 = 1;
    /// `SigAction.flags`.
    pub const SA_SIGINFO: u32 = 4;
    pub const SA_ONSTACK: u32 = 0x0800_0000;
    /// Interrupted calls are restarted after the handler, except sleeps, `poll`, `futex_wait`
    /// and `sigsuspend`, which return `Intr`.
    pub const SA_RESTART: u32 = 0x1000_0000;
    pub const SA_NODEFER: u32 = 0x4000_0000;
    pub const SA_RESETHAND: u32 = 0x8000_0000;
    /// `sigprocmask` operations.
    pub const SIG_BLOCK: u32 = 0;
    pub const SIG_UNBLOCK: u32 = 1;
    pub const SIG_SETMASK: u32 = 2;
    /// `StackT.flags`.
    pub const SS_ONSTACK: u32 = 1;
    pub const SS_DISABLE: u32 = 2;
    /// Smallest alternate stack the kernel accepts.
    pub const MINSIGSTKSZ: u64 = 2048;
    /// `SigInfo.code` values.
    pub const SI_USER: i32 = 0;
    pub const SEGV_MAPERR: i32 = 1;
    pub const SEGV_ACCERR: i32 = 2;
    pub const FPE_INTDIV: i32 = 1;
    pub const ILL_ILLOPC: i32 = 1;
}

/// A signal disposition (`sigaction`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SigAction {
    /// `sig::DFL`, `sig::IGN` or the handler address.
    pub handler: u64,
    pub flags: u32,
    pub _pad: u32,
    /// Extra signals blocked while the handler runs.
    pub mask: u64,
    /// Address of the code that calls `sigreturn` (the handler returns to it).
    pub restorer: u64,
}

/// An alternate signal stack.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct StackT {
    pub sp: u64,
    pub size: u64,
    pub flags: u32,
    pub _pad: u32,
}

/// Second handler argument (`rsi`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SigInfo {
    pub signo: i32,
    pub code: i32,
    /// Faulting address for `SEGV`/`BUS`; 0 otherwise.
    pub addr: u64,
    /// Sender pid for signals sent with `signal`/`tkill`.
    pub pid: u64,
    pub _reserved: [u64; 4],
}

/// Saved user registers (third handler argument, `rdx`); `sigreturn` restores them, so a
/// handler may edit them (e.g. to skip a faulting instruction).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SigContext {
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rax: u64,
    pub rcx: u64,
    pub rsp: u64,
    pub rip: u64,
    pub rflags: u64,
    /// Blocked-signal mask to restore on `sigreturn`.
    pub mask: u64,
}

/// What the kernel pushes on the user stack: `[restorer address][SigFrame]`. The handler is
/// entered with `rsp` pointing at the restorer address; `sigreturn` finds the frame at `rsp`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigFrame {
    pub info: SigInfo,
    pub ctx: SigContext,
    /// `fxsave` image of the interrupted code's FPU/SSE state.
    pub fpu: [u8; 512],
}

/// `spawn2` arguments: the `spawn` arguments plus options.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SpawnArgs2 {
    pub base: SpawnArgs,
    /// Working directory for the child (`cwd_len` 0 = inherit).
    pub cwd: *const u8,
    pub cwd_len: usize,
    pub flags: u32,
    /// With `spawn2::PGROUP`: the group to join (0 = a new group led by the child).
    pub pgid: u32,
}

pub mod spawn2 {
    /// Put the child in the group `pgid` (or a new one when `pgid` is 0).
    pub const PGROUP: u32 = 1;
    /// Make the child's group the foreground group of the terminal on handle 0 (if it is one).
    pub const FOREGROUND: u32 = 2;
    /// The child also gets every open handle of the caller that is not `CLOEXEC`, at the same
    /// numbers (the explicit `handles` pairs are applied afterwards and win).
    pub const INHERIT: u32 = 4;
}

/// An IPv4 socket address.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SockAddr {
    /// Address bytes in network order (`[127, 0, 0, 1]`); all zero = any address.
    pub addr: [u8; 4],
    /// Port in host order; 0 = pick one. Ping sockets use it for the echo sequence number.
    pub port: u16,
    /// `sock::AF_INET`.
    pub family: u16,
}

/// Sockets (ADR 0019).
pub mod sock {
    pub const AF_INET: u16 = 2;
    /// A TCP socket.
    pub const STREAM: u64 = 1;
    /// A UDP socket.
    pub const DGRAM: u64 = 2;
    /// An ICMP echo socket: `sendto` sends one echo request carrying the buffer as its data, with
    /// the destination's `port` as the sequence number; `recvfrom` returns the data of a reply and
    /// its sequence number.
    pub const PING: u64 = 3;
    /// A local socket that keeps message boundaries (`socketpair` only).
    pub const SEQPACKET: u64 = 4;
    /// `socket`/`accept` flag: the handle is closed in children and by `exec`.
    pub const CLOEXEC: u32 = 1 << 31;
    /// `recvfrom` flags.
    pub const MSG_PEEK: u64 = 1;
    /// `sendto`/`recvfrom`: fail with `Again` instead of waiting, for this call only.
    pub const MSG_DONTWAIT: u64 = 2;
    /// `recvmsg`: the handles received are closed by `exec`.
    pub const MSG_CMSG_CLOEXEC: u64 = 4;
    /// Returned in `MsgHdr::flags`: the message did not fit the buffers (the rest is gone).
    pub const MSG_TRUNC: u32 = 1;
    /// Returned in `MsgHdr::flags`: not all handles fit (the others were closed).
    pub const MSG_CTRUNC: u32 = 2;
    /// Most handles one message may carry.
    pub const MAX_PASSED: usize = 253;
    pub const SHUT_RD: u64 = 0;
    pub const SHUT_WR: u64 = 1;
    pub const SHUT_RDWR: u64 = 2;
    pub const NAME_LOCAL: u64 = 0;
    pub const NAME_PEER: u64 = 1;
    /// Receive and send timeouts in milliseconds (0 = wait for ever).
    pub const OPT_RCVTIMEO_MS: u64 = 1;
    pub const OPT_SNDTIMEO_MS: u64 = 2;
    /// IP time-to-live (1 to 255).
    pub const OPT_TTL: u64 = 3;
    /// TCP: send small segments at once (no Nagle).
    pub const OPT_NODELAY: u64 = 4;
    /// UDP: allow sending to the broadcast address.
    pub const OPT_BROADCAST: u64 = 5;
    /// Read only: the pending error of a socket (a failed non-blocking `connect`), as a positive
    /// errno or 0.
    pub const OPT_ERROR: u64 = 6;
    /// Largest datagram payload `sendto` accepts on a UDP or ping socket (no fragmentation).
    pub const MAX_DATAGRAM: usize = 1472;
}

/// The wired network interface (`netif_info`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetInfo {
    /// 1 if the machine has a supported Ethernet controller.
    pub present: u32,
    /// Link speed in Mbit/s; 0 = no link.
    pub link_mbps: u32,
    pub mac: [u8; 6],
    /// Prefix length of `addr`.
    pub prefix: u8,
    pub _pad: u8,
    /// Configured IPv4 address and default gateway (all zero = none).
    pub addr: [u8; 4],
    pub gateway: [u8; 4],
}

/// `netif_config`: the whole configuration; an all-zero `addr` removes it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetConfig {
    pub addr: [u8; 4],
    /// All zero = no default route.
    pub gateway: [u8; 4],
    pub prefix: u8,
    pub _pad: [u8; 3],
}

/// `seek` origins.
pub mod whence {
    pub const SET: u32 = 0;
    pub const CUR: u32 = 1;
    pub const END: u32 = 2;
}

/// `mem_limit` value meaning "no limit" (larger values are clamped to it).
pub const MEM_UNLIMITED: u64 = 1 << 62;

/// `mmap` flags.
pub mod mmap {
    /// Writes go to the file (and are visible to other mappers). Without it the mapping is private
    /// (copy-on-write; the file is never modified).
    pub const SHARED: u32 = 1;
}

/// `map` protection / flags.
pub mod prot {
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const EXEC: u32 = 4;
    /// Added to the protection argument of `map` and `mmap`: the area goes exactly at the
    /// (page-aligned) hint, replacing whatever is mapped there.
    pub const FIXED: u32 = 0x100;
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File = 1,
    Dir = 2,
    Char = 3,
    Pipe = 4,
    /// An open terminal (the console / tty line discipline). Other devices are `Char`.
    Tty = 5,
    /// A symbolic link (only reported when the final component is not followed: `lstat`, `readdir`).
    Symlink = 6,
    /// A network socket.
    Socket = 7,
}

impl FileKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => FileKind::File,
            2 => FileKind::Dir,
            3 => FileKind::Char,
            4 => FileKind::Pipe,
            5 => FileKind::Tty,
            6 => FileKind::Symlink,
            7 => FileKind::Socket,
            _ => return None,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Stat {
    pub kind: u32,
    /// Permission bits only (`0o7777`); the file kind is in `kind`.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub inode: u64,
    pub nlink: u32,
    pub _pad: u32,
    /// Last access, last modification and last status change, in nanoseconds since the Unix
    /// epoch (0 when unknown: the filesystem has no timestamps, or the machine had no clock).
    pub atime_ns: u64,
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    /// The filesystem (mounted volume) the node is on, like Unix `st_dev`: equal for two nodes
    /// exactly when they are on the same filesystem (ABI v9). Lets programs stay on one
    /// filesystem while walking a tree (`install`, `du -x`-style tools).
    pub volume: u64,
}

/// Result of `statfs`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct StatFs {
    pub block_size: u32,
    pub _pad: u32,
    /// Blocks and inodes available to files in total / still free. Filesystems without limits
    /// (tmpfs reports its RAM budget) fill these in as well as they can.
    pub blocks: u64,
    pub free_blocks: u64,
    pub files: u64,
    pub free_files: u64,
}

/// Longest chain of symbolic links `open`/`stat`... follow before failing with `Errno::Loop`.
pub const SYMLOOP_MAX: usize = 40;

pub const NAME_MAX: usize = 255;

/// One directory entry as returned by `readdir`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DirEntry {
    pub kind: u32,
    pub name_len: u32,
    pub inode: u64,
    pub name: [u8; NAME_MAX + 1],
}

impl DirEntry {
    pub const fn empty() -> Self {
        DirEntry { kind: 0, name_len: 0, inode: 0, name: [0; NAME_MAX + 1] }
    }
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }
}

/// Arguments to `spawn`, passed by pointer. All pointers are user addresses.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SpawnArgs {
    pub path: *const u8,
    pub path_len: usize,
    /// Array of `StrRef`.
    pub argv: *const StrRef,
    pub argc: usize,
    pub envp: *const StrRef,
    pub envc: usize,
    /// Array of `(parent_handle, child_handle)` pairs to install in the child.
    pub handles: *const [u32; 2],
    pub nhandles: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StrRef {
    pub ptr: *const u8,
    pub len: usize,
}

/// Standard handles.
pub const STDIN: u32 = 0;
pub const STDOUT: u32 = 1;
pub const STDERR: u32 = 2;

/// Process status as reported by `/sys/procs`-style introspection.
pub const MAX_PATH: usize = 4096;

/// Passed to a new process's entry point in `rcx` (4th argument, after argc/argv/envp).
/// Describes the program's `PT_TLS` template so the runtime can build thread-local storage.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct StartInfo {
    /// ABI version the kernel speaks.
    pub abi_version: u32,
    pub _pad: u32,
    /// Address and size of the initialised TLS image (`.tdata`); `tls_memsz` includes `.tbss`.
    pub tls_addr: u64,
    pub tls_filesz: u64,
    pub tls_memsz: u64,
    pub tls_align: u64,
    /// Added in ABI v5 (position-independent programs). All addresses include the load bias.
    /// Load bias of the program (0 for a fixed-address `ET_EXEC`).
    pub load_base: u64,
    /// Program header table of the program, for a dynamic linker or `dl_iterate_phdr`.
    pub phdr: u64,
    pub phent: u64,
    pub phnum: u64,
    /// Entry point of the program itself (differs from the initial `rip` when an interpreter runs first).
    pub entry: u64,
    /// `PT_DYNAMIC` of the program, 0 for a static executable.
    pub dynamic: u64,
    /// Load base of the interpreter, 0 if none.
    pub interp_base: u64,
    /// Added in ABI v8: the interpreter's program header table (0 if none) and entry count.
    pub interp_phdr: u64,
    pub interp_phnum: u64,
    /// Added in ABI v8: the initial argument and environment vectors (as passed in
    /// `rdi/rsi/rdx`), so a runtime whose start-up code did not run can still find them.
    pub argc: u64,
    pub argv: u64,
    pub envp: u64,
}

/// `futex_wait` timeout meaning "no timeout".
pub const FUTEX_NO_TIMEOUT: u64 = u64::MAX;

/// Passing this as the uid or gid to `chown` leaves that field unchanged.
pub const ID_UNCHANGED: u32 = u32::MAX;

/// Users and permissions: the access check shared by the kernel and (for tools) userland.
pub mod perm {
    /// Mode bits above the `rwx` triplets. A set-user-id (set-group-id) program runs with its
    /// owner's (group's) effective id. In a sticky directory (`/tmp`) only a file's owner, the
    /// directory's owner and root may remove or rename the file.
    pub const SETUID: u32 = 0o4000;
    pub const SETGID: u32 = 0o2000;
    pub const STICKY: u32 = 0o1000;

    /// May `cred` remove or rename an entry owned by `file_uid` in a directory with `dir_mode`
    /// owned by `dir_uid`? (The caller has already checked write permission on the directory.)
    pub fn may_delete(cred: Cred, dir_mode: u32, dir_uid: u32, file_uid: u32) -> bool {
        dir_mode & STICKY == 0 || cred.is_root() || cred.uid == file_uid || cred.uid == dir_uid
    }

    /// May a process with real/effective ids `sender_real`/`sender_eff` signal one whose real
    /// user id is `target_uid`? Root may signal anyone, others only their own processes.
    pub fn may_signal(sender_real: u32, sender_eff: u32, target_uid: u32) -> bool {
        sender_eff == 0 || sender_real == target_uid || sender_eff == target_uid
    }

    /// Permission request bits, same values as the `rwx` triplets in a mode.
    pub const R: u32 = 4;
    pub const W: u32 = 2;
    pub const X: u32 = 1;

    /// Who is asking: one user id and one group id (no supplementary groups).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Cred {
        pub uid: u32,
        pub gid: u32,
    }

    impl Cred {
        pub const ROOT: Cred = Cred { uid: 0, gid: 0 };
        pub const fn is_root(&self) -> bool {
            self.uid == 0
        }
    }

    /// May `cred` do all of `want` (a mask of [`R`], [`W`], [`X`]) to a node owned by
    /// `owner_uid:owner_gid` with permission bits `mode`?
    ///
    /// The first matching class decides (owner, else group, else other), as in Unix. Root passes
    /// everything except executing a non-directory that has no execute bit at all.
    pub fn allowed(cred: Cred, mode: u32, owner_uid: u32, owner_gid: u32, is_dir: bool, want: u32) -> bool {
        let want = want & 7;
        if cred.is_root() {
            return want & X == 0 || is_dir || mode & 0o111 != 0;
        }
        let class = if cred.uid == owner_uid {
            (mode >> 6) & 7
        } else if cred.gid == owner_gid {
            (mode >> 3) & 7
        } else {
            mode & 7
        };
        class & want == want
    }
}

#[cfg(test)]
mod tests {
    use super::perm::*;

    const ALICE: Cred = Cred { uid: 1000, gid: 100 };
    const BOB: Cred = Cred { uid: 1001, gid: 100 };
    const EVE: Cred = Cred { uid: 1002, gid: 200 };

    #[test]
    fn owner_group_other_classes() {
        // rw-r-----, owned by alice:100
        let m = 0o640;
        assert!(allowed(ALICE, m, 1000, 100, false, R | W));
        assert!(!allowed(ALICE, m, 1000, 100, false, X));
        assert!(allowed(BOB, m, 1000, 100, false, R));
        assert!(!allowed(BOB, m, 1000, 100, false, W));
        assert!(!allowed(EVE, m, 1000, 100, false, R));
    }

    #[test]
    fn first_matching_class_wins() {
        // ----rw-rw-: the owner is denied even though group and other would allow it.
        assert!(!allowed(ALICE, 0o066, 1000, 100, false, R));
        assert!(allowed(BOB, 0o066, 1000, 100, false, R | W));
    }

    #[test]
    fn root_bypasses_read_write_but_not_exec_of_plain_files() {
        let root = Cred::ROOT;
        assert!(allowed(root, 0o000, 1000, 100, false, R | W));
        assert!(!allowed(root, 0o644, 1000, 100, false, X));
        assert!(allowed(root, 0o700, 1000, 100, false, X));
        assert!(allowed(root, 0o000, 1000, 100, true, X));
    }

    #[test]
    fn sticky_directories_protect_other_users_files() {
        assert!(may_delete(ALICE, 0o777, 0, 1001));
        assert!(!may_delete(ALICE, 0o1777, 0, 1001));
        assert!(may_delete(ALICE, 0o1777, 0, 1000));
        assert!(may_delete(ALICE, 0o1777, 1000, 1001));
        assert!(may_delete(Cred::ROOT, 0o1777, 5, 1001));
    }

    #[test]
    fn signals_stay_within_one_user() {
        assert!(may_signal(1000, 1000, 1000));
        assert!(!may_signal(1000, 1000, 1001));
        assert!(!may_signal(1000, 1000, 0));
        assert!(may_signal(1000, 0, 1001)); // a set-user-id root program
        assert!(may_signal(0, 0, 1001));
    }

    #[test]
    fn raw_mode_clears_line_processing() {
        use super::{Termios, termios::*};
        let t = Termios::cooked();
        assert!(t.lflag & (ICANON | ECHO | ISIG) == ICANON | ECHO | ISIG);
        let r = t.raw();
        assert_eq!(r.lflag & (ICANON | ECHO | ISIG), 0);
        assert_eq!(r.cc[VMIN], 1);
    }

    #[test]
    fn empty_request_is_always_allowed() {
        assert!(allowed(EVE, 0o000, 1000, 100, false, 0));
    }
}
