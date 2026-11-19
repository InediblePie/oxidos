# ADR 0008: `fork` and `exec`

Status: accepted, implemented (ABI v6).

## Context
ADR 0004 chose `spawn` only. The C library (ADR 0007) is meant to run existing C and POSIX
programs, and `fork` is by far the easiest way for a program to set up a child
(`fork; dup2; exec`, daemons, shell-style code, `popen`). The COW machinery of ADR 0004
(frame refcounts, `cow_break`, `modify_range`) was written with this in mind, so adding it costs
little. `spawn`/`spawn2` stay: they are cheaper and are what `std::process::Command` and the
shell use. `posix_spawn`, `system` and `popen` in rlibc are built on `spawn2`, not on `fork`.

## Decisions
- **Syscall 72 `fork()`**: returns the child pid in the parent, 0 in the child. The child is a
  copy of the *calling thread only* (as POSIX says): same registers (taken from the syscall
  frame, `rax = 0`), same user stack, FS base and FPU/SSE state, a copy of the handle table
  (`Arc` clones: shared offsets, `CLOEXEC` flags kept), cwd, credentials, process group and
  session, ignored-signal mask, memory limit. The parent's other threads do not exist in the
  child.
- **Memory**: `proc::fork` walks the parent's areas under its `vmas` lock (so no other thread
  can fault or map meanwhile). Private pages (anonymous and `MAP_PRIVATE` file pages) are mapped
  in the child with the same frame, read-only, and the parent's PTEs are write-protected
  (`modify_range` = one TLB shootdown per chunk); the next write on either side takes the usual
  COW fault. `MAP_SHARED` file areas keep sharing frames read-write. The zero frame is shared as
  before. Cost is proportional to the number of resident pages, not to the mapped size. If page
  tables run out of memory half way, the half-built child space is dropped (`clear_user`
  releases the references).
- **Syscall 73 `exec(path, len, argv, argc, envp, envc)`**: the new image is built first in a
  spare address space (`load_elf` + `setup_stack`, exactly as `spawn`), so every failure (no
  such file, not executable, bad ELF, out of memory) returns an error with the process
  untouched. Then, with the process flagged `exiting` (so `thread_create` is refused), the
  other threads are killed and joined, `CLOEXEC` handles are closed, the old user half is freed
  (`clear_user` on the kernel root) and the spare space's lower page-table half is *moved* into
  the process's PML4 (`AddressSpace::adopt_user`), the area list replaced, the name, FS base and
  FPU state reset, then the task enters the new program through `enter_user`. Pid, parent,
  group, session, credentials, cwd, handles without `CLOEXEC` and the ignored-signal mask
  survive. The process's `aspace` field never changes identity, which keeps every other
  `&AddressSpace` user simple. The syscall must not hold an `Arc<Process>` when it enters user
  mode (same rule as `exit`), hence `sys_exec` is dispatched before `current()` is taken.
- **No `vfork`, no `clone` flags, no shebang** in the kernel yet.
- **Library side (rlibc)**: `fork` takes the heap lock and the open-stream-list lock around the
  syscall and releases them in both processes, so the child's allocator is consistent even if
  another thread was inside `malloc`. pthread mutexes held by other threads stay locked in the
  child (POSIX). `execve/execv/execvp/execl/execlp` wrap `exec`.

## Consequences / limits
- A `fork` of a process with a huge resident set takes proportionally long and needs page-table
  frames (about 1/512 of the resident pages) up front; the pages themselves are shared.
- `exec` of a program with a missing interpreter fails cleanly (the spare space catches it).
- No `wait` for process groups (`waitpid(-pgid)`), no `SIGCHLD`; unchanged from M16.
- OOM-kill and `mem_limit` accounting treat each process separately: after `fork` the child's
  `rss` counts every shared page it maps (like Linux, where RSS includes shared pages).

## Tests
`user/cfork/cfork.c` (static and dynamic): COW isolation in both directions, a 24 MiB heap,
`fork` from a threaded process (the other thread is absent in the child; malloc/stdio locks
usable), `fork`+`exec` through pipes with a close-on-exec check and a failed `exec`, `exec`
with a second thread present, children killed by a fault / `SIGKILL` / `abort`, private vs
shared mappings and FPU state, 48 forks in a row. `cargo xtask test` runs it three times and
compares free frames; the hardware test image (`hwtest-installer`) runs the same on real
machines.
