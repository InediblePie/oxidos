//! rustos extensions for handle-level I/O: `poll`, non-blocking mode, pipe sizing,
//! close-on-spawn flags and pseudo-terminals.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::fs::File;
use crate::io::{self, Stderr, Stdin, Stdout};
use crate::process::{ChildStderr, ChildStdin, ChildStdout};
use crate::sys::abi::{self, sys};
use crate::sys::fs::File as SysFile;
use crate::sys::handle::Handle;
use crate::sys::{AsInner, FromInner, call};

/// One entry of [`poll`]: a handle number, the events asked for and (after the call) the ready ones.
#[stable(feature = "rustos_ext", since = "1.100.0")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PollFd {
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub handle: i32,
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub events: u16,
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub revents: u16,
}

/// Event bits of [`PollFd`].
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub mod poll_events {
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const IN: u16 = crate::sys::abi::poll::IN;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const OUT: u16 = crate::sys::abi::poll::OUT;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const ERR: u16 = crate::sys::abi::poll::ERR;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const HUP: u16 = crate::sys::abi::poll::HUP;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const NVAL: u16 = crate::sys::abi::poll::NVAL;
}

/// Types that wrap a kernel handle.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub trait AsRawHandle {
    /// The handle number (stays owned by `self`).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn as_raw_handle(&self) -> u32;
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for File {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for Stdin {
    fn as_raw_handle(&self) -> u32 {
        0
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for Stdout {
    fn as_raw_handle(&self) -> u32 {
        1
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for Stderr {
    fn as_raw_handle(&self) -> u32 {
        2
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for ChildStdin {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for ChildStdout {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for ChildStderr {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for crate::io::PipeReader {
    fn as_raw_handle(&self) -> u32 {
        self.0.handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for crate::io::PipeWriter {
    fn as_raw_handle(&self) -> u32 {
        self.0.handle().raw()
    }
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for crate::net::TcpStream {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for crate::net::TcpListener {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
#[stable(feature = "rustos_ext", since = "1.100.0")]
impl AsRawHandle for crate::net::UdpSocket {
    fn as_raw_handle(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}

/// Wait until one of `fds` is ready (or `timeout_ms` passes; negative = forever, 0 = just look).
/// Returns how many entries have non-zero `revents`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn poll(fds: &mut [PollFd], timeout_ms: i64) -> io::Result<usize> {
    call::raw(sys::POLL, [fds.as_mut_ptr() as u64, fds.len() as u64, timeout_ms as u64, 0, 0, 0]).map(|n| n as usize)
}

fn fcntl(h: &impl AsRawHandle, cmd: u64, arg: u64) -> io::Result<u64> {
    call::raw(sys::FCNTL, [h.as_raw_handle() as u64, cmd, arg, 0, 0, 0])
}

/// Make reads and writes on the handle fail with `WouldBlock` instead of waiting
/// (pipes, terminals, pseudo-terminals, sockets).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_nonblocking(h: &impl AsRawHandle, on: bool) -> io::Result<()> {
    let flags = fcntl(h, abi::fcntl::GETFL, 0)? as u32;
    let flags = if on { flags | abi::open::NONBLOCK } else { flags & !abi::open::NONBLOCK };
    fcntl(h, abi::fcntl::SETFL, flags as u64).map(|_| ())
}

/// Close the handle in children started with inheritance of all handles (not the default).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_cloexec(h: &impl AsRawHandle, on: bool) -> io::Result<()> {
    fcntl(h, abi::fcntl::SETFD, if on { abi::fcntl::CLOEXEC } else { 0 }).map(|_| ())
}

/// Capacity of a pipe in bytes.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn pipe_size(h: &impl AsRawHandle) -> io::Result<usize> {
    fcntl(h, abi::fcntl::GETPIPE_SZ, 0).map(|n| n as usize)
}

/// Resize a pipe (rounded up to whole pages); returns the new capacity.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_pipe_size(h: &impl AsRawHandle, bytes: usize) -> io::Result<usize> {
    fcntl(h, abi::fcntl::SETPIPE_SZ, bytes as u64).map(|n| n as usize)
}

/// A new pseudo-terminal: `(master, slave)`. Bytes written to the master are the slave's keyboard
/// input (cooked mode, Ctrl-C reaches the slave's foreground group); what the slave writes is
/// read from the master.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn openpty() -> io::Result<(File, File)> {
    let mut fds = [0u32; 2];
    call::raw(sys::OPENPTY, [fds.as_mut_ptr() as u64, 0, 0, 0, 0, 0])?;
    Ok((
        File::from_inner(SysFile::from_handle(Handle::from_raw(fds[0]))),
        File::from_inner(SysFile::from_handle(Handle::from_raw(fds[1]))),
    ))
}

/// Make `pgid` the foreground process group of the terminal behind `h`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn tcsetpgrp(h: &impl AsRawHandle, pgid: u32) -> io::Result<()> {
    call::raw(sys::TCSETPGRP, [h.as_raw_handle() as u64, pgid as u64, 0, 0, 0, 0]).map(|_| ())
}

/// The foreground process group of the terminal behind `h`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn tcgetpgrp(h: &impl AsRawHandle) -> io::Result<u32> {
    call::raw(sys::TCGETPGRP, [h.as_raw_handle() as u64, 0, 0, 0, 0, 0]).map(|n| n as u32)
}

/// A new handle for the same open file as `h` (like Unix `dup`), as a `File` that owns it.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn dup(h: u32) -> io::Result<File> {
    let n = call::raw(sys::DUP, [h as u64, 0, 0, 0, 0, 0])?;
    Ok(crate::sys::FromInner::from_inner(SysFile::from_handle(Handle::from_raw(n as u32))))
}
