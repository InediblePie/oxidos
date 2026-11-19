//! rustos extensions to `std::process`.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::io;
use crate::sys::abi::sys;
use crate::sys::call;

/// Terminate the process with the given id (unconditional; there are no signals).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn kill(pid: u32) -> io::Result<()> {
    call::raw(sys::KILL, [pid as u64, 0, 0, 0, 0, 0]).map(|_| ())
}

/// Deliver signal `sig` to process `pid`, or to the whole group `-pid` when `pid` is negative.
/// There are no handlers: the target terminates with status `128 + sig` unless it ignores the
/// signal (`SIGKILL` cannot be ignored). `sig` 0 only checks that the target exists.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn signal(pid: i64, sig: u32) -> io::Result<()> {
    call::raw(sys::SIGNAL, [pid as u64, sig as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Signal numbers for [`signal`].
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub mod sig {
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const HUP: u32 = crate::sys::abi::sig::HUP;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const INT: u32 = crate::sys::abi::sig::INT;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const KILL: u32 = crate::sys::abi::sig::KILL;
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub const TERM: u32 = crate::sys::abi::sig::TERM;
}

/// Ignore the signals whose bit (`1 << signal`) is set in `mask`; returns the previous mask.
/// Not inherited by children.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn sigignore(mask: u64) -> io::Result<u64> {
    call::raw(sys::SIGIGNORE, [mask, 0, 0, 0, 0, 0])
}

/// The parent process id (1 after the parent exited).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn getppid() -> u32 {
    call::raw(sys::GETPPID, [0; 6]).unwrap_or(0) as u32
}

/// Process group of `pid` (0 = the calling process).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn getpgid(pid: u32) -> io::Result<u32> {
    call::raw(sys::GETPGID, [pid as u64, 0, 0, 0, 0, 0]).map(|n| n as u32)
}

/// Move `pid` (0 = self; self or a child) into group `pgid` (0 = a group of its own).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn setpgid(pid: u32, pgid: u32) -> io::Result<()> {
    call::raw(sys::SETPGID, [pid as u64, pgid as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Start a new session (and process group) led by the caller; returns its id.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn setsid() -> io::Result<u32> {
    call::raw(sys::SETSID, [0; 6]).map(|n| n as u32)
}

/// Extra options for [`Command`](crate::process::Command).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub trait CommandExt {
    /// Run the child in process group `pgroup` (0 = a new group led by the child).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn process_group(&mut self, pgroup: u32) -> &mut crate::process::Command;
    /// Make the child's group the foreground group of the terminal on its stdin.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn foreground(&mut self) -> &mut crate::process::Command;
    /// Set the program's `argv[0]` (its own name as it sees it), e.g. `-sh` for a login shell.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn arg0<S: AsRef<crate::ffi::OsStr>>(&mut self, arg: S) -> &mut crate::process::Command;
    /// Replace the calling program with this command, in the same process and with the same
    /// open handles (the stdio settings of the `Command` are not applied). Returns only if
    /// that failed.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn exec(&mut self) -> io::Error;
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl CommandExt for crate::process::Command {
    fn process_group(&mut self, pgroup: u32) -> &mut crate::process::Command {
        crate::sys::AsInnerMut::as_inner_mut(self).pgroup(pgroup);
        self
    }
    fn foreground(&mut self) -> &mut crate::process::Command {
        crate::sys::AsInnerMut::as_inner_mut(self).foreground();
        self
    }
    fn arg0<S: AsRef<crate::ffi::OsStr>>(&mut self, arg: S) -> &mut crate::process::Command {
        crate::sys::AsInnerMut::as_inner_mut(self).arg0(arg.as_ref());
        self
    }
    fn exec(&mut self) -> io::Error {
        crate::sys::AsInnerMut::as_inner_mut(self).exec()
    }
}

/// The real user id: the user who started the program. Inside a set-user-id program this
/// differs from [`geteuid`].
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn getuid() -> u32 {
    call::raw(sys::GETUID, [0; 6]).unwrap_or(0) as u32
}

/// The real group id.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn getgid() -> u32 {
    call::raw(sys::GETGID, [0; 6]).unwrap_or(0) as u32
}

/// The effective user id: the one permission checks use (a set-user-id program runs with its
/// file's owner here).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn geteuid() -> u32 {
    call::raw(sys::GETEUID, [0; 6]).unwrap_or(0) as u32
}

/// The effective group id.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn getegid() -> u32 {
    call::raw(sys::GETEGID, [0; 6]).unwrap_or(0) as u32
}

/// Change the user id. A process whose effective user is root may become anyone (real and
/// effective id both change, and it cannot return); anyone else may only set the effective id
/// to the real one, which is how a set-user-id program gives up its privilege.
/// Drop the group first: after `setuid` a non-root process can no longer call `setgid`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn setuid(uid: u32) -> io::Result<()> {
    call::raw(sys::SETUID, [uid as u64, 0, 0, 0, 0, 0]).map(|_| ())
}

/// Change the group id (same rules as [`setuid`]).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn setgid(gid: u32) -> io::Result<()> {
    call::raw(sys::SETGID, [gid as u64, 0, 0, 0, 0, 0]).map(|_| ())
}
