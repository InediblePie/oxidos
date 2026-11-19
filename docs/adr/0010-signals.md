# ADR 0010: signal handlers

Status: accepted (M18d-3). Needed by rustc/LLVM (stack-overflow reporting, crash handlers, jobserver
`SIGCHLD`/`EINTR` loops) and by C programs in general.

## Decisions
- **Model**: Linux numbering; per-process disposition table (`Process::sigact`), per-thread blocked mask,
  alternate stack and thread-pending set (`Task`), process-pending set for `kill`. A process-directed
  signal wakes the first thread that does not block it; if all block it, it stays pending.
- **Delivery points**: end of syscall (edit `SyscallFrame`, leave through `sysret`), end of an interrupt
  from user mode and user faults (edit `TrapFrame`, `iretq`). No IPI: a thread spinning in user mode on
  another CPU notices at its next timer tick (<= 10 ms).
- **Interrupting waits**: `Task::sigflag` is set when a deliverable signal exists; `interrupted()` =
  killed or sigflag is what every interruptible wait (`WaitQueue`, sleeps, `nanosleep`) checks, so
  blocked calls return `Intr`. `SA_RESTART`: the delivery code rewinds the saved `rip` by 2 and puts the syscall number back in `rax`, so `sigreturn` re-executes the `syscall` instruction with the original arguments; sleeps, `poll`, `futex_wait` and `sigsuspend` are never restarted. `SIGCHLD` is sent from `exit_current_process` after the status is published.
- **Frame**: `[restorer][SigFrame{SigInfo, SigContext(all GPRs, rip, rflags, rsp, old mask), fxsave}]`.
  Skips the 128-byte red zone. `sigreturn` restores everything through a dedicated `iretq` path
  (`enter_user_full`), so `rcx`/`r11` and the SSE state survive even though the signal may have
  arrived on the `sysret` path. rflags and rip/rsp are sanitised; MXCSR reserved bits are cleared.
- **Faults**: `idt::user_fault` asks `signal::on_fault` first. A handler runs with the signal blocked; a
  second fault of the same signal inside it, or a fault with default/ignored disposition, kills the
  process (status `128 + sig`, message unchanged). Handlers may edit the saved context to resume.
- **User side**: rlibc `sigaction/signal/sigprocmask/sigaltstack/sigsuspend/sigpending/raise/pause`
  (restorer `__restore_rt`); `std::os::rustos::signal`; std installs SIGSEGV/SIGBUS handlers on a
  per-thread 32 KiB alternate stack (`[guard|stack|TLS|altstack]`) and reports "thread has overflowed
  its stack" then aborts (134) for faults in the guard range.

## Not done (tracked in docs/SELFHOST.md)
`alarm`/`setitimer`/`SIGALRM`, `pthread_kill`, real-time
signals/queued info, stop/continue (`SIGSTOP/TSTP/CONT` job control), `sigwait`, `SIGPIPE` on broken
pipes (EPIPE only), SIGBUS for failed file mappings (still a plain kill), IPI kick for user-mode spinners.
