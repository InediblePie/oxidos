//! Typed wrappers over the raw syscalls.

use crate::raw;
use abi::{DirEntry, Errno, FileKind, Stat, StrRef, sys};
use alloc::{string::String, vec::Vec};

pub type Result<T> = core::result::Result<T, Errno>;

pub use abi::open;

pub fn open(path: &str, flags: u32) -> Result<u32> {
    raw(sys::OPEN, [path.as_ptr() as u64, path.len() as u64, flags as u64, 0, 0, 0]).map(|h| h as u32)
}

pub fn close(h: u32) -> Result<()> {
    raw(sys::CLOSE, [h as u64, 0, 0, 0, 0, 0]).map(|_| ())
}

pub fn read(h: u32, buf: &mut [u8]) -> Result<usize> {
    raw(sys::READ, [h as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]).map(|n| n as usize)
}

pub fn write(h: u32, buf: &[u8]) -> Result<usize> {
    raw(sys::WRITE, [h as u64, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0]).map(|n| n as usize)
}

pub fn write_all(h: u32, mut buf: &[u8]) -> Result<()> {
    while !buf.is_empty() {
        let n = write(h, buf)?;
        if n == 0 {
            return Err(Errno::Io);
        }
        buf = &buf[n..];
    }
    Ok(())
}

pub fn seek(h: u32, off: i64, whence: u32) -> Result<u64> {
    raw(sys::SEEK, [h as u64, off as u64, whence as u64, 0, 0, 0])
}

pub fn stat(path: &str) -> Result<Stat> {
    let mut st = Stat::default();
    raw(sys::STAT, [path.as_ptr() as u64, path.len() as u64, &mut st as *mut Stat as u64, 0, 0, 0])?;
    Ok(st)
}

pub fn lstat(path: &str) -> Result<Stat> {
    let mut st = Stat::default();
    raw(sys::LSTAT, [path.as_ptr() as u64, path.len() as u64, &mut st as *mut Stat as u64, 0, 0, 0])?;
    Ok(st)
}

pub fn symlink(target: &str, path: &str) -> Result<()> {
    raw(sys::SYMLINK, [target.as_ptr() as u64, target.len() as u64, path.as_ptr() as u64, path.len() as u64, 0, 0]).map(|_| ())
}

pub fn readlink(path: &str) -> Result<String> {
    let mut buf = alloc::vec![0u8; abi::MAX_PATH];
    let n = raw(sys::READLINK, [path.as_ptr() as u64, path.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0])?;
    buf.truncate(n as usize);
    String::from_utf8(buf).map_err(|_| Errno::Inval)
}

pub fn link(existing: &str, new: &str) -> Result<()> {
    raw(sys::LINK, [existing.as_ptr() as u64, existing.len() as u64, new.as_ptr() as u64, new.len() as u64, 0, 0]).map(|_| ())
}

pub fn fsync(h: u32, datasync: bool) -> Result<()> {
    raw(sys::FSYNC, [h as u64, datasync as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn statfs(path: &str) -> Result<abi::StatFs> {
    let mut st = abi::StatFs::default();
    raw(sys::STATFS, [path.as_ptr() as u64, path.len() as u64, &mut st as *mut abi::StatFs as u64, 0, 0, 0])?;
    Ok(st)
}

pub fn fstat(h: u32) -> Result<Stat> {
    let mut st = Stat::default();
    raw(sys::FSTAT, [h as u64, &mut st as *mut Stat as u64, 0, 0, 0, 0])?;
    Ok(st)
}

pub fn dup(h: u32) -> Result<u32> {
    raw(sys::DUP, [h as u64, 0, 0, 0, 0, 0]).map(|h| h as u32)
}

pub fn dup2(old: u32, new: u32) -> Result<()> {
    raw(sys::DUP2, [old as u64, new as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn pipe() -> Result<(u32, u32)> {
    let mut fds = [0u32; 2];
    raw(sys::PIPE, [fds.as_mut_ptr() as u64, 0, 0, 0, 0, 0])?;
    Ok((fds[0], fds[1]))
}

pub fn mkdir(path: &str) -> Result<()> {
    raw(sys::MKDIR, [path.as_ptr() as u64, path.len() as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn chmod(path: &str, mode: u32) -> Result<()> {
    raw(sys::CHMOD, [path.as_ptr() as u64, path.len() as u64, mode as u64, 0, 0, 0]).map(|_| ())
}

pub fn unlink(path: &str) -> Result<()> {
    raw(sys::UNLINK, [path.as_ptr() as u64, path.len() as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn rename(from: &str, to: &str) -> Result<()> {
    raw(sys::RENAME, [from.as_ptr() as u64, from.len() as u64, to.as_ptr() as u64, to.len() as u64, 0, 0]).map(|_| ())
}

pub fn chdir(path: &str) -> Result<()> {
    raw(sys::CHDIR, [path.as_ptr() as u64, path.len() as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn getcwd() -> String {
    let mut buf = [0u8; abi::MAX_PATH];
    match raw(sys::GETCWD, [buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0]) {
        Ok(n) => String::from_utf8_lossy(&buf[..n as usize]).into_owned(),
        Err(_) => String::from("/"),
    }
}

pub fn sleep_ms(ms: u64) {
    let _ = raw(sys::SLEEP_MS, [ms, 0, 0, 0, 0, 0]);
}

pub fn uptime_ms() -> u64 {
    raw(sys::UPTIME_MS, [0; 6]).unwrap_or(0)
}

/// Nanoseconds on `abi::clock::MONOTONIC` or `abi::clock::REALTIME`.
pub fn clock_ns(clock: u64) -> Result<u64> {
    raw(sys::CLOCK_NS, [clock, 0, 0, 0, 0, 0])
}

/// Sleep at least `ns` nanoseconds.
pub fn nanosleep(ns: u64) {
    let _ = raw(sys::NANOSLEEP, [ns, 0, 0, 0, 0, 0]);
}

pub fn kill(pid: u64) -> Result<()> {
    raw(sys::KILL, [pid, 0, 0, 0, 0, 0]).map(|_| ())
}

/// Wait for a child (`pid` 0 = any). Returns (pid, exit status).
pub fn wait(pid: u64) -> Result<(u64, i32)> {
    let mut status = 0i32;
    let p = raw(sys::WAIT, [pid, &mut status as *mut i32 as u64, 0, 0, 0, 0])?;
    Ok((p, status))
}

/// Start a program. `handles` are `(my_handle, child_handle)` pairs.
pub fn spawn(path: &str, argv: &[&str], env: &[&str], handles: &[(u32, u32)]) -> Result<u64> {
    let refs = |v: &[&str]| -> Vec<StrRef> { v.iter().map(|s| StrRef { ptr: s.as_ptr(), len: s.len() }).collect() };
    let (a, e) = (refs(argv), refs(env));
    let h: Vec<[u32; 2]> = handles.iter().map(|&(p, c)| [p, c]).collect();
    let sa = abi::SpawnArgs {
        path: path.as_ptr(),
        path_len: path.len(),
        argv: a.as_ptr(),
        argc: a.len(),
        envp: e.as_ptr(),
        envc: e.len(),
        handles: h.as_ptr(),
        nhandles: h.len(),
    };
    raw(sys::SPAWN, [&sa as *const abi::SpawnArgs as u64, 0, 0, 0, 0, 0])
}

/// `spawn2`: like [`spawn`] plus `abi::spawn2` flags and a process group (`pgid` 0 with
/// `PGROUP` = a new group led by the child).
pub fn spawn_ex(path: &str, argv: &[&str], env: &[&str], handles: &[(u32, u32)], flags: u32, pgid: u32) -> Result<u64> {
    let refs = |v: &[&str]| -> Vec<StrRef> { v.iter().map(|s| StrRef { ptr: s.as_ptr(), len: s.len() }).collect() };
    let (a, e) = (refs(argv), refs(env));
    let h: Vec<[u32; 2]> = handles.iter().map(|&(p, c)| [p, c]).collect();
    let sa = abi::SpawnArgs2 {
        base: abi::SpawnArgs {
            path: path.as_ptr(),
            path_len: path.len(),
            argv: a.as_ptr(),
            argc: a.len(),
            envp: e.as_ptr(),
            envc: e.len(),
            handles: h.as_ptr(),
            nhandles: h.len(),
        },
        cwd: core::ptr::null(),
        cwd_len: 0,
        flags,
        pgid,
    };
    raw(sys::SPAWN2, [&sa as *const abi::SpawnArgs2 as u64, 0, 0, 0, 0, 0])
}

/// Process group of `pid` (0 = this process).
pub fn getpgid(pid: u64) -> Result<u64> {
    raw(sys::GETPGID, [pid, 0, 0, 0, 0, 0])
}

pub fn setpgid(pid: u64, pgid: u64) -> Result<()> {
    raw(sys::SETPGID, [pid, pgid, 0, 0, 0, 0]).map(|_| ())
}

/// Make `pgid` the foreground group of the terminal on handle `h`.
pub fn tcsetpgrp(h: u32, pgid: u64) -> Result<()> {
    raw(sys::TCSETPGRP, [h as u64, pgid, 0, 0, 0, 0]).map(|_| ())
}

/// Ignore the signals in `mask` (bit n = signal n); returns the old mask.
pub fn sigignore(mask: u64) -> Result<u64> {
    raw(sys::SIGIGNORE, [mask, 0, 0, 0, 0, 0])
}

/// The calling process's group and terminal helpers used by the shell.
pub fn tcgetpgrp(h: u32) -> Result<u64> {
    raw(sys::TCGETPGRP, [h as u64, 0, 0, 0, 0, 0])
}

/// The modes of the terminal on handle `h` (`NotTty` if it is not one).
pub fn tcgetattr(h: u32) -> Result<abi::Termios> {
    let mut t = abi::Termios::cooked();
    raw(sys::TCGETATTR, [h as u64, &mut t as *mut abi::Termios as u64, 0, 0, 0, 0])?;
    Ok(t)
}

pub fn tcsetattr(h: u32, t: &abi::Termios) -> Result<()> {
    raw(sys::TCSETATTR, [h as u64, t as *const abi::Termios as u64, 0, 0, 0, 0]).map(|_| ())
}

/// (columns, rows) of the terminal on handle `h`.
pub fn winsize(h: u32) -> Result<(usize, usize)> {
    let mut w = abi::WinSize::default();
    raw(sys::TCGETWINSIZE, [h as u64, &mut w as *mut abi::WinSize as u64, 0, 0, 0, 0])?;
    Ok((w.cols as usize, w.rows as usize))
}

/// Is handle `h` a terminal?
pub fn isatty(h: u32) -> bool {
    fstat(h).is_ok_and(|st| st.kind == FileKind::Tty as u32)
}

/// Wait up to `timeout_ms` (negative = forever) for `h` to become readable.
pub fn poll_in(h: u32, timeout_ms: i64) -> bool {
    let mut fd = abi::PollFd { handle: h as i32, events: abi::poll::IN, revents: 0 };
    matches!(raw(sys::POLL, [&mut fd as *mut abi::PollFd as u64, 1, timeout_ms as u64, 0, 0, 0]), Ok(n) if n > 0)
        && fd.revents & abi::poll::IN != 0
}

/// Real and effective user ids.
pub fn getuid() -> u32 {
    raw(sys::GETUID, [0; 6]).unwrap_or(0) as u32
}
pub fn geteuid() -> u32 {
    raw(sys::GETEUID, [0; 6]).unwrap_or(0) as u32
}

/// `fork`: 0 in the child, the child's pid in the parent.
pub fn fork() -> Result<u64> {
    raw(sys::FORK, [0; 6])
}

/// Replace this program (returns only on failure).
pub fn exec(path: &str, argv: &[&str], env: &[&str]) -> Errno {
    let refs = |v: &[&str]| -> Vec<StrRef> { v.iter().map(|s| StrRef { ptr: s.as_ptr(), len: s.len() }).collect() };
    let (a, e) = (refs(argv), refs(env));
    match raw(sys::EXEC, [path.as_ptr() as u64, path.len() as u64, a.as_ptr() as u64, a.len() as u64, e.as_ptr() as u64, e.len() as u64]) {
        Err(e) => e,
        Ok(_) => Errno::Inval,
    }
}

/// Send `sig` to process `pid` (or to the group `-pid` when negative).
pub fn signal(pid: i64, sig: u32) -> Result<()> {
    raw(sys::SIGNAL, [pid as u64, sig as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Duplicate `h` to the lowest free handle that is at least `min`.
pub fn dup_above(h: u32, min: u32) -> Result<u32> {
    raw(sys::FCNTL, [h as u64, abi::fcntl::DUPFD, min as u64, 0, 0, 0]).map(|h| h as u32)
}

core::arch::global_asm!(
    ".globl __libsys_sigreturn",
    "__libsys_sigreturn:",
    "mov eax, {nr}",
    "syscall",
    "ud2",
    nr = const abi::sys::SIGRETURN,
);
unsafe extern "C" {
    fn __libsys_sigreturn();
}

/// What to do when signal `sig` arrives.
pub enum Disposition {
    Default,
    Ignore,
    /// Run this function (on the interrupted thread's stack). Blocking calls that were
    /// interrupted return `Errno::Intr`. The handler may only do async-signal-safe things:
    /// in practice, set an atomic flag.
    Handler(extern "C" fn(u64)),
}

pub fn sigaction(sig: u32, d: Disposition) -> Result<()> {
    let act = abi::SigAction {
        handler: match d {
            Disposition::Default => abi::sig::DFL,
            Disposition::Ignore => abi::sig::IGN,
            Disposition::Handler(f) => f as usize as u64,
        },
        flags: 0,
        _pad: 0,
        mask: 0,
        restorer: __libsys_sigreturn as *const () as usize as u64,
    };
    raw(sys::SIGACTION, [sig as u64, &act as *const abi::SigAction as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Like [`wait`] but returns `Ok(None)` instead of blocking when no child has exited.
pub fn try_wait(pid: u64) -> Result<Option<(u64, i32)>> {
    let mut status = 0i32;
    match raw(sys::WAIT, [pid, &mut status as *mut i32 as u64, abi::wait::NOHANG, 0, 0, 0])? {
        0 => Ok(None),
        p => Ok(Some((p, status))),
    }
}

/// Read one directory entry; `None` at the end.
pub fn readdir(h: u32) -> Result<Option<DirEntry>> {
    let mut e = DirEntry::empty();
    match raw(sys::READDIR, [h as u64, &mut e as *mut DirEntry as u64, 0, 0, 0, 0])? {
        0 => Ok(None),
        _ => Ok(Some(e)),
    }
}

/// List a directory's entries (name, kind), in directory order.
pub fn list_dir(path: &str) -> Result<Vec<(String, Option<FileKind>)>> {
    let h = open(path, open::READ | open::DIR)?;
    let mut out = Vec::new();
    let r = loop {
        match readdir(h) {
            Ok(Some(e)) => out.push((String::from_utf8_lossy(e.name()).into_owned(), FileKind::from_u32(e.kind))),
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    let _ = close(h);
    r.map(|_| out)
}

pub fn read_to_end(h: u32) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match read(h, &mut buf)? {
            0 => return Ok(data),
            n => data.extend_from_slice(&buf[..n]),
        }
    }
}

pub fn read_file(path: &str) -> Result<Vec<u8>> {
    let h = open(path, open::READ)?;
    let r = read_to_end(h);
    let _ = close(h);
    r
}

/// Buffered line reader over a handle.
pub struct LineReader {
    h: u32,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl LineReader {
    pub fn new(h: u32) -> Self {
        LineReader { h, buf: Vec::new(), pos: 0, eof: false }
    }

    /// Next line without its trailing newline; `Ok(None)` at EOF.
    pub fn read_line(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(i) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&self.buf[self.pos..self.pos + i]).into_owned();
                self.pos += i + 1;
                return Ok(Some(line));
            }
            if self.eof {
                if self.pos < self.buf.len() {
                    let line = String::from_utf8_lossy(&self.buf[self.pos..]).into_owned();
                    self.pos = self.buf.len();
                    return Ok(Some(line));
                }
                return Ok(None);
            }
            self.buf.drain(..self.pos);
            self.pos = 0;
            let mut tmp = [0u8; 1024];
            match read(self.h, &mut tmp)? {
                0 => self.eof = true,
                n => self.buf.extend_from_slice(&tmp[..n]),
            }
        }
    }
}
