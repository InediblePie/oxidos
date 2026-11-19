//! Synchronisation primitives: IRQ-safe spinlock, wait queues and a blocking mutex.
//!
//! Rule: any lock that an interrupt handler may take must be an `IrqLock` (held
//! with interrupts off). Locks only used from task context may be plain `spin`
//! locks or the blocking `Mutex`; with a time-sliced scheduler a spinning waiter
//! is eventually preempted, so the holder always makes progress.

use alloc::{collections::VecDeque, sync::Arc};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

/// Saves the interrupt flag and disables interrupts; restores on drop.
pub struct IrqGuard {
    was_enabled: bool,
}

impl IrqGuard {
    pub fn new() -> Self {
        let was_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();
        IrqGuard { was_enabled }
    }
}

impl Drop for IrqGuard {
    fn drop(&mut self) {
        if self.was_enabled {
            x86_64::instructions::interrupts::enable();
        }
    }
}

/// Spin lock. While it is held the holder's CPU does not preempt the holder.
///
/// The kernel is preemptible (the timer interrupt reschedules kernel code too). If the holder
/// of a spin lock could be switched out, a waiter spinning with interrupts off (inside an
/// `IrqLock`, an `IrqGuard`, a `WaitQueue` condition) on the holder's CPU would wait for a task
/// that can never run there again: the machine deadlocks. So taking a `SpinLock` raises the CPU's
/// `preempt_off` count and `sched::preempt_point` defers rescheduling until it is zero; the
/// holder is always running and every waiter, whatever its interrupt state, eventually gets in.
/// A holder must not block (`schedule` asserts it in debug builds). Interrupt handlers must not
/// take a `SpinLock` the interrupted code may hold: use an [`IrqLock`] for data they touch.
pub struct SpinLock<T: ?Sized> {
    inner: spin::Mutex<T>,
}

pub struct SpinLockGuard<'a, T: ?Sized> {
    // Field order matters: the lock is released before preemption is allowed again.
    guard: spin::MutexGuard<'a, T>,
    _np: NoPreempt,
}

/// Preemption of the current task stays off on this CPU while one of these lives.
pub struct NoPreempt {
    counted: bool,
}

impl NoPreempt {
    #[track_caller]
    pub fn new() -> Self {
        if !crate::sched::is_ready() {
            return NoPreempt { counted: false }; // early boot: nothing preempts yet
        }
        // The increment must happen on the CPU we stay on: no interrupt (so no migration)
        // between reading `this_cpu` and raising its count.
        let _irq = IrqGuard::new();
        let cpu = crate::percpu::this_cpu();
        if cpu.preempt_off.fetch_add(1, Ordering::Relaxed) == 0 {
            cpu.preempt_off_at.store(core::panic::Location::caller() as *const _ as u64, Ordering::Relaxed);
        }
        NoPreempt { counted: true }
    }

    /// Where the current CPU's outermost spin lock was taken, if one is held.
    pub fn held_at() -> Option<&'static core::panic::Location<'static>> {
        let cpu = crate::percpu::this_cpu();
        let at = cpu.preempt_off_at.load(Ordering::Relaxed);
        // SAFETY: only `&'static Location` pointers are stored (`new`).
        (cpu.preempt_off.load(Ordering::Relaxed) != 0 && at != 0).then(|| unsafe { &*(at as *const core::panic::Location<'static>) })
    }
}

impl Drop for NoPreempt {
    fn drop(&mut self) {
        if self.counted {
            let _irq = IrqGuard::new();
            crate::percpu::this_cpu().preempt_off.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        SpinLock { inner: spin::Mutex::new(value) }
    }
}

impl<T: ?Sized> SpinLock<T> {
    #[track_caller]
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let np = NoPreempt::new();
        SpinLockGuard { guard: self.inner.lock(), _np: np }
    }

    #[track_caller]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let np = NoPreempt::new();
        self.inner.try_lock().map(|guard| SpinLockGuard { guard, _np: np })
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut()
    }

    /// # Safety
    /// Only for the panic path, when the holder will never run again.
    pub unsafe fn force_unlock(&self) {
        // SAFETY: forwarded to the caller.
        unsafe { self.inner.force_unlock() }
    }
}

impl<T: ?Sized> Deref for SpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T: ?Sized> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for SpinLockGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        (**self).fmt(f)
    }
}

/// Spinlock that keeps interrupts disabled while held.
pub struct IrqLock<T> {
    inner: spin::Mutex<T>,
}

pub struct IrqLockGuard<'a, T> {
    // Field order matters: the lock must be released before interrupts are restored.
    guard: spin::MutexGuard<'a, T>,
    _irq: IrqGuard,
}

impl<T> IrqLock<T> {
    pub const fn new(value: T) -> Self {
        IrqLock { inner: spin::Mutex::new(value) }
    }

    pub fn lock(&self) -> IrqLockGuard<'_, T> {
        let irq = IrqGuard::new();
        IrqLockGuard { guard: self.inner.lock(), _irq: irq }
    }

    /// # Safety
    /// Only for the panic path, when the holder will never run again.
    #[allow(dead_code)]
    pub unsafe fn force_unlock(&self) {
        // SAFETY: forwarded to the caller.
        unsafe { self.inner.force_unlock() }
    }
}

impl<T> Deref for IrqLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T> DerefMut for IrqLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitResult {
    Ready,
    TimedOut,
    Killed,
}

/// Queue of blocked tasks.
pub struct WaitQueue {
    q: IrqLock<VecDeque<Arc<crate::sched::Task>>>,
}

impl WaitQueue {
    pub const fn new() -> Self {
        WaitQueue { q: IrqLock::new(VecDeque::new()) }
    }

    /// Block until `cond()` is true. `cond` runs with interrupts off, so a
    /// wakeup between the check and the sleep cannot be lost. `cond` must only
    /// use atomics or `IrqLock`s. Returns `false` if the task was killed while
    /// waiting (the condition did not become true).
    #[track_caller]
    pub fn wait_until(&self, cond: impl FnMut() -> bool) -> bool {
        self.wait_impl(cond, true, core::panic::Location::caller())
    }

    /// Like `wait_until` but never interrupted by `kill`.
    #[track_caller]
    pub fn wait_until_uninterruptible(&self, cond: impl FnMut() -> bool) {
        self.wait_impl(cond, false, core::panic::Location::caller());
    }

    fn wait_impl(&self, mut cond: impl FnMut() -> bool, interruptible: bool, site: &'static core::panic::Location<'static>) -> bool {
        let me = crate::sched::current();
        me.set_wait_site(Some(site));
        loop {
            let _irq = IrqGuard::new();
            // SMP: a waker on another CPU can run at any moment, so first mark ourselves Blocked
            // and publish on the queue, and only then test the condition. Either the waker finds
            // us queued, or we see its condition change.
            me.mark_blocked();
            self.enqueue(&me);
            let ok = cond();
            if ok || (interruptible && me.interrupted()) {
                if !me.cancel_block() {
                    // A waker already claimed us and queued us to run again; consume that once.
                    crate::sched::schedule();
                }
                self.remove(&me);
                me.set_wait_site(None);
                return ok;
            }
            crate::sched::schedule();
        }
    }

    /// Add `t` once (a spurious wakeup may have left an older entry behind).
    fn enqueue(&self, t: &Arc<crate::sched::Task>) {
        let mut q = self.q.lock();
        q.retain(|x| !Arc::ptr_eq(x, t));
        q.push_back(t.clone());
    }

    fn remove(&self, t: &Arc<crate::sched::Task>) {
        self.q.lock().retain(|x| !Arc::ptr_eq(x, t));
    }

    /// Like `wait_until`, but gives up at tick `deadline` (`u64::MAX` = never).
    #[track_caller]
    pub fn wait_until_deadline(&self, mut cond: impl FnMut() -> bool, deadline: u64) -> WaitResult {
        let me = crate::sched::current();
        me.set_wait_site(Some(core::panic::Location::caller()));
        let result = loop {
            let _irq = IrqGuard::new();
            crate::sched::cancel_sleep(&me);
            me.mark_blocked();
            if deadline != u64::MAX {
                crate::sched::add_sleeper(deadline, &me);
            }
            self.enqueue(&me);
            let r = if cond() {
                Some(WaitResult::Ready)
            } else if me.interrupted() {
                Some(WaitResult::Killed)
            } else if crate::time::ticks() >= deadline {
                Some(WaitResult::TimedOut)
            } else {
                None
            };
            match r {
                Some(r) => {
                    if !me.cancel_block() {
                        crate::sched::schedule();
                    }
                    break r;
                }
                None => crate::sched::schedule(),
            }
        };
        crate::sched::cancel_sleep(&me);
        self.remove(&me);
        me.set_wait_site(None);
        result
    }

    /// Wake waiters. (Always wakes all: entries can be stale after a `kill`, so waking
    /// "one" could wake the wrong task and lose the wakeup.)
    #[allow(dead_code)]
    pub fn wake_one(&self) {
        self.wake_all();
    }

    pub fn wake_all(&self) {
        let all: VecDeque<_> = core::mem::take(&mut *self.q.lock());
        for t in all {
            crate::sched::make_ready(&t);
        }
    }
}

/// Blocking mutex (sleeps instead of spinning). Task context only.
pub struct Mutex<T> {
    locked: AtomicBool,
    wq: WaitQueue,
    data: UnsafeCell<T>,
}

// SAFETY: access to `data` is serialised by `locked`.
unsafe impl<T: Send> Sync for Mutex<T> {}
unsafe impl<T: Send> Send for Mutex<T> {}

pub struct MutexGuard<'a, T> {
    m: &'a Mutex<T>,
}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Mutex { locked: AtomicBool::new(false), wq: WaitQueue::new(), data: UnsafeCell::new(value) }
    }

    #[track_caller]
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.wq.wait_until_uninterruptible(|| self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok());
        MutexGuard { m: self }
    }

    /// Take the lock if it is free right now.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).ok().map(|_| MutexGuard { m: self })
    }
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard proves exclusive ownership.
        unsafe { &*self.m.data.get() }
    }
}
impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves exclusive ownership.
        unsafe { &mut *self.m.data.get() }
    }
}
impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.m.locked.store(false, Ordering::Release);
        self.m.wq.wake_one();
    }
}
