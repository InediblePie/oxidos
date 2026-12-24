# Roadmap and Task List

Check items off as they land. Each milestone should end in something observable in QEMU. See [DESIGN.md](DESIGN.md) for rationale.

## M0 - Project scaffolding
- [x] Create cargo workspace, `rust-toolchain.toml` (stable, `rust-src`, `llvm-tools`)
- [x] Kernel target: built-in `x86_64-unknown-none` on stable (static relocation model); custom target JSON deferred to M9 with `build-std`
- [x] `xtask` crate: build kernel, make Limine UEFI image, run QEMU (OVMF), run with GDB
- [x] `limine.conf`, vendor/fetch Limine binaries
- [x] README with setup instructions (Arch packages)
- [x] Git init, `.gitignore`, CLAUDE.md, license (MIT, `LICENSE` + generated `NOTICE`, ADR 0015)
- [x] Reproducible from-source Docker build: pinned inputs (`tools/sources.toml`), vendored crates, upstream changes as `patches/`, `dist/SHA256SUMS` (ADR 0015, docs/BUILD.md)
- [ ] Build the kernel's and `no_std` programs' `core`/`alloc` with `-Zbuild-std` too (last prebuilt code in OS images, docs/BUILD-INPUTS.md)

## M1 - Hello, kernel
- [x] Limine requests (HHDM, memmap, framebuffer, RSDP, modules)
- [x] `_start` entry, halt loop
- [x] UART 16550 serial driver + `print!`/`println!` + log levels
- [x] Panic handler with message and location
- [x] Framebuffer text console (embedded bitmap font)
- [x] QEMU `isa-debug-exit` and test harness skeleton (`cargo xtask test`; in-kernel registry in `kernel/src/selftest.rs`)

## M2 - CPU setup and interrupts
- [x] GDT + TSS (kernel/user segments, IST stack for double fault)
- [x] IDT and exception handlers (page fault, GPF, double fault with diagnostics)
- [x] ACPI table parsing (MADT) - hand-written in `acpi.rs` (no crate)
- [x] Disable legacy PIC, enable LAPIC and IO-APIC
- [x] LAPIC timer (calibrated) and monotonic clock
- [x] Keyboard (PS/2) IRQ -> input queue
- [x] Early page-mapping helper (`vmm.rs`): maps ACPI tables and MMIO on demand; **M3 must reconcile its bump-allocated page-table frames**

## M3 - Memory management
- [x] Physical frame allocator from Limine memmap (bitmap or buddy)
- [x] Page table manager (map/unmap/protect, 4-level, huge pages optional)
- [x] Kernel heap + `#[global_allocator]`; `alloc` collections available
- [x] Kernel virtual address space layout documented
- [ ] Slab allocator replacement (stretch)
- [x] Host-side tests for allocator logic

## M4 - Tasks and scheduling
- [x] Task/thread structs, kernel stacks, context switch (asm)
- [x] Round-robin preemptive scheduler driven by timer
- [x] Spinlocks (IRQ-safe), mutex, wait queues, sleep/wakeup
- [x] Idle task; per-CPU data structure (even for single CPU)
- [x] Kernel threads demo (concurrent printing)

## M5 - Userspace and syscalls
- [x] `crates/abi`: syscall numbers, errno-style errors, shared types
- [x] `syscall`/`sysret` entry (MSRs STAR/LSTAR/SFMASK), per-thread kernel stack switch
- [x] Per-process address space; user stack; ring 3 transition
- [x] `UserPtr`/`UserSlice` validated copy in/out
- [x] ELF64 loader (static)
- [x] Minimal syscalls: `write` (console), `exit`, `yield`, `getpid`
- [x] First user program from initramfs prints "hello"
- [x] Write `docs/ABI.md` v0

## M6 - VFS and filesystems
- [x] Handle table per process; `open/read/write/close/seek/stat/dup`
- [x] VFS traits (`FileSystem`, `Inode`, `FileOps`), path resolution, mount table
- [x] Initramfs (cpio/tar) mounted as `/`
- [x] tmpfs
- [x] devfs: `/dev/console`, `null`, `zero`, `random`
- [x] Directory ops: `readdir`, `mkdir`, `unlink`, `rename`
- [x] Pipes
- [x] Introspection fs (`/sys` or `/proc`)

## M7 - Processes
- [x] `spawn` (load ELF, args, env, inherited handles)
- [x] `wait`/exit status, zombie reaping, orphan handling
- [x] Process teardown frees all memory and handles
- [x] `map`/`unmap` user memory syscalls; user heap via `map`
- [ ] Demand paging and copy-on-write (stretch; no `fork`, so optional) - deferred, see BACKLOG.md
- [x] `kill`/terminate mechanism (no signal handlers)

## M8 - First userland
- [x] `libsys`: syscall wrappers, `no_std` runtime (entry, panic, allocator)
- [x] `init` (PID 1)
- [x] Shell: prompt, line editing (tty cooked mode only; history deferred), run programs, pipes, redirection, builtins (`cd`, `exit`)
- [x] Core utilities: `ls cat echo mkdir rm cp mv touch wc head tail ps kill`
- [x] Keyboard-driven interactive console (TTY line discipline)

## M9 - Rust `std` port
- [x] Stabilize ABI v1; document in `docs/ABI.md`
- [x] Custom user target `x86_64-unknown-rustos` with `-Zbuild-std` (`std-port/`, `cargo xtask std-build`; see `docs/adr/0001-std-port.md`)
- [x] Patched `std` sys layer: alloc, io, fs, process, thread, time, env, args, sync (futex)
- [x] Futex-like syscall + thread creation syscall
- [x] Port coreutils to `std` (`userstd/utils`; the `no_std` copies were removed)
- [x] TLS support (FS base, `PT_TLS` via `StartInfo`)

## M10 - Storage
- [x] PCI enumeration (`kernel/src/pci.rs`)
- [x] virtio-blk driver (block device handle): modern transport, polled (`kernel/src/virtio_blk.rs`)
- [x] Block cache: write-back LRU, `crates/blockcache`
- [x] Custom on-disk filesystem RFS (design doc `docs/FS.md`; `crates/rfs`; ADR 0002)
- [x] Host-side tool (`mkfs`/`fsck`/`ls`/`cat`) in `tools/rfstool` so images can be built and checked on Linux
- [x] Mount at boot from disk at `/data` (since ADR 0012 the disk is `/`); persistent files across reboots (`cargo xtask test` boots twice and fscks)
- [x] Permissions and users (uid/gid, mode bits): ABI v2, `chmod`/`chown`/`setuid`, `id`/`runas` utilities

## M11 - SMP
- [x] AP startup via Limine MP request (`kernel/src/smp.rs`, per-CPU GDT/TSS, LAPIC timer, syscall MSRs)
- [x] Per-CPU scheduler queues, idle-time work stealing, IPI wakeups (ADR 0003)
- [x] TLB shootdown IPIs (`smp::tlb_shootdown`, called from `vmm` unmap/protect)
- [x] Lock-order audit of scheduler/wait queues/VMM (documented in `sched.rs`); parallel stress and shootdown self-tests; panic stops all CPUs by NMI
- [ ] Follow-ups in `docs/BACKLOG.md` ("SMP (M11)"): `available_parallelism`, per-CPU frame caches, finer-grained VFS/PMM locking

## Path to self-hosting (M12-M18)

Goal: build the kernel and userland **on rust_os itself** (`cargo build` inside the OS, producing a bootable image). Networking is a stretch goal after that. The order is chosen so each milestone unblocks the next and ends in something observable:

```
M12 hardware ─┐
M13 CPU/time ─┼─> M14 memory ─> M15 journaling ─┐
              └─> M16 POSIX surface ────────────┼─> M17 dynamic linking ─> M18 toolchain ─> M19 net
```

M15 comes before the toolchain work because a compile hammers the filesystem and a crash mid-build must not corrupt it. M17 is a decision point: the toolchain can instead be built fully static and M17 deferred (see ADR to be written at M17 start).

## M12 - Real hardware bring-up
- [x] CPU info, fast console, shutdown/reboot, GPT USB image (`cargo xtask usb`)
- [x] xHCI + USB HID keyboard + USB mass storage, NVMe, storage layer (`docs/HARDWARE.md`; QEMU-tested only)
- [ ] (deferred by the user; E2-9000e is the priority system) Verify on the three target laptops (E2-9000e, Framework 7640U, Dell i7-8557U); record results in `docs/HARDWARE.md` (E2-9000e: boot, console, PS/2, AHCI, installer done; Framework and Dell still to do)
- [x] Real ACPI power-off/reboot (FADT `PM1a_CNT`/`PM1b_CNT`, `\_S5` from the DSDT, `RESET_REG`; legacy ports remain as fallback; QEMU-tested, real-hardware poweroff/reboot still to be confirmed per laptop)
- [x] AHCI/SATA driver (`kernel/src/ahci.rs`, QEMU-tested) and an installer stick (`cargo xtask installer`, `install DISK`) that wipes an internal disk and installs rust_os
- [x] Verify the installer on the E2-9000e (installed to the internal SATA disk and booted from it, confirmed by the user)
- [x] RTC wall clock (`rtc.rs`, syscall 39 `realtime_ms`, `std::time::SystemTime`, `date` utility)

## M13 - CPU state and time
- [x] FPU/SSE state save/restore per task (eager `fxsave`/`fxrstor` for user tasks, `cpustate.rs`); the std user target is now SSE2 (hard-float). AVX/`xsave` is not done
- [x] Enable SMEP/SMAP/UMIP (CPUID-gated); kernel-stack guard pages (`kstack.rs`); user-stack guard pages (main stack and thread stacks); user-mode exceptions now kill the process (status 128+signal) instead of panicking the kernel
- [x] `clock_gettime`-style syscalls (`clock_ns`, `nanosleep`: monotonic + realtime, TSC resolution), `Instant`/`SystemTime`/`thread::sleep` in std (sleep precision ~microseconds, achieved by spinning the last 2 ticks)
- [x] TSC/HPET/CPUID-0x15 calibration fallbacks for machines without a usable PIT; x2APIC mode (firmware-enabled, APIC ids > 254, or `x2apic` flag)

## M14 - Memory management
- [x] Per-process virtual address allocator (`mm::VmaMap`, `Process.vmas`) replacing the bump-only `map` area; `unmap` splits and frees with VA reuse (first fit), `mprotect` (42), `map` takes an address hint. `mremap` is not done
- [x] Demand paging: lazy anonymous `map`, shared zero page on first read, private frame on first write, user page-fault handler (`umem.rs`), lazily grown 8 MiB stack, `usercopy` faults pages in itself
- [x] Copy-on-write machinery (frame refcounts, `cow_break`, batched `AddressSpace::{unmap_range,modify_range}`); ADR 0004: **`spawn` only, no `fork`/`vfork`** (the machinery is what a `fork` would use)
- [x] File-backed `mmap` (private and shared, syscall 43) with a per-file page cache (`pagecache.rs`) coherent with `read`/`write`; `msync` (44), writeback on unmap/exit/`sync`. The cache is *not* frame-shared with `blockcache` (see ADR 0004)
- [x] Memory accounting: `rss`, per-process address-space limit (45, inherited), OOM killer (largest RSS, pid 1 exempt), `/sys/mem`, `/sys/memprocs`; frames freed on all paths (leak checks in the self-tests)
- [x] Swap is NOT planned; RAM above 4 GiB works (self-tests pass with `RUSTOS_MEM=6G`; DMA buffers prefer memory below 4 GiB)
- [x] Slab allocator (`crates/slab`) in front of the kernel heap, per-CPU frame caches
- [x] Stress test: `stdtest` memory section runs in `cargo xtask test`; `cargo xtask stress --secs N --threads T` runs the multi-threaded map/touch/verify/unmap loop for as long as you like

## M15 - Filesystem durability and features
- [x] Metadata journal for RFS (redo log, replay at mount, rollback per operation); `docs/FS.md`, ADR 0005; format v2 with in-place upgrade (`rfstool upgrade`)
- [x] `fsync`/`fdatasync`/`sync_all` (syscall 49, `File::sync_all`; currently volume-wide); device flush (virtio FLUSH, NVMe Flush, AHCI FLUSH CACHE EXT, USB SYNCHRONIZE CACHE)
- [x] Crash-injection test (`CrashDisk` host tests; `cargo xtask crash-test`): kill QEMU at random points during a write workload, then replay + `fsck` must be clean (host-side too: fault-injecting `BlockDevice` wrapper in `crates/rfs`)
- [x] Timestamps (atime/mtime/ctime, from M13/M12 clocks) in RFS and tmpfs; `stat` exposes them
- [x] Symlinks and hard-link counts; `readlink`/`symlink` syscalls; path resolution with loop limit
- [x] Large files (triple-indirect, about 4 TiB; extents rejected in ADR 0005), many-small-files performance, `rename` atomicity, free-space accounting
- [x] Writable root: directories in `/data/root` are mounted over `/` (home usr opt src var by default; replaced by the disk root, ADR 0012)
- [x] Basic unified buffer cache: block cache and page cache share frames (`kernel/src/bufcache.rs`), shrinker before OOM

## M16 - POSIX-ish surface for real toolchains
- [x] File locking (`flock`, per open file description), `fchmod`/`fchown`/`ftruncate`, `utimes`/`futimes`, `fcntl` (`DUPFD`, `CLOEXEC`, `NONBLOCK`); `dup2` already existed
- [x] `poll` over pipes, ttys, ptys and files; non-blocking I/O (no `select`/epoll: `poll` only, see ADR 0006)
- [x] Process groups, sessions, foreground group, Ctrl-C delivery (minimal signal model without handlers; ADR 0006). The shell runs each job in its own foreground group
- [x] `pipe2` with flags and sizing, `wait` on a specific child plus `NOHANG`, `getppid`, `spawn2` (cwd, process group, foreground, handle inheritance with `CLOEXEC`)
- [x] `std` port: `available_parallelism`, `File::set_times/set_modified/set_len/set_permissions/lock*`, `fs::set_times`, `Command::current_dir`, `Child::try_wait`, `os::rustos::{io, process}` (poll, nonblocking, pty, groups, signals, `CommandExt::process_group/foreground`)
- [x] Pseudo-terminals (`openpty`, `/dev/ptmx`, `/dev/pts/N`) so tools see a tty. Missing: termios/raw mode, window size, controlling-terminal semantics
- [ ] Shell job control (stretch): `jobs`/`fg`/`bg`, Ctrl-Z. Needs a stopped task state and `SIGTSTP/SIGCONT` (BACKLOG)
- [x] ABI v4 documented in `docs/ABI.md`; tests in `stdtest` (`userstd/stdtest/src/posix.rs`, part of `cargo xtask test`)

## M17 - Dynamic linking and shared libraries
- [x] ADR 0007: dynamic linking built in stages (not deferred); the C library is written in Rust with a C ABI (`programs/runtime/rlibc`), not musl
- [x] Kernel: `ET_DYN` (PIE) at a random base, `PT_INTERP` (the interpreter is mapped as a second image and entered first), `StartInfo` v5 (base, phdr, dynamic, interp base); all `no_std` and `std` programs are static-PIE
- [x] `ld-rustos.so` (`programs/runtime/ld`, entry `_start`): loads `DT_NEEDED` from `/lib`, RELATIVE/64/GLOB_DAT/JUMP_SLOT/DTPMOD64/DTPOFF64 relocations (eager binding), GNU+SysV hash lookup, init/fini arrays; shared logic in the host-tested `crates/dynlink`
- [x] `dlopen`/`dlsym`/`dlclose`/`dlerror` exported by the interpreter; `std::os::rustos::dl::Library`; `cdylib` crates on the rustos target (`userstd/stdplug` + `userstd/dltest`)
- [x] Dynamic TLS: `__tls_get_addr` (per-thread vector at `tp+8`, blocks allocated on first use). Not done: static-TLS relocations in libraries (`TPOFF64`), so libraries must be built general-dynamic
- [x] `programs/runtime/rlibc`: C library in Rust (string, ctype, stdlib + malloc, stdio + printf/scanf families incl. floating point (`crates/cfloat`, SSE2 build), math (`libm` crate), unistd/stat/dirent/pipe/fcntl/poll/mmap/signal-ish wrappers, time/`strftime`, `getopt`, `setenv`, `posix_spawn`/`system`/`popen`, pthreads over `thread_create` + futex, `fork`/`exec*`, setjmp, errno, `crt1.S`) with headers in `programs/runtime/rlibc/include`; shipped as `libc.a` (static-PIE) and `libc.so`. Gaps: locale, wide chars, signal handlers
- [x] ADR 0008 / ABI v6: kernel `fork` (COW copy of the calling thread's process) and `exec` (spare address space swapped in); tests `user/cfork` (static + dynamic) in `cargo xtask test`
- [x] `hwtest-installer` runs on real hardware: PIE/ASLR + interpreter + dlopen + TLS, the C programs (SSE2 floats, 4 pthreads, spawn/popen) and `cfork` (with a frame-leak check)
- [x] Tests: C program built by clang and run linked statically and dynamically (`user/ctest`), a `no_std` plugin test (`user/dyntest`: init arrays, data/TLS relocations, `dlopen` with a dependency), a `std` cdylib plugin, PIE run twice at different bases
- [ ] Follow-ups (BACKLOG "Dynamic linking"): lazy binding, `RUNPATH`/`LD_LIBRARY_PATH`, symbol versioning, `dl_iterate_phdr`/unwinding across objects, IFUNC/COPY relocations, `dlclose` of objects with TLS, thread-exit cleanup of the per-thread TLS vector

## M18 - Toolchain on rust_os (self-hosting)
Plan and dependency survey: ADR 0009 (stages 18a-e). Suggested order: 18a on-target linker, 18b toolchain layout in the image, 18c stepping-stone compiler, 18d C++ runtime + LLVM/rustc, 18e std/cargo/kernel build.
- [x] Survey of OS requirements and staged plan (ADR 0009)
- [x] 18a: on-target static linker `rld` (`crates/rld`, `/bin/rld`; ADR 0009) instead of cross-building `rust-lld`: links objects + `libc.a` into a static-PIE; `ctest` and `cfork` linked on-target run correctly (selftest). `rld` also links `std` programs and does `-shared` / dynamic executables (`DT_NEEDED`, PLT, GLOB_DAT, GD TLS in libraries, `--version-script`, `-z defs`, `--whole-archive`, `@file`, `--reproduce`); `RUSTOS_LINKER=rld cargo xtask test` builds and passes everything except the fixed-address `link.ld` programs (no linker scripts) with it. The selftest relinks `ld-rustos.so`, `libplug*.so` and `ctest-dyn` on-target and re-runs the dynamic tests. Still open: `.eh_frame`/unwinding, `.symtab` for debugging, lazy PLT
- [x] 18d (ADR 0009, docs/SELFHOST.md): C++ runtime (libunwind, libc++abi, libc++), Rust `panic=unwind`, signal handlers, LLVM 23.1.5 cross-built, rustc hosted on rustos
- [x] Cross-build `rustc` (stage 1 for rustos) and compile `no_std` programs on-target
- [x] 18b: toolchain tree `/usr/lib/rustos` (`cargo xtask toolchain`, `RUSTOS_TOOLCHAIN=1` puts it on the data disk/USB image; `cargo xtask toolchain-test` links a C and a `std` hello on-target from the files on disk and runs them): `lib/{crt1.o,libc.a,libc.so}`, `include/`, `targets/x86_64-unknown-rustos.json`, `src/library` (patched std sources), `sysroot/` (prebuilt std rlibs), `examples/`. Not in the installer image (the installer payload lives in the initramfs; 150 MiB does not fit the kernel heap)
- [x] Compile `std` programs on-target (requires the patched `std` sources and `x86_64-unknown-rustos` target spec shipped on the disk)
- [x] Port `cargo` (vendored dependencies, offline); build the workspace's userland on-target (`userstd`; `cargo xtask ws-test`)
- [x] Build the kernel on-target and boot it in QEMU from the image it produced (`cargo xtask selfimage-test`, native image builder `install --image`)
- [~] Resource targets: build time table under QEMU in docs/SELFHOST.md 18e; RAM lower bound and real-hardware numbers still to measure
- [x] 18g the disk is the root filesystem (ADR 0012): `rustos-root` partition mounted at `/` with the whole system (`/bin /lib /etc /boot /usr /home /root /var`), no `/data` or bind mounts; RAM root only as fallback (`root=ram`); tmpfs on page frames (no heap limit, `NoSpc` instead of a kernel panic); ABI v9 `Stat.volume`; the installer stick is a live system that `install` copies (toolchain included by default, `RUSTOS_TOOLCHAIN=0` / `--no-toolchain` leave it out); one staged root for every image, the dev disk refreshed by `rfstool sync`
- [x] 18f toolchain bones (ADR 0011): plain `rustc`/`cargo` on the machine (sysroot at `/usr/lib/rustos`, no flags or config), compile errors exit 1, one unwinder, no link shims or duplicate-definition overrides, `dl_iterate_phdr`/`dladdr` across objects, ABI v8 `start_info`/`exe_path`, toolchain fingerprinted and installable with `install`, pinned toolchain
- [ ] The whole image built by the machine (port xtask's orchestration; C test programs still need clang on the host)
- [ ] Optional stepping stone first: `tcc` or a tiny self-written compiler running on-target (skipped: rustc runs on-target; a C compiler on rust_os is still missing, see BACKLOG)

## M19 - Networking (stretch, after self-hosting)
- [x] Intel e1000e driver, QEMU's 82574L (ADR 0018; virtio-net dropped)
- [x] The same driver confirmed on real hardware (I219-LM, Latitude 7490)
- [x] `smoltcp` integration; DHCP and ICMP echo; status in `/sys/net`

**Next up** (agreed 2026-12-11):
- [x] Sockets: UDP, TCP and ICMP echo as handles over `smoltcp`, usable with `poll`; loopback;
  DNS and `std::net` in the std port (ABI v11, calls 90-102, ADR 0019). rustc and cargo for
  rust_os must be rebuilt before a toolchain image can be built.
- [x] `ping` and a simple `nc`
- [x] A service manager (`serviced`, `service start|stop|restart|enable|disable`, ADR 0020) with
  DHCP as its first service (`/bin/dhcpcd`)
- [x] DHCP service, DNS, `ping` (local machines and the internet) and TCP (HTTP with `nc`)
  confirmed on the I219 (Latitude 7490)
- [x] Telnet logins (`telnetd`, off by default; ADR 0021), a client for the development machine
  (`tools/telnet/rtel.py`) and pushing programs to a running machine (docs/REMOTE.md).
  QEMU-tested (`cargo xtask test`, `cargo xtask telnet-test`) and in use on the laptop
- [x] `curl` (`programs/std/bin/curl`, logic in `crates/http`): HTTP only; GET/POST, `-o -i -I -L -H -d -X
  -m -s -S -v`, chunked responses; run on the laptop
- [x] Socket functions in the C library (`rlibc/src/net.rs`): `sys/socket.h`, `netinet/in.h`,
  `netinet/tcp.h`, `arpa/inet.h`, `netdb.h` with `getaddrinfo`, with Linux's constants translated
  to the kernel's calls (ADR 0019). `user/ctest`, static and dynamic. IPv4 TCP and UDP only; no
  `socketpair`, `sendmsg`/`recvmsg`, `select`, `gethostbyname` or `getnameinfo`. `user/ctest` passes on the
  laptop too
- [x] Gigabit on the I219: it linked at 100 since the driver began resetting the PHY. Fixed
  (ADR 0018): the PHY's low-power-link-up and gigabit bits are rewritten after the reset, with a
  fallback to the 100 Mbit/s setup (`crates/linkguard`). The laptop links at 1000 Mbit/s with it
  (2026-12-11).
- [x] `/dev/netctl` (a debugging tool for that problem) removed (2026-12-12), and with it the
  timed `use wifi` override
- [ ] Clean-up after gigabit: decide whether the transmit-diagnosis setups in
  `kernel/src/net/e1000e.rs` stay.

Later:
- [x] MSI interrupts and larger TCP windows for the e1000e (ADR 0018); confirmed on the Latitude
  7490's I219: LAN receive went from 2.2 to 79 MB/s
- [ ] Internet downloads reach 5-7 MB/s on the laptop where a Linux machine on the same network
  gets 25-30 (HTTP and HTTPS alike; cause not found)
- [x] The laptop's clock lost 10 s an hour (the PIT window read 0.27 % long). The TSC rate now comes
  from CPUID where stated; on the laptop the `sntp` offset stayed within 2 ms over 7.5 minutes (it
  grew 2.7 ms a second before). CPUs that state no rate still use the PIT
- [ ] Other NICs: USB CDC-ECM/ASIX/Realtek via xHCI, Realtek r8169
- [ ] `cargo` fetching crates (needs the TLS stack below, ADR 0022 section 5); then drop the
  vendored-deps requirement of M18 (restores the `RUSTOS-STUB` network crates, docs/SELFHOST.md 18e)
- [x] Wi-Fi on the Latitude 7490, WPA2-Personal (ADR 0023)
  - [x] `crates/wlan`: frames, WPA2 handshakes, join state machine (host tests only)
  - [x] The card is an Intel 8265 (`8086:24fd`)
  - [x] Replace the kernel on the running laptop without reflashing: `kupdate`
  - [x] Driver: the firmware loads and reports alive (`echo start > /dev/wlan`, `/sys/wlan`)
  - [x] Driver: command queue, NVM, calibration, runtime image, passive scan
    (`echo scan > /dev/wlan`; on the laptop 110 to 140 networks on both bands in 4.5 s)
  - [x] Join a network (`/dev/wlan`, `wlan setup`, the `wlan` service)
  - [x] Data through the network stack: DHCP, `ping`, SSH; the cable is preferred while it has a link
  - [ ] Use the card's interrupt instead of looking once a tick; rate scaling; roaming
- [ ] `dhcpcd` takes an offered address without checking that it is free (ARP probe and DECLINE,
  RFC 5227). Seen on the user's network: the router offered an address another device used

## M19b - Cryptography, TLS and SSH (ADR 0022)
Why: everything on the network is plain text (HTTP, Telnet passwords), and the only random source
is not secure. Order matters: each step needs the one before.

1. **Secure randomness**
   - [x] `kernel/src/entropy.rs`: ChaCha20 CSPRNG with fast key erasure, seeded from `RDSEED` /
     `RDRAND`, TSC jitter, the RTC and a saved seed; reseeded from interrupt/IO timing
   - [x] `/dev/random` = `/dev/urandom` (never blocks, seeded before user mode); write = mix in
     (root); `/sys/random` (sources used, bytes served, reseeds); boot log names the sources
   - [x] Seed file `/var/lib/random-seed` (0600) loaded by `init`, rewritten at boot and by `poweroff`
   - [x] Kernel self-test (distinct, non-zero, mixed output; the statistics are only a smoke
     test) and host tests for the generator (`crates/csprng`, known-answer ChaCha20 vectors)
   - [x] ASLR, TCP ports and smoltcp use the generator too
2. **Network time**
   - [x] `/dev/clock` (root; no ABI change): `rtc.rs` keeps an offset; `/sys/clock` shows the source
   - [x] `crates/sntp` (packet, offset/delay, sanity checks; host tests) and `/bin/sntp [-s] [-f] [SERVER]`
   - [x] `sntp.service` (enabled): once after DHCP, then hourly
   - [ ] Investigate the unexplained RTC hwtest failure on the Latitude (`grep -E 'rtc|clock'
     /var/log/hwtest-report.txt` when it recurs)
3. **TLS client**
   - [x] rustls + `rustls-rustcrypto` + `webpki-roots` vendored; `third_party/` patches
     (`rustls-webpki`, `getrandom`)
   - [x] `programs/std/lib/tls`: client over any `Read + Write`, CA roots (compiled-in +
     `/etc/ssl/certs/*.pem`), clear errors for a wrong clock
   - [x] `curl https://` (`-k`, `--cacert`, `-v` shows protocol and cipher)
   - [x] QEMU test (`cargo xtask tls-test`): a TLS server on the host (generated CA and certificate), reached through
     `10.0.2.2`; checks a good chain, a wrong host name, an expired certificate, an untrusted CA
   - [ ] On the laptop: a real HTTPS site (chain to a Mozilla root)
   - [ ] Not done on purpose: revocation (OCSP/CRL), client certificates, session resumption tuning
4. **SSH**
   - [x] `programs/std/lib/ssh` (sans-IO server): packets, `curve25519-sha256`, `ssh-ed25519`, `chacha20-poly1305@openssh.com`,
     password auth; host tests with fixed vectors and a loopback client/server test
   - [x] `sshd` (service `ssh`, host key generated on first start) in front of `login -f`; `cargo xtask ssh-test` with host OpenSSH (commands, pty, exit status, 1 MB both ways, wrong passwords)
   - [x] `ssh` client (`ssh::Client`, `/bin/ssh`, `ssh-keygen`, known_hosts, `SSH_ASKPASS`); `cargo xtask ssh-client-test`
     (against our own `sshd`; to another Linux machine by hand from the Latitude 7490)
   - [x] `tools/telnet/rtel.py --ssh` (run, push with checksum); telnet stays off by default
   - [x] Public-key auth (`~/.ssh/authorized_keys`, ed25519) and `scp` (classic protocol, `scp -O` from OpenSSH 9)
   - [ ] SFTP (so that plain `scp` from OpenSSH 9 works), encrypted private keys, port forwarding
5. **Cargo and the C libraries**
   - [x] Route chosen: a Rust libcurl subset inside the patched `curl-sys` that runs `/bin/curl` (ADR 0022 section 5)
   - [x] `cargo fetch` of a crate from a mock HTTPS registry on the machine (`cargo xtask cargo-fetch-test`), and from the real
     crates.io (`--real`)
   - [x] `cargo build` of crates.io dependencies on the machine (Latitude 7490, by hand, 2026-12-12)
   - [ ] Git dependencies (`libgit2`/`libssh2` are still stubs in `tools/rustc/netstubs.c`)

## M20 - Polish and stretch ideas
- [x] Framebuffer terminal emulator (ANSI escapes, colours, cursor), termios and window sizes (ADR 0014)
- [x] A real shell: line editing, history, completion, `$PATH`, control flow, functions, `$(...)`, globs (ADR 0014)
- [x] Core utilities with the usual flags, a pager and an editor, in one multi-call binary (ADR 0014)
- [x] User accounts: login, passwords, `su`/`sudo`/`passwd`, `useradd` & co., set-user-id, sticky `/tmp` (ADR 0014)
- [x] Installer sets up host name, root password and a first user; installed systems carry no installer files (ADR 0014)
- [x] One cargo package per program and library under `programs/`, discovered by the build; the multi-call binary split up (ADR 0016)
- [ ] Job control (stop/continue signals, `fg`/`bg`/Ctrl-Z), supplementary groups, umask
- [ ] Hardware stretch goals (I2C-HID touchpad, USB hubs/hotplug, interrupts/MSI, IOMMU, GPU): see `docs/HARDWARE.md`
- [ ] aarch64 / riscv64 port via HAL

## M21 - Graphical session (ADR 0024)
- [x] Graphics layer (`/dev/gpu`, surfaces, software backend), `/dev/input`, PS/2 and USB mouse
- [x] Intel Gen9 backend: blitter fills and copies, page flips, hardware cursor
- [x] GUI toolkit, display server (`startgui`), terminal, widget demo, system monitor
- [ ] GPU and vblank interrupts instead of polling
- [ ] A session for a normal user (who may take the screen)
- [x] Touchpad: tap to click, tap-and-drag and two-finger scrolling on the Latitude 7490's I2C pad (ADR 0030)
- [ ] Keyboard layouts, more touchpad gestures (two-finger tap, pinch, drag lock)
- [ ] Mode setting, external displays

## M22 - Desktop (ADR 0025)
- [x] Files, text editor, image viewer, calculator, settings; task manager with processor, memory, graphics, disk and network views
- [x] Start menu with power options, desktop icons, calendar, window snapping, screenshots, clipboard, units and time zone
- [x] Kernel statistics (`/sys/cpustat`, `gpustat`, `iostat`, `procstat`), backlight control
- [ ] Confirm sensors, graphics figures and backlight on the Latitude 7490
- [ ] Battery indicator (needs an ACPI AML interpreter)
- [x] Web browser (its own project, ADR 0026, `docs/BROWSER.md`)
- [x] Sound (`/dev/audio`, Intel HD Audio) and video in the browser; YouTube plays (ADR 0028)
- [x] GPU scaling, blending and colour conversion (the Gen9 render engine, ADR 0029)
- [ ] Hardware video decoding (the Gen9 VCS engine)

## Standing tasks
- [ ] Keep `docs/DESIGN.md` and `docs/ABI.md` in sync with code
- [ ] Record significant decisions as ADRs in `docs/adr/`
- [ ] Keep CI smoke test (boot in QEMU, assert serial output) green
