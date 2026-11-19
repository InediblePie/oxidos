# ADR 0006: Process groups, a minimal signal model, poll and pseudo-terminals (M16)

Status: accepted.

## Context
Real toolchains (cargo, rustc, make, pagers) expect: Ctrl-C that stops a job but not the shell, `poll`-style waiting on pipes and terminals, non-blocking I/O, advisory file locks, `ftruncate`/`fchmod`/`utimes`, a way to start a child in a given directory and process group, and a terminal on stdio. The OS has no `fork` (ADR 0004) and no asynchronous user-mode upcalls.

## Decisions

**Signals are termination requests, not handlers.** `signal(target, sig)` marks the target (a pid, or every member of a group when negative) and kills its threads exactly like `kill`; the exit status becomes `128 + sig` (`Process.term_sig`). `SIGKILL` keeps the old status -9. Delivery to a process that has set the signal in its ignore mask (`sigignore`, bit n = signal n) is dropped; `SIGKILL` cannot be ignored and pid 1 cannot be signalled. The ignore mask is *not* inherited (unlike POSIX), because there is no `exec` step between a shell's setup and its children. *Rejected for now:* user-mode handlers (needs signal frames and `sigreturn`), stop/continue (`SIGTSTP`, `SIGCONT`: needs a stopped task state). Programs that need to clean up on Ctrl-C cannot yet; this is listed in BACKLOG.

**Groups and sessions as in POSIX, without controlling-terminal bookkeeping.** `pgid` and `sid` live in `Process`; a child inherits both (or gets a group through `spawn2`). `setpgid` follows the POSIX rules (self or child, same session, not a session leader, joining needs an existing group of that session); `setsid` fails for a group leader. A terminal has a *foreground group* (`tcsetpgrp/tcgetpgrp`); there is no controlling-terminal association and no `SIGTTIN/SIGTTOU`, so a background job can still read the terminal.

**`spawn2` instead of growing `spawn`.** `SpawnArgs` is frozen by the stability rules, so options live in `SpawnArgs2 { base, cwd, flags, pgid }`: working directory for the child, `PGROUP` (join `pgid`, or lead a new group when 0), `FOREGROUND` (make the child's group the foreground group of the terminal behind its handle 0, done by the kernel so there is no window where Ctrl-C hits the shell), and `INHERIT` (pass every parent handle that is not `CLOEXEC`, then apply the explicit pairs). The program path is still resolved against the *caller's* cwd.

**The console is fed by a task.** Before M16 the line discipline ran only inside `read`, so Ctrl-C typed while a child computed would never be seen. `tty-pump` drains the keyboard/serial queue continuously through `vfs/ldisc.rs` (shared with ptys), echoes, and raises SIGINT on the console's foreground group (`FG_PGRP`; 0 = nobody, Ctrl-C does nothing). The interactive shell makes itself a group leader, ignores SIGINT, and starts every job in its own group with `FOREGROUND`; afterwards it takes the terminal back with `tcsetpgrp`.

**`poll`, not `select`/epoll.** `FileOps::poll(events)` reports readiness (IN/OUT/ERR/HUP) from state that is readable with interrupts off (atomics, `IrqLock`). One global wait queue (`vfs::POLL_WQ`) is woken by every pipe/tty/pty state change and `poll` re-scans: O(watched handles) per wakeup, fine for the handful a build tool watches; a per-object wait list is the scalable alternative. Regular files are always ready.

**Non-blocking mode is a property of the open file description** (`open::NONBLOCK`, `fcntl SETFL`), implemented for pipes, the console and ptys; per-handle `CLOEXEC` lives in the handle table slot. Pipes got `pipe2` (flags, size) and `fcntl SETPIPE_SZ/GETPIPE_SZ` (4 KiB..1 MiB, never below the queued bytes).

**`flock`** locks are keyed by (volume, inode) and owned by the open file description (so `dup`ed handles share, separate `open`s conflict), released when the description is dropped. Shared/exclusive, `NB`, upgrade/downgrade (not atomic: the old lock is replaced only if nobody conflicts). No deadlock detection, no `fcntl` byte-range locks.

**Pseudo-terminals.** `openpty` (and `/dev/ptmx` + `/dev/pts/N`) create a master and a slave. The slave end applies the same cooked line discipline as the console (echo, backspace, Ctrl-U, Ctrl-D, Ctrl-C to the pty's foreground group); closing the master hangs up the foreground group with SIGHUP and the slave reads EOF. Output is passed through unchanged (no `\n` -> `\r\n` translation). There is no raw mode / termios yet, so a full-screen program or a pager on a pty still sees line-buffered input; `isatty` is true, which is what cargo's progress output and colour detection need.

## Consequences
ABI v4 only adds calls (52-71), `Errno::NotTty`, and flags; `spawn`, `wait` (a new optional `NOHANG` flag in the formerly unused third argument) and existing calls are unchanged for old callers. Everything in the repo is rebuilt together anyway. `Process.pgid/sid/term_sig/sig_ignore` are new fields; `proc::spawn` keeps its signature (`spawn_in_group` is the new entry point).
