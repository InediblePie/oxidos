//! Preemptive round-robin scheduler with per-CPU run queues (SMP).
//!
//! * Tasks own a heap-allocated kernel stack; `switch_context` swaps stacks.
//! * Every CPU has its own run queue (`CpuSched`), a `current` task and an idle task. The
//!   timer interrupt on each CPU sets that CPU's `need_resched`; `interrupt_dispatch` calls
//!   `schedule()` after the EOI, so kernel code is fully preemptible.
//! * Placement: a woken/new task goes to its previous CPU if that one is idle, otherwise to the
//!   least loaded online CPU (an IPI wakes it if it is idle). An idle CPU that finds its own
//!   queue empty steals from the others, so the load evens out within a tick.
//! * Blocking uses `WaitQueue` (see `sync.rs`). The protocol is "mark Blocked, publish on the
//!   wait queue, re-check the condition, then switch away": a waker on another CPU claims the
//!   task with a Blocked -> Ready compare-exchange, so exactly one party enqueues it.
//! * A task may be woken and picked up by another CPU while its own CPU is still switching away
//!   from it. `Task::on_cpu` covers that window: it is set when a CPU starts running the task and
//!   cleared by the *next* task on that CPU once the old stack pointer has been saved. Such a
//!   task is queued only on that CPU, and stealing skips it, so no CPU ever waits for another to
//!   finish a switch (waiting could form a ring). Dead tasks are only freed when `on_cpu` is clear.
//!
//! Lock order (outermost first): `WaitQueue::q` / futex lists -> `SLEEPERS` -> a run queue ->
//! heap. Two run queues are never locked at once.

use crate::percpu::{self, PerCpu};
use crate::sync::{IrqGuard, IrqLock, WaitQueue};
use alloc::{boxed::Box, collections::VecDeque, string::String, sync::{Arc, Weak}, vec::Vec};
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Ready,
    Running,
    Blocked,
    Dead,
}

pub struct Task {
    pub id: u64,
    pub name: String,
    state: AtomicU8,
    /// Saved kernel stack pointer while not running.
    rsp: AtomicU64,
    kstack: Option<crate::kstack::KStack>,
    entry: crate::sync::SpinLock<Option<Box<dyn FnOnce() + Send>>>,
    exit_wq: WaitQueue,
    /// Process this task belongs to (user tasks only; set before it first runs).
    pub process: IrqLock<Option<Arc<crate::proc::Process>>>,
    killed: AtomicBool,
    /// Blocked-signal mask and thread-directed pending signals (bit n = signal n).
    pub sig_blocked: AtomicU64,
    pub sig_pending: AtomicU64,
    /// A deliverable signal is (probably) waiting: blocking calls return `Intr` (see `signal.rs`).
    sigflag: AtomicBool,
    /// Mask to restore after the handler when `sigsuspend` replaced it (`sig_saved_set`).
    pub sig_saved_mask: AtomicU64,
    pub sig_saved_set: AtomicBool,
    pub altstack: crate::sync::SpinLock<abi::StackT>,
    /// User FS base (TLS pointer), loaded on every switch to this task.
    fs_base: AtomicU64,
    /// Some CPU is running this task or has not finished switching away from it.
    on_cpu: AtomicBool,
    /// Where the task is blocked (`&'static Location` of the wait call, 0 = not waiting), for
    /// the status report (Ctrl-T).
    wait_site: AtomicUsize,
    /// CPU it last ran on (placement hint).
    last_cpu: AtomicUsize,
    /// FPU/SSE registers while a user task is not running.
    fpu: crate::cpustate::FpuArea,
}

impl Task {
    pub fn fs_base(&self) -> u64 {
        self.fs_base.load(Ordering::Relaxed)
    }
    pub fn set_fs_base(&self, v: u64) {
        self.fs_base.store(v, Ordering::Relaxed);
    }
    /// `fork`: give this (not yet running) task a copy of the calling task's live FPU/SSE state.
    pub fn copy_fpu_from_current(&self) {
        let _irq = crate::sync::IrqGuard::new();
        // SAFETY: the area belongs to a task that has not started; the live registers are the
        // caller's, and the kernel never touches the FPU itself.
        unsafe { self.fpu.save() };
    }
    /// `exec`: the calling task starts over with the default FPU/SSE state.
    pub fn reset_fpu_current(&self) {
        let _irq = crate::sync::IrqGuard::new();
        // SAFETY: `self` is the calling task, interrupts are off so it cannot be switched out.
        unsafe {
            self.fpu.reset();
            self.fpu.restore();
        }
    }
    /// Record (or clear) the call site this task is about to block at.
    pub fn set_wait_site(&self, site: Option<&'static core::panic::Location<'static>>) {
        self.wait_site.store(site.map_or(0, |l| l as *const _ as usize), Ordering::Release);
    }
    pub fn state(&self) -> State {
        match self.state.load(Ordering::Acquire) {
            0 => State::Ready,
            1 => State::Running,
            2 => State::Blocked,
            _ => State::Dead,
        }
    }
    fn set_state(&self, s: State) {
        self.state.store(s as u8, Ordering::Release);
    }
    /// Atomically move `from` -> `to`; false if the task was in another state.
    fn transition(&self, from: State, to: State) -> bool {
        self.state.compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    pub fn kstack_top(&self) -> u64 {
        self.kstack.as_ref().map_or(0, |k| k.top())
    }
    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }
    /// Killed, or a signal that has a handler is waiting: blocking waits give up.
    pub fn interrupted(&self) -> bool {
        self.killed.load(Ordering::Acquire) || self.sigflag.load(Ordering::Acquire)
    }
    pub fn set_sigflag(&self, v: bool) {
        self.sigflag.store(v, Ordering::SeqCst);
    }
    /// Block until the task has exited.
    pub fn join(&self) {
        self.exit_wq.wait_until_uninterruptible(|| self.state() == State::Dead);
    }

    /// First step of blocking (interrupts off, called on the running task): declare the task
    /// Blocked *before* publishing it anywhere a waker can find it.
    pub fn mark_blocked(&self) {
        self.set_state(State::Blocked);
    }

    /// Undo `mark_blocked` because the wait condition turned out to hold. Returns false if a
    /// waker already claimed the task (it is then queued to run again, so the caller must
    /// `schedule()` once to let that happen cleanly).
    pub fn cancel_block(&self) -> bool {
        self.transition(State::Blocked, State::Running)
    }
}

/// Per-CPU scheduler state, embedded in `PerCpu`.
pub struct CpuSched {
    rq: IrqLock<VecDeque<Arc<Task>>>,
    /// Length of `rq`, readable without the lock (load estimate, steal filter).
    queued: AtomicUsize,
    /// This CPU is running something other than its idle task.
    busy: AtomicBool,
    /// Reschedule at the next interrupt exit (set by the tick and by the resched IPI).
    need_resched: AtomicBool,
    /// Task we just switched away from; its `on_cpu` is cleared by whoever runs next.
    prev: AtomicPtr<Task>,
    /// The task running here. Only this CPU replaces it; other CPUs may read it (diagnostics).
    current: IrqLock<Option<Arc<Task>>>,
    /// Runs when the queue is empty; never queued, never blocks.
    idle: spin::Once<Arc<Task>>,
    /// Monotonic time up to which this CPU's time has been accounted (0 = not yet).
    stamp: AtomicU64,
    /// Time spent running a task, and in the idle task (`/sys/cpustat`).
    busy_ns: AtomicU64,
    idle_ns: AtomicU64,
}

impl CpuSched {
    pub const fn new() -> Self {
        CpuSched {
            rq: IrqLock::new(VecDeque::new()),
            queued: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            need_resched: AtomicBool::new(false),
            prev: AtomicPtr::new(core::ptr::null_mut()),
            current: IrqLock::new(None),
            idle: spin::Once::new(),
            stamp: AtomicU64::new(0),
            busy_ns: AtomicU64::new(0),
            idle_ns: AtomicU64::new(0),
        }
    }

    fn current(&self) -> Arc<Task> {
        self.current.lock().clone().expect("scheduler not initialised on this cpu")
    }

    fn idle(&self) -> &Arc<Task> {
        self.idle.get().expect("scheduler not initialised on this cpu")
    }

    /// Runnable tasks including the one running.
    fn load(&self) -> usize {
        self.queued.load(Ordering::Relaxed) + self.busy.load(Ordering::Relaxed) as usize
    }

    /// (busy, idle) nanoseconds since the scheduler started on this CPU.
    pub fn times(&self) -> (u64, u64) {
        (self.busy_ns.load(Ordering::Relaxed), self.idle_ns.load(Ordering::Relaxed))
    }

    /// Charge the time since the last call to `cur`, the task that has been running. Every tick
    /// comes through `schedule`, so a task that keeps its CPU is charged 100 times a second.
    fn account(&self, cur: &Arc<Task>) {
        let now = crate::time::monotonic_ns();
        let then = self.stamp.swap(now, Ordering::Relaxed);
        if then == 0 {
            return;
        }
        let spent = now.saturating_sub(then);
        if Arc::ptr_eq(cur, self.idle()) {
            self.idle_ns.fetch_add(spent, Ordering::Relaxed);
        } else {
            self.busy_ns.fetch_add(spent, Ordering::Relaxed);
            if let Some(p) = cur.process.lock().as_ref() {
                p.cpu_ns.fetch_add(spent, Ordering::Relaxed);
            }
        }
    }

    /// Ask this CPU to reschedule at its next interrupt exit.
    pub fn request_resched(&self) {
        self.need_resched.store(true, Ordering::Relaxed);
    }
}

static READY: AtomicBool = AtomicBool::new(false);
static SLEEPERS: IrqLock<Vec<(u64, Arc<Task>)>> = IrqLock::new(Vec::new());
static DEAD: IrqLock<Vec<Arc<Task>>> = IrqLock::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

global_asm!(
    r#"
    .global switch_context
    // switch_context(old_rsp: *mut u64 [rdi], new_rsp: u64 [rsi])
    switch_context:
        push rbp
        push rbx
        push r12
        push r13
        push r14
        push r15
        mov [rdi], rsp
        mov rsp, rsi
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbx
        pop rbp
        ret
    "#
);

unsafe extern "C" {
    fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

fn bare_task(name: &str, state: State, kstack: Option<crate::kstack::KStack>, rsp: u64, entry: Option<Box<dyn FnOnce() + Send>>) -> Arc<Task> {
    let t = Arc::new(Task {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        name: String::from(name),
        state: AtomicU8::new(state as u8),
        rsp: AtomicU64::new(rsp),
        kstack,
        entry: crate::sync::SpinLock::new(entry),
        exit_wq: WaitQueue::new(),
        process: IrqLock::new(None),
        killed: AtomicBool::new(false),
        sig_blocked: AtomicU64::new(0),
        sig_pending: AtomicU64::new(0),
        sigflag: AtomicBool::new(false),
        sig_saved_mask: AtomicU64::new(0),
        sig_saved_set: AtomicBool::new(false),
        altstack: crate::sync::SpinLock::new(abi::StackT { sp: 0, size: 0, flags: abi::sig::SS_DISABLE, _pad: 0 }),
        fs_base: AtomicU64::new(0),
        on_cpu: AtomicBool::new(false),
        wait_site: AtomicUsize::new(0),
        last_cpu: AtomicUsize::new(0),
        fpu: crate::cpustate::FpuArea::new(),
    });
    let mut all = ALL_TASKS.lock();
    all.retain(|w| w.strong_count() > 0);
    all.push(Arc::downgrade(&t));
    drop(all);
    t
}

/// Every task that still exists (for the status report; tasks blocked on a wait queue are on no
/// run queue). Task context only.
static ALL_TASKS: crate::sync::SpinLock<Vec<Weak<Task>>> = crate::sync::SpinLock::new(Vec::new());

/// One line per task: id, state, name, process, and where a blocked task waits. Printed by the
/// terminal's status key (Ctrl-T), so a machine whose foreground job hangs can be inspected.
pub fn status_report() -> String {
    use core::fmt::Write;
    let tasks: Vec<Arc<Task>> = ALL_TASKS.lock().iter().filter_map(Weak::upgrade).collect();
    let mut s = alloc::format!("{} tasks, {} free frames, uptime {} ms\n", tasks.len(), crate::pmm::free_frames(), crate::time::uptime_ms());
    for t in &tasks {
        let pid = t.process.lock().as_ref().map_or(0, |p| p.pid);
        let _ = write!(s, "  {:>4} {:<8} pid {:>4} {:<16}", t.id, alloc::format!("{:?}", t.state()), pid, t.name);
        let site = t.wait_site.load(Ordering::Acquire);
        if site != 0 && t.state() == State::Blocked {
            // SAFETY: only `&'static Location` pointers are stored (`set_wait_site`).
            let loc = unsafe { &*(site as *const core::panic::Location<'static>) };
            let _ = write!(s, " waits at {}:{}", loc.file(), loc.line());
        }
        s.push('\n');
    }
    s
}

/// `None` if there is no memory for its kernel stack.
fn new_task(name: &str, entry: Box<dyn FnOnce() + Send>) -> Option<Arc<Task>> {
    let kstack = crate::kstack::KStack::new()?;
    let top = kstack.top() & !0xF;
    // Initial frame popped by switch_context: 6 callee-saved regs, then `ret` into the trampoline.
    let rsp = top - 16 - 6 * 8;
    // SAFETY: the stack was just allocated and is exclusively ours.
    unsafe {
        let p = rsp as *mut u64;
        for i in 0..6 {
            p.add(i).write(0);
        }
        p.add(6).write(task_trampoline as *const () as usize as u64);
        p.add(7).write(0); // fake return address of the trampoline
    }
    Some(bare_task(name, State::Ready, Some(kstack), rsp, Some(entry)))
}

extern "C" fn task_trampoline() -> ! {
    finish_switch();
    reap();
    x86_64::instructions::interrupts::enable();
    let entry = current().entry.lock().take().expect("task started twice");
    entry();
    exit_current()
}

/// Run by whichever task resumes on a CPU after `switch_context`: the previous task's stack
/// pointer is saved by now, so other CPUs may run it.
fn finish_switch() {
    let prev = percpu::this_cpu().sched.prev.swap(core::ptr::null_mut(), Ordering::Relaxed);
    if !prev.is_null() {
        // SAFETY: `prev` is kept alive by a queue, a wait list or `DEAD` until its `on_cpu` clears.
        unsafe { (*prev).on_cpu.store(false, Ordering::Release) };
    }
}

/// Bootstrap processor: turn the boot thread into task "main" and create its idle task.
pub fn init() {
    let cpu = percpu::init_bsp();
    let main = bare_task("main", State::Running, None, 0, None);
    main.on_cpu.store(true, Ordering::Relaxed);
    let idle = new_task("idle", Box::new(|| loop {
        x86_64::instructions::interrupts::enable_and_hlt();
    }))
    .expect("no memory for the idle task's stack");
    *cpu.sched.current.lock() = Some(main);
    cpu.sched.idle.call_once(|| idle);
    cpu.sched.busy.store(true, Ordering::Relaxed);
    cpu.online.store(true, Ordering::Release);
    READY.store(true, Ordering::Release);
    info!("scheduler: ready (main + idle)");
}

/// Application processor: its boot context becomes this CPU's idle task. `cpu` is already
/// installed in GS.
pub fn init_ap(cpu: &'static PerCpu) {
    let idle = bare_task("idle", State::Running, None, 0, None);
    idle.on_cpu.store(true, Ordering::Relaxed);
    idle.last_cpu.store(cpu.id, Ordering::Relaxed);
    *cpu.sched.current.lock() = Some(idle.clone());
    cpu.sched.idle.call_once(|| idle);
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn current() -> Arc<Task> {
    let _irq = IrqGuard::new();
    percpu::this_cpu().sched.current()
}

/// Pick the CPU a runnable task should go to.
fn pick_cpu(t: &Task) -> &'static PerCpu {
    let n = percpu::count();
    let last = percpu::cpu(t.last_cpu.load(Ordering::Relaxed)).filter(|c| c.online.load(Ordering::Acquire));
    if n == 1 {
        return percpu::cpu(0).unwrap();
    }
    if let Some(l) = last {
        if l.sched.load() == 0 {
            return l;
        }
    }
    let mut best = last;
    for c in percpu::iter().filter(|c| c.online.load(Ordering::Acquire)) {
        if best.is_none_or(|b| c.sched.load() < b.sched.load()) {
            best = Some(c);
        }
    }
    best.unwrap_or_else(|| percpu::cpu(0).unwrap())
}

/// Put a Ready task on a run queue and poke the CPU if it is idle.
fn enqueue(t: Arc<Task>) {
    let _irq = IrqGuard::new();
    let me = percpu::this_cpu();
    let mut target = pick_cpu(&t);
    // A task that is still switching away (woken as it went to sleep) stays on that CPU's queue:
    // any other CPU would have to wait for it, and CPUs waiting like that for each other in a
    // ring never move again. Stealing already passes it over.
    let mut spare = None;
    if t.on_cpu.load(Ordering::Acquire) {
        let own = percpu::cpu(t.last_cpu.load(Ordering::Relaxed)).expect("a running task without a cpu");
        if own.id != target.id {
            // The one that would have taken it can steal it once it has left.
            spare = Some(target);
            target = own;
        }
    }
    {
        let mut rq = target.sched.rq.lock();
        rq.push_back(t);
        target.sched.queued.fetch_add(1, Ordering::Relaxed);
    }
    // An idle CPU only reschedules when an interrupt asks it to. Without this a task woken onto
    // one would sit until the next timer tick.
    if !target.sched.busy.load(Ordering::Relaxed) {
        if target.id != me.id {
            crate::smp::kick(target);
        } else {
            // This CPU is idle, so we are in an interrupt handler: its exit will schedule.
            me.sched.request_resched();
        }
    }
    if let Some(spare) = spare.filter(|c| c.id != me.id && !c.sched.busy.load(Ordering::Relaxed)) {
        crate::smp::kick(spare);
    }
}

/// Create a kernel thread and make it runnable. For the kernel's own threads: it panics without
/// memory, so what a user program asks for goes through `create_blocked`.
pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Arc<Task> {
    let t = new_task(name, Box::new(f)).expect("no memory for a kernel thread");
    enqueue(t.clone());
    t
}

/// Create a task without queueing it (caller sets it up, then calls `make_ready`); `None` if
/// there is no memory for it.
pub fn create_blocked(name: &str, f: impl FnOnce() + Send + 'static) -> Option<Arc<Task>> {
    let t = new_task(name, Box::new(f))?;
    t.set_state(State::Blocked);
    Some(t)
}

/// Move a blocked task to a run queue (no-op if it is not blocked; safe against concurrent wakers).
pub fn make_ready(t: &Arc<Task>) {
    if t.transition(State::Blocked, State::Ready) {
        enqueue(t.clone());
    }
}

pub fn yield_now() {
    schedule();
}

/// Free the stacks of tasks that exited and are no longer running anywhere.
fn reap() {
    let dead = {
        let mut g = DEAD.lock();
        if g.is_empty() {
            return;
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < g.len() {
            if g[i].on_cpu.load(Ordering::Acquire) {
                i += 1;
            } else {
                out.push(g.swap_remove(i));
            }
        }
        out
    };
    drop(dead);
}

/// Take a queued task from another CPU (called when our own queue is empty).
fn steal(me: &PerCpu) -> Option<Arc<Task>> {
    let n = percpu::count();
    for k in 1..n {
        let Some(v) = percpu::cpu((me.id + k) % n) else { continue };
        if v.sched.queued.load(Ordering::Relaxed) == 0 {
            continue;
        }
        let mut rq = v.sched.rq.lock();
        // Prefer a task that has fully left its CPU; a queued task's `on_cpu` can only go true -> false.
        if let Some(pos) = rq.iter().rposition(|t| !t.on_cpu.load(Ordering::Acquire)) {
            let t = rq.remove(pos).unwrap();
            v.sched.queued.fetch_sub(1, Ordering::Relaxed);
            return Some(t);
        }
    }
    None
}

static TAKEN_TOO_EARLY: AtomicU64 = AtomicU64::new(0);

/// Times a CPU picked a task that another CPU had not switched away from yet (should be never).
pub fn taken_too_early() -> u64 {
    TAKEN_TOO_EARLY.load(Ordering::Relaxed)
}

pub fn schedule() {
    let _irq = IrqGuard::new();
    let cpu = percpu::this_cpu();
    if cfg!(debug_assertions) {
        if let Some(at) = crate::sync::NoPreempt::held_at() {
            panic!("schedule() while holding a SpinLock taken at {at} (a spin-lock holder must not block)");
        }
    }
    let cs = &cpu.sched;
    let cur = cs.current();
    let idle = cs.idle();
    cs.account(&cur);

    let mut next = {
        let mut rq = cs.rq.lock();
        // A running task that is being preempted/yielding goes to the back of our queue. A task
        // that already blocked (or was woken between blocking and here) is not ours to queue.
        if cur.state() == State::Running {
            cur.set_state(State::Ready);
            if !Arc::ptr_eq(&cur, idle) {
                rq.push_back(cur.clone());
                cs.queued.fetch_add(1, Ordering::Relaxed);
            }
        }
        let t = rq.pop_front();
        if t.is_some() {
            cs.queued.fetch_sub(1, Ordering::Relaxed);
        }
        t
    };
    if next.is_none() {
        next = steal(cpu);
    }
    let next = next.unwrap_or_else(|| idle.clone());

    if Arc::ptr_eq(&next, &cur) {
        cur.set_state(State::Running);
        return;
    }
    // `enqueue` and `steal` never hand a CPU a task that another one is still running; if that
    // ever breaks, waiting beats resuming a stale stack (and the self-test sees the count).
    if next.on_cpu.load(Ordering::Acquire) {
        TAKEN_TOO_EARLY.fetch_add(1, Ordering::Relaxed);
    }
    while next.on_cpu.load(Ordering::Acquire) {
        crate::smp::service_tlb();
        core::hint::spin_loop();
    }
    next.on_cpu.store(true, Ordering::Relaxed);
    next.last_cpu.store(cpu.id, Ordering::Relaxed);
    next.set_state(State::Running);
    cs.busy.store(!Arc::ptr_eq(&next, idle), Ordering::Relaxed);
    cpu.kernel_rsp.store(next.kstack_top(), Ordering::Relaxed);
    crate::proc::on_switch(&next);
    // Kernel tasks never touch the FPU, so only user tasks' state is exchanged.
    // SAFETY: interrupts are off; `cur` is this CPU's task and `next` was claimed via `on_cpu`.
    unsafe {
        if cur.process.lock().is_some() {
            cur.fpu.save();
        }
        if next.process.lock().is_some() {
            next.fpu.restore();
        }
    }
    let new_rsp = next.rsp.load(Ordering::Acquire);
    let old = cs.current.lock().replace(next).expect("no current task");
    cs.prev.store(Arc::as_ptr(&old) as *mut Task, Ordering::Relaxed);
    let old_rsp = old.rsp.as_ptr();
    // The old task stays alive via a run queue / wait queue / the dead list, and its stack and
    // `rsp` slot are not freed while `on_cpu` is set.
    drop(old);
    drop(cur);
    // SAFETY: `old_rsp` points into a live Task; `new_rsp` was produced by switch_context or new_task.
    unsafe { switch_context(old_rsp, new_rsp) };
    finish_switch();
    reap();
}

pub fn exit_current() -> ! {
    x86_64::instructions::interrupts::disable();
    // Leave the process's address space first: once we are Dead a joiner on another CPU may free it.
    crate::vmm::activate_root(crate::vmm::kernel_root());
    let cur = current();
    cur.set_state(State::Dead);
    DEAD.lock().push(cur.clone());
    cur.exit_wq.wake_all();
    drop(cur);
    schedule();
    unreachable!("dead task was rescheduled");
}

pub fn sleep_ticks(ticks: u64) {
    if ticks == 0 {
        return yield_now();
    }
    let wake = crate::time::ticks() + ticks;
    let cur = current();
    loop {
        let _irq = IrqGuard::new();
        if crate::time::ticks() >= wake || cur.interrupted() {
            return;
        }
        cur.mark_blocked();
        SLEEPERS.lock().push((wake, cur.clone()));
        schedule();
    }
}

/// Register `t` to be made ready at tick `wake` (used by timed waits; pair with `cancel_sleep`).
pub fn add_sleeper(wake: u64, t: &Arc<Task>) {
    SLEEPERS.lock().push((wake, t.clone()));
}

/// Drop any pending timed wakeup for `t`.
pub fn cancel_sleep(t: &Arc<Task>) {
    SLEEPERS.lock().retain(|(_, x)| !Arc::ptr_eq(x, t));
}

/// Sleeps this short end on time (by spinning at the end); longer ones end on a tick.
const PRECISE_NS: u64 = 5_000_000;

/// Sleep for at least `ns` nanoseconds. Whole ticks are slept in the scheduler (waking a tick
/// early). A short sleep then yields until the monotonic clock reaches the deadline, which gives
/// TSC precision at the price of processor time; a long one blocks to the next tick and may be up
/// to one tick late. (A per-CPU one-shot timer would give both; see docs/BACKLOG.md.)
pub fn sleep_ns(ns: u64) {
    const TICK_NS: u64 = 1_000_000_000 / crate::time::TICK_HZ;
    let deadline = crate::time::monotonic_ns().saturating_add(ns);
    let cur = current();
    loop {
        let now = crate::time::monotonic_ns();
        if now >= deadline || cur.interrupted() {
            return;
        }
        let left = deadline - now;
        if left > 2 * TICK_NS {
            sleep_ticks(left / TICK_NS - 1);
        } else if ns <= PRECISE_NS || left < TICK_NS / 10 {
            yield_now();
            core::hint::spin_loop();
        } else {
            // The end of a long sleep: waking at a tick (late by up to one) is better than
            // keeping a processor busy, which a program that sleeps in a loop would do for
            // much of its time.
            sleep_ticks(1);
        }
    }
}

pub fn sleep_ms(ms: u64) {
    sleep_ns(ms.saturating_mul(1_000_000));
}

/// Timer interrupt on the BSP (interrupts off): wake sleepers whose deadline has passed.
pub fn on_tick(now: u64) {
    let mut sleepers = SLEEPERS.lock();
    let mut i = 0;
    while i < sleepers.len() {
        if sleepers[i].0 <= now {
            let (_, t) = sleepers.swap_remove(i);
            make_ready(&t);
        } else {
            i += 1;
        }
    }
}

/// Timer interrupt on every CPU: end of this CPU's time slice.
pub fn tick_local() {
    percpu::this_cpu().sched.request_resched();
}

/// Called at the end of interrupt dispatch, after the EOI.
pub fn preempt_point() {
    if !is_ready() {
        return;
    }
    let cpu = percpu::this_cpu();
    // A spin lock is held by the interrupted code: leave `need_resched` set, the next
    // interrupt after its release reschedules (`sync::SpinLock`).
    if cpu.preempt_off.load(Ordering::Relaxed) != 0 {
        return;
    }
    if cpu.sched.need_resched.swap(false, Ordering::Relaxed) {
        schedule();
    }
}

/// Flag `t` as killed and wake it from any sleep so it notices.
pub fn kill_task(t: &Arc<Task>) {
    t.killed.store(true, Ordering::Release);
    SLEEPERS.lock().retain(|(_, x)| !Arc::ptr_eq(x, t));
    make_ready(t);
}

/// Tell `t` a signal is waiting: set its flag and wake it from any sleep so it notices.
pub fn signal_task(t: &Arc<Task>) {
    t.set_sigflag(true);
    SLEEPERS.lock().retain(|(_, x)| !Arc::ptr_eq(x, t));
    make_ready(t);
}

/// Snapshot of the tasks that are running, queued or sleeping: (id, state, name).
pub fn list() -> Vec<(u64, State, String)> {
    let mut v = Vec::new();
    if !is_ready() {
        return v;
    }
    let _irq = IrqGuard::new();
    let mut add = |t: &Arc<Task>| v.push((t.id, t.state(), t.name.clone()));
    for cpu in percpu::iter().filter(|c| c.online.load(Ordering::Acquire)) {
        {
            let rq = cpu.sched.rq.lock();
            rq.iter().for_each(&mut add);
        }
        if let Some(cur) = cpu.sched.current.lock().as_ref() {
            add(cur);
        }
    }
    SLEEPERS.lock().iter().for_each(|(_, t)| add(t));
    v
}
