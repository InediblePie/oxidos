# Syscall ABI (v12)

Own ABI, not POSIX. Numbers, errors and shared structs live in `crates/abi` (`abi::ABI_VERSION = 12`); user wrappers in `programs/nostd/lib/libsys` (`no_std`) and in the ported `std` (`std-port/sys/pal/rustos`, which compiles a verbatim copy of `crates/abi`).

**Stability rules:** existing syscall numbers, argument order, struct layouts and errno values never change. New functionality gets new numbers (and new `StartInfo` fields are appended). `StartInfo.abi_version` tells a program which ABI the kernel speaks.

**v4 (M16)** only adds: calls 52-71 (file-descriptor operations, `poll`, process groups and sessions, `signal`, `spawn2`, pseudo-terminals, `getppid`, `ncpus`, `sigignore`), `open::NONBLOCK`, `Errno::NotTty`, and an optional `NOHANG` flag in `wait`'s third argument. See ADR 0006. (v3, M15, changed `Stat` and added 46-51.)

**v2 (M10)** is the one deliberate break: `Stat` grew (`uid`, `gid`, `nlink`; see below) and `Errno::XDev` was added, together with calls 31-37 (sync, users, permissions). Everything that ships in this repo is rebuilt together, so v1 binaries were not kept working.

## Calling convention
- Instruction: `syscall`. Number in `rax`; arguments in `rdi, rsi, rdx, r10, r8, r9`.
- Return in `rax`: a value `>= 0` on success, `-errno` on failure (see `abi::Errno`). `rcx` and `r11` are clobbered; all other registers are preserved.
- Strings are passed as `(ptr, len)`, not NUL-terminated. All user pointers are validated by the kernel (`usercopy.rs`); bad pointers give `Fault`.
- Interrupts stay enabled during a syscall; the kernel may block and reschedule.

## Program start
Entry is the ELF entry point with SysV-style registers: `rdi = argc`, `rsi = argv` (NULL-terminated array of NUL-terminated strings), `rdx = envp` (same shape), `rcx = *const StartInfo` (ABI version and the program's `PT_TLS` template, see Threads and TLS). `rsp + 8` is 16-byte aligned. Handles 0/1/2 (stdin/stdout/stderr) are whatever the parent passed to `spawn`. Exit by calling `exit` (returning from `_start` is not allowed).

## Handles
Small integers per process, referring to open file descriptions (files, directories, devices, pipe ends). `dup` shares the description (and offset). A new handle gets the lowest free number. Max 256.

## Calls
| # | Name | Args | Result |
|---|------|------|--------|
| 0 | `exit` | code | never returns |
| 1 | `yield` | | 0 |
| 2 | `getpid` | | pid |
| 3 | `write` | handle, buf, len | bytes written |
| 4 | `read` | handle, buf, len | bytes read (0 = EOF) |
| 5 | `open` | path, path_len, flags | handle |
| 6 | `close` | handle | 0 |
| 7 | `seek` | handle, offset (i64), whence | new offset |
| 8 | `stat` | path, path_len, *Stat | 0 |
| 9 | `fstat` | handle, *Stat | 0 |
| 10 | `dup` | handle | new handle |
| 11 | `dup2` | old, new | new |
| 12 | `readdir` | handle, *DirEntry | 1 = entry written, 0 = end |
| 13 | `mkdir` | path, path_len | 0 |
| 14 | `unlink` | path, path_len | 0 (files and empty dirs) |
| 15 | `rename` | from, from_len, to, to_len | 0 |
| 16 | `pipe` | *[u32; 2] (read, write) | 0 |
| 17 | `spawn` | *SpawnArgs | child pid |
| 18 | `wait` | pid (0 = any child), *i32 status (nullable) | pid reaped |
| 19 | `kill` | pid | 0 |
| 20 | `map` | len, prot, hint (optional) | address of fresh zeroed pages |
| 21 | `unmap` | addr, len | 0 |
| 22 | `getcwd` | buf, len | length (not NUL-terminated) |
| 23 | `chdir` | path, path_len | 0 |
| 24 | `sleep_ms` | ms | 0 |
| 25 | `uptime_ms` | | milliseconds since boot |
| 26 | `thread_create` | entry, stack_top, arg, tls_base | thread id |
| 27 | `thread_exit` | stack_base, stack_len | never returns |
| 28 | `futex_wait` | addr, expected (u32), timeout_ms | 0 |
| 29 | `futex_wake` | addr, count | number of waiters woken |
| 30 | `set_fs_base` | addr | 0 |
| 31 | `sync` | | 0 (all cached filesystem data written to disk) |
| 32 | `getuid` | | uid |
| 33 | `getgid` | | gid |
| 34 | `setuid` | uid | 0 |
| 35 | `setgid` | gid | 0 |
| 38 | `power` | kind (0 = power off, 1 = reboot) | never returns on success; `Perm` unless root, `Inval` for other kinds. Kills all other processes, syncs the filesystems, stops the other CPUs, then powers off/resets. New `spawn`s fail with `Again` meanwhile |
| 39 | `realtime_ms` | - | milliseconds since the Unix epoch (RTC read at boot + uptime, UTC); `NoSys` if the machine has no valid RTC. Added without a version bump |
| 40 | `clock_ns` | clock (0 = monotonic, 1 = realtime) | nanoseconds; `NoSys` for realtime without an RTC, `Inval` for other clocks |
| 41 | `nanosleep` | ns | 0 after sleeping at least that long; `Intr` if killed |
| 42 | `mprotect` | addr, len, prot | 0; the range must be entirely mapped (`NoMem` otherwise); a file mapping cannot gain access beyond its open mode (`Acces`) |
| 43 | `mmap` | handle, offset (page aligned), len, prot, flags (`abi::mmap::SHARED`), hint | address; maps a regular file. Private (default): copy-on-write, the file is never modified. Shared: stores reach the file and other mappers (needs the file opened for writing if `prot` has `WRITE`). Touching a page wholly past EOF kills the process (status 135) |
| 44 | `msync` | addr, len | 0; writes back the shared file mappings in the range |
| 45 | `mem_limit` | bytes (`u64::MAX` = query only) | previous limit; caps the total size of the process's mappings, inherited by `spawn`; `abi::MEM_UNLIMITED` = none |
| 46 | `symlink` | target, target_len, path, path_len | 0; creates `path` as a symbolic link whose text is `target` (not resolved at creation; up to 4095 bytes) |
| 47 | `readlink` | path, path_len, buf, buf_len | length of the target (no NUL); `Range` if `buf` is too small; `Inval` if `path` is not a symlink |
| 48 | `link` | existing, existing_len, new, new_len | 0; hard link to a file or symlink (`Perm` for directories, `XDev` across filesystems) |
| 49 | `fsync` | handle, datasync | 0; makes the file's data and metadata durable (on RFS: commits the journal and flushes the device) |
| 50 | `statfs` | path, path_len, *StatFs | 0; block size, total/free blocks and inodes of the filesystem holding `path` |
| 51 | `lstat` | path, path_len, *Stat | 0; like `stat` but does not follow a final symlink |
| 52 | `fchmod` | handle, mode | 0; owner or root |
| 53 | `fchown` | handle, uid, gid (`ID_UNCHANGED` = keep) | 0; root only |
| 54 | `ftruncate` | handle, size | 0; the handle must be a regular file opened for writing (`BadF` otherwise); growing zero-fills |
| 55 | `utimes` | path, path_len, atime_ns, mtime_ns, flags | 0; `abi::TIME_OMIT` leaves a time alone, `TIME_NOW` uses the clock; explicit times need ownership, "now" only write permission; `utimes::NOFOLLOW` acts on a final symlink |
| 56 | `futimes` | handle, atime_ns, mtime_ns | 0 |
| 57 | `flock` | handle, op (`abi::flock`: `SH=1 EX=2 NB=4 UN=8`) | 0; advisory, per open file description; `Again` if `NB` and held; closing the last handle of the description releases it |
| 58 | `fcntl` | handle, cmd, arg (`abi::fcntl`) | `DUPFD` (lowest free >= arg) -> new handle; `GETFD/SETFD` (`CLOEXEC`); `GETFL/SETFL` (`open::NONBLOCK`; regular files report their open flags); `GETPIPE_SZ/SETPIPE_SZ` -> capacity |
| 59 | `poll` | `*PollFd`, count (<= 1024), timeout_ms (negative = forever) | number of entries with non-zero `revents`. `PollFd { handle: i32, events: u16, revents: u16 }`; bits `abi::poll::{IN, OUT, ERR, HUP, NVAL}` (`ERR`/`HUP`/`NVAL` are always reported). Negative handles are ignored. `Intr` if killed |
| 60 | `setpgid` | pid (0 = self), pgid (0 = pid) | 0; self or a child, same session, not a session leader; joining requires a group in the session |
| 61 | `getpgid` | pid (0 = self) | group id |
| 62 | `setsid` | | new session id; `Perm` if the caller already leads a group |
| 63 | `tcsetpgrp` | handle, pgid | 0; `NotTty` if the handle is not a terminal |
| 64 | `tcgetpgrp` | handle | foreground group (0 = none) |
| 65 | `pipe2` | *[u32; 2], flags (`NONBLOCK`), size (0 = 4096) | 0 |
| 66 | `signal` | target (i64: > 0 pid, < 0 group), sig | 0; sig 0 only checks existence; `Srch` if nothing matches. Delivery terminates the target with status `128 + sig` (see below) |
| 67 | `spawn2` | *SpawnArgs2 | child pid; `spawn` plus `cwd`, `flags` (`abi::spawn2::{PGROUP, FOREGROUND, INHERIT}`), `pgid` |
| 68 | `openpty` | *[u32; 2] (master, slave) | 0 |
| 69 | `getppid` | | parent pid (1 once reparented) |
| 70 | `ncpus` | | online CPUs |
| 71 | `sigignore` | mask (bit n = signal n) | previous mask; `SIGKILL` cannot be ignored; not inherited |
| 36 | `chmod` | path, path_len, mode | 0 |
| 37 | `chown` | path, path_len, uid, gid (`abi::ID_UNCHANGED` = keep) | 0 |

## Semantics worth knowing
- Paths are absolute or relative to the process's cwd. The `.`/`..` of the caller's own path are collapsed lexically *before* walking; symbolic links met while walking are followed (relative targets from the link's directory, `..` in a target against the physical path), at most `abi::SYMLOOP_MAX` (40) per call, otherwise `Loop`. Every call follows a final symlink except `lstat`, `readlink`, `symlink`, `link`, `unlink`, `rename` and `rmdir` (which act on the link itself).
- `open` flags: `READ WRITE CREATE TRUNC APPEND DIR EXCL` (`abi::open`). Directories are opened with `READ | DIR` and read with `readdir`.
- `spawn` loads an ELF from the VFS. The child gets only the handles listed in `SpawnArgs.handles` as `(parent_handle, child_handle)` pairs, inherits the cwd, and starts with a fresh address space. There is no `fork`.
- `wait` returns `Child` if there are no children, `Intr` if the caller was killed meanwhile. Exited processes stay zombies until waited for; orphans are adopted by pid 1.
- `kill` is unconditional termination (no signals, no handlers): the target exits with status -9 the next time it would return to user mode, and blocking calls are interrupted. pid 1 cannot be killed.
- `map` places the pages at `hint` if that range is page-aligned, at or above `0x0000_1000_0000_0000` and free; otherwise at the lowest free address (first fit over the process's VMA map, so address space freed by `unmap` is reused). With `abi::prot::FIXED` added to `prot` (`map` and `mmap`, v12) the area goes exactly at `hint` (page-aligned, at or above that address, else `Inval`), replacing whatever is mapped there. Pages are zeroed and allocated lazily on first touch (a first read maps a shared zero page). A fault outside any mapping, or against its protection, kills the process (139). `unmap` accepts any sub-range of mapped areas (splitting them) and ignores unmapped parts. `mprotect(addr, len, prot)` (42) needs the whole range mapped (`NoMem` otherwise).
- Blocking reads on pipes and the console are interruptible only by `kill`.
- Errors: `Errno` values follow Linux numbering where an equivalent exists (`Again` = 11, `TimedOut` = 110).

## Process groups, signals, terminals (v4)
- Every process has a process group (`pgid`) and session (`sid`), inherited from the parent; `spawn2 PGROUP` puts the child in a given or new group. A terminal (console, pty) has a foreground group; **Ctrl-C** on the console or on a pty slave delivers `SIGINT` to it. With no foreground group set (0) Ctrl-C does nothing. **Ctrl-T** prints a status report of all tasks (state, process, where a blocked task waits) to the terminal, without signalling anyone.
- Signals (handlers since v7, see below): an unhandled `signal` terminates the target with status `128 + sig` (`SIGKILL`/`kill` keep status -9) unless the signal is ignored or default-ignored (`CHLD`, `URG`, `WINCH`, `CONT`). pid 1 cannot be signalled. There is no stop/continue and no `SIGTTIN/SIGTTOU`.
- Pseudo-terminals: `openpty`, or open `/dev/ptmx` (master) and `/dev/pts/N` (slave, listed while the master is open). The slave has the console's cooked line discipline (echo, backspace, Ctrl-U, Ctrl-D, Ctrl-C, Ctrl-T); the master reads the slave's output (and the echo) unchanged and writes the slave's input. Closing the master sends `SIGHUP` to the foreground group and the slave reads EOF. No raw mode.
- `FileKind::Tty` is reported for the console and pty slaves (what `isatty` checks).
- Non-blocking handles return `Again` (`WouldBlock` in std) instead of waiting.

## Threads and TLS
- A process is an address space plus one or more threads (kernel tasks). `thread_create` starts a thread at `entry` as if called as `extern "C" fn entry(arg: u64) -> !` (`rdi = arg`, `rsp` set from `stack_top` so that `rsp + 8` is 16-aligned); `tls_base` becomes the thread's FS base. The caller allocates the stack with `map`. `entry` must never return: it ends with `thread_exit`.
- `thread_exit(stack_base, stack_len)` unmaps that range (the thread's stack and TLS block, which the thread can no longer touch) and ends the thread. When the last thread of a process calls it, the process exits with status 0. `exit` ends the *whole* process: all other threads are killed first. `kill` flags every thread of the target.
- `futex_wait` atomically checks that the 32-bit word at `addr` (4-aligned) still equals `expected` and sleeps; it fails with `Again` if not, `TimedOut` after `timeout_ms` (`abi::FUTEX_NO_TIMEOUT` = forever) and `Intr` if the process is being killed. `futex_wake` wakes up to `count` waiters on the same address in the same process. Waiters are matched by (process, address), so futexes are process-private.
- TLS is x86_64 variant II. The kernel does not allocate TLS: the program gets the `PT_TLS` image in `StartInfo` (`tls_addr`, `tls_filesz`, `tls_memsz`, `tls_align`), builds `[TLS block | TCB]` in memory from `map`, stores the thread pointer at `*tp`, and calls `set_fs_base(tp)`. The kernel saves/restores FS base per thread.
- User code may use x87/SSE/SSE2; the kernel saves and restores that state per thread (`fxsave`). Threads start with the default control words (x87 0x037F, MXCSR 0x1F80). AVX is not enabled.
- Unhandled user-mode exceptions terminate the process with status 128 + signal (139 page fault/GP, 136 arithmetic, 132 invalid opcode) and a message on the console.

## Types
`Stat { kind: u32, mode: u32 (permission bits only), uid: u32, gid: u32, size: u64, inode: u64, nlink: u32, _pad: u32, atime_ns: u64, mtime_ns: u64, ctime_ns: u64, volume: u64 }` (times: nanoseconds since the Unix epoch, 0 = unknown; `volume`: the filesystem id, like `st_dev`, v9); `StatFs { block_size: u32, _pad: u32, blocks, free_blocks, files, free_files: u64 }`; `FileKind`: 1 file, 2 dir, 3 char device, 4 pipe, 5 tty (an open terminal), 6 symlink. `Errno::Loop` = 40. `DirEntry`, `SpawnArgs`, `StrRef`, `StartInfo` are `#[repr(C)]` in `crates/abi`.

## Filesystem layout
`/` is the RFS root volume of the boot disk (ADR 0012; a tmpfs filled from the initramfs when there is none or with `root=ram`, the volume then at `/mnt`); `/dev` (`console null zero random ptmx pts/`); `/sys` (`uptime version mem procs tasks`, generated on read); `/tmp` (a tmpfs).

## Users and permissions (v2)
- A process has one user id and one group id (no supplementary groups), inherited by `spawn`. `init` runs as root (0:0).
- `setuid`/`setgid`: root may set any id (and then can no longer change it back, there are no saved ids; drop the group *before* the user). Non-root callers may only "set" the id they already have.
- Files carry `uid`, `gid` and permission bits (`0o7777`). Access is decided like Unix: the owner class if `uid` matches, else the group class if `gid` matches, else "other". Root passes every read/write check; executing a regular file needs at least one `x` bit even for root.
- Path resolution needs `x` on every directory it passes through; creating, removing or renaming an entry needs `w`+`x` on the directory; `open` needs `r` and/or `w` according to the flags; `spawn` needs `x` on the program file.
- New files and directories belong to the creating process and get mode 0644 / 0755 (there is no umask and `open`/`mkdir` take no mode; use `chmod`).
- `chmod`: owner or root. `chown`: root only. The set-id and sticky bits are stored but have no effect.
- Missing permission is `Acces`; `chmod`/`chown`/`setuid` by the wrong caller is `Perm`. `rename` between two different filesystems fails with `XDev`.
- The system files are owned by root with the modes of the build (`rootfs/`, the programs); `/tmp` and `/var/tmp` are 0777, `/root` 0700.

## ABI v5 (M17)
`StartInfo` gained `load_base, phdr, phent, phnum, entry, dynamic, interp_base` (appended; all include the load bias). `ET_DYN` programs load at a random base. If the program has `PT_INTERP`, the kernel also maps that interpreter (must be `ET_DYN` without `PT_INTERP`) and enters it instead: `rip` = interpreter entry, same registers and stack as for a normal start; `StartInfo.entry` is where the interpreter must finally jump (registers `rdi/rsi/rdx/rcx` and `rsp` as received) and `interp_base != 0` tells the program that relocation is done. Without an interpreter the program relocates itself. The interpreter is `/lib/ld-rustos.so`; see ADR 0007.

## ABI v6 (fork and exec, ADR 0008)
| # | name | args | notes |
|---|------|------|-------|
| 72 | `fork` | - | child pid in the parent, 0 in the child; copy-on-write copy of the calling thread's process |
| 73 | `exec` | path, path_len, argv (`StrRef[]`), argc, envp (`StrRef[]`), envc | replaces the program image; returns only on error; closes `CLOEXEC` handles and kills the other threads |

No struct changed; `ABI_VERSION` is 6 so that userland can tell whether the calls exist.

## ABI v7 (signals, ADR 0010)
Linux signal numbers (`abi::sig`). Calls 74-81:

| # | name | args | notes |
|---|------|------|-------|
| 74 | `sigaction` | sig, *const SigAction, *mut SigAction | either pointer may be 0. `handler` is `DFL` (0), `IGN` (1) or an address (then `restorer` must be set too). `KILL`/`STOP` cannot change. Flags: `SA_SIGINFO`, `SA_ONSTACK`, `SA_NODEFER`, `SA_RESETHAND`; `SA_RESTART` re-runs the interrupted call after the handler (not `nanosleep`, `sleep_ms`, `poll`, `futex_wait`, `sigsuspend`) |
| 75 | `sigprocmask` | how (`SIG_BLOCK/UNBLOCK/SETMASK`), *const u64, *mut u64 | per thread; `KILL`/`STOP` are never blocked |
| 76 | `sigreturn` | - | called by the restorer with `rsp` at the `SigFrame`; restores every register, the FPU/SSE state and the mask; never returns |
| 77 | `sigaltstack` | *const StackT, *mut StackT | per thread; `EPERM` while running on it; `NoMem` if smaller than `MINSIGSTKSZ` |
| 78 | `sigsuspend` | mask | swaps the mask, sleeps until a handler has run, returns `Intr` with the old mask back |
| 79 | `sigpending` | *mut u64 | blocked + pending |
| 80 | `tkill` | thread id, sig | thread-directed |
| 81 | `gettid` | | id `thread_create` returned for this thread |

`sigignore` (71) still works and edits the same table. Delivery: at the end of a syscall, of an interrupt from user mode, or right after a user fault; one signal per return (the next is picked up on the following return, i.e. at once after `sigreturn`). The kernel pushes `[restorer][SigFrame{info, ctx, fpu}]` below `rsp - 128` (or on the alternate stack), enters the handler with `rdi = sig`, `rsi = &info`, `rdx = &ctx`, `rsp` pointing at the restorer address, and blocks `sig | action.mask` meanwhile. The handler may edit `ctx` (e.g. skip an instruction). A blocking call interrupted by a *handled* signal fails with `Errno::Intr`, unless the handler has `SA_RESTART`. A process that exits sends `SIGCHLD` to its parent (ignored by default) after its status is collectable. Hardware faults become `SEGV` (`si_addr` = CR2), `FPE`, `ILL`; a fault whose signal has no usable handler (default, ignored or already blocked) terminates with `128 + sig` as before. `fork` copies the table and the mask; `exec` resets caught signals to default, keeps ignored ones and the mask; new threads inherit the mask.

## ABI v9 (filesystem ids, ADR 0012)
- `Stat` gains `volume: u64` at the end: the id of the filesystem the node is on (tmpfs 1, RFS volumes from 2, the other in-memory filesystems 0). Equal for two nodes exactly when they are on the same filesystem, like Unix `st_dev`. std: `std::os::rustos::fs::MetadataExt::dev()`; rlibc: `st_dev`.
- No new calls. `Stat` grew, so everything that calls `stat`/`fstat`/`lstat` must be rebuilt: xtask rebuilds the userland, but rustc and cargo for rust_os must be rebuilt by hand (`tools/rustc/build.sh`, `build-cargo.sh`); xtask refuses stale ones.

## ABI v8 (start-up data for every runtime, ADR 0011)
`StartInfo` gained `interp_phdr, interp_phnum` (the interpreter's program headers, 0 without one) and `argc, argv, envp` (the initial vectors, as in `rdi/rsi/rdx`); both appended. Two calls let any code in a process get what only the start-up code used to see, so several runtimes can share a process (a Rust `std` program linked with the C library, a `std` `cdylib` loaded into a C program):

| # | name | args | returns / notes |
|---|---|---|---|
| 82 | `start_info` | *mut StartInfo, size | copies `min(size, sizeof)` bytes of the `StartInfo` the running program was started with; returns `sizeof(StartInfo)`. Survives `fork`, replaced by `exec` |
| 83 | `exe_path` | buf, len | absolute path of the program file with symbolic links resolved (as found at `spawn`/`exec`); returns its length, `Range` if `len` is too small, `NoEnt` for programs the kernel started from memory. `std::env::current_exe` and rustc's sysroot discovery use it |


## ABI v10 (terminals and identities, ADR 0014)
Terminal modes and sizes, real and effective ids, and permission checks for signals and sticky directories.

| # | name | args | returns / notes |
|---|---|---|---|
| 84 | `tcgetattr` | handle, *mut Termios | the terminal's modes; `NotTty` for other handles |
| 85 | `tcsetattr` | handle, *const Termios | set them. Modes belong to the terminal (console or pty), not to the handle or process: a program that changes them restores them before it exits |
| 86 | `tcgetwinsize` | handle, *mut WinSize | rows and columns: the size set by `tcsetwinsize`, else (console) the framebuffer text grid or 80x24, (pty) 80x24 |
| 87 | `tcsetwinsize` | handle, *const WinSize | record a size (a terminal emulator on a pty master; `stty rows R cols C` on a serial line); a change sends `SIGWINCH` to the foreground group |
| 88 | `geteuid` | | the effective user id (what permission checks use) |
| 89 | `getegid` | | the effective group id |

- `Termios { iflag, oflag, cflag, lflag: u32, cc: [u8; 16] }` uses the Linux values and `cc` indices. Effective flags: `ICRNL` (CR typed -> NL), `OPOST|ONLCR` (pty output `\n` -> `\r\n`; the console always starts a new line at the left), `ISIG` (`cc[VINTR]`, default Ctrl-C, raises `SIGINT`; Ctrl-T prints the status report), `ICANON` (line editing: erase `cc[VERASE]`/Backspace, kill `cc[VKILL]` Ctrl-U, word erase Ctrl-W, EOF `cc[VEOF]` Ctrl-D; escape sequences are dropped instead of being left on the line), `ECHO`. Without `ICANON` a read returns as soon as bytes are there (`cc[VMIN]` 0: at once, possibly 0 bytes). `Termios::cooked()` is the default, `.raw()` clears `ICRNL ICANON ECHO ISIG`.
- Input bytes: keyboards (PS/2 and USB) send what a VT100/xterm sends: Ctrl-letter as control codes, arrows `ESC [ A..D`, Home/End `ESC [ H`/`F`, Insert/Delete/PgUp/PgDn `ESC [ 2/3/5/6 ~`, Alt-key as `ESC key`. The serial port passes CR through (the line discipline maps it).
- Console output understands the common ANSI/VT100 sequences: cursor movement (`CSI A B C D E F G H d f`), erase (`J K X`), insert/delete (`@ P L M`), scrolling (`S T`), the 16 colours and bold/reverse (`m`, also `38;5;n` for n < 16), save/restore (`s u`, `ESC 7/8`), cursor visibility (`?25h/l`), reset (`ESC c`); `ESC ] ... BEL` (titles) is skipped.
- Ids: `getuid`/`getgid` (32/33) now return the *real* ids. A program file with mode bit `0o4000` (set-user-id) runs with its owner as effective user (`0o2000`: group), at `spawn` and `exec`; the real ids stay the caller's. `setuid`/`setgid`: an effective root sets real and effective (and cannot return); anyone else may set the effective id to the real one or leave it.
- `signal` (66) and `kill` (19) now need permission: root (effective), or a sender whose real or effective uid equals the target's real uid; otherwise `Perm`. For a group, only the permitted members are signalled (`Perm` if there are none).
- Sticky directories (mode `0o1000`, e.g. `/tmp`, `/var/tmp`): `unlink` and `rename` of an entry need the caller to own the entry or the directory (or be root), else `Perm`.
- `/sys/procs` has the columns `PID PPID UID STATE NAME`.

## ABI v11 (sockets, ADR 0019)
A socket is a handle: `read`, `write`, `close`, `dup`, `poll`, `fcntl` (`NONBLOCK`) and `fstat` (`FileKind::Socket` = 7) work on it. IPv4 only. `SockAddr { addr: [u8; 4], port: u16, family: u16 }`: address bytes in network order, port in host order, `family` = `AF_INET` (2). Constants are in `abi::sock`.

| # | name | args | returns / notes |
|---|---|---|---|
| 90 | `socket` | type, flags | handle. Types `STREAM` (1, TCP), `DGRAM` (2, UDP), `PING` (3, ICMP echo); flags `open::NONBLOCK`, `sock::CLOEXEC` |
| 91 | `bind` | handle, *const SockAddr | address 0 = any, port 0 = pick one. Ports below 1024 need root (`Acces`) |
| 92 | `connect` | handle, *const SockAddr | TCP: connects (20 s limit), or `InProgress` when non-blocking (then `poll` for `OUT`/`ERR` and read `OPT_ERROR`). UDP/ping: default destination and receive filter |
| 93 | `listen` | handle, backlog | backlog 1 to 8 |
| 94 | `accept` | handle, *mut SockAddr or 0, flags | new handle |
| 95 | `sendto` | handle, buf, len, *const SockAddr or 0, flags | bytes sent. `MsgSize` above 1472 bytes on UDP/ping; broadcast needs `OPT_BROADCAST` |
| 96 | `recvfrom` | handle, buf, len, *mut SockAddr or 0, flags | bytes received; flags `MSG_PEEK`, `MSG_DONTWAIT`. The rest of a datagram that does not fit is dropped |
| 97 | `shutdown` | handle, how | `SHUT_RD`/`WR`/`RDWR` |
| 98 | `sockname` | handle, which, *mut SockAddr | `NAME_LOCAL` or `NAME_PEER` |
| 99 | `setsockopt` | handle, option, value | `OPT_RCVTIMEO_MS`, `OPT_SNDTIMEO_MS` (0 = none; an expired wait returns `Again`), `OPT_TTL`, `OPT_NODELAY`, `OPT_BROADCAST` |
| 100 | `getsockopt` | handle, option | value; `OPT_ERROR` returns and clears the pending error |
| 101 | `netif_info` | *mut NetInfo | `present, link_mbps, mac, prefix, addr, gateway` of the wired interface |
| 102 | `netif_config` | *const NetConfig | root only: set `addr/prefix` and the default `gateway`; address 0 removes them |

A ping socket's `sendto` sends one echo request with the buffer as its data and the destination's `port` as the sequence number; `recvfrom` returns a reply's data, with its sequence number in `port`.

New errors (Linux values): `NotSock`, `DestAddrReq`, `MsgSize`, `OpNotSupp`, `AddrInUse`, `AddrNotAvail`, `NetUnreach`, `ConnAborted`, `ConnReset`, `IsConn`, `NotConn`, `ConnRefused`, `HostUnreach`, `Already`, `InProgress`.

No existing struct or call changed.

## ABI v12 (local sockets and shared memory, ADR 0027)

| # | name | args | returns / notes |
|---|---|---|---|
| 103 | `socketpair` | type, flags, *[u32; 2] | two connected local sockets: `sock::STREAM` or `sock::SEQPACKET` (keeps message boundaries); flags `open::NONBLOCK`, `sock::CLOEXEC` |
| 104 | `sendmsg` | handle, *const MsgHdr, flags | bytes sent; `MsgHdr.fds` may name up to 253 handles to pass. Flags `MSG_DONTWAIT`. A packet is at most 64 KiB (`MsgSize`); `Pipe` if the peer is gone; `Loop` if passing a handle would let a socket hold itself (below); `OpNotSupp` on an Internet socket |
| 105 | `recvmsg` | handle, *mut MsgHdr, flags | bytes received, 0 at the end. `nfds` is room on entry, count on return; `flags` gets `sock::MSG_TRUNC` (packet longer than the buffers) and `MSG_CTRUNC` (handles that did not fit were closed). Flags `MSG_PEEK`, `MSG_DONTWAIT`, `MSG_CMSG_CLOEXEC` |
| 106 | `memfd` | flags (`sock::CLOEXEC`) | handle of a new empty file with no name, readable and writable: `ftruncate`, `mmap` with `SHARED`, pass it on |
| 107 | `eventfd` | initial, flags (`abi::eventfd`) | handle of a counter: `write` adds an 8-byte value, `read` takes all of it (`SEMAPHORE`: one), waiting while it is 0; `poll` sees it |

`MsgHdr { iov: u64 (*IoVec), iovlen: u32, nfds: u32, fds: u64 (*i32), flags: u32, _pad: u32 }`,
`IoVec { base, len: u64 }` (C's `struct iovec`), at most 64 buffers.

A local socket works with `read`, `write`, `close`, `dup`, `poll`, `fcntl`, `fstat`
(`FileKind::Socket`), `sendto` (no address), `recvfrom`, `shutdown`, `getsockopt` and
`setsockopt` (timeouts). A `write` or `read` on a `SEQPACKET` socket is one packet. Each
direction holds 64 KiB. There are no names to `bind` or `connect` to.

A queued handle keeps its file open. So that no socket can keep itself open, `sendmsg` fails with
`Loop` if it would close a cycle: the endpoint the message is queued for is one of the sockets
passed, or is held by their queues, directly or through further sockets. A socket that merely has
handles queued may be passed.

The handle limit is 1024 per process.

## Graphics and input devices (ADR 0024)
No system calls; the formats are in `crates/gfxabi`.
- `/dev/gpu` (root): each write is one request (`gfxabi::proto::Request`); a read returns the reply
  of the last one. `Acquire` fails with `Again` while another handle owns the screen; closing the
  owner gives the screen back to the console.
- `/dev/gpubuf`: write a surface's 8-byte key, then `mmap` the handle (shared).
- `/dev/input` (root): the first opener holds the input until it closes; a read returns whole
  16-byte events (`gfxabi::input::Event`). `poll` and non-blocking mode work.
