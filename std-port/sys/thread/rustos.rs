//! Threads: one kernel task per thread, sharing the process address space. Each thread gets one
//! mapping `[guard page | stack | TLS block + TCB]`, which the kernel unmaps when the thread exits.
use crate::io;
use crate::num::NonZeroUsize;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::sys::pal::abi::{self, sys};
use crate::sys::pal::{call, tls};
use crate::thread::ThreadInit;
use crate::time::Duration;
use crate::mem;

pub const DEFAULT_MIN_STACK_SIZE: usize = 256 * 1024;

const RUNNING: u32 = 0;
const DONE: u32 = 1;
const DETACHED: u32 = 2;

pub struct Thread {
    /// Completion state shared with the thread: `RUNNING` -> `DONE`, or `DETACHED` if nobody joins.
    state: *const AtomicU32,
}

// SAFETY: `state` is only accessed atomically.
unsafe impl Send for Thread {}
unsafe impl Sync for Thread {}

struct Start {
    init: *mut ThreadInit,
    state: *const AtomicU32,
    base: usize,
    len: usize,
    alt: usize,
}

impl Thread {
    pub unsafe fn new(stack: usize, init: Box<ThreadInit>) -> io::Result<Thread> {
        let info = tls::template();
        let tls_len = tls::size(&info).next_multiple_of(16);
        let stack_len = stack.max(16 * 1024).next_multiple_of(4096);
        // [guard | stack | TLS block | signal stack]; the stack grows down towards the guard.
        let len = 4096 + stack_len + tls_len.next_multiple_of(4096) + crate::sys::pal::signal::ALT_LEN;
        let base = call::map(len)?;
        // Guard page: keep it reserved but inaccessible (unmapping it would let a later `map`
        // reuse it, and the whole block is unmapped again when the thread exits).
        call::protect(base, 4096, 0);
        let tls_base = base as usize + 4096 + stack_len;
        let alt = tls_base + tls_len.next_multiple_of(4096);
        // SAFETY: fresh zeroed mapping; `tls_base` is page-aligned and has `tls::size` bytes.
        let tp = unsafe { tls::install_template(tls_base as *mut u8, &info) };

        let state: *const AtomicU32 = Box::into_raw(Box::new(AtomicU32::new(RUNNING)));
        let start = Box::into_raw(Box::new(Start { init: Box::into_raw(init), state, base: base as usize, len, alt }));

        let r = call::raw(sys::THREAD_CREATE, [thread_start as usize as u64, tls_base as u64, start as u64, tp, 0, 0]);
        match r {
            Ok(_) => Ok(Thread { state }),
            Err(e) => {
                // SAFETY: the thread never started; reclaim everything we leaked above.
                unsafe {
                    let start = Box::from_raw(start);
                    drop(Box::from_raw(start.init));
                    drop(Box::from_raw(start.state as *mut AtomicU32));
                }
                call::unmap(base, len);
                Err(e)
            }
        }
    }

    pub fn join(self) {
        // SAFETY: `state` stays valid until either side frees it (see `finish`).
        let state = unsafe { &*self.state };
        while state.load(Ordering::Acquire) != DONE {
            let _ = call::futex_wait(self.state as *const u32, RUNNING, abi::FUTEX_NO_TIMEOUT);
        }
        // SAFETY: the thread finished and no longer touches `state`.
        unsafe { drop(Box::from_raw(self.state as *mut AtomicU32)) };
        mem::forget(self);
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // Detach: whoever finishes second frees the state.
        // SAFETY: `state` is valid until freed by exactly one side.
        let prev = unsafe { &*self.state }.swap(DETACHED, Ordering::AcqRel);
        if prev == DONE {
            // SAFETY: the thread is done with it.
            unsafe { drop(Box::from_raw(self.state as *mut AtomicU32)) };
        }
    }
}

extern "C" fn thread_start(arg: *mut Start) -> ! {
    // SAFETY: `arg` is the Box leaked in `Thread::new`.
    let Start { init, state, base, len, alt } = unsafe { *Box::from_raw(arg) };
    // SAFETY: the signal stack lives in this thread's block, which outlives the thread's code.
    unsafe { crate::sys::pal::signal::thread_init(alt as *mut u8, base, base + 4096) };
    // SAFETY: as above.
    let init = unsafe { Box::from_raw(init) };
    let rust_start = init.init();
    rust_start();
    // SAFETY: thread exit; no live references to TLS remain.
    unsafe { crate::sys::thread_local::destructors::run() };
    crate::rt::thread_cleanup();
    // Publish completion. After the swap the joiner may free `state`, so only its address is used.
    // SAFETY: `state` is valid until freed by exactly one side.
    let prev = unsafe { &*state }.swap(DONE, Ordering::AcqRel);
    if prev == DETACHED {
        // SAFETY: nobody will ever look at it again.
        unsafe { drop(Box::from_raw(state as *mut AtomicU32)) };
    } else {
        call::futex_wake(state as *const u32, 1);
    }
    call::thread_exit(base as u64, len as u64)
}

pub fn set_name(_name: &crate::ffi::CStr) {}

pub fn current_os_id() -> Option<u64> {
    None
}

pub fn available_parallelism() -> io::Result<NonZeroUsize> {
    let n = call::raw(crate::sys::pal::abi::sys::NCPUS, [0; 6])?;
    Ok(NonZeroUsize::new(n as usize).unwrap_or(NonZeroUsize::MIN))
}

pub fn yield_now() {
    call::yield_now()
}

pub fn sleep(dur: Duration) {
    call::nanosleep(dur.as_nanos().min(u64::MAX as u128) as u64);
}
