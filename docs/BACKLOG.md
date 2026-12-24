# Backlog: deferred items to revisit after a working prototype

Things deliberately skipped or simplified on the way to the prototype (M8). Grouped by area; each says why it was deferred. Move an item into ROADMAP.md when it is scheduled.

## Memory (from M3)
- **Slab allocator**: done in M14 for objects up to 1 KiB; the first-fit heap still serves larger ones.
- **Growable kernel heap**: heap is a fixed window; `GlobalAlloc` should extend it on exhaustion (outside the allocator lock).
- **Huge-page mappings in `vmm`** (2 MiB/1 GiB map/unmap); currently 4 KiB only, and the HHDM large pages are never split.
- **Physical allocator scalability**: per-CPU frame caches exist (M14); contiguous allocs are still an O(n) bitmap scan, consider a buddy allocator.
- **Reclaim bootloader-reclaimable memory** after boot (currently never freed).
- **Page-table frame freeing for kernel-half** mappings (only user address spaces free their tables).

- **Memory management leftovers (M14)**: `mremap`; huge pages (user and kernel); shared anonymous memory between processes; (the unified buffer cache landed in M15 for RFS files; tmpfs and raw disks are not unified) finer locking in the fault path (one `vmas` lock per process serialises faults and `map`); background writeback of dirty shared pages (today: `msync`, unmap, exit, `sync`, before `read`); `usercopy` resolves a page and then copies through the HHDM without pinning it, so a copy racing an `unmap` of the same page by another thread can touch a freed frame (it predates M14).

## Scheduling and synchronisation (M4)
- **Priorities / better fairness**: plain round-robin with a 10 ms slice.
- **`wait_until` conditions** may only use atomics or `IrqLock`s (they run with IRQs off); enforce with a type (e.g. a closure bound) or lint, and audit for plain `spin::Mutex` taken in IRQ context.
- **`WaitQueue::wake_one`** currently wakes everyone (stale entries after `kill`); use ticketed entries so one-wake is exact.
- **`/sys/tasks`** only lists runnable/sleeping tasks, not ones blocked on wait queues; keep an all-tasks registry.
- **Lock-order documentation / deadlock detection** (debug builds).

## SMP (M11)
- (`thread::available_parallelism` reports the online CPU count since M16, syscall 70.)
- **TLB shootdowns flush everything** (CR3 reload) on the target CPUs and are issued per page, so unmapping a multi-page range in a multi-threaded process sends one round of IPIs per page. Batch ranges and use `invlpg`/PCID.
- **Coarse locks**: one global heap lock, one PMM lock, `VMM_LOCK`, one RFS volume mutex, one `TABLE` lock for processes. Per-CPU frame caches and a per-CPU heap front-end are the first things to try if parallel workloads contend.
- **Load balancing is reactive**: placement at wakeup plus stealing by CPUs that run out of work. There is no periodic rebalance for long-running CPU hogs, no CPU affinity, no priorities.
- **Idle CPUs use `hlt`** (woken by the tick or the resched IPI); no `mwait`, no tickless idle, all CPUs tick at 100 Hz.
- **xAPIC only** (MMIO); x2APIC (needed beyond 255 CPUs) is not requested from Limine.
- **IO-APIC interrupts all go to the BSP**; no balancing or MSI-X.
- **Stopping on panic** uses an NMI broadcast; a CPU that is in the middle of a print still holds the serial lock until the panic handler force-unlocks it, so the message can interleave with it.
- **`/sys/tasks`** lists each CPU's current/idle tasks plus queued and sleeping ones; tasks blocked on wait queues are still missing (see M4 above).
- **Lock-order checking** is by convention only (documented in `sched.rs`); a debug-build lock-dependency checker would catch new violations.

## Real hardware
- **Storage/input**: virtio-blk, NVMe, xHCI USB mass storage and USB HID keyboards exist but have only run in QEMU. Still missing: AHCI/SATA, I2C-HID touchpads other than the Latitude 7490's (ADR 0030), USB hubs/hotplug, interrupts/MSI. See `docs/HARDWARE.md` for the ranked stretch-goal list and per-laptop notes.
- **Output**: Limine's framebuffer only; no GPU driver, fine for a text console. Check the fonts/resolution on a high-DPI panel.
- **Boot**: UEFI only (`BOOTX64.EFI`); legacy BIOS would need `limine bios-install` and a BIOS-boot partition. Secure Boot must be off (nothing is signed).
- **Image**: the backup GPT sits at the end of the *image*, not the stick (harmless; `sgdisk -e` moves it). Unique GUIDs are random per build. No ISO9660 image: an ISO is read-only, so it cannot carry the writable data partition.
- ACPI, SMP, APIC code has only run under QEMU/OVMF: expect surprises (MADT quirks, x2APIC-only machines, missing legacy PIT for timer calibration, > 64 CPUs).

- **CPU frequency control**: none. `/sys/cpu` only reports. AMD family 15h needs P-state MSR writes (C001_0062) / boost control (HWCR bit 25); decode for other families (17h+ use a different P-state layout) is not implemented. Idle uses `hlt` only.
- **Framebuffer caching**: the framebuffer is used with whatever cache attributes Limine's HHDM gave it; mapping it write-combining through the PAT would speed up glyph drawing further.

## Power (shutdown/reboot)
- **Platform support**: power-off uses the FADT `PM1a/b_CNT` + DSDT `\_S5` sleep type and reboot the FADT `RESET_REG` (`acpi.rs`, `power.rs`), falling back to QEMU/Bochs/VirtualBox ports, i8042, 0xCF9 and a triple fault. `_S5` is only searched in the DSDT (not SSDTs) and PM1 blocks must be I/O ports.
- Processes get no warning (`kill` is unconditional) and are not asked to flush; only the kernel-side caches are synced. The caller's other threads are not stopped. `init` retries starting the shell while shutting down and prints "cannot start shell: try again".
- No `shutdown -h +N`, no halt-without-power-off, no `Ctrl-Alt-Del`/ACPI power-button handling.
- xtask passes `-no-reboot` (to catch triple faults), so a reboot just exits QEMU; set `RUSTOS_REBOOT=1` to let it restart.

## Userspace and ABI (M5-M7)
- **Signals**: handlers, `SIGCHLD` and `SA_RESTART` exist since M18d-3 (ADR 0010); still no stop/continue (`SIGTSTP`, `SIGCONT`, shell `fg`/`bg`; `jobs` lists background jobs only), no `SIGTTIN/SIGTTOU`, no controlling-terminal association (no `/dev/tty`; full-screen programs fall back to the terminal on handle 2 when stdin is a pipe), no `SIGPIPE` (write to a closed pipe returns `Pipe`). **Terminals**: termios (raw mode, echo, signals), window sizes, `ONLCR` on ptys and ANSI escapes on the console since ADR 0014; missing: `VTIME` timeouts, `IXON` flow control, `TOSTOP`, a 256-colour/true-colour palette, Unicode glyphs on the framebuffer (non-ASCII shows as `?`).
- **Security hardening** (SMEP/SMAP/UMIP, guard pages, ASLR of program and libraries done in M13/M14/M17): ASLR for the stack and the mmap area, a W^X audit of the ELF loader, and **RELRO**: nobody applies `PT_GNU_RELRO` after relocation (`dynlink::relocate_self`, `ld-rustos.so`), so the target spec says `relro-level: off`; implement it, then switch the spec to `full`.
- **Resource limits** (max processes, memory per process, tmpfs size), and fair OOM behaviour. A user process can currently exhaust frames.
- **Environment handling**: `envp` is passed through; `std` has `env::var`, but `libsys` (used by `sh`/`init`) has no `getenv`; shell exports every variable.
- **Time**: `uptime_ms` and a boot-time RTC reading (`realtime_ms`; no clock setting, no drift correction, RTC assumed UTC); no `nanosleep`-style precision.
- **ELF**: `ET_EXEC`, static-PIE and dynamically linked `ET_DYN` (M17), no stack-size note (`PT_TLS` is passed to the program, not instantiated by the kernel).
- **`getppid`, process names via `/sys/procs` only**, no per-process `/proc/<pid>` tree.

## Filesystem (M6)
- **Done in M15/M16**: symlinks, hard links, timestamps, `fsync`, `statfs`, `utimes`/`futimes`, `fchmod`/`fchown`/`ftruncate`, `flock`. Still missing: `O_NOFOLLOW`, `openat`-style calls, `fchdir`.
- **tmpfs**: `readdir_at` is O(n) per entry; no memory accounting; `rename` across filesystems is not detected.
- **Mount management**: no `umount`, no mount syscall for userland, no bind mounts.
- **The caller's own `..` is lexical**: `ls link/..` goes to the parent of the link's path, not of its target (`..` inside link targets is physical).
- `FileOps` has `poll` and non-blocking mode since M16 (one global wake-up queue re-scanned by every `poll`; per-object wait lists would scale better), `ftruncate` exists. Still no `ioctl`, `select`/epoll, `fcntl` byte-range locks, `openat`-style calls, mandatory locks.

## Storage and permissions (M10)
- **Crash safety**: RFS has a metadata journal since M15 (single slot). Still open: `fsck --repair` for media damage, per-file `fsync` (it commits the whole volume), a multi-transaction journal for throughput, journal checksums per block.
- **virtio-blk**: interrupt-driven completion (MSI-X or INTx via the IO-APIC) instead of polling, several requests in flight, larger transfers than one 4 KiB block, discard.
- **Block cache**: read-ahead, separate metadata/data priorities, cache size from available memory, flush only dirty blocks of a file on `fsync`, `fchmod`.
- **RFS**: on-disk indexed (hashed/htree) directories (lookup is fast through an in-memory index, but a directory is capped at 32768 entries and never shrinks), extents, block-group locality, `.`/`..` entries.
- **Permissions**: done in ADR 0014: real/effective ids, set-user-id programs, sticky directories, signal permission checks, `login`/`su`/`sudo`/`passwd` with PBKDF2 password hashes in `/etc/shadow`, `useradd` & co. Still missing: **supplementary groups** in the kernel (`Cred` has one gid, so membership in `/etc/group` only matters to `sudo`'s `wheel` check, not to file access), saved ids, umask and mode arguments for `open`/`mkdir`, ACLs, per-user resource limits, a lock-out after repeated wrong passwords (only a delay), `sudo` rules beyond "members of wheel may do anything".
- **Mounting**: more than one disk, mount/umount syscalls (the root is on disk since ADR 0012, but other volumes cannot be mounted by hand), choosing the root on the command line (`root=` other than `ram`), bind-mount syscall.
- **Updating an installed system**: there is no package manager or upgrade path; a machine is updated by reinstalling (the development disk by `cargo xtask run`, which syncs `/bin /lib /boot`). The kernel does not check that the userland on the root disk matches its ABI.
- `spawn`/`exec` stream programs from the file since M18d-4 but copy every segment into fresh frames; demand-load (map) ELF segments from the page cache instead. The interpreter is still read whole.

## Terminal and shell (M8, ADR 0014)
- **Done in ADR 0014**: line editing with history, reverse search and Tab completion; `$PATH` search; `if/while/until/for/case`, functions, `&&`/`||`, `$(...)`, `$((...))`, globbing, `2>&1`, `VAR=x cmd`, aliases, `~/.shrc`; the coreutils grew the usual flags plus `grep sort uniq cut tr find du xargs less edit printf` and friends. Long command lines over serial arrive intact now (tested up to 255 characters; the old "truncated at about 80 characters" was not reproduced after the rewrite, whose cause was never pinned down; the UART also interrupts on every received byte now instead of at 14).
- **Shell**: no job control beyond `&`/`wait`/`jobs` (needs stop signals), no here-documents (`<<`), no `select`, arrays or `local`, no `trap`, no `set -e/-x`; `read` has no `-t`. Prompt escapes are `\u \h \w \W \$ \e \n`.
- **Utilities**: `grep` is a small backtracking matcher (no back-references or `{n,m}`), `sort` is in-memory, `find` has no `-exec` (use `xargs`), `edit` has no undo, no syntax colours and no multi-line selection, `less` reads the whole input first.
- **Keyboard**: US layout only, no function keys, no compose/dead keys.

## Tooling
- `cargo xtask test` only runs kernel self-tests; add host-side runs of all `crates/*` tests and an interactive-session test script (serial stdin).
- **Building the image on rust_os**: everything except the C test programs (clang) and the rld test fixtures (`ar`/`strip`) can be built by the machine, but the orchestration is `xtask`, which runs on the host; port it (it is a std program) or write an on-target build script (docs/SELFHOST.md 18f).
- Release-mode kernel and user builds are not part of CI; the user programs are always built in release mode.
- `cargo build --workspace` on the host fails for the `user/*` crates (they are `no_std`/`no_main` for the OS target); use xtask.

## std port and threads (M9)
- **FPU/SSE state**: done for SSE2 (eager `fxsave`). Missing: lazy switching, `xsave`/AVX, and moving the `user/*` no_std programs off the soft-float `x86_64-unknown-none` target.
- **Timers**: there is no per-CPU one-shot timer/TSC-deadline mode, so `nanosleep` either spins (sleeps of 5 ms or less, precise) or ends on the next 100 Hz tick (longer ones, up to 10 ms late). A tickless design would give both and remove the tick. Cross-CPU TSC offsets are only masked by a monotonic clamp, not measured.
- **`std` gaps**: thread names, `std::net` (M19), `std::backtrace` symbol names (needs `.symtab` from rld and a ported symbolizer; addresses only today). (`current_dir`, `try_wait`, `set_len`, locks, symlinks, `set_times`, `available_parallelism` were done in M15/M16.)
- **`std` port robustness**: the allocator is a simple size-class allocator with a global spinlock and never returns small blocks to the kernel; make it per-thread cached and return empty chunks. Detached thread stacks are freed by the kernel at exit, but thread ids are not reusable-checked.
- **Kernel threads**: futexes are process-private and keyed by (pid, address); `WaitQueue` still wakes all waiters (thundering herd on the shared futex queue); no thread ids in the ABI beyond `thread_create`'s return (no `thread_join`/`kill_thread`); `exit` from any thread kills the others by flagging them, so a thread stuck in an uninterruptible kernel wait delays process exit.
- **`std` build tooling**: depends on `RUSTC_BOOTSTRAP`; a toolchain bump can break the anchored edits in `xtask/src/stdport.rs`. Consider pinning the exact toolchain version in `rust-toolchain.toml`.
- **Panics**: unwinding works (M18d-2), also through shared libraries and in std programs linked with the C library (M18f); no backtrace symbol names.
- **Port `sh` and `init` to `std`** and retire `libsys` once `std` covers them (kept `no_std` for now because they were not part of the M9 scope).

## Dynamic linking and libc (M17)
- **Linker**: lazy binding (PLT stubs); `DT_RUNPATH`/`LD_LIBRARY_PATH`; `DT_SONAME` matching; symbol versioning; `IRELATIVE`/`COPY`/static-TLS (`TPOFF64`) relocations; thread-safe dlopen vs. concurrent symbol lookups is a single spin lock; per-thread TLS vectors leak at thread exit; no RTLD_LOCAL. (`dl_iterate_phdr`/`dladdr` across objects: M18f.)
- **rlibc**: locale and wide characters; hex floats in `strtod`/`%a`; `aligned_alloc` above 16 bytes; when linked into a std program, rlibc's `environ` starts as the initial environment and is not kept in sync with std's `env::set_var`; per-stream `stdio` locks (a `FILE` is not thread-safe); pthread cancellation, priorities, affinity, process-shared primitives, `pthread_atfork`; `vfork`; `waitpid` on process groups; shebang scripts in `exec`; `termios` (`tcgetattr` is a stub); the per-thread `ld-rustos.so` TLS table is not freed at thread exit.
- **Toolchain (M18)**: `rld` has no `.symtab`/full section headers (no `readelf -s`, no symbol names in backtraces), no lazy PLT, no string merging, SysV hash only, no copy relocations, no `-r`. The toolchain reaches an installed machine through the installer stick's data partition (`RUSTOS_TOOLCHAIN=1 cargo xtask installer`; `install` copies it), never through the initramfs (heap-sized). No C compiler runs on rust_os (clang is not ported); C code comes pre-compiled.
- **Signals**: see docs/SELFHOST.md 18d-3 for what is left (timers, pthread_kill, job control).
