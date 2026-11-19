//! Signal handlers for rustos programs. Thin, unsafe wrappers over the kernel calls (ADR 0010).
//!
//! A handler runs on the interrupted thread's stack (or the alternate stack with
//! `SA_ONSTACK`), is entered with `fn(sig: i32, info: *const SigInfo, ctx: *mut SigContext)`
//! and leaves through the trampoline that [`sigaction`] fills in. Blocking calls interrupted by
//! a handled signal fail with `ErrorKind::Interrupted`; there is no `SA_RESTART`.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::io;
use crate::sys::abi::sys;
use crate::sys::call;

macro_rules! mirror {
    ($(#[$m:meta])* $name:ident { $($f:ident : $t:ty),* $(,)? }) => {
        $(#[$m])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default)]
        #[stable(feature = "rustos_ext", since = "1.100.0")]
        pub struct $name {
            $(#[stable(feature = "rustos_ext", since = "1.100.0")] pub $f: $t,)*
        }
    };
}

mirror!(/// A disposition: `handler` is `sig::DFL`, `sig::IGN` or a function address.
    SigAction { handler: u64, flags: u32, _pad: u32, mask: u64, restorer: u64 });
mirror!(/// An alternate signal stack.
    StackT { sp: u64, size: u64, flags: u32, _pad: u32 });
mirror!(/// Second handler argument.
    SigInfo { signo: i32, code: i32, addr: u64, pid: u64, _reserved0: u64, _reserved1: u64, _reserved2: u64, _reserved3: u64 });
mirror!(/// Saved registers (third handler argument); edits are restored by `sigreturn`.
    SigContext { r8: u64, r9: u64, r10: u64, r11: u64, r12: u64, r13: u64, r14: u64, r15: u64,
        rdi: u64, rsi: u64, rbp: u64, rbx: u64, rdx: u64, rax: u64, rcx: u64, rsp: u64, rip: u64,
        rflags: u64, mask: u64 });

/// Signal numbers, flags and constants.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub mod sig {
    macro_rules! consts { ($($n:ident : $t:ty),* $(,)?) => {$(
        #[stable(feature = "rustos_ext", since = "1.100.0")]
        pub const $n: $t = crate::sys::abi::sig::$n;
    )*}; }
    consts!(HUP: u32, INT: u32, QUIT: u32, ILL: u32, TRAP: u32, ABRT: u32, BUS: u32, FPE: u32, KILL: u32,
        USR1: u32, SEGV: u32, USR2: u32, PIPE: u32, ALRM: u32, TERM: u32, CHLD: u32, CONT: u32, STOP: u32,
        TSTP: u32, URG: u32, WINCH: u32, DFL: u64, IGN: u64, SA_SIGINFO: u32, SA_ONSTACK: u32,
        SA_RESTART: u32, SA_NODEFER: u32, SA_RESETHAND: u32, SIG_BLOCK: u32, SIG_UNBLOCK: u32,
        SIG_SETMASK: u32, SS_ONSTACK: u32, SS_DISABLE: u32, MINSIGSTKSZ: u64);
}

/// Install (`act`) and/or fetch (`old`) the disposition of `signo`. If `act.handler` is a
/// function address and `act.restorer` is 0, the standard trampoline is used.
///
/// # Safety
/// `act.handler` must be `SIG_DFL`/`SIG_IGN` or an `extern "C"` function with the signature
/// above that only does async-signal-safe things.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub unsafe fn sigaction(signo: u32, act: Option<&SigAction>, old: Option<&mut SigAction>) -> io::Result<()> {
    let mut a = act.copied();
    if let Some(a) = a.as_mut() {
        if a.handler > sig::IGN && a.restorer == 0 {
            a.restorer = crate::sys::signal::restorer();
        }
    }
    let ap = a.as_ref().map_or(0, |v| v as *const _ as u64);
    let op = old.map_or(0, |v| v as *mut _ as u64);
    call::raw(sys::SIGACTION, [signo as u64, ap, op, 0, 0, 0]).map(|_| ())
}

/// Change the calling thread's blocked set (`how` = `sig::SIG_BLOCK/UNBLOCK/SETMASK`); returns
/// the previous mask.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn sigprocmask(how: u32, set: u64) -> io::Result<u64> {
    let mut old = 0u64;
    call::raw(sys::SIGPROCMASK, [how as u64, &set as *const _ as u64, &mut old as *mut _ as u64, 0, 0, 0])?;
    Ok(old)
}

/// The calling thread's blocked set.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn blocked() -> io::Result<u64> {
    let mut old = 0u64;
    call::raw(sys::SIGPROCMASK, [0, 0, &mut old as *mut _ as u64, 0, 0, 0])?;
    Ok(old)
}

/// Set (and/or query) the calling thread's alternate signal stack.
///
/// # Safety
/// The memory must stay valid while it is installed.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub unsafe fn sigaltstack(new: Option<&StackT>, old: Option<&mut StackT>) -> io::Result<()> {
    let np = new.map_or(0, |v| v as *const _ as u64);
    let op = old.map_or(0, |v| v as *mut _ as u64);
    call::raw(sys::SIGALTSTACK, [np, op, 0, 0, 0, 0]).map(|_| ())
}

/// Id of the calling thread (the argument of [`tkill`]).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn gettid() -> u64 {
    call::raw(sys::GETTID, [0; 6]).unwrap_or(0)
}

/// Send `signo` to one thread of this process.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn tkill(tid: u64, signo: u32) -> io::Result<()> {
    call::raw(sys::TKILL, [tid, signo as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Send `signo` to the calling thread; a handler has run when this returns.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn raise(signo: u32) -> io::Result<()> {
    tkill(gettid(), signo)
}

/// Replace the blocked set with `mask` and sleep until a handler has run (always returns
/// `Err(Interrupted)` after restoring the old mask).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn sigsuspend(mask: u64) -> io::Result<()> {
    call::raw(sys::SIGSUSPEND, [mask, 0, 0, 0, 0, 0]).map(|_| ())
}

/// Signals that are pending and blocked.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn sigpending() -> io::Result<u64> {
    let mut p = 0u64;
    call::raw(sys::SIGPENDING, [&mut p as *mut _ as u64, 0, 0, 0, 0, 0])?;
    Ok(p)
}
