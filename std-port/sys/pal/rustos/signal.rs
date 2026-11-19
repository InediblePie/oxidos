//! Signal plumbing inside std: the `sigreturn` trampoline, per-thread alternate stacks and the
//! SIGSEGV/SIGBUS handler that turns a stack overflow into a diagnostic + abort (like the unix
//! port does) instead of a silent kill.
use super::{abi, call};
use crate::cell::Cell;
use crate::ffi::c_void;

core::arch::global_asm!(
    ".globl __rustos_restore_rt",
    "__rustos_restore_rt:",
    "mov eax, {nr}",
    "syscall",
    "ud2",
    nr = const abi::sys::SIGRETURN,
);
unsafe extern "C" {
    fn __rustos_restore_rt();
}

/// Address of the code a handler returns into (it calls `sigreturn`).
pub fn restorer() -> u64 {
    __rustos_restore_rt as *const () as usize as u64
}

/// Size of the alternate signal stack each thread owns.
pub const ALT_LEN: usize = 32 * 1024;

/// Guard range of the running thread: a fault inside it is a stack overflow.
#[thread_local]
static GUARD: Cell<(usize, usize)> = Cell::new((0, 0));

/// Give the calling thread its alternate stack and tell the handler where its guard page is.
///
/// # Safety
/// `alt..alt+ALT_LEN` must stay mapped for the thread's life.
pub unsafe fn thread_init(alt: *mut u8, guard_lo: usize, guard_hi: usize) {
    GUARD.set((guard_lo, guard_hi));
    let st = abi::StackT { sp: alt as u64, size: ALT_LEN as u64, flags: 0, _pad: 0 };
    let _ = call::raw(abi::sys::SIGALTSTACK, [&st as *const _ as u64, 0, 0, 0, 0, 0]);
}

/// Process start: handlers for SIGSEGV/SIGBUS and the main thread's alternate stack.
pub fn init() {
    // The kernel puts the main stack's top at 0x7fff_ffff_0000 and allows it to grow 8 MiB;
    // the 1 MiB below is reserved, so a fault there is an overflow.
    const MAIN_STACK_LO: usize = 0x7fff_ffff_0000 - 8 * 1024 * 1024;
    if let Ok(alt) = call::map(ALT_LEN) {
        // SAFETY: a fresh mapping that is never unmapped.
        unsafe { thread_init(alt, MAIN_STACK_LO - 1024 * 1024, MAIN_STACK_LO) };
    }
    for s in [abi::sig::SEGV, abi::sig::BUS] {
        let act = abi::SigAction {
            handler: overflow_handler as *const () as usize as u64,
            flags: abi::sig::SA_SIGINFO | abi::sig::SA_ONSTACK,
            _pad: 0,
            mask: 0,
            restorer: restorer(),
        };
        let _ = call::raw(abi::sys::SIGACTION, [s as u64, &act as *const _ as u64, 0, 0, 0, 0]);
    }
}

extern "C" fn overflow_handler(sig: i32, info: *const abi::SigInfo, _ctx: *mut c_void) {
    // SAFETY: the kernel passes a valid SigInfo.
    let addr = unsafe { (*info).addr } as usize;
    let (lo, hi) = GUARD.get();
    if addr >= lo && addr < hi {
        let _ = call::write(2, b"\nthread has overflowed its stack\nfatal runtime error: stack overflow, aborting\n");
        super::abort_internal();
    }
    // Not ours: restore the default action and return; the access faults again and kills us
    // (or reaches a handler the program installed after us).
    let act = abi::SigAction::default();
    let _ = call::raw(abi::sys::SIGACTION, [sig as u64, &act as *const _ as u64, 0, 0, 0, 0]);
}
