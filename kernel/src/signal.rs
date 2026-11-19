//! POSIX-style signals (ADR 0010). Dispositions live in `Process::sigact`; each thread has a
//! blocked mask, thread-directed pending bits and an alternate stack (all in `Task`); signals
//! sent to a process wait in `Process::sig_pending` until some thread that does not block them
//! picks them up.
//!
//! Delivery happens on the way back to user mode (end of a syscall, end of an interrupt, or
//! right after a user fault): `prepare` pops one deliverable signal and either terminates the
//! process (default action), drops it (ignored), or pushes a `SigFrame` on the user stack and
//! redirects the saved registers to the handler. The handler returns into the process's
//! `restorer`, which calls `sigreturn`; that restores *all* registers from the frame and leaves
//! through `iretq` (so even `rcx`/`r11` survive).
//!
//! A thread with a deliverable signal has `Task::sigflag` set; every interruptible wait gives
//! up while it is set (the call returns `Intr`, there is no `SA_RESTART`).

use crate::idt::TrapFrame;
use crate::proc::{self, Process};
use crate::sched::{self, Task};
use crate::syscall::SyscallFrame;
use crate::usercopy;
use abi::{Errno, SigAction, SigContext, SigFrame, SigInfo, sig};
use alloc::sync::Arc;
use core::mem::size_of;
use core::sync::atomic::Ordering;

pub const NSIG: usize = 64;
/// Signals that can never be blocked or caught.
const UNBLOCKABLE: u64 = (1 << sig::KILL) | (1 << sig::STOP);

/// Fresh disposition table: everything default.
pub fn default_table() -> [SigAction; NSIG] {
    [SigAction::default(); NSIG]
}

fn default_ignored(s: u32) -> bool {
    matches!(s, sig::CHLD | sig::CONT | sig::URG | sig::WINCH)
}

/// Bit mask of the signals currently set to `IGN`.
pub fn ignored_mask(p: &Process) -> u64 {
    let t = p.sigact.lock();
    (1..NSIG).filter(|&i| t[i].handler == sig::IGN).fold(0, |m, i| m | 1 << i)
}

/// `sigignore` compatibility: make exactly the signals in `mask` ignored (the rest that were
/// ignored go back to default); returns the old mask.
pub fn set_ignored_mask(p: &Process, mask: u64) -> u64 {
    let mask = mask & !UNBLOCKABLE & !1;
    let mut t = p.sigact.lock();
    let mut old = 0;
    for i in 1..NSIG {
        if t[i].handler == sig::IGN {
            old |= 1 << i;
            if mask & (1 << i) == 0 {
                t[i] = SigAction::default();
            }
        } else if mask & (1 << i) != 0 {
            t[i] = SigAction { handler: sig::IGN, ..SigAction::default() };
        }
    }
    old
}

/// `exec`: caught signals go back to default (ignored ones stay ignored).
pub fn reset_for_exec(p: &Process, task: &Task) {
    let mut t = p.sigact.lock();
    for a in t.iter_mut() {
        if a.handler > sig::IGN {
            *a = SigAction::default();
        }
    }
    *task.altstack.lock() = abi::StackT { flags: sig::SS_DISABLE, ..Default::default() };
}

// ---------------------------------------------------------------- sending

/// Send `s` to process `p` (the old `deliver`).
pub fn send(p: &Arc<Process>, s: u32) {
    if s == 0 || s as usize >= NSIG {
        return;
    }
    let handler = if s == sig::KILL { sig::DFL } else { p.sigact.lock()[s as usize].handler };
    match handler {
        sig::IGN => {}
        sig::DFL => {
            if !default_ignored(s) {
                terminate(p, s);
            }
        }
        _ => queue(p, s),
    }
}

/// Default action: the whole process dies with status `128 + s`.
fn terminate(p: &Arc<Process>, s: u32) {
    let _ = p.term_sig.compare_exchange(0, s, Ordering::AcqRel, Ordering::Relaxed);
    for t in p.threads_snapshot() {
        sched::kill_task(&t);
    }
}

/// Make `s` pending for the process and wake one thread that does not block it.
fn queue(p: &Arc<Process>, s: u32) {
    p.sig_pending.fetch_or(1 << s, Ordering::SeqCst);
    wake_acceptor(p, 1 << s);
}

fn wake_acceptor(p: &Arc<Process>, bits: u64) {
    for t in p.threads_snapshot() {
        if t.sig_blocked.load(Ordering::SeqCst) & bits != bits {
            sched::signal_task(&t);
            return;
        }
    }
}

/// Send `s` to one thread (`tkill`, synchronous faults use `prepare` directly).
pub fn send_thread(p: &Arc<Process>, tid: u64, s: u32) -> Result<(), Errno> {
    if s as usize >= NSIG {
        return Err(Errno::Inval);
    }
    let t = p.threads_snapshot().into_iter().find(|t| t.id == tid).ok_or(Errno::Srch)?;
    if s == 0 {
        return Ok(());
    }
    let handler = if s == sig::KILL { sig::DFL } else { p.sigact.lock()[s as usize].handler };
    match handler {
        sig::IGN => {}
        sig::DFL => {
            if !default_ignored(s) {
                terminate(p, s);
            }
        }
        _ => {
            t.sig_pending.fetch_or(1 << s, Ordering::SeqCst);
            if t.sig_blocked.load(Ordering::SeqCst) & (1 << s) == 0 {
                sched::signal_task(&t);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- syscalls

pub fn sys_sigaction(p: &Arc<Process>, s: u64, new: u64, old: u64) -> Result<u64, Errno> {
    if s == 0 || s >= NSIG as u64 {
        return Err(Errno::Inval);
    }
    let s = s as usize;
    let newact = if new != 0 { Some(usercopy::read_struct::<SigAction>(new)?) } else { None };
    if let Some(a) = &newact {
        if (s as u32 == sig::KILL || s as u32 == sig::STOP) && a.handler != sig::DFL {
            return Err(Errno::Inval);
        }
        if a.handler > sig::IGN && (a.handler >= crate::vmm::USER_END || a.restorer == 0 || a.restorer >= crate::vmm::USER_END) {
            return Err(Errno::Inval);
        }
    }
    let prev = {
        let mut t = p.sigact.lock();
        let prev = t[s];
        if let Some(mut a) = newact {
            a.mask &= !UNBLOCKABLE;
            a._pad = 0;
            t[s] = a;
        }
        prev
    };
    if old != 0 {
        usercopy::write_struct(old, &prev)?;
    }
    if let Some(a) = newact {
        // Ignoring a signal discards what is pending for it.
        if a.handler == sig::IGN || (a.handler == sig::DFL && default_ignored(s as u32)) {
            p.sig_pending.fetch_and(!(1u64 << s), Ordering::SeqCst);
            for t in p.threads_snapshot() {
                t.sig_pending.fetch_and(!(1u64 << s), Ordering::SeqCst);
            }
        }
    }
    Ok(0)
}

/// Recompute whether `task` has a deliverable signal (after the mask changed).
pub fn recompute(task: &Arc<Task>, p: &Process) {
    let pending = task.sig_pending.load(Ordering::SeqCst) | p.sig_pending.load(Ordering::SeqCst);
    task.set_sigflag(pending & !task.sig_blocked.load(Ordering::SeqCst) & !1 != 0);
}

pub fn sys_sigprocmask(p: &Arc<Process>, how: u64, set: u64, old: u64) -> Result<u64, Errno> {
    let task = sched::current();
    let cur = task.sig_blocked.load(Ordering::SeqCst);
    if old != 0 {
        usercopy::write_struct(old, &cur)?;
    }
    if set != 0 {
        let v: u64 = usercopy::read_struct(set)?;
        let new = match how as u32 {
            sig::SIG_BLOCK => cur | v,
            sig::SIG_UNBLOCK => cur & !v,
            sig::SIG_SETMASK => v,
            _ => return Err(Errno::Inval),
        };
        task.sig_blocked.store(new & !UNBLOCKABLE & !1, Ordering::SeqCst);
        recompute(&task, p);
    }
    Ok(0)
}

pub fn sys_sigaltstack(user_sp: u64, new: u64, old: u64) -> Result<u64, Errno> {
    let task = sched::current();
    let mut st = task.altstack.lock();
    let mut cur = *st;
    if cur.flags & sig::SS_DISABLE == 0 && user_sp > cur.sp && user_sp <= cur.sp + cur.size {
        cur.flags |= sig::SS_ONSTACK;
    }
    if new != 0 {
        let n: abi::StackT = usercopy::read_struct(new)?;
        if cur.flags & sig::SS_ONSTACK != 0 {
            return Err(Errno::Perm); // cannot change the stack we are running on
        }
        if n.flags & sig::SS_DISABLE != 0 {
            *st = abi::StackT { flags: sig::SS_DISABLE, ..Default::default() };
        } else {
            if n.size < sig::MINSIGSTKSZ || n.sp == 0 || n.sp.checked_add(n.size).is_none_or(|e| e > crate::vmm::USER_END) {
                return Err(Errno::NoMem);
            }
            *st = abi::StackT { sp: n.sp, size: n.size, flags: 0, _pad: 0 };
        }
    }
    drop(st);
    if old != 0 {
        usercopy::write_struct(old, &cur)?;
    }
    Ok(0)
}

pub fn sys_sigsuspend(p: &Arc<Process>, mask: u64) -> Result<u64, Errno> {
    let task = sched::current();
    task.sig_saved_mask.store(task.sig_blocked.load(Ordering::SeqCst), Ordering::SeqCst);
    task.sig_saved_set.store(true, Ordering::SeqCst);
    task.sig_blocked.store(mask & !UNBLOCKABLE & !1, Ordering::SeqCst);
    recompute(&task, p);
    let wq = crate::sync::WaitQueue::new();
    let t2 = task.clone();
    wq.wait_until(|| t2.interrupted());
    Err(Errno::Intr)
}

pub fn sys_sigpending(p: &Arc<Process>, out: u64) -> Result<u64, Errno> {
    let task = sched::current();
    let pend = (task.sig_pending.load(Ordering::SeqCst) | p.sig_pending.load(Ordering::SeqCst)) & task.sig_blocked.load(Ordering::SeqCst);
    usercopy::write_struct(out, &pend)?;
    Ok(0)
}

// ---------------------------------------------------------------- delivery

/// Registers as `SigContext` (the `mask` field is unused here).
fn from_syscall(f: &SyscallFrame) -> SigContext {
    SigContext {
        r8: f.r8, r9: f.r9, r10: f.r10, r11: f.r11, r12: f.r12, r13: f.r13, r14: f.r14, r15: f.r15,
        rdi: f.rdi, rsi: f.rsi, rbp: f.rbp, rbx: f.rbx, rdx: f.rdx, rax: f.rax,
        rcx: f.rcx, rsp: f.rsp, rip: f.rcx, rflags: f.r11, mask: 0,
    }
}

fn apply_syscall(f: &mut SyscallFrame, c: &SigContext) {
    f.rcx = c.rip; // sysret reloads rip from rcx and rflags from r11
    f.r11 = c.rflags;
    f.rsp = c.rsp;
    f.rdi = c.rdi;
    f.rsi = c.rsi;
    f.rdx = c.rdx;
    f.rax = c.rax;
}

fn from_trap(f: &TrapFrame) -> SigContext {
    SigContext {
        r8: f.r8, r9: f.r9, r10: f.r10, r11: f.r11, r12: f.r12, r13: f.r13, r14: f.r14, r15: f.r15,
        rdi: f.rdi, rsi: f.rsi, rbp: f.rbp, rbx: f.rbx, rdx: f.rdx, rax: f.rax,
        rcx: f.rcx, rsp: f.rsp, rip: f.rip, rflags: f.rflags, mask: 0,
    }
}

fn apply_trap(f: &mut TrapFrame, c: &SigContext) {
    f.rip = c.rip;
    f.rflags = c.rflags;
    f.rsp = c.rsp;
    f.rdi = c.rdi;
    f.rsi = c.rsi;
    f.rdx = c.rdx;
    f.rax = c.rax;
}

enum Outcome {
    /// Nothing to do, or the registers now enter a handler.
    Continue,
    /// Terminate the process with this exit status.
    Die(i32),
}

/// A synchronous fault: signal, faulting address, `si_code`.
type Fault = (u32, u64, i32);

fn pick(task: &Arc<Task>, p: &Process) -> Option<u32> {
    loop {
        let blocked = task.sig_blocked.load(Ordering::SeqCst);
        let cand = (task.sig_pending.load(Ordering::SeqCst) | p.sig_pending.load(Ordering::SeqCst)) & !blocked & !1;
        if cand == 0 {
            return None;
        }
        let s = cand.trailing_zeros();
        let bit = 1u64 << s;
        let had = task.sig_pending.fetch_and(!bit, Ordering::SeqCst) | p.sig_pending.fetch_and(!bit, Ordering::SeqCst);
        if had & bit != 0 {
            return Some(s);
        }
    }
}

/// Deliver at most one signal into `regs`.
fn prepare(regs: &mut SigContext, fault: Option<Fault>, restart: Option<u64>) -> Outcome {
    let task = sched::current();
    let Some(p) = proc::current() else { return Outcome::Continue };
    let mut fault = fault;
    loop {
        let (s, info, was_fault) = match fault.take() {
            Some((s, addr, code)) => (s, SigInfo { signo: s as i32, code, addr, ..Default::default() }, true),
            None => match pick(&task, &p) {
                Some(s) => (s, SigInfo { signo: s as i32, ..Default::default() }, false),
                None => {
                    // Nothing deliverable: drop the flag, then look again in case a sender
                    // slipped in between (it sets the flag after queueing).
                    task.set_sigflag(false);
                    recompute(&task, &p);
                    if task.interrupted() && !task.is_killed() {
                        continue;
                    }
                    return Outcome::Continue;
                }
            },
        };
        let act = p.sigact.lock()[s as usize];
        let blocked_now = task.sig_blocked.load(Ordering::SeqCst) & (1 << s) != 0;
        match act.handler {
            sig::IGN if !was_fault => continue,
            sig::DFL if !was_fault && default_ignored(s) => continue,
            // A fault with no usable handler (default, ignored, or its signal is blocked because
            // we are already inside its handler) kills the process, as on Linux.
            sig::DFL | sig::IGN => return Outcome::Die(128 + s as i32),
            _ if was_fault && blocked_now => return Outcome::Die(128 + s as i32),
            _ => {}
        }
        return match push_frame(&task, &p, regs, &act, s, info, restart) {
            Ok(()) => Outcome::Continue,
            Err(_) => Outcome::Die(128 + sig::SEGV as i32), // cannot write the signal frame
        };
    }
}

fn push_frame(task: &Arc<Task>, p: &Arc<Process>, regs: &mut SigContext, act: &SigAction, s: u32, info: SigInfo, restart: Option<u64>) -> Result<(), Errno> {
    let old_mask = if task.sig_saved_set.swap(false, Ordering::SeqCst) {
        task.sig_saved_mask.load(Ordering::SeqCst)
    } else {
        task.sig_blocked.load(Ordering::SeqCst)
    };
    let alt = *task.altstack.lock();
    let on_alt = alt.flags & sig::SS_DISABLE == 0 && regs.rsp > alt.sp && regs.rsp <= alt.sp + alt.size;
    let base = if act.flags & sig::SA_ONSTACK != 0 && alt.flags & sig::SS_DISABLE == 0 && !on_alt {
        alt.sp + alt.size
    } else {
        regs.rsp.wrapping_sub(128) // the red zone
    };
    let size = size_of::<SigFrame>() as u64;
    let addr = base.checked_sub(size).ok_or(Errno::Fault)? & !15;
    if addr < 0x1000 || addr >= crate::vmm::USER_END || base > crate::vmm::USER_END {
        return Err(Errno::Fault);
    }
    let mut ctx = *regs;
    ctx.mask = old_mask;
    if let (Some(nr), true) = (restart, act.flags & sig::SA_RESTART != 0) {
        // SA_RESTART: after `sigreturn` the interrupted `syscall` instruction (2 bytes) runs
        // again with its original number and arguments.
        ctx.rip -= 2;
        ctx.rax = nr;
    }
    let frame = SigFrame { info, ctx, fpu: crate::cpustate::save_live() };
    usercopy::write_struct(addr, &frame)?;
    usercopy::write_struct(addr - 8, &act.restorer)?;
    // Mask for the handler.
    let mut new = old_mask | act.mask;
    if act.flags & sig::SA_NODEFER == 0 {
        new |= 1 << s;
    }
    task.sig_blocked.store(new & !UNBLOCKABLE & !1, Ordering::SeqCst);
    if act.flags & sig::SA_RESETHAND != 0 {
        p.sigact.lock()[s as usize] = SigAction::default();
    }
    regs.rsp = addr - 8;
    regs.rip = act.handler;
    regs.rdi = s as u64;
    regs.rsi = addr;
    regs.rdx = addr + size_of::<SigInfo>() as u64;
    regs.rax = 0;
    regs.rflags &= !(0x400 | 0x100); // DF, TF
    Ok(())
}

/// End of a syscall: deliver a pending signal by editing the saved registers.
pub fn on_syscall_return(f: &mut SyscallFrame, nr: u64, interrupted_call: bool) {
    let task = sched::current();
    if !task.interrupted() {
        return;
    }
    // Calls that wait for a time or a signal on purpose are never restarted.
    let restartable = interrupted_call
        && !matches!(nr, abi::sys::NANOSLEEP | abi::sys::SLEEP_MS | abi::sys::SIGSUSPEND | abi::sys::POLL | abi::sys::FUTEX_WAIT);
    let mut regs = from_syscall(f);
    match prepare(&mut regs, None, restartable.then_some(nr)) {
        Outcome::Continue => apply_syscall(f, &regs),
        Outcome::Die(code) => proc::exit_current_process(code),
    }
}

/// End of an interrupt that came from user mode.
pub fn on_trap_return(f: &mut TrapFrame) {
    let task = sched::current();
    if !task.interrupted() {
        return;
    }
    let mut regs = from_trap(f);
    match prepare(&mut regs, None, None) {
        Outcome::Continue => apply_trap(f, &regs),
        Outcome::Die(code) => proc::exit_current_process(code),
    }
}

/// A user-mode fault. Returns true if a handler was set up (the frame now enters it); false
/// means the process must be terminated with status `128 + sig`.
pub fn on_fault(f: &mut TrapFrame, fault: Fault) -> bool {
    let mut regs = from_trap(f);
    match prepare(&mut regs, Some(fault), None) {
        Outcome::Continue => {
            apply_trap(f, &regs);
            true
        }
        Outcome::Die(_) => false,
    }
}

core::arch::global_asm!(
    r#"
    .global enter_user_full
    // enter_user_full(ctx [rdi]: &SigContext) -> !   (rflags already sanitised)
    enter_user_full:
        cli
        push 0x23
        push qword ptr [rdi + 120]   // rsp
        push qword ptr [rdi + 136]   // rflags
        push 0x2b
        push qword ptr [rdi + 128]   // rip
        mov r8,  [rdi]
        mov r9,  [rdi + 8]
        mov r10, [rdi + 16]
        mov r11, [rdi + 24]
        mov r12, [rdi + 32]
        mov r13, [rdi + 40]
        mov r14, [rdi + 48]
        mov r15, [rdi + 56]
        mov rsi, [rdi + 72]
        mov rbp, [rdi + 80]
        mov rbx, [rdi + 88]
        mov rdx, [rdi + 96]
        mov rax, [rdi + 104]
        mov rcx, [rdi + 112]
        mov rdi, [rdi + 64]
        iretq
    "#
);

unsafe extern "C" {
    fn enter_user_full(ctx: *const SigContext) -> !;
}

/// `sigreturn`: restore everything from the frame at the user `rsp`. Never returns.
pub fn sigreturn(f: &SyscallFrame) -> ! {
    let ctx = {
        let frame: Result<SigFrame, Errno> = usercopy::read_struct(f.rsp);
        let Ok(frame) = frame else { proc::exit_current_process(128 + sig::SEGV as i32) };
        let mut c = frame.ctx;
        if c.rip >= crate::vmm::USER_END || c.rsp >= crate::vmm::USER_END {
            proc::exit_current_process(128 + sig::SEGV as i32);
        }
        c.rflags = (c.rflags & 0xCD5) | 0x202;
        crate::cpustate::restore_live(&frame.fpu);
        let task = sched::current();
        task.sig_blocked.store(c.mask & !UNBLOCKABLE & !1, Ordering::SeqCst);
        if let Some(p) = proc::current() {
            recompute(&task, &p);
        }
        c
    };
    // SAFETY: `ctx` is a fully sanitised user context; nothing with a destructor is live here.
    unsafe { enter_user_full(&ctx) }
}
