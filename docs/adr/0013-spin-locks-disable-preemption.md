# ADR 0013: holding a spin lock disables preemption

Status: accepted (M18g). Amends the locking rules of ADR 0003 (SMP) and M4.

## Context
Parallel builds on the machine (`cargo build` with 4 jobs, `cargo xtask ws-test` and
`selfimage-test`) hung within minutes, every time once it was looked for: the console stopped,
nothing more reached the disk, and even the console's input task stopped answering. With the
QEMU gdb stub (`gdbserver` from the HMP monitor) two CPUs were found spinning on the physical
frame allocator's bitmap lock (`pmm::PMM`), one of them inside the per-CPU frame cache lock (an
`IrqLock`, so with interrupts off), the other two CPUs running user code.

The kernel is fully preemptible: the timer interrupt reschedules kernel code too. `PMM` was a
plain `spin::Mutex`, taken with interrupts *on* by `free_frames()` and others. So a task could
be preempted while holding it; a task on the same CPU then took its frame-cache `IrqLock`
(interrupts off) and spun on `PMM` forever. That CPU never took another interrupt, the preempted
holder sat on that CPU's run queue (only idle CPUs steal), and every other CPU that touched the
allocator joined the queue. The rule that should have prevented it ("a lock taken with interrupts
off must be an `IrqLock` everywhere", written on `WaitQueue::wait_until`) was not enforced, and
the same trap existed for every spin lock.

## Decision
- **`sync::SpinLock` replaces `spin::Mutex` in the kernel.** Taking one raises the CPU's
  `preempt_off` count (`sync::NoPreempt`); `sched::preempt_point` does not reschedule while it is
  non-zero (the `need_resched` flag stays set and the next interrupt after the release acts on
  it). A spin-lock holder is therefore always running, and every waiter gets the lock whatever its
  own interrupt state. This is what Linux does (`spin_lock` disables preemption).
- **A spin-lock holder must not block.** In debug builds `schedule()` panics if the CPU holds a
  spin lock, naming where it was taken (the outermost site is recorded per CPU,
  `#[track_caller]`). That check found two old bugs at once: the file offset lock
  (`InodeFile::pos`) was a spin lock held across the filesystem call (it is a sleeping
  `sync::Mutex` now, like Linux's `f_pos_lock`), and three syscalls held the `cwd` spin lock
  across `mkdir`/`unlink`/`rename` through a temporary (`&me.cwd.lock().clone()`; use `cwd_of`).
- **`pmm::PMM` is an `IrqLock`**: it nests inside the per-CPU cache `IrqLock`s.
- The serial and console print locks are `SpinLock`s too (with `force_unlock` for the panic path).
- `IrqLock` is unchanged (interrupts off, so no preemption either). Interrupt handlers still must
  not take a `SpinLock` that the interrupted code may hold.

## Diagnostics added on the way
- **Ctrl-T** on a terminal (console or pty) prints a status report, as on BSD: every task with its
  state, process and, for a blocked task, the source location it waits at (`WaitQueue` waits
  record `#[track_caller]` sites; `sched::status_report`). It works while the foreground job hangs.
- The test harness streams every console to `target/qemu/console.log` as it arrives;
  `RUSTOS_QEMU_EXTRA="-monitor unix:target/qemu/hmp.sock,server,nowait"` attaches a monitor, and
  `gdbserver tcp::PORT` there starts a gdb stub on a running machine.

## Consequences
- A long spin-locked section now delays preemption on its CPU (no worse than an `IrqLock`
  section, and interrupts stay on). Keep spin-locked sections short; anything that may wait
  (disk I/O, other blocking locks) must use `sync::Mutex`.
