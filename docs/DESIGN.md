# Design Document

Status: DRAFT v0.1. Decisions marked **[DECIDED]** came from the project owner. Decisions marked **[PROPOSED]** are defaults awaiting confirmation. Open questions are listed in section 12.

## 1. Vision and goals

A Unix-philosophy operating system written in Rust, built primarily as a learning and hobby project.

- **Primary goal:** deep understanding of every layer. Depth over breadth, and rewrites are acceptable.
- **Unix philosophy:** small composable tools, everything is a file, text streams, hierarchical namespace, processes with isolated address spaces.
- **Own API:** we are **not** bound by POSIX or Linux syscall compatibility. We borrow ideas (fd-like handles, pipes, fork-free spawn) where they fit.
- **Rust-specific:** keep `unsafe` small, isolated and documented. Prefer type-driven wrappers for hardware and kernel objects.

Non-goals (for now): running Linux binaries, POSIX conformance, real-hardware support beyond what QEMU emulates, GUI, security hardening against hostile code.

## 2. Key decisions

| Area | Decision | Status |
|---|---|---|
| Architecture | x86_64, developed and tested on QEMU | DECIDED |
| Kernel type | Monolithic; keep module boundaries clean | DECIDED |
| Boot | UEFI + Limine bootloader (Limine boot protocol) | DECIDED |
| Compatibility | Own syscall API, Unix philosophy, not POSIX | DECIDED |
| Userland | Rust `std` port via custom target (`x86_64-unknown-<os>`) | DECIDED |
| Crates | Core subsystems by hand; crates for plumbing | DECIDED |
| Docs | Markdown in `docs/` | DECIDED |
| Name | Placeholder: `rustos` | PROPOSED |
| Toolchain | Rust 1.100.0 pinned (`rust-toolchain.toml`; the std port, the rustc source and the LLVM libraries must match it) + built-in `x86_64-unknown-none` target for kernel and `no_std` userland; on the host `std` programs use a custom target JSON with `-Zbuild-std` via `RUSTC_BOOTSTRAP` and a patched `rust-src` copy (ADR 0001, M9). On rust_os the target is built in and checked identical to the JSON (ADR 0011) | DECIDED |
| SMP | Single core first, then SMP in M11: Limine starts the APs, per-CPU run queues with work stealing, TLB shootdown IPIs (ADR 0003); holding a spin lock disables preemption (ADR 0013) | DECIDED |
| Filesystem | tmpfs/initramfs first, then a custom simple on-disk FS (RFS, `docs/FS.md`; implemented in M10; M15 added a metadata journal, symlinks, timestamps and a unified buffer cache, ADR 0005; since ADR 0012 the RFS volume is the root filesystem, tmpfs only for `/tmp` and the RAM fallback) | DECIDED |
| Self-hosting | Staged: on-target linker, toolchain layout, C++ runtime + rustc, cargo and the kernel build on-target (ADR 0009); the toolchain is a rustc sysroot at `/usr/lib/rustos`, runtimes get start-up data from the kernel, one unwinder (ADR 0011) | DECIDED |
| Process creation | `spawn` (primary) plus `fork`/`exec` for C programs (ADR 0008) | DECIDED |
| Notifications | Signals with user handlers, Linux numbering (ADR 0010) | DECIDED |
| Display | Framebuffer text terminal plus serial | DECIDED |
| Debug | QEMU + GDB, serial logging via COM1 | PROPOSED |

## 3. Repository layout

```
rust_os/
  Cargo.toml            # root workspace: kernel, crates, no_std userland, host tools
  CLAUDE.md             # pointers to docs for AI sessions
  docs/                 # DESIGN.md, ROADMAP.md, subsystem notes, ADRs
  kernel/               # no_std kernel binary
  crates/               # pure-logic libraries (abi, rfs, ...), host-tested
  programs/             # the OS's programs and libraries, one package each (programs/README.md)
    std/                #   workspace: bin/ls, bin/cp, ..., lib/utils
    nostd/              #   bin/init, bin/sh, lib/libsys (members of the root workspace)
    runtime/            #   ld (dynamic loader) and rlibc (C library): shipped, own link recipes
  user/                 # no_std / C test programs (programs/runtime/ holds ld and rlibc)
  userstd/              # std test programs and the toolchain's example
  std-port/             # the Rust std port
  rootfs/               # files copied into the image
  tools/ xtask/         # build scripts; image builder and QEMU runner
  limine.conf
```

Build orchestration with a cargo `xtask` that builds the kernel, userland, an initramfs, assembles a Limine UEFI disk image, and launches QEMU (OVMF firmware).

## 4. Kernel architecture

### 4.1 Boot and early init
Limine hands off in 64-bit long mode with: higher-half direct map (HHDM), memory map, framebuffer, ACPI RSDP, kernel address, and modules (initramfs). Early init order:

1. Serial logger
2. GDT/TSS, IDT, exception handlers
3. Physical memory manager from Limine memory map
4. Kernel page tables and heap (`#[global_allocator]`)
5. ACPI (MADT), Local APIC and IO-APIC, timer
6. Scheduler and first kernel threads
7. VFS and mount the initramfs
8. Spawn `/bin/init` in userspace

### 4.2 Memory management
- **Layout:** higher-half kernel, HHDM for physical access, user space in the lower half.
- **PMM:** bitmap allocator (`crates/mm::FrameBitmap`, host-tested) over all frames up to the highest usable address; bitmap lives at the start of the first usable region >= 1 MiB. Frames < 1 MiB and early page-table frames are reserved. **[DECIDED, M3]**
- **Kernel virtual layout (PML4 slots):** `0xffff_8000_0000_0000` HHDM (Limine-provided, maps RAM only; MMIO/ACPI via `vmm::ensure_mapped`); `0xffff_c000_0000_0000` kernel heap (8 MiB, fixed); `0xffff_d000_...` scratch/test mappings; `0xffff_ffff_8000_0000` kernel image. User space is the lower half.
- **VMM:** 4-level paging, per-process address spaces (`AddressSpace` owning a PML4), kernel mappings shared. Per-process area list (`mm::VmaMap`), demand paging, copy-on-write, file mappings with a page cache, an OOM killer: ADR 0004 (M14); processes can volunteer to be ended first, and the browser unloads hidden tabs when memory is low: ADR 0031. No swap or compressed memory. **[DECIDED, M14]**
- **Kernel heap:** a slab allocator (`crates/slab`, 16-1024 byte classes) in front of `linked_list_allocator` (fixed 32 MiB window, does not grow). Frames: per-CPU caches over the bitmap PMM. **[DECIDED, M14]**
- **User memory access:** all kernel access to user pointers goes through checked `UserPtr`/`UserSlice` types.

### 4.3 Processes and threads
- Process = address space + handle table + cwd + credentials. Thread = kernel stack + saved context + scheduling state.
- **Creation:** a `spawn` call (new address space + load ELF + inherit chosen handles). `fork`/`exec` exist too (ADR 0008, added with the C library); `std` and the shell use `spawn`. Copy-on-write is what makes `fork` cheap. **[DECIDED]**
- **Scheduler:** preemptive, round-robin with time slice, then priority/multilevel feedback queue. Timer from LAPIC.
- **Sync:** spinlocks (interrupt-safe), then sleeping mutexes, wait queues, futex-like primitive for userland.
- **Signals:** none. Processes can be killed/terminated and report an exit status. Event handles may be considered later. **[DECIDED]**

### 4.4 Syscall interface (own ABI)
- `syscall`/`sysret` with a register-based ABI; numbers and error codes live in `crates/abi`.
- Resources are **handles** (small integers per process), uniform for files, pipes, directories, devices, sockets. Operations: `open`, `read`, `write`, `seek`, `close`, `dup`, `stat`, `ioctl`-like `control`.
- Process calls: `spawn`, `exit`, `wait`, `yield`, `sleep`, `getpid`.
- Memory calls: `map`, `unmap`, `protect`, `brk`-free design (`std` allocator uses `map`).
- Errors returned as negative `isize` or a `Result`-shaped pair; defined once in `abi`.
- The ABI is versioned and documented in `docs/ABI.md` before the `std` port begins.

### 4.5 Virtual filesystem and "everything is a file"
- Single hierarchical namespace rooted at `/`. VFS layer with `Inode`, `Dentry`, `FileSystem`, `FileOps` traits.
- Mountable filesystems: `initramfs` (tar/cpio), `tmpfs`, `devfs` (`/dev`), `procfs`-style `/sys` or `/proc` for kernel introspection, then a disk filesystem (RFS, the root filesystem since ADR 0012).
- Devices exposed as files: `/dev/console`, `/dev/null`, `/dev/zero`, `/dev/random`, block devices.
- Pipes as handles; the shell composes programs with pipes.

### 4.6 Drivers
Order: serial (UART 16550), PIT/LAPIC timer, PS/2 keyboard, framebuffer console, PCI enumeration, virtio-blk, virtio-net (later), RTC. A `Driver`/`Device` trait set with interrupt registration. Drivers are in-kernel modules (monolithic), compiled in.

### 4.7 Networking (ADR 0018, ADR 0019)
DECIDED: an Intel `e1000e` driver (QEMU and the laptop's I219) plus `smoltcp` in the kernel, polled by a
`net` task, with loopback in the device layer; status in `/sys/net`. Sockets (TCP, UDP, ICMP echo)
are handles. DHCP (`/bin/dhcpcd`) and DNS (`std`) are in userland.

Wi-Fi (ADR 0023), DECIDED: an Intel 8265 driver in the kernel, WPA2-Personal joined by a userland
service (`/bin/wlan`) through `/dev/wlan`. The one interface is the cable while it has a link,
otherwise Wi-Fi.

### 4.8 Graphics and input (ADR 0024)
`/dev/gpu` gives surfaces, fills, copies, present and a cursor; a `Backend` does them (software on
any framebuffer, Intel Gen9 on the hardware). `/dev/input` hands the keyboard and pointer to one
program. An I2C touchpad is read by the kernel and arrives there as movement, buttons and
scrolling; whether scrolling is "natural" is the desktop's choice (ADR 0030). The display server, `startgui`, is an ordinary program; windows talk to it over loopback
TCP and share surfaces with it. See `docs/GUI.md`.

The desktop's programs are toolkit programs sharing `/etc/gui.conf`; what they show about the
machine comes from counters in `/sys` (ADR 0025).

## 5. Userland

- **Rust `std` port:** add a target and `std::sys::<os>` platform layer (threads, fs, io, time, process, alloc, env, args). Needs a stable-enough ABI first, so milestone M9 follows the syscall design. Before that, userland is `no_std` + `libsys`.
- **init:** PID 1; starts the service manager, runs `login` on the console in a loop (`login -f USER` with `/etc/autologin`), reaps orphans. Filesystems are mounted by the kernel (ADR 0012). DECIDED (ADR 0014).
- **Services:** `serviced` runs the programs described in `/etc/service.d`; `service` starts, stops, enables and disables them. DECIDED (ADR 0020).
- **Shell:** a POSIX-subset `sh` with line editing, history, completion, `$PATH`, control flow, functions, `$(...)`, globbing (ADR 0014; `docs/USERGUIDE.md`). Pure logic in `crates/shlang` and `crates/lineedit`.
- **Programs:** every program and program library is its own cargo package under `programs/` (`std/`, `nostd/`); the build discovers them and installs their binaries in `/bin` and shared libraries in `/lib` (ADR 0016, `programs/README.md`). DECIDED.
- **Terminal UIs:** `ruit` (`programs/std/lib/ruit`) is the TUI library (layout, styles, a diffing cell buffer, widgets, a `Backend` trait); `rano` is the editor built on it, with a per-language highlighter (ADR 0017). DECIDED.
- **Coreutils:** about 60 commands, one `std` binary each, sharing the `utils` library; set-user-id `su`/`sudo`/`passwd`, `install` and `rld` (ADR 0014, ADR 0016). DECIDED.
- **Terminals:** termios (cooked/raw, echo, signals), window sizes, ANSI escapes on the framebuffer console, VT100 key sequences from every keyboard (ADR 0014).
- **Remote access:** Telnet (`telnetd`, off by default, password always required); programs are updated by pushing them to the machine (ADR 0021, `docs/REMOTE.md`). DECIDED.
- **Cryptography:** a kernel CSPRNG behind `/dev/urandom`, network time (`sntp`), TLS with `rustls` and a pure-Rust provider, SSH replacing Telnet; no C crypto libraries (ADR 0022). DECIDED; implementation staged, see ROADMAP M19b.
- **Executable format:** ELF64 static binaries to start; dynamic linking is out of scope.

## 6. Security model (minimal)
Ring 0/3 separation, per-process address spaces, validated user pointers, SMEP/SMAP/UMIP (M13). Users and permissions (uid/gid, Unix mode bits, root bypass) are implemented in the VFS layer (M10, see `docs/ABI.md`). Since ADR 0014: real and effective ids, set-user-id programs, sticky directories, permission checks on signals, password logins (`/etc/shadow`, PBKDF2-SHA256), `su`/`sudo` (group `wheel`). Still missing: supplementary groups, resource limits, umask; not hardened against a determined local attacker.

## 7. Unsafe and safety policy
- All `unsafe` blocks carry a `// SAFETY:` comment.
- Hardware access is wrapped in small modules (ports, MMIO, page tables, context switch asm) so the rest of the kernel is safe Rust.
- `#![deny(unsafe_op_in_unsafe_fn)]`; clippy and rustfmt enforced.

## 8. Testing and debugging
- QEMU `isa-debug-exit` device for pass/fail exit codes; integration tests run in QEMU via the xtask.
- Host-side unit tests for pure logic crates (allocators, path handling, ABI types, FS data structures) with `cargo test`.
- GDB stub (`-s -S`) and serial logging; panic handler prints backtrace-ish info.
- CI (optional): build and run QEMU smoke test headlessly.

## 9. Tooling
- Rust nightly (`rust-src`, `build-std` for `core`, `alloc`, `compiler_builtins`).
- QEMU (`qemu-system-x86_64`) and GDB on the host. OVMF (edk2), Limine, libunwind/libc++ and host clang/lld are built from pinned sources (no `xorriso`/`mtools`: images are written in Rust).
- Reproducible build (ADR 0015, DECIDED): `tools/docker/Dockerfile` builds everything from pinned, hash-checked inputs (`tools/sources.toml`, docs/BUILD-INPUTS.md), crates from the committed `vendor/`, upstream changes as `patches/`; `dist/SHA256SUMS`. docs/BUILD.md.
- Host build on Arch: `qemu-full gdb git cmake ninja nasm acpica gcc` plus rustup.

## 10. Reference material
- OSDev wiki (osdev.org), *Writing an OS in Rust* (os.phil-opp.com), Limine boot protocol spec.
- Intel SDM Vol. 3, AMD64 APM.
- Redox OS (Rust, Unix-like, own libc), Theseus, Hermit, xv6 (small Unix teaching kernel), Plan 9 papers (everything-is-a-file model).
- Rust std porting: `library/std/src/sys` layout in rust-lang/rust, `-Zbuild-std`, adding a target tier-3 style.

## 11. Risks
- `std` port is a big chunk of work: mitigate by keeping the ABI small and doing it late.
- Own ABI means no existing binaries run: accepted tradeoff.
- Scope creep (networking, GUI): gated behind later milestones.
- Early SMP/locking mistakes: design with per-CPU data and lock ordering rules from the start.

## 12. Open questions
1. Project/OS name? (`rustos` is a placeholder)

Resolved: licensing (MIT, `LICENSE`; third-party notices in `NOTICE`, ADR 0015), spawn-only process creation, minimal kill/terminate notifications (event handles may be revisited later), custom disk filesystem, single-core first with SMP at M11, framebuffer terminal plus serial.
