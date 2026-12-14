//! POSIX threads over `thread_create` and futexes. One kernel task per thread, sharing the
//! address space. Each thread owns one mapping `[guard | stack | TLS block + TCB]` that the
//! kernel unmaps when the thread exits (same layout as the Rust `std` port).
//!
//! Limits: no cancellation, no thread-specific signal masks, priorities or affinity, and
//! `stdio` streams have no per-stream lock (serialise access to a `FILE` yourself). In
//! dynamically linked programs `ld-rustos.so` allocates a small TLS table per thread lazily; it
//! is not freed when the thread exits.
use crate::alloc::{free, malloc};
use crate::sys::{call, errno};
use abi::StartInfo;
use abi::sys as nr;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering::*};

const EAGAIN: c_int = 11;
const EBUSY: c_int = 16;
const EINVAL: c_int = 22;
const EDEADLK: c_int = 35;
const EPERM: c_int = 1;
const ETIMEDOUT: c_int = 110;
const NO_TIMEOUT: u64 = u64::MAX;

// ---- futex helpers ---------------------------------------------------------------------

fn futex_wait(addr: &AtomicU32, expected: u32, timeout_ms: u64) -> c_int {
    let r = call(nr::FUTEX_WAIT, [addr as *const _ as u64, expected as u64, timeout_ms, 0, 0, 0]);
    if r < 0 && errno() == ETIMEDOUT_KERNEL { ETIMEDOUT } else { 0 }
}
/// The kernel's `Errno::TimedOut` is the POSIX number.
const ETIMEDOUT_KERNEL: c_int = 110;

fn futex_wake(addr: &AtomicU32, n: u64) {
    call(nr::FUTEX_WAKE, [addr as *const _ as u64, n, 0, 0, 0, 0]);
}

/// Milliseconds until the absolute `CLOCK_REALTIME` deadline (rounded up), 0 if already past.
unsafe fn ms_until(abs: *const crate::unistd::timespec) -> u64 {
    // SAFETY: caller passes a valid timespec.
    let (s, ns) = unsafe { ((*abs).tv_sec, (*abs).tv_nsec) };
    let want = (s as i128) * 1_000_000_000 + ns as i128;
    let now = call(nr::CLOCK_NS, [abi::clock::REALTIME, 0, 0, 0, 0, 0]) as i128;
    if want <= now { 0 } else { ((want - now + 999_999) / 1_000_000) as u64 }
}

// ---- thread identity -------------------------------------------------------------------

const RUNNING: u32 = 0;
const DONE: u32 = 1;
const DETACHED: u32 = 2;

#[repr(C)]
pub struct Pthread {
    state: AtomicU32,
    retval: *mut c_void,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
    base: usize,
    len: usize,
    /// Bytes of stack above the guard page at `base`.
    stack: usize,
    /// The kernel's thread id (what `tkill` takes); 0 until known.
    tid: AtomicU32,
}

static mut MAIN: Pthread = Pthread { state: AtomicU32::new(RUNNING), retval: core::ptr::null_mut(), start: None, arg: core::ptr::null_mut(), base: 0, len: 0, stack: 0, tid: AtomicU32::new(0) };
#[thread_local]
static mut SELF: *mut Pthread = core::ptr::null_mut();
#[thread_local]
static mut TID: u32 = 0;
static NEXT_TID: AtomicU32 = AtomicU32::new(1);

// SAFETY (for both): `StartInfo` is plain integers; written once, published through `INFO_STATE`.
static mut TEMPLATE: StartInfo = unsafe { core::mem::zeroed() };
/// 0 = not known yet, 1 = being fetched, 2 = `TEMPLATE` valid.
static INFO_STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The `StartInfo` of this program. `__libc_start` records it; in programs whose start-up code is
/// not ours (a Rust `std` program linked with `libc.a`, such as rustc) it comes from the kernel
/// (`START_INFO`) on first use, and `environ` is initialised from it at the same time.
pub fn start_info() -> StartInfo {
    loop {
        match INFO_STATE.compare_exchange(0, 1, Acquire, Acquire) {
            Ok(_) => {
                let mut si = StartInfo::default();
                call(nr::START_INFO, [&raw mut si as u64, core::mem::size_of::<StartInfo>() as u64, 0, 0, 0, 0]);
                // SAFETY: only the thread that won the exchange writes, before publishing.
                unsafe {
                    TEMPLATE = si;
                    if crate::stdlib::environ.is_null() {
                        crate::stdlib::environ = si.envp as *mut *mut core::ffi::c_char;
                    }
                }
                INFO_STATE.store(2, Release);
                return si;
            }
            // SAFETY: published with Release and never written again.
            Err(2) => return unsafe { *core::ptr::addr_of!(TEMPLATE) },
            Err(_) => core::hint::spin_loop(),
        }
    }
}

/// Remember the start-up data (`__libc_start`, before any thread exists).
pub fn save_template(info: &StartInfo) {
    // SAFETY: single-threaded start-up.
    unsafe { TEMPLATE = *info };
    INFO_STATE.store(2, Release);
    // SAFETY: as above; `MAIN` is the calling thread's record.
    unsafe { (*core::ptr::addr_of!(MAIN)).tid.store(call(nr::GETTID, [0; 6]) as u32, Relaxed) };
}

fn tid() -> u32 {
    // SAFETY: thread-local.
    unsafe {
        if TID == 0 {
            TID = NEXT_TID.fetch_add(1, Relaxed);
        }
        TID
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pthread_self() -> *mut Pthread {
    // SAFETY: thread-local; MAIN is only used for the initial thread.
    unsafe { if SELF.is_null() { &raw mut MAIN } else { SELF } }
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_equal(a: *mut Pthread, b: *mut Pthread) -> c_int {
    (a == b) as c_int
}

#[repr(C)]
pub struct Attr {
    stack: usize,
    detached: c_int,
    /// Lowest address of the stack; only set by `pthread_getattr_np`.
    addr: usize,
}
const DEFAULT_STACK: usize = 256 * 1024;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_init(a: *mut Attr) -> c_int {
    unsafe { *a = Attr { stack: DEFAULT_STACK, detached: 0, addr: 0 } };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_attr_destroy(_a: *mut Attr) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_setstacksize(a: *mut Attr, n: usize) -> c_int {
    if n < 16 * 1024 {
        return EINVAL;
    }
    unsafe { (*a).stack = n };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_getstacksize(a: *const Attr, n: *mut usize) -> c_int {
    unsafe { *n = (*a).stack };
    0
}
/// 0 = joinable, 1 = detached.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_setdetachstate(a: *mut Attr, s: c_int) -> c_int {
    if !(0..=1).contains(&s) {
        return EINVAL;
    }
    unsafe { (*a).detached = s };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_getdetachstate(a: *const Attr, s: *mut c_int) -> c_int {
    unsafe { *s = (*a).detached };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_create(out: *mut *mut Pthread, attr: *const Attr, start: unsafe extern "C" fn(*mut c_void) -> *mut c_void, arg: *mut c_void) -> c_int {
    // SAFETY: raw memory management of the thread block; see the module docs.
    unsafe {
        let info = start_info();
        let (stack, detached) = if attr.is_null() { (DEFAULT_STACK, 0) } else { ((*attr).stack, (*attr).detached) };
        let align = info.tls_align.max(1);
        let blk = info.tls_memsz.next_multiple_of(align);
        let tp_align = align.max(8);
        let tls_len = ((blk + tp_align + 16) as usize).next_multiple_of(4096);
        let stack_len = stack.max(16 * 1024).next_multiple_of(4096);
        let len = 4096 + stack_len + tls_len;
        let base = crate::sys::map(len);
        if base.is_null() {
            return EAGAIN;
        }
        // Reserve the guard page without mapping anything else over it later.
        call(nr::MPROTECT, [base as u64, 4096, 0, 0, 0, 0]);
        let tls_base = base as u64 + (len - tls_len) as u64;
        let tp = (tls_base + blk).next_multiple_of(tp_align);
        if info.tls_filesz > 0 {
            core::ptr::copy_nonoverlapping(info.tls_addr as *const u8, (tp - blk) as *mut u8, info.tls_filesz as usize);
        }
        (tp as *mut u64).write(tp);

        let t = malloc(core::mem::size_of::<Pthread>()) as *mut Pthread;
        if t.is_null() {
            call(nr::UNMAP, [base as u64, len as u64, 0, 0, 0, 0]);
            return EAGAIN;
        }
        t.write(Pthread { state: AtomicU32::new(if detached != 0 { DETACHED } else { RUNNING }), retval: core::ptr::null_mut(), start: Some(start), arg, base: base as usize, len, stack: stack_len, tid: AtomicU32::new(0) });
        let r = call(nr::THREAD_CREATE, [thread_main as extern "C" fn(*mut Pthread) -> ! as usize as u64, tls_base, t as u64, tp, 0, 0]);
        if r < 0 {
            let e = errno();
            free(t as *mut c_void);
            call(nr::UNMAP, [base as u64, len as u64, 0, 0, 0, 0]);
            return e;
        }
        // A detached thread may already be gone, and its record with it.
        if detached == 0 {
            (*t).tid.store(r as u32, Release);
        }
        if !out.is_null() {
            *out = t;
        }
    }
    0
}

extern "C" fn thread_main(t: *mut Pthread) -> ! {
    // SAFETY: `t` was created by pthread_create and lives until joined/finished.
    unsafe {
        SELF = t;
        (*t).tid.store(call(nr::GETTID, [0; 6]) as u32, Release);
        let rv = ((*t).start.unwrap())((*t).arg);
        finish(t, rv)
    }
}

unsafe fn finish(t: *mut Pthread, rv: *mut c_void) -> ! {
    // SAFETY: `t` is the calling thread's own record.
    unsafe {
        run_key_destructors();
        (*t).retval = rv;
        let (base, len) = ((*t).base, (*t).len);
        let prev = (*t).state.swap(DONE, AcqRel);
        if prev == DETACHED {
            free(t as *mut c_void);
        } else {
            futex_wake(&(*t).state, 1);
        }
        call(nr::THREAD_EXIT, [base as u64, len as u64, 0, 0, 0, 0]);
        loop {}
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_exit(rv: *mut c_void) -> ! {
    // SAFETY: own thread record.
    unsafe {
        let t = pthread_self();
        if t == &raw mut MAIN {
            // The initial thread leaving ends the process (no lingering "zombie main").
            crate::stdlib::exit(0);
        }
        finish(t, rv)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_join(t: *mut Pthread, rv: *mut *mut c_void) -> c_int {
    // SAFETY: `t` is a joinable thread created by pthread_create.
    unsafe {
        if t == pthread_self() {
            return EDEADLK;
        }
        let state = &(*t).state;
        if state.load(Acquire) == DETACHED {
            return EINVAL;
        }
        while state.load(Acquire) != DONE {
            futex_wait(state, RUNNING, NO_TIMEOUT);
        }
        if !rv.is_null() {
            *rv = (*t).retval;
        }
        free(t as *mut c_void);
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_detach(t: *mut Pthread) -> c_int {
    // SAFETY: valid thread record.
    unsafe {
        let prev = (*t).state.swap(DETACHED, AcqRel);
        if prev == DONE {
            free(t as *mut c_void);
        } else if prev == DETACHED {
            return EINVAL;
        }
    }
    0
}

// ---- what a garbage collector needs ------------------------------------------------------

/// The initial thread's stack, as the kernel lays it out (`USER_STACK_TOP`, `USER_STACK_SIZE`).
const MAIN_STACK_TOP: usize = 0x0000_7fff_ffff_0000;
const MAIN_STACK_SIZE: usize = 8 * 1024 * 1024;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_getattr_np(t: *mut Pthread, a: *mut Attr) -> c_int {
    // SAFETY: valid thread record and out-pointer.
    unsafe {
        let (addr, stack) = if t == &raw mut MAIN {
            (MAIN_STACK_TOP - MAIN_STACK_SIZE, MAIN_STACK_SIZE)
        } else {
            ((*t).base + 4096, (*t).stack)
        };
        let detached = ((*t).state.load(Acquire) == DETACHED) as c_int;
        *a = Attr { stack, detached, addr };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_attr_getstack(a: *const Attr, addr: *mut *mut c_void, size: *mut usize) -> c_int {
    // SAFETY: standard contract.
    unsafe {
        *addr = (*a).addr as *mut c_void;
        *size = (*a).stack;
    }
    0
}

/// Threads cannot run on a caller's memory: the stack is part of the thread's own mapping.
#[unsafe(no_mangle)]
pub extern "C" fn pthread_attr_setstack(_a: *mut Attr, _addr: *mut c_void, _size: usize) -> c_int {
    95 // ENOTSUP
}

/// No scheduling policies or priorities: every thread is `SCHED_OTHER`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_getschedparam(_t: *mut Pthread, policy: *mut c_int, param: *mut c_int) -> c_int {
    // SAFETY: caller's out-pointers (`struct sched_param` is one int).
    unsafe {
        *policy = 0;
        *param = 0;
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_setschedparam(_t: *mut Pthread, _policy: c_int, _param: *const c_int) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_kill(t: *mut Pthread, sig: c_int) -> c_int {
    const ESRCH: c_int = 3;
    // SAFETY: valid thread record.
    let tid = unsafe { (*t).tid.load(Acquire) };
    if tid == 0 {
        return ESRCH;
    }
    if call(nr::TKILL, [tid as u64, sig as u64, 0, 0, 0, 0]) < 0 { errno() } else { 0 }
}

// ---- mutexes ---------------------------------------------------------------------------

pub const MUTEX_NORMAL: c_int = 0;
pub const MUTEX_RECURSIVE: c_int = 1;
#[allow(dead_code)]
pub const MUTEX_ERRORCHECK: c_int = 2;

/// Matches `pthread_mutex_t` in `pthread.h`. `state`: 0 free, 1 locked, 2 locked with waiters.
#[repr(C)]
pub struct Mutex {
    state: AtomicU32,
    kind: c_int,
    owner: AtomicU32,
    count: u32,
}

#[repr(C)]
pub struct MutexAttr {
    kind: c_int,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutexattr_init(a: *mut MutexAttr) -> c_int {
    unsafe { (*a).kind = MUTEX_NORMAL };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutexattr_destroy(_a: *mut MutexAttr) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutexattr_settype(a: *mut MutexAttr, k: c_int) -> c_int {
    if !(0..=2).contains(&k) {
        return EINVAL;
    }
    unsafe { (*a).kind = k };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutexattr_gettype(a: *const MutexAttr, k: *mut c_int) -> c_int {
    unsafe { *k = (*a).kind };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutex_init(m: *mut Mutex, a: *const MutexAttr) -> c_int {
    unsafe { m.write(Mutex { state: AtomicU32::new(0), kind: if a.is_null() { MUTEX_NORMAL } else { (*a).kind }, owner: AtomicU32::new(0), count: 0 }) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_destroy(_m: *mut Mutex) -> c_int {
    0
}

fn raw_lock(m: &Mutex, timeout: Option<*const crate::unistd::timespec>) -> c_int {
    if m.state.compare_exchange(0, 1, Acquire, Relaxed).is_ok() {
        return 0;
    }
    loop {
        // Mark contended; if it was free we now own it (in the contended state, which only
        // costs one spurious wake on unlock).
        if m.state.swap(2, Acquire) == 0 {
            return 0;
        }
        let ms = match timeout {
            // SAFETY: caller's timespec.
            Some(ts) => unsafe { ms_until(ts) },
            None => NO_TIMEOUT,
        };
        if timeout.is_some() && ms == 0 {
            return ETIMEDOUT;
        }
        if futex_wait(&m.state, 2, ms) == ETIMEDOUT && timeout.is_some() {
            // One last try before giving up.
            if m.state.swap(2, Acquire) == 0 {
                return 0;
            }
            return ETIMEDOUT;
        }
    }
}

unsafe fn lock_impl(m: *mut Mutex, timeout: Option<*const crate::unistd::timespec>) -> c_int {
    // SAFETY: initialised mutex.
    unsafe {
        let m = &mut *m;
        let me = tid();
        if m.kind != MUTEX_NORMAL && m.owner.load(Relaxed) == me && m.state.load(Relaxed) != 0 {
            if m.kind == MUTEX_RECURSIVE {
                m.count += 1;
                return 0;
            }
            return EDEADLK;
        }
        let r = raw_lock(m, timeout);
        if r == 0 {
            m.owner.store(me, Relaxed);
            m.count = 1;
        }
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutex_lock(m: *mut Mutex) -> c_int {
    unsafe { lock_impl(m, None) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutex_timedlock(m: *mut Mutex, ts: *const crate::unistd::timespec) -> c_int {
    unsafe { lock_impl(m, Some(ts)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutex_trylock(m: *mut Mutex) -> c_int {
    // SAFETY: initialised mutex.
    unsafe {
        let m = &mut *m;
        let me = tid();
        if m.kind == MUTEX_RECURSIVE && m.owner.load(Relaxed) == me && m.state.load(Relaxed) != 0 {
            m.count += 1;
            return 0;
        }
        if m.state.compare_exchange(0, 1, Acquire, Relaxed).is_ok() {
            m.owner.store(me, Relaxed);
            m.count = 1;
            0
        } else {
            EBUSY
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_mutex_unlock(m: *mut Mutex) -> c_int {
    // SAFETY: initialised mutex.
    unsafe {
        let m = &mut *m;
        if m.kind != MUTEX_NORMAL {
            if m.state.load(Relaxed) == 0 || m.owner.load(Relaxed) != tid() {
                return EPERM;
            }
            if m.count > 1 {
                m.count -= 1;
                return 0;
            }
        }
        m.owner.store(0, Relaxed);
        m.count = 0;
        if m.state.swap(0, Release) == 2 {
            futex_wake(&m.state, 1);
        }
    }
    0
}

// ---- condition variables ---------------------------------------------------------------

#[repr(C)]
pub struct Cond {
    seq: AtomicU32,
    _pad: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_cond_init(c: *mut Cond, _a: *const c_void) -> c_int {
    unsafe { c.write(Cond { seq: AtomicU32::new(0), _pad: 0 }) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_destroy(_c: *mut Cond) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_condattr_init(_a: *mut c_void) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_condattr_destroy(_a: *mut c_void) -> c_int {
    0
}

unsafe fn cond_wait(c: *mut Cond, m: *mut Mutex, ts: Option<*const crate::unistd::timespec>) -> c_int {
    // SAFETY: initialised objects, mutex held by the caller.
    unsafe {
        let seq = (*c).seq.load(Acquire);
        let ms = match ts {
            Some(t) => ms_until(t),
            None => NO_TIMEOUT,
        };
        pthread_mutex_unlock(m);
        let r = if ts.is_some() && ms == 0 { ETIMEDOUT } else { futex_wait(&(*c).seq, seq, ms) };
        pthread_mutex_lock(m);
        r
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_cond_wait(c: *mut Cond, m: *mut Mutex) -> c_int {
    unsafe { cond_wait(c, m, None) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_cond_timedwait(c: *mut Cond, m: *mut Mutex, ts: *const crate::unistd::timespec) -> c_int {
    unsafe { cond_wait(c, m, Some(ts)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_cond_signal(c: *mut Cond) -> c_int {
    // SAFETY: initialised condvar.
    unsafe {
        (*c).seq.fetch_add(1, Release);
        futex_wake(&(*c).seq, 1);
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_cond_broadcast(c: *mut Cond) -> c_int {
    // SAFETY: initialised condvar.
    unsafe {
        (*c).seq.fetch_add(1, Release);
        futex_wake(&(*c).seq, i32::MAX as u64);
    }
    0
}

// ---- read-write locks ------------------------------------------------------------------

const WRITER: u32 = 0x8000_0000;

#[repr(C)]
pub struct RwLock {
    state: AtomicU32,
    _pad: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_init(l: *mut RwLock, _a: *const c_void) -> c_int {
    unsafe { l.write(RwLock { state: AtomicU32::new(0), _pad: 0 }) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_rwlock_destroy(_l: *mut RwLock) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_rdlock(l: *mut RwLock) -> c_int {
    // SAFETY: initialised lock.
    let s = unsafe { &(*l).state };
    loop {
        let v = s.load(Relaxed);
        if v & WRITER != 0 {
            futex_wait(s, v, NO_TIMEOUT);
        } else if s.compare_exchange(v, v + 1, Acquire, Relaxed).is_ok() {
            return 0;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_tryrdlock(l: *mut RwLock) -> c_int {
    // SAFETY: initialised lock.
    let s = unsafe { &(*l).state };
    let v = s.load(Relaxed);
    if v & WRITER == 0 && s.compare_exchange(v, v + 1, Acquire, Relaxed).is_ok() { 0 } else { EBUSY }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_wrlock(l: *mut RwLock) -> c_int {
    // SAFETY: initialised lock.
    let s = unsafe { &(*l).state };
    loop {
        let v = s.load(Relaxed);
        if v != 0 {
            futex_wait(s, v, NO_TIMEOUT);
        } else if s.compare_exchange(0, WRITER, Acquire, Relaxed).is_ok() {
            return 0;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_trywrlock(l: *mut RwLock) -> c_int {
    // SAFETY: initialised lock.
    if unsafe { &(*l).state }.compare_exchange(0, WRITER, Acquire, Relaxed).is_ok() { 0 } else { EBUSY }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_rwlock_unlock(l: *mut RwLock) -> c_int {
    // SAFETY: initialised lock held by the caller.
    let s = unsafe { &(*l).state };
    let v = s.load(Relaxed);
    let now = if v & WRITER != 0 {
        s.store(0, Release);
        0
    } else {
        s.fetch_sub(1, Release) - 1
    };
    if now == 0 {
        futex_wake(s, i32::MAX as u64);
    }
    0
}

// ---- once, keys, barriers, semaphores --------------------------------------------------

#[repr(C)]
pub struct Once {
    state: AtomicU32,
}

/// 0 = not run, 1 = running, 2 = done.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_once(o: *mut Once, f: extern "C" fn()) -> c_int {
    // SAFETY: initialised once-control.
    let s = unsafe { &(*o).state };
    loop {
        match s.compare_exchange(0, 1, Acquire, Acquire) {
            Ok(_) => {
                f();
                s.store(2, Release);
                futex_wake(s, i32::MAX as u64);
                return 0;
            }
            Err(2) => return 0,
            Err(v) => {
                futex_wait(s, v, NO_TIMEOUT);
            }
        }
    }
}

const MAX_KEYS: usize = 64;
type Dtor = Option<unsafe extern "C" fn(*mut c_void)>;
static KEY_USED: [AtomicU32; MAX_KEYS] = [const { AtomicU32::new(0) }; MAX_KEYS];
static mut KEY_DTOR: [Dtor; MAX_KEYS] = [None; MAX_KEYS];
#[thread_local]
static mut VALS: [*mut c_void; MAX_KEYS] = [core::ptr::null_mut(); MAX_KEYS];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_key_create(key: *mut u32, d: Dtor) -> c_int {
    for (i, u) in KEY_USED.iter().enumerate() {
        if u.compare_exchange(0, 1, AcqRel, Relaxed).is_ok() {
            // SAFETY: slot `i` is ours now.
            unsafe {
                KEY_DTOR[i] = d;
                *key = i as u32;
            }
            return 0;
        }
    }
    EAGAIN
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_key_delete(key: u32) -> c_int {
    match KEY_USED.get(key as usize) {
        Some(u) => {
            u.store(0, Release);
            0
        }
        None => EINVAL,
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_setspecific(key: u32, v: *const c_void) -> c_int {
    if key as usize >= MAX_KEYS {
        return EINVAL;
    }
    // SAFETY: thread-local table.
    unsafe { VALS[key as usize] = v as *mut c_void };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_getspecific(key: u32) -> *mut c_void {
    if key as usize >= MAX_KEYS {
        return core::ptr::null_mut();
    }
    // SAFETY: thread-local table.
    unsafe { VALS[key as usize] }
}

unsafe fn run_key_destructors() {
    // SAFETY: own thread-local table; destructor pointers were stored before the key was used.
    unsafe {
        for _ in 0..4 {
            let mut any = false;
            for i in 0..MAX_KEYS {
                let v = VALS[i];
                if !v.is_null() && KEY_USED[i].load(Acquire) != 0 {
                    if let Some(d) = KEY_DTOR[i] {
                        VALS[i] = core::ptr::null_mut();
                        d(v);
                        any = true;
                    }
                }
            }
            if !any {
                break;
            }
        }
    }
}

#[repr(C)]
pub struct Barrier {
    count: AtomicU32,
    total: u32,
    seq: AtomicU32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_barrier_init(b: *mut Barrier, _a: *const c_void, n: u32) -> c_int {
    if n == 0 {
        return EINVAL;
    }
    unsafe { b.write(Barrier { count: AtomicU32::new(0), total: n, seq: AtomicU32::new(0) }) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_barrier_destroy(_b: *mut Barrier) -> c_int {
    0
}
/// Returns `PTHREAD_BARRIER_SERIAL_THREAD` (-1) in exactly one waiter.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_barrier_wait(b: *mut Barrier) -> c_int {
    // SAFETY: initialised barrier.
    unsafe {
        let b = &*b;
        let seq = b.seq.load(Acquire);
        if b.count.fetch_add(1, AcqRel) + 1 == b.total {
            b.count.store(0, Relaxed);
            b.seq.fetch_add(1, Release);
            futex_wake(&b.seq, i32::MAX as u64);
            return -1;
        }
        while b.seq.load(Acquire) == seq {
            futex_wait(&b.seq, seq, NO_TIMEOUT);
        }
    }
    0
}

#[repr(C)]
pub struct Sem {
    value: AtomicU32,
    _pad: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_init(s: *mut Sem, _shared: c_int, v: u32) -> c_int {
    unsafe { s.write(Sem { value: AtomicU32::new(v), _pad: 0 }) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn sem_destroy(_s: *mut Sem) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_post(s: *mut Sem) -> c_int {
    // SAFETY: initialised semaphore.
    let v = unsafe { &(*s).value };
    v.fetch_add(1, Release);
    futex_wake(v, 1);
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_trywait(s: *mut Sem) -> c_int {
    // SAFETY: initialised semaphore.
    let v = unsafe { &(*s).value };
    loop {
        let cur = v.load(Acquire);
        if cur == 0 {
            crate::sys::set_errno(EAGAIN);
            return -1;
        }
        if v.compare_exchange(cur, cur - 1, AcqRel, Relaxed).is_ok() {
            return 0;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_wait(s: *mut Sem) -> c_int {
    // SAFETY: initialised semaphore.
    let v = unsafe { &(*s).value };
    loop {
        let cur = v.load(Acquire);
        if cur == 0 {
            futex_wait(v, 0, NO_TIMEOUT);
        } else if v.compare_exchange(cur, cur - 1, AcqRel, Relaxed).is_ok() {
            return 0;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_getvalue(s: *mut Sem, out: *mut c_int) -> c_int {
    unsafe { *out = (*s).value.load(Acquire) as c_int };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_getunique_np(t: *const *mut Pthread, id: *mut usize) -> c_int {
    // SAFETY: caller's pointers.
    unsafe { *id = *t as usize };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_getthreadid_np() -> usize {
    pthread_self() as usize
}
