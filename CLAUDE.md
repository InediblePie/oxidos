# rust_os

A Unix-philosophy hobby OS in Rust. x86_64, QEMU, UEFI + Limine, monolithic kernel, own syscall ABI (not POSIX), Rust `std` port for userland.

## Read first
- `docs/DESIGN.md` - architecture, decisions (DECIDED vs PROPOSED), open questions
- `docs/ROADMAP.md` - milestone task list; check items off as work lands
- `docs/ABI.md` - syscall ABI (v12)
- `docs/FS.md` - the RFS on-disk format
- `programs/README.md` - where OS programs and libraries live and how to add one

## Conventions
- Kernel is `#![no_std]`; userland is `no_std` until the `std` port (M9).
- Every `unsafe` block gets a `// SAFETY:` comment; keep unsafe in small hardware-wrapper modules.
- Shared kernel/user types live in `crates/abi`.
- Pure-logic code should be host-testable with `cargo test`; kernel integration tests run in QEMU via `cargo xtask`.
- Every OS program or library is its own cargo package under `programs/` (`std/` unless it must be `no_std`); xtask discovers them, so adding one needs no build-system edit (`programs/README.md`, ADR 0016). `user/` and `userstd/` hold the system runtime and test programs only.
- Core subsystems (scheduler, VMM, VFS, syscalls) are hand-written; crates are for plumbing (`x86_64`, `spin`, `bitflags`, `acpi`, `limine`, `smoltcp`).
- Record notable decisions as ADRs in `docs/adr/` and update DESIGN.md.

## Running and debugging QEMU (interactive)
Use the background mode so a session can inspect the VM without blocking:
- `cargo xtask start [--gdb]` boots QEMU daemonized (serial -> `target/qemu/serial.log`, HMP monitor socket, GDB stub on :1234; `--gdb` waits for a debugger)
- `cargo xtask serial` prints the serial log; strip ANSI escapes (firmware noise) with `sed 's/\x1b\[[0-9;=?]*[a-zA-Z]//g'`
- `cargo xtask monitor <cmd>` sends an HMP command (`info registers`, `info mem`, `x/8i $pc`, `info status`); output includes some echoed input noise
- `cargo xtask screenshot` writes `target/qemu/screen.ppm`
- `cargo xtask stop` quits the VM. Always stop it when finished.
- For source-level debugging use `cargo xtask start --gdb`, then `gdb target/x86_64-unknown-none/debug/kernel -ex 'target remote :1234'`.

## Kernel layout and gotchas (as of M1)
- `kernel/src`: `boot.rs` (Limine requests in `.requests`), `serial.rs`, `console.rs` (framebuffer), `print.rs` (`println!`, `info!/warn!/error!/debug!`), `qemu.rs` (debug-exit), `arch.rs` (port I/O, halt), `selftest.rs`.
- `cargo xtask test` boots with `--features selftest`; add tests to the `TESTS` array. Exit 33 = pass, 35 = fail.
- Uses `limine` crate **0.5** (stable-compatible); 0.6.x needs nightly. Limine bootloader is 9.x, built from its pinned source release (`cargo xtask limine` -> `target/limine-uefi`, ADR 0015).
- `spin` needs explicit features (`spin_mutex`, `once`, `lazy`) because default features are off.
- Panic handler force-unlocks serial/console so it can always print.

## M2 notes
- Interrupts: `idt.rs` has asm stubs for all 256 vectors -> `interrupt_dispatch(&mut TrapFrame)`; register handlers with `idt::register(vector, fn)`. Handlers run with IF=0 and must NOT take print/serial/console locks (use atomics/queues). Exceptions without a handler panic with a full register dump.
- The `x86_64` crate's `x86-interrupt` ABI is unstable, so the IDT is hand-written; the crate is used for GDT/TSS, MSRs, Cr2/Cr3, page table types.
- Limine base revision 3: HHDM does NOT map ACPI regions or MMIO. Use `vmm::ensure_mapped(phys, len, flags)` before touching them (`acpi.rs`/`apic.rs` do). Its page-table frames come from a bump allocator at the end of the largest usable region (`vmm::early_frames_used`); the M3 PMM must reserve them.
- Vectors: 0x20 LAPIC timer (100 Hz), 0x21 PS/2 keyboard via IO-APIC, 0xFF spurious. `time::uptime_ms()`, `time::sleep_ms()`, `keyboard::pop()`.
- Interactive keyboard test: `cargo xtask start`, `cargo xtask monitor "sendkey h"`, `cargo xtask screenshot`.
- GDT layout is fixed for future syscall/sysret: kcode, kdata, user32 placeholder, udata, ucode, TSS.

## M3 notes
- `crates/mm` is the host-testable pure-logic crate (`cargo test -p mm`): `FrameBitmap` frame allocator.
- Boot order in `_start`: ... `init_cpu_and_interrupts` -> `pmm::init` -> `heap::init`. PMM init must come after ACPI/APIC (they use the early bump allocator in `vmm`; its frames are then reserved and `vmm` switches to `pmm`).
- `vmm`: `map/unmap/protect/translate` for 4 KiB pages in the active address space; refuses to touch huge-page-covered ranges. `ensure_mapped` wraps `map` for HHDM MMIO.
- `alloc` is available (`extern crate alloc` in main.rs). Heap is a fixed 8 MiB window at `0xffff_c000_0000_0000`; it does not grow. PMM/heap locks are not IRQ-safe: never allocate in interrupt handlers.
- Not done: slab allocator (stretch), per-process address spaces (M5).

## M4-M8 notes
- Tasks/sched: `sched.rs` (round-robin, timer sets NEED_RESCHED, `interrupt_dispatch` calls `schedule()` after EOI), `sync.rs` (`IrqLock`, `WaitQueue`, blocking `Mutex`). `WaitQueue::wait_until` conditions run with IRQs off: use only atomics/`IrqLock`s, never a plain `spin::Mutex` (deadlocks if its holder was preempted). The heap is IRQ-safe.
- User mode: `syscall.rs` (entry asm + dispatch), `proc.rs` (processes, ELF load, exit/wait/kill), `usercopy.rs` (all user pointer access), GS base permanently points at `PerCpu` (no `swapgs`). Exiting paths must not hold `Arc<Process>` on the stack (see `syscall::dispatch`).
- Filesystem: `vfs/` (`mod.rs` traits + mounts + handle table, `tmpfs`, `devfs`, `sysfs`, `pipe`, `tty`). Root = tmpfs filled from the initramfs tar at boot.
- Userland (as of M8; the paths are current): `libsys` (syscalls, heap, `entry!`; `programs/nostd/lib/libsys`), `init` and `sh` (`programs/nostd/bin`), the `hello` test program (`user/hello`); the coreutils moved to `std` in M9. `cargo xtask` builds them (release, `target/user`) and packs `rootfs/` + binaries into `target/initramfs.tar` (a Limine module). Never use `cargo build --workspace`.
- Pure-logic crates (host tests: `cargo test -p mm -p elf -p ustar -p vfspath`): `mm`, `elf`, `ustar`, `vfspath`; `abi` is shared with userland.
- Self-tests include a shell script (`rootfs/etc/selftest.sh`) whose captured output is compared in `selftest.rs`.
- Interactive userland over serial: `(sleep 12; printf 'ls /bin\r'; sleep 2) | cargo xtask run --headless`. Deferred work: `docs/BACKLOG.md`.

## M9 notes (std port)
- The OS's `std` programs live in `programs/std/` (ADR 0016), the `std` test programs and `hello-std` in `userstd/` (two cargo workspaces). `cargo xtask std-build` builds both, `cargo xtask std-setup` only prepares the patched std in `target/rustos-std/`. `cargo xtask`/`test` pack them into the initramfs (two packages producing the same file name stop the build).
- The port: `std-port/sys/**` (+ `std-port/os/rustos`) copied over a copy of rust-src by `xtask/src/stdport.rs`, after `patches/rust-std` (`cargo xtask patch`, ADR 0015) wires `target_os = "rustos"` into std. If a toolchain bump changes a patched file, the pristine-hash check in `patches/rust-std/SHA256SUMS` names it. First build takes ~1 min. See `docs/adr/0001-std-port.md`. `abi.rs` inside std is generated from `crates/abi`.
- ABI v1 (`docs/ABI.md`): added `thread_create/thread_exit/futex_wait/futex_wake/set_fs_base`, `Errno::Again/TimedOut`, `FileKind::Tty`, `StartInfo` in `rcx` at entry (PT_TLS template). Processes now own several threads (`Process.threads`, `exiting` flag; the first thread to tear down kills and joins the rest). FS base is per-task and written on every switch (`proc::on_switch`).
- Panics unwind (`panic=unwind`, LLVM libunwind from `target/unwind/lib/libunwind.a`, built by `cargo xtask unwind`, libc shims in `std-port/sys/pal/rustos/cshim.rs`); an uncaught panic exits 101, `process::abort` 134. See docs/SELFHOST.md 18d-2.
- `std` errors print like "no such file or directory (os error 2)"; the utilities strip the suffix with `utils::msg` to keep their output stable (the shell selftest compares it). Use `utils::out` instead of `println!` in utilities so a closed pipe does not panic.
- `ReadDir` snapshots the directory at open (the kernel readdir cursor is positional).

## M10 notes (storage, users)
- Stack: `pci.rs` -> `virtio_blk.rs` (modern PCI transport, polled, one request at a time) -> `crates/blockcache` (write-back LRU, `BlockDevice` trait) -> `crates/rfs` (the filesystem, generic over `BlockDevice`, host-tested) -> `vfs/rfsfs.rs` (adapter, one blocking mutex per volume, open-handle counting so unlinked-but-open files survive) -> mounted at `/` (the root filesystem since ADR 0012). `docs/FS.md`, ADR 0002.
- Disk image: `cargo xtask run|start` use `target/root.img` (a root disk, see M18g notes; made on first use, refreshed by every run, delete to reset). `cargo xtask test` makes a fresh root image, boots the selftests **twice**, and between boots runs `rfstool fsck` and checks the `/var/boots` counter file the kernel increments. `cargo xtask fsck [image]`. The host tool: `cargo run -p rfstool -- mkfs|fsck|ls|cat|sync`. Host tests: `cargo test -p blockcache -p rfs -p abi` (plus the older crates).
- Anything written to the RFS volume is flushed by the `rfs-flush` task every second and by the `sync` syscall/`sync` utility; the selftest runner syncs before exiting QEMU. A kill of the VM can lose the last second (the journal, M15, keeps the volume consistent).
- Permissions: `abi::perm::{Cred, allowed}` is the single rule. Every `vfs::*` path function takes a `Cred` first (kernel-internal callers pass `Cred::ROOT`); checks live in `vfs/mod.rs` (`check_access`), not in the filesystems. `Process.cred`, inherited via `SpawnSpec.cred`. Inode trait gained `uid/gid/nlink/set_attr/volume`, and `create(name, kind, owner)`. tmpfs keeps mutable mode/owner; initramfs files keep the tar modes (root-owned), `/tmp` is 0777.
- ABI v2 changed `Stat` (uid/gid/nlink) and added calls 31-37; `std::os::rustos::{fs::{chmod,chown,sync,MetadataExt}, process::{getuid,getgid,setuid,setgid}}`. Userland: `id`, `chmod`, `chown`, `sync`; `ls -l` shows owner/group (accounts and `sudo` since ADR 0014, see below). `fs::copy` can't set the mode by handle (no fchmod); `cp` chmods by path afterwards.
- Gotchas: kernel stacks are 96 KiB and the heap 16 MiB because rfs puts several 4 KiB buffers on the stack (no guard pages!). Drop the group before the user when switching identity (`setgid` then `setuid`). QEMU needs the root disk attached as `virtio-blk-pci,disable-legacy=on` (done in xtask); with no disk the system runs from RAM (the initramfs).

## M11 notes (SMP)
- `cargo xtask` runs QEMU with `-smp 4`; `RUSTOS_SMP=n cargo xtask test|run|start` changes it (1 = old single-CPU behaviour). Design and lock order: ADR 0003 and the header of `sched.rs`.
- `percpu.rs`: `this_cpu()` reads `gs:[16]`; IRQs must be off if the code cares which CPU it is on. `smp.rs`: AP entry, IPIs (0xFC resched, 0xFD TLB), `tlb_shootdown`, panic NMI. `gdt::init_ap` builds each AP's GDT/TSS; set GS base *after* segment loads.
- Scheduler: per-CPU run queues + stealing. Never block with the old `block_current` pattern; use `WaitQueue` (it marks the task Blocked *before* publishing and re-checks the condition). `Task::on_cpu` guards the switch-away window; a task that exits leaves its address space before it can be seen Dead.
- Timer: all CPUs tick at 100 Hz, only the BSP counts `time::ticks()` and wakes sleepers. IO-APIC IRQs (keyboard, serial) go to the BSP.
- Page-table changes: `vmm::unmap/protect` end with a TLB shootdown; do not call them holding a lock another CPU's IRQ-off code may spin on. `AddressSpace` drop asserts no CPU still has its root loaded.
- Before `sched::init` there is no per-CPU data: early IRQ code (the timer handler, `preempt_point`) checks `sched::is_ready()`.

## Power (shutdown/reboot)
- `poweroff` / `reboot` utilities (root only) -> syscall 38 `power` -> `kernel/src/power.rs`: refuse new spawns, kill other processes, `vfs::sync_all`, stop other CPUs (NMI), then QEMU PM port 0x604 (off) or i8042/0xCF9/triple fault (reboot). `std::os::rustos::power::{poweroff, reboot}`.
- xtask starts QEMU with `-no-reboot`, so reboot ends the VM; use `RUSTOS_REBOOT=1 cargo xtask run` to watch a real reboot. Not covered by `cargo xtask test` (it would end the VM); verify by hand: `(sleep 6; printf 'poweroff\r'; sleep 4) | cargo xtask run --headless`.

## USB / real-hardware image
- `cargo xtask usb [--size MiB]` (default: just big enough + 256 MiB): release build -> `target/rustos-usb.img`, GPT with (1) 64 MiB FAT32 ESP (Limine `BOOTX64.EFI`, `limine.conf`, `boot/kernel`, `boot/initramfs.tar`) and (2) a `rustos-root` RFS partition (type `gpt::TYPE_RUSTOS_ROOT`) with the staged root tree (`xtask/src/rootimg.rs`). UEFI only. Everything is written in Rust (no mtools/sgdisk needed): `crates/gpt` (parse + build, shared with the kernel and rfstool), `xtask/src/fat32.rs` (FAT32 + long-name writer, host tests), `xtask/src/usb.rs`.
- `usb-run [--headless]` boots the image in QEMU as the only (virtio-blk) disk; `usb-fsck` = `rfstool fsck --part`; `usb-test` boots it twice, writes a file, powers off, fscks, and reads the file back.
- Kernel: `vfs::root_partition` reads a disk's GPT; with a GPT it uses the `rustos-root` partition (`blockcache::Partition`), without one (a plain image on virtio, `target/root.img`) the whole disk. Partitions must be 4 KiB aligned.
- Real hardware: AHCI, NVMe and USB storage drivers exist now (next section); see docs/HARDWARE.md for what has been confirmed.

## USB, NVMe, storage layer
- `kernel/src/usb/{mod,xhci}.rs`: polled xHCI driver (root ports only, no hubs, no hotplug), HID boot keyboard task, bulk-only mass storage (`UsbDisk: BlockDevice`). Pure logic in `crates/usb` (descriptors, HID report -> bytes, SCSI/CBW/CSW; host tests). `kernel/src/nvme.rs`: polled NVMe, one I/O queue, namespace 1. `kernel/src/dma.rs`: `DmaBuf` contiguous DMA memory (no IOMMU programming).
- `storage.rs`: `AnyDisk` (virtio/NVMe/USB) + `probe`. `vfs::init(disks)` mounts the root disk's `rustos-root` partition at `/`; only virtio may be used whole (never mount an arbitrary real disk).
- `ahci.rs`: polled AHCI (SATA) driver, one slot, 4 KiB per command; needs the BIOS SATA mode set to AHCI (it warns when it sees an IDE-mode controller).
- Kernel command line (`cmdline:` in `limine.conf`): `noxhci`, `nonvme`, `noahci` (`boot::has_flag`).
- Raw disks: every disk that is not the root disk appears as `/dev/diskN` (root only, regular-file semantics, `vfs/rawdisk.rs`) and in `/sys/disks` (the root disk as `in-use(root)`). The root disk is the one the kernel booted from (Limine reports the boot partition GUID, `boot::boot_partition_guid`, matched against each disk's GPT) if it has a `rustos-root` partition, otherwise the first with one. Booting the SSD with the installer stick plugged in therefore runs from the SSD (tested in `installer-test`). `sync` also flushes raw disks.

## Installer
- `cargo xtask installer [--size MiB]` -> `target/rustos-installer.img` (dd it to a stick, boot, run `install` to list disks, `install disk0` to wipe + install; it asks you to type `erase`, `--yes` skips). The stick is a live rust_os system disk (the USB image) and **includes the toolchain by default** (needs `tools/rustc/build.sh` + `build-cargo.sh` built; `RUSTOS_TOOLCHAIN=0` leaves it out).
- `programs/std/bin/install` does the work from userland: measures the system first (`rfs::mkfs_capacity`; refuses before writing if it does not fit), wipes old tables, writes a 64 MiB FAT32 ESP made from `/boot` (`crates/fat32`, verified by read-back), formats an RFS `rustos-root` partition (the rest of the disk, `--root-mib N`), copies the running system (`/bin /lib /etc /boot /usr`, staying on the root filesystem; `--no-toolchain` skips `/usr/lib/rustos`) plus an empty skeleton, writes the GPT last. `install --image FILE [--kernel K] [--toolchain]` writes an image file. 512-byte-sector disks only.
- `cargo xtask installer-run [--headless] [--target-only] [--fresh]` (QEMU, blank SATA disk + stick) and `cargo xtask installer-test` (install, fsck, boot the installed disk alone, reinstall). The installed disk boots through the UEFI fallback path (`EFI/BOOT/BOOTX64.EFI`); no NVRAM entry is written.
- Kernel heap is sized from RAM (ADR 0031). tmpfs file data is in page frames, not the heap (ADR 0012).
- Tests: `RUSTOS_BUS=virtio|nvme|usb cargo xtask usb-test`; xtask QEMU always has `qemu-xhci` + `usb-kbd`; `RUSTOS_QEMU_EXTRA` adds QEMU args (e.g. `-machine q35,i8042=off` to prove USB-only input). Hardware status and stretch goals: `docs/HARDWARE.md`.

## ACPI power and RTC
- `acpi.rs` also parses the FADT and the DSDT's `\_S5` (`acpi::power()`); `power.rs` writes PM1a/PM1b_CNT (after the SMI_CMD ACPI-enable handshake if SCI_EN is clear) or `RESET_REG` (memory, I/O or PCI config space) before the legacy fallbacks. Pure logic (FADT fields, `_S5` AML, calendar/RTC decoding) is in `crates/acpitab` (`cargo test -p acpitab`).
- `rtc.rs` reads the CMOS clock once at boot (after the timer); wall time = that + uptime, UTC. Syscall 39 `realtime_ms`, std `SystemTime::now()`, `date` utility. `uptime` now reads `/sys/uptime`.

## M13 notes (CPU state, time)
- `cpustate.rs`: per-CPU CR0/CR4 setup (SSE, SMEP/SMAP/UMIP when CPUID has them) and the per-task `FpuArea`; `sched::schedule` saves/restores it only for tasks that belong to a process (the kernel is soft-float and never touches the FPU). The std target `std-port/x86_64-unknown-rustos.json` is SSE2 now; `user/*` no_std programs still use `x86_64-unknown-none` (soft-float). SMAP needs no stac/clac because `usercopy` goes through the HHDM, never user VAs.
- `kstack.rs`: kernel stacks (96 KiB) live in a guarded region at `HEAP_START + 1 GiB` (unmapped page below each), pooled and never unmapped. The fault reporter prints "KERNEL STACK OVERFLOW". Leak checks in selftests add `kstack::frames_held()` to `pmm::free_frames()`.
- User-mode exceptions: `idt::user_fault` prints and calls `proc::exit_current_process(128+sig)` (139 segv, 136 fpe, 132 ill). Kernel-mode exceptions still panic.
- `time.rs`: calibration window (10 ms, best of 5: a delay can only inflate the counts) timed by the TSC itself when CPUID 0x15 states its rate (`acpitab::cpuid_tsc_hz`, incl. the 24 MHz crystal of Skylake-family client parts on bare metal), else PIT -> HPET; measures LAPIC timer and TSC together. (The PIT read 0.27 % long on the Latitude 7490; `nocpuidclock` goes back to it.) `monotonic_ns()` uses the TSC only if invariant (or `forcetsc`), else 10 ms ticks; it never goes backwards (`fetch_max`). `sched::sleep_ns` sleeps whole ticks then yields until the deadline. Syscalls 40 `clock_ns(clock)` and 41 `nanosleep(ns)`; `abi::clock::{MONOTONIC, REALTIME}`.
- Kernel flags (`cmdline:`): `forcetsc`, `nopit` (test the HPET fallback), `nocpuidclock`, `x2apic`, `nox2apic`. `RUSTOS_CMDLINE="..." cargo xtask test|run` injects them; selftest builds default to `forcetsc` (QEMU TCG has no invariant TSC). xtask QEMU now uses `-cpu max` (SMEP/SMAP/UMIP/x2APIC visible).

## Hardware test image
- `cargo xtask hwtest-installer [--size MiB]` -> `target/rustos-hwtest-installer.img`: the normal installer built with the kernel feature `hwtest` and `/bin/stdtest` in the initramfs. `cargo xtask installer` stays the production image (no test code, no `stdtest`; `initramfs(tests)` in `xtask/src/main.rs` decides). Whatever `install` writes from the test stick is also a test build that runs the suite at every boot.
- `kernel/src/hwtest.rs`: runs after drivers/vfs init and before `/bin/init`. Each test returns `Pass/Fail/Skip/Info` (no panics; the name prints first so a hang is attributable), then the report goes to the screen, serial, `/var/log/hwtest-report.txt` (the stick's root partition) and `/tmp`. A key press (or 60 s) continues to the shell. Add tests to the `TESTS` array. Tests must be non-destructive on real machines (no raw disk writes, no power changes).
- On the PC: `cargo xtask hwtest-report /dev/sdX` (or the .img; default is the built image) prints the saved report. `hwtest-installer-run [--headless]` boots the test image in QEMU, `hwtest-installer-test` checks that the suite runs and passes there, pressing a key at the prompt (the `hwtest-nowait` kernel flag skips the wait; the wait holds the `tty-pump` off, `tty::wait_key`). `/sys/clock` shows the time source (also what `stdtest` consults).

## CPU info and console speed
- `cpuinfo.rs` (read-only, MSRs gated on CPUID): boot log line + `/sys/cpu` with vendor/brand/family, TSC MHz, effective MHz under load (APERF/MPERF, if present) and, for AMD family 15h, the hardware P-state table, current P-state and the CPB (boost) disable bit. There is no frequency *control* yet.
- `console.rs` keeps a character grid in RAM and never reads the framebuffer; scrolling redraws only changed cells (the old row-copy scroll read video memory, which crawls on real hardware).

## M14 notes (memory management)
- Design and rationale: ADR 0004. Pure logic: `crates/mm` (`FrameBitmap`, `VmaMap<Backing>`), `crates/slab`. Kernel: `umem.rs` (areas, fault handler, COW, `map_region/unmap_region/protect_region`), `pagecache.rs` (file mappings), `oom.rs`, `pmm.rs` (per-CPU caches, `frame_get/frame_put` refcounts, zero frame), `heap.rs` (slab + first-fit).
- `map` is lazy and uses first-fit address reuse (hint = exact placement if free). **Never unmap a hole and later unmap the whole block** (the std thread guard page is `PROT_NONE` for that reason). Kernel code touches user memory only via `usercopy` (it calls `Process::resolve`, which faults pages in / breaks COW); never read `aspace.translate()` directly for user data.
- Free user frames with `pmm::frame_put`, not `free_frame`, whenever the frame may be shared. User-fault handling runs with IRQs on and may sleep/allocate; kernel-mode faults still panic.
- Syscalls 42-45: `mprotect`, `mmap` (file), `msync`, `mem_limit`. std: `std::os::rustos::mem`. `/sys/mem`, `/sys/memprocs` show totals and per-process RSS.
- Tests: `stdtest` memory section (`userstd/stdtest/src/memtest.rs`), OOM self-test (skipped above 2 GiB RAM), `RUSTOS_MEM=6G cargo xtask test` for >4 GiB, `cargo xtask stress --secs 300 --threads 8` (boots with the `testbin` kernel feature so `/bin/stdtest` exists).
- Fixed on the way: `rfs` truncated a file to the end of a short overwrite in its middle (`write_inner`).


## M15 notes (journal, symlinks, unified cache)
- Design and rationale: ADR 0005, format in `docs/FS.md` (RFS v2). `crates/rfs` is split into `lib.rs`, `journal.rs`, `dirs.rs`, `fsck.rs`; crash tests in `tests_crash.rs` (uses `CrashDisk`/`Rng` from `crates/blockcache`). Every mutating `Rfs` method runs in the running transaction (in-memory metadata overlay) and is rolled back on error; `commit` = flush, journal write, flush, checkpoint. Mount replays the journal and upgrades v1 volumes. `BlockDevice` gained `write_block_nocache` and `discard`.
- **ABI v3** (breaking): `Stat` has atime/mtime/ctime (ns), `FileKind::Symlink`, `Errno::Loop`, syscalls 46-51 (`symlink readlink link fsync statfs lstat`). Rebuild userland with the kernel (`cargo xtask` does). std: `fs::symlink_metadata/read_link/hard_link/canonicalize`, `std::os::rustos::fs::{symlink, statfs, MetadataExt::ctime_ns}`, `File::sync_all/sync_data`, times via `Metadata::modified/accessed`. Utilities `ln [-s]`, `readlink`, `df`, `stat`; `ls -l` shows links, count and mtime.
- VFS symlink walk is in `vfs/mod.rs::walk` (limit 40); filesystems only implement `symlink/read_link/link`. tmpfs volume id is 1, RFS ids start at 2 (cross-volume `link`/`rename` get `XDev`).
- Unified cache: `kernel/src/bufcache.rs` (`FrameStore`, `Shrink` registry, `usage()`); RFS file mappings map the cache's frames. Selftests that count frames must add `bufcache::usage().0` (the cache can grow or be shrunk behind their back); memory checks in `stdtest` therefore allow a few MiB of slack.
- (The M15 "persistent root" bind mounts from `/data/root` were replaced by the disk root, ADR 0012.)
- Tests: `cargo xtask test` (also checks that `/` is the disk volume), `cargo xtask crash-test [--rounds N]` (random SIGKILLs of `stdtest fsstress`, fsck after each, kernel-side replay on the next boot), `cargo test -p rfs -p blockcache -p abi`. `File::set_len` is still unsupported (no `ftruncate` yet); use `OpenOptions::truncate`.

## M16 notes (POSIX-ish surface)
- ADR 0006, ABI v4 (`docs/ABI.md`, calls 52-71). New VFS hooks on `FileOps`: `inode`, `poll`, `status_flags/set_status_flags` (NONBLOCK), `pipe_size`, `tcgetpgrp/tcsetpgrp`; `Inode::set_times`. `HandleTable` slots carry per-handle flags (`CLOEXEC`). `flock` table and `POLL_WQ` are in `vfs/mod.rs`. `FileOps::poll` runs with IRQs off: atomics/`IrqLock` only.
- Terminals: `vfs/ldisc.rs` (shared cooked line discipline), `vfs/tty.rs` (console; the `tty-pump` task drains the keyboard queue so Ctrl-C works while a child runs), `vfs/pty.rs` (`openpty`, `/dev/ptmx`, `/dev/pts/N`). The console echoes bare `\n` (the ldisc emits `\r\n`, the pump strips `\r`).
- Processes: `pgid/sid/term_sig/sig_ignore` in `Process`; `proc::{send_signal, signal_group, setpgid, setsid, spawn_in_group}`; `check_killed` exits with `128 + term_sig` (SIGKILL keeps -9). `syscall::sys_spawn_common` implements `spawn` and `spawn2`.
- Shell: interactive `sh` leads its own group, ignores SIGINT, spawns each job with `PGROUP|FOREGROUND` and takes the terminal back afterwards. Manual check: `(sleep 7; printf 'sleep 30\r'; sleep 2; printf '\x03'; sleep 2; printf 'echo alive\r'; sleep 2) | cargo xtask run --headless`.
- Tests: `userstd/stdtest/src/posix.rs` (files/times/truncate, flock, poll + non-blocking pipes, groups + signals, `Command` options, ptys), run by `cargo xtask test`. `stdtest posix-child <mode>` are the helper children. A selftest child has no stdin: give test `Command`s explicit `Stdio`.

## M17 notes (dynamic linking, libc)
- ADR 0007 has the design, limits and rationale; ABI v5 in `docs/ABI.md`. Programs (`no_std` and `std`) are static-PIE: random base, `libsys::_start` / std `_start` call `dynlink::relocate_self` (skipped when an interpreter ran: `StartInfo.interp_base != 0`). `libsys::load_base()`.
- `crates/dynlink` (host tests: `cargo test -p dynlink`): dynamic-section parsing, RELATIVE relocation, GNU/SysV symbol lookup. Copied into std as `sys/pal/rustos/dynlink.rs` (like `abi.rs`; the copy is cut at `#[cfg(test)] mod tests`, keep that marker).
- `programs/runtime/ld` -> `/lib/ld-rustos.so`: the interpreter and `dlopen/dlsym/dlclose/dlerror/__tls_get_addr`. Built as a `staticlib` and linked by xtask (`SHARED_LIBS`, `rust-lld -shared`); needs `-C relocation-model=pie -Z plt=yes` (no GOT calls before it has relocated itself). Kernel side: `proc::load_elf` maps the interpreter named by `PT_INTERP`.
- xtask `build_dynamic()` builds the shared libs (`ld`, test libs `plug`/`plug2`), `rlibc` (`libc.a`, `libc.so`, `crt1.o`, C test `user/ctest/ctest.c` static + dynamic; **needs `clang` and `ar`**), and the dynamically linked `user/dyntest` (`DYN_PROGRAMS`). Everything lands in `target/user-dyn/{lib,bin}` and is packed into `/lib` and `/bin`. PIE `no_std` programs (`PIE_PROGRAMS`, `user/pie`) use their own target dir.
- std programs that call `std::os::rustos::dl` link dynamically via a `build.rs` (`RUSTOS_LIBDIR`, see `userstd/dltest`); std `cdylib`s work (`userstd/stdplug`); the std start code's `main` reference is weak so a cdylib links.
- `programs/runtime/rlibc`: the C library in Rust (headers in `include/`); see the ADR for what is missing (no float printf, scanf, pthreads, fork/exec). `memcpy` & co. are assembly in `mem.rs` on purpose.
- Selftests: `user/pie` twice at different bases, `dyntest`, `dltest`, `ctest-static`/`ctest-dyn` (all in `kernel/src/selftest.rs`).

## M17b notes (libc completion, fork/exec)
- rlibc now has: `posix.rs` (stat/dirent/pipe/fcntl/poll/mmap/signals-lite/wait/sysconf), `util.rs` (getopt, getline, setenv, realpath, strtod, string extras), `time.rs`, `math.rs` (`libm` crate), `scanf.rs`, `spawn.rs` (`posix_spawn[p]`, `system`, `popen`), `thread.rs` (pthreads, semaphores, barriers, keys), `exec.rs` (`fork`, `exec*`). Floating point works because rlibc is built for the SSE2 std target (`build_rlibc`); `cfloat` does the digit work (host tests: `cargo test -p cfloat`).
- `libc.so` is linked from rlibc's own objects (`c-`, `abi-`, `dynlink-`, `cfloat-`, `libm-`) plus a private archive of the remaining members (core, compiler_builtins) whose weak hidden copies of symbols we define (libm, mem*) are `objcopy --localize-symbol`ed first; otherwise lld merges their hidden visibility into our exports and `sin`, `pow`, ... vanish from the dynamic symbol table.
- Threads: `pthread_create` builds `[guard|stack|TLS+TCB]` like std's `Thread::new`; the TLS template is saved in `__libc_start`. stdio streams have no per-stream lock.
- Kernel `fork`/`exec`: ADR 0008, `proc::{fork, exec_replace, enter_exec}`, `vmm::AddressSpace::adopt_user`, `HandleTable::{fork_clone, close_on_exec}`, `SyscallFrame` is `Copy` and `enter_user_regs` (asm) is the child's first return. `exec` is dispatched before `current()` (no `Arc<Process>` may stay on the abandoned stack). In selftest children fd 0 does not exist: a `pipe()` there returns fd 0, so C tests keep it occupied with /dev/null.
- Tests: `user/ctest` (libc, ~250 checks) and `user/cfork`; `cargo xtask test` runs both statically and dynamically; `cargo xtask hwtest-installer[-test]` adds `userland: PIE/ASLR...`, `C library...`, `fork/exec...` lines (the test binaries are `TEST_ONLY`, absent from production images).

## M18 notes (self-hosting)
- Plan: ADR 0009. 18a done: `crates/rld` is the linker (`cargo test -p rld`; host binary `cargo run -p rld -- ...`, same CLI as `/bin/rld`; accepts the lld flags xtask uses). Static-PIE output only, `.eh_frame` is dropped. Selftest "rld: ..." links `ctest`/`cfork` on-target from `/lib/rld-test` (test builds only), then relinks `ld-rustos.so`, `libplug*.so` and `ctest-dyn` there and reruns the dynamic tests.
- `rld` also does `-shared` and dynamic executables. `RUSTOS_LINKER=rld cargo xtask test|...` builds every lld-flavoured link (std programs, shared libs, libc.so, C programs, PIE/dyn programs) with it; only the `link.ld` fixed-address programs still use lld. Host tests: `cargo test -p rld` (needs clang; runs output natively and under glibc's ld.so). Debug a link with `--reproduce=DIR` (saves objects + `link.rsp`; `rld @link.rsp`).
- 18b: `cargo xtask toolchain` stages `target/toolchain` (= `/usr/lib/rustos`: libc, headers, target json, patched std sources, std sysroot rlibs, examples); `RUSTOS_TOOLCHAIN=1` includes it in data disks/USB images; `cargo xtask toolchain-test` links C and std hellos on-target. Not in the installer image (initramfs/heap size). A kernel selftest image must stay small: the initramfs is copied into the 32 MiB kernel heap, so test fixtures are stripped (see `initramfs()` in xtask).

## M18d-3 notes (signals)
- ADR 0010, ABI v7 (`docs/ABI.md`, calls 74-81). `kernel/src/signal.rs`: dispositions in `Process::sigact`, mask/pending/altstack in `Task`; delivery at syscall return (`on_syscall_return`), interrupt return (`on_trap_return`) and user faults (`on_fault`, called from `idt::user_fault`); `sigreturn` leaves through `enter_user_full` (iretq, restores every register + FPU). `Task::interrupted()` (killed or signal waiting) is what waits check; calls return `Intr` unless the handler has `SA_RESTART` (rip rewound in `push_frame`); `exit_current_process` sends `SIGCHLD`.
- User side: rlibc `__restore_rt` (posix.rs), `std::os::rustos::signal`, `std-port/sys/pal/rustos/signal.rs` (restorer, per-thread 32 KiB alt stack inside the thread block, SIGSEGV/SIGBUS stack-overflow reporter -> exit 134). Tests: `signal_tests()` in `user/ctest/ctest.c`, `userstd/stdtest/src/signals.rs`.

## M18d-4 notes (LLVM on rustos)
- LLVM 23.1.5 X86 libs are cross-built with `tools/llvm/build.sh` (see docs/SELFHOST.md 18d-4); `tools/llvm/build-llvmtest.sh` links `user/llvmtest` (40 MiB), `cargo xtask llvm-test` runs it on-target (data disk via `RUSTOS_LLVMTEST=path`, 160 MiB disk).
- `exec`/`spawn` stream the program from the file (`proc::ImageSource`, `FileImage`; `elf::Elf::parse_prefix`), so program size is not limited by the 32 MiB kernel heap. Headers and `PT_INTERP` must be in the first 1 MiB; only as much as they take is read (`read_head`), since every start in progress holds it in the 32 MiB heap (1 MiB each panicked the kernel when `cargo` started dozens of `curl`s).

## M18d-5 notes (rustc on rustos)
- `tools/rustc/build.sh` builds rustc 1.100.0 for rustos (source in `target/rustc-src`, patched with `patches/rustc` by `tools/rustc/prepare.sh`; ~3 min; dynamic executable with `/lib/ld-rustos.so`); `cargo xtask rustc-test` boots with it and compiles std / no_std / proc-macro programs on-target (~40 s). `tools/rustc/run-target.sh 'cmd'...` for ad-hoc sessions (env `RUSTC_MAIN`, `CARGO_MAIN`, `RUSTOS_DISK_MIB`, `RUSTOS_MEM`, `RUSTOS_BOOT_TIMEOUT`).
- Cargo does not re-check vendored (directory-source) crates: after editing one, delete its `target/rustc-build/**/build/<crate>` dir. Compiler-source changes are patches in `patches/rustc` (one per crate/unit); `tools/rustc/prepare.sh` re-unpacks and re-patches the tree whenever the patch set changes.
- `rld` now keeps `.rustc` metadata sections of shared objects (minimal section header table) and has `--allow-multiple-definition`. Details and gaps: docs/SELFHOST.md 18d-5.

## M18f notes (toolchain bones, ADR 0011)
- On rust_os the toolchain is a rustc sysroot at `/usr/lib/rustos` (`bin/rustc`, `bin/cargo`, `lib/rustlib/...`) with `/usr/bin/{rustc,cargo}` links: `rustc main.rs` and `cargo build` need no flags, config or `RUSTC_BOOTSTRAP` (the shell has no PATH search yet, so type `/usr/bin/cargo`). rustc finds its sysroot via `exe_path`; `lib/rustlib/x86_64-unknown-rustos/bin/rust-lld` links to `/bin/rld`. `RUSTOS_TOOLCHAIN=1` installs it on data disks; `xtask/src/toolchain.rs` stages it (`ensure()` rebuilds it when its fingerprint changes; it includes rustc/cargo when `tools/rustc/build*.sh` built them).
- ABI v8: `start_info` (82) and `exe_path` (83); `StartInfo` has `argc/argv/envp` and `interp_phdr/interp_phnum`. rlibc and std must not assume their own start code ran (a std program linked with `libc.a` runs std's `_start`): use `thread::start_info()` (rlibc) / `call::start_info()` (std).
- `ld-rustos.so` exports `dl_iterate_phdr`/`dladdr`; rlibc's and std's copies forward to it via `dynlink::iterate_phdr`/`interp_symbol`. rlibc also has `dlopen` & co. (forwarders; fail with a message in static programs).
- One unwinder: `target/unwind/lib/libunwind.a` (`cargo xtask unwind` = `tools/cxxrt/build.sh SRC BUILD target/unwind libunwind`; LLVM version in `target/unwind/llvm-version`, checked by xtask; std-port/lib/README.md). libc++ has no unwinder inside: C++ links `-lc++ -lunwind`. Never add `--allow-multiple-definition`; rld now resolves archives like lld (first defining member wins).
- rlibc: `libc.so` is the `cdylib` output, `crt1.o` comes from `crt/crt1.rs` (`rustc --emit obj`), the panic handler is the separate `rlibc-panic` crate (keep it alone). `compiler_builtins` must stay one-CGU-per-intrinsic (`[profile.release.package.compiler_builtins]` in both workspaces). The initramfs is written by `ustar::Builder` (`xtask::write_tar`).
- Target specs: the built-in one (`tools/rustc/x86_64_unknown_rustos.rs`) and `std-port/x86_64-unknown-rustos.json` must stay identical; `rustc-test` compares them. Link conventions go in the spec (`relro-level: off`), not in link args. `std::os::rustos` is stable (no `#![feature(rustos_ext)]`).
- std `Command` searches `PATH` (default `/bin:/usr/bin`), `home_dir` falls back to `/etc/passwd`; root's home is the persistent `/root`.
- `install` copies `/usr/lib/rustos` to the new disk when present (installer sticks have it by default since M18g); `--no-toolchain` skips it, `install --image` copies it only with `--toolchain`. It checks the contents fit (`rfs::mkfs_capacity`) before erasing anything.
- cmake for the C++/LLVM cross builds: the system's (Debian's 3.31 in Docker), or `target/tools-venv` if present (`python3 -m venv target/tools-venv && target/tools-venv/bin/pip install cmake`); the scripts put the venv first on PATH.

## M18e notes (cargo and the kernel build on-target)
- Details and the resource table: docs/SELFHOST.md "18e". `tools/rustc/build-cargo.sh` builds cargo for rustos (network `-sys` crates stubbed by `tools/rustc/netstubs.c`, restore in M19); `cargo xtask cargo-test` (hello crate), `ws-test` (the `userstd` workspace), `selfimage-test` (kernel + boot image) run it on-target. None of the last two is part of `cargo xtask test`.
- Harness: `RUSTOS_DISK_BINS="name=path ..."` copies files to `/root/<name>`, `RUSTOS_DISK_TREES="dest=dir ..."` whole source trees to `/root/<dest>` (without `target/`, `.git`). `tools/rustc/run-target.sh` (`LOG=file`, `WAIT=secs`) runs commands in a VM; it keeps the VM for WAIT seconds, so kill stale QEMUs by PID (never `pkill -f`) or the disk lock fails the next run. The on-target shell has no globs, no `2>&1`, no `VAR=x cmd`, and truncates input lines of about 80 characters: put commands in script files on the disk.
- Cargo's directory-source/new build layout: the cached build of a vendored crate lives in `<target>/<triple>/release/build/<crate>/<hash>`; delete `build/<crate>` after patching it by hand (`tools/rustc/prepare.sh` drops the build directories whenever `patches/rustc` changes).
- `rld -T script` links fixed-address ET_EXEC output (kernel, `user/link.ld` programs); `RUSTOS_LINKER=rld` uses it everywhere. `RUSTOS_KERNEL_BIN=path` boots an externally built kernel.

## M18g notes (the disk is the root, ADR 0012)
- The `rustos-root` GPT partition (`gpt::TYPE_RUSTOS_ROOT`; on virtio a plain whole-disk RFS image) is mounted at `/` and holds everything: `/bin /lib /etc /boot /usr /home /root /var/{log,tmp} /opt /src`; `/dev`, `/sys` and a tmpfs `/tmp` are mounted on top. There is no `/data`. Without a usable root (or with `root=ram`) the root is a tmpfs from the initramfs and a found volume is at `/mnt`. Old `rustos-data` disks are reported and left alone (reinstall). `vfs::root_on_disk()`.
- `/boot` holds `BOOTX64.EFI limine.conf kernel initramfs.tar`; `install` makes the ESP from it. The ESP still carries the initramfs for the RAM fallback; a disk boot never unpacks it.
- tmpfs data is in page frames (`vfs/tmpfs.rs` `Pages`), shared with `mmap` via `cache_page`; leak checks use `bufcache::free_or_held()` (free + kernel stacks + block caches + tmpfs). ABI v9: `Stat.volume` (`MetadataExt::dev()`, `st_dev`).
- xtask: `rootimg::stage(esp, toolchain)` builds the root tree (initramfs tree + `/boot` + skeleton + toolchain + `/root` extras); `rootimg::disk` makes fresh images, `rootimg::dev_disk` keeps `target/root.img` in sync (`rfstool sync --replace bin --replace lib --replace boot`), `usb::build_from(esp, stage, ...)` writes GPT images. `qemu_base(esp, disk)` takes both explicitly. `rootimg::toolchain_wanted(default)`: `RUSTOS_TOOLCHAIN=1|0`, defaults on for `installer`/`hwtest-installer`, off elsewhere.
- rustc/cargo for rust_os link std statically: `tools/rustc/build*.sh` write `<binary>.std-stamp`, and xtask refuses to stage a compiler built against an older std/ABI. After touching `std-port` or `crates/abi`, rerun both scripts (rustc ~3 min, cargo ~1.5 min).
- Test scratch on disk is `/var/tmp` (stdtest `fstest::disk_dir()`); the selftest boot counter is `/var/boots`; on-target test files live in `/root` (`/root/ws`, `/root/vendor`, `/root/llvmtest`).
- Every `boot_script_with` boot (the `*-test` commands) streams its console to `target/qemu/console.log` as it runs; read it when a test hangs or is killed.

## Locking (ADR 0013)
- Kernel spin locks are `sync::SpinLock` (imported as `Mutex` in many modules), never `spin::Mutex`: holding one disables preemption on the CPU (`percpu.preempt_off`), so a holder is always running. A holder must not block: debug builds panic in `schedule()` naming where the lock was taken. Anything held across disk I/O or other waits must be `sync::Mutex` (sleeping). Watch temporaries: `f(&x.lock().clone())` holds the guard for the whole call.
- `IrqLock` for data touched with interrupts off (`pmm::PMM` nests in the per-CPU cache locks); interrupt handlers must not take a `SpinLock` the interrupted code may hold.
- Debugging a hang: **Ctrl-T** on the console/pty prints every task, its state and where it waits (`sched::status_report`; also `cargo xtask monitor "sendkey ctrl-t"`). For a wedged machine: `RUSTOS_QEMU_EXTRA="-monitor unix:$PWD/target/qemu/hmp.sock,server,nowait"`, then HMP `gdbserver tcp::1238` and `gdb target/x86_64-unknown-none/debug/kernel -ex 'target remote :1238' -ex 'thread apply all bt'`.


## Userland polish (ADR 0014, ABI v10): shell, terminal, accounts
- User-facing guide: `docs/USERGUIDE.md` (also on the system as `/usr/share/doc/rustos/USERGUIDE.md`). Design: ADR 0014.
- Shell: `crates/shlang` (parser/expansion/glob/arith, `cargo test -p shlang`), `crates/lineedit` (keys + line editor, `cargo test -p lineedit`), `programs/nostd/bin/sh` (`exec.rs` runs the tree, `builtins.rs`, `complete.rs`, `main.rs` terminal loop). External commands use `spawn`; builtins/compound commands in pipelines, `( )` and `$( )` use `fork`. Error messages are always `sh: ...` (the selftest compares them).
- The interactive shell sets the terminal title (`ESC ] 0 ; ... BEL`) before every prompt; xtask harnesses wait for `PROMPT_MARK` (not prompt text). `usb::boot_login(cmd, user, pw, cmds)` answers a login prompt first (installed systems); `boot_script_with` is for auto-login images.
- Terminals: termios/winsize in `vfs/ldisc.rs` (shared by console and ptys; pty output gets `\r\n`), ANSI escapes + cursor in `console.rs`, keyboards emit VT100 sequences (`keyboard.rs`, `crates/usb/src/hid.rs`). Full-screen programs use `utils::Term` (raw mode restored on drop).
- Utilities: one package and binary per command, `programs/std/bin/NAME` (ADR 0016 replaced the multi-call `box`). Shared helpers are the `utils` library (`programs/std/lib/utils`). `su` is set-user-id root with `sudo`/`passwd` links, `less`/`edit` have `more`/`nano` links, all declared in `[package.metadata.rustos]`. The initramfs/RFS images carry symlinks (`ustar::Kind::Symlink`).
- Accounts: `crates/accounts` (passwd/group/shadow, PBKDF2-SHA256; `cargo test -p accounts`), helpers in `utils` (`Accounts::load/save`, `lock_accounts`, `read_password`). Kernel: `Process.real` (real ids) vs `Process.cred` (effective, used by every check), set-user-id at spawn/exec (`proc::exec_cred`), signal permission (`proc::may_signal`), sticky directories (`vfs::check_sticky`). No supplementary groups in the kernel.
- Boot: `init` runs `/bin/login` in a loop, `login -f USER` if `/etc/autologin` names one. `rootimg::stage` writes `/etc/autologin` = root for every xtask image (dev, test, USB, installer stick); `install` leaves `INSTALLER_ONLY` (`/bin/install`, `/etc/autologin`, `/etc/installer/`) behind and writes hostname/accounts (`--hostname --user --password --root-password`, else it asks). The installer stick's own greeting is its `/etc/motd`; the normal one waits in `/etc/installer/motd`.
- The dev disk refresh (`rootimg::dev_disk`) keeps the machine's `/etc/{passwd,group,shadow,hostname,autologin}` (`rfstool sync --keep`).
- xtask uses KVM when `/dev/kvm` opens (`RUSTOS_KVM=0` for TCG) with `-cpu host,migratable=no,+invtsc` (plain `host` hides the invariant TSC and the kernel drops to its 10 ms tick clock): `cargo xtask test` ~45 s, `installer-test` ~3 min. Timing checks in tests must allow for a tick-resolution clock (sleep several ticks). Never run the compiler builds (`tools/rustc/build*.sh`) at the same time as a QEMU test: the starved VM misses harness deadlines.
- Host `fs::copy` drops set-user-id: xtask `copy_tree` re-applies the source mode. Mind spin-lock guards in one expression on the *same* process (`a.real.lock().uid` twice deadlocks): copy into `let`s first.

## Program packages (ADR 0016)
- `xtask/src/programs.rs` asks `cargo metadata` for the packages (`programs/std`, `programs/nostd`, `userstd`, `user/*`) and installs exactly what they declare: bins -> `/bin`, `cdylib` -> `/lib/lib<name>.so`, rlibs nothing; `[package.metadata.rustos]` `mode`/`links`. JSON is read by `xtask/src/json.rs`; host tests `cargo test -p xtask`.
- Only test packages are subject to `TEST_ONLY` (left out of production images, `hello` and `hello-std` included); everything in `programs/` ships everywhere. A name clash (including with a test program's name, e.g. `libplug.so`) is a build error.
- `programs/std` has its own lock file and a size-optimised profile (LTO, `opt-level = "s"`, strip); add its dependencies to `[workspace.dependencies]` there (root `Cargo.toml` for `nostd`).

## Terminal UI (ADR 0017)
- `ruit` (`programs/std/lib/ruit`) is the TUI library: `Terminal::draw(|f| ..)` renders widgets into a cell `Buffer` and writes only the diff; `Backend` is `SysBackend` (rustos only, wraps `utils::Term`) or `TestBackend`. `rano` (`programs/std/bin/rano`) is the editor on top of it; `syntax.rs` is the per-line highlighter (`Language::from_path`, `LexState` carried between lines).
- Host tests: `cd programs/std && cargo test --offline -p ruit -p rano` (on the host `rano`'s `main` just exits; the logic and drawing are tested with `TestBackend`).

## Reproducible build, licensing (ADR 0015)
- Project license: MIT (`LICENSE`, "Copyright (c) 2026 rust_os contributors"). `NOTICE` is generated: `cargo xtask notice` (the Docker build runs `--check`); images carry the license texts in `/usr/share/doc/rustos/licenses/` (`xtask/src/licenses.rs`, called from `rootimg::stage`).
- Fresh start: `tools/clean.sh [--keep-sources] [--docker] [--dry-run]` removes all build output (and with `--docker` the image and BuildKit cache).
- Docker: `tools/docker/build.sh [--dev] [--no-browser]` -> `dist/` + `SHA256SUMS` (the browser included, `webkit-*` stages); `tools/docker/run.sh <xtask cmd>` in the `rustos-build` image. QEMU tests stay on the host. docs/BUILD.md.
- Every external input is in `tools/sources.toml` (`cargo xtask fetch NAME`, `--list`; hash/commit mismatch is fatal; cache `target/sources`, `RUSTOS_SOURCES`). Inventory and how pins were found: docs/BUILD-INPUTS.md. Never add a download without a pin, never commit binaries.
- Crates come from the committed `vendor/` (source replacement in `.cargo/config.toml`, also for `-Zbuild-std`); after `cargo update` re-vendor (command in that file) and rerun `cargo xtask notice`.
- Upstream changes are `patches/<component>/` (`series`, `*.patch`, `SHA256SUMS` = `<pristine> <patched> <path>`, `overlays`); `cargo xtask patch COMPONENT TREE`, regenerate sums with `cargo xtask patch-sums`, diffs with `tools/patches/mkpatch.sh`.
- Built, not committed: `target/unwind` (`cargo xtask unwind`), `target/limine-uefi` (`cargo xtask limine`), `target/ovmf` (`cargo xtask ovmf`; `OVMF_CODE`/`OVMF_VARS` still override), host clang/lld `tools/llvm/build-host.sh`. Env overrides: `RUSTOS_UNWIND_DIR`, `RUSTOS_LIMINE_DIR`, `RUSTOS_OVMF_DIR`, `RUSTOS_LLVM_DIR`, `RUSTOS_LLVM_SRC`.
- Determinism: `SOURCE_DATE_EPOCH` drives rfstool times and GPT GUIDs; `tools/repro/rustc-wrapper` (`RUSTC_WRAPPER`, `RUSTOS_REMAP_ROOT`) remaps paths; C/C++ builds use `-ffile-prefix-map`. Keep new writers clock- and path-free.

## Networking (ADR 0018)
- `kernel/src/net/mod.rs`: `smoltcp` (Ethernet, IPv4, ICMP, DHCP), one `net` task woken by the NIC's MSI and at least every tick (ADR 0018; `nomsi` = tick only; `/sys/net` shows `interrupts msi N`), `STACK` is a sleeping mutex, status in `/sys/net` (includes NIC registers); `nonet` on the command line leaves the controller alone (loopback still works).
- QEMU's network answers instantly and hides latency problems: add `-object filter-buffer,id=fb,netdev=ID,queue=tx,interval=1000` (the `-nic` needs `id=ID`) to reproduce a LAN round trip.
- `kernel/src/net/e1000e.rs`: Intel e1000e (QEMU 82574L) and PCH I217/I218/I219. PCH quirks follow Linux's `e1000e` (MAC+PHY reset, link-up workarounds; `nophyreset` skips the PHY reset). QEMU exercises none of the PCH paths; the I219 works on the Latitude 7490, so test changes to them there. On it, nothing was transmitted until TCTL kept its reset bits (MULR) and PBA was set to 26 (which of the two mattered was not isolated). Real-hardware path (I219) is untested until the Latitude 7490 confirms it.
- PCH gigabit setup is on trial at boot (`crates/linkguard`: gateway must answer ARP, else reset into the 100 Mbit/s setup); `nogigabit` skips it. A cable plugged in later (5 s without a link) starts the trial again. The log of it is in `/sys/net`.
- xtask's QEMU has `-nic user,model=e1000e` (gateway 10.0.2.2); the selftest needs a DHCP lease and 200 pings, hwtest has two `net:` lines (skip without a cable).

## Sockets and services (ADR 0019, 0020, ABI v11)
- `kernel/src/net/{socket,syscalls}.rs`: a socket is a `FileOps` holding an id and readiness bits; protocol state is in `socket::Table` under `STACK`. `Drop` only queues the id (it may run under a spin lock). `poll` reads the atomic only. `phy.rs` adds loopback (`127.0.0.1` and the own address) to the one `smoltcp` interface.
- Gotcha: `smoltcp`'s TCP timeout also aborts idle connections, so it is set only while connecting, half-open or with unacknowledged data (`refresh_sockets`).
- C: `rlibc/src/net.rs` translates Linux constants and `sockaddr_in` to the kernel's (IPv4 TCP/UDP; `getaddrinfo` uses `crates/dns`). `tools/rustc/netstubs.c` links `libc.a`: keep its names from colliding. Tests in `user/ctest`.
- Userland: `std::net` (`std-port/sys/net/connection/rustos.rs`, hunk in `patches/rust-std`), `std::os::rustos::net` (`PingSocket`, `interface`, `configure`). `crates/dns` is copied into std (keep its `mod tests` marker), `crates/dhcp` is the DHCP client's state machine.
- The kernel has no DHCP client: `/bin/dhcpcd` sets the address (`netif_config`) and writes `/etc/resolv.conf`.
- Services: `init` starts `/bin/serviced`; units in `/etc/service.d/*.service`, boot list `enabled` (kept by the dev-disk refresh), runtime state in `/run/service` (tmpfs `/run`). Logic in `crates/svc`.
- Tests: `userstd/stdtest/src/net.rs` (TCP, UDP, names, ping, services; must run before the section that drops root), the `net:` selftest and hwtest lines run `dhcpcd --once`. Host: `cargo test -p dns -p dhcp -p svc`. By hand: `ping 10.0.2.2` in `cargo xtask run` (QEMU's gateway is also the host for `nc`).

## Remote access (ADR 0021, docs/REMOTE.md)
- `telnetd` (service `telnet`, not enabled by default) runs `login -r` on a pty per connection; protocol in `crates/telnet` (`cargo test -p telnet`). `login -r` refuses empty passwords.
- `tools/telnet/rtel.py HOST run CMD...` / `push FILE DEST` works on the user's laptop; take the IP and password from the user at run time (`--password-file` or `RUSTOS_PASSWORD`), never commit them. `push` updates userland only: the kernel needs a reflash.
- QEMU: `cargo xtask telnet-test` (end to end), `RUSTOS_HOSTFWD="2323:23 9000:9000"` for any run. The `telnet` self-test is in `userstd/stdtest/src/net.rs`.
- Self-tests have no `init`, so orphans stay zombies; a panic in `stdtest` while a service it started still runs shows up only as a self-test timeout (the service holds the output pipe).

## Kernel updates on a running machine
- `/bin/kupdate` writes a new kernel to `/dev/esp` (the boot partition of the root disk, root only) with a second Limine entry for the last good one (`docs/REMOTE.md`). `/sys/cmdline` has `previous` when that entry booted. Test: `cargo xtask kupdate-test`.
- The root disk is a `storage::SharedDisk` for this: the root volume and `/dev/esp` share the driver.

## Wi-Fi (ADR 0023)
- Intel 8265 on the Latitude 7490; WPA2-Personal only. It joins, gets an address and serves SSH there. `crates/wlan` (`cargo test -p wlan`) has the frames, handshakes, join state machine, `/dev/wlan` messages and `/etc/wlan.conf`. `crates/iwl` parses the firmware file (pinned in `tools/sources.toml`, installed in `/lib/firmware`).
- `kernel/src/wlan/`: `iwl8265.rs` is the hardware (DMA, firmware load, command and data queues, everything polled), `mvm.rs` the sequence of firmware commands, the access point's contexts and keys and the frames both ways, `iwl::msg` their bytes (host-tested: `cargo test -p iwl`). It touches the card only on a write to `/dev/wlan`: text (`start`, `scan`, `stop`, `dump`, `csr OFF`, `prph ADDR`) or a `wlan::device::Request` (first byte below 0x20; some codes are white space, so never test for that). State, networks and log in `/sys/wlan`, with the firmware's error table after a failure.
- `/bin/wlan` (`setup`, `daemon` = the `wlan` service, `scan`, `status`). The net stack uses the cable while it has a link, else Wi-Fi (`net::Stack::watch_link`); frames go through queues so the stack never takes the card's lock. To try Wi-Fi, unplug the cable.
- QEMU has no such card: test on the laptop via `scp` + `kupdate`. Over SSH, run tests that move the network with output to a file (`sh test.sh > log`): the session over the cable may not survive.
- Reference for registers and sequences: OpenBSD `sys/dev/pci/if_iwm.c` (ISC). DMA behind a PCIe bridge needs bus mastering on the bridge (`pci::Device::bridges`).

## Cryptography, TLS, time, SSH (ADR 0022)
- Randomness: `crates/csprng` (ChaCha20, fast key erasure, `Pool`; host tests with RFC 8439 vectors) behind `kernel/src/entropy.rs` (RDSEED/RDRAND/TSC jitter/RTC at boot; timer, key and packet events folded in later). `/dev/random` = `/dev/urandom` = the CSPRNG, writes mix in (world-writable like Linux); `/sys/random`. `entropy::u64()` for ASLR, TCP ports, smoltcp. The seed file `/var/lib/random-seed` (0600) is loaded and rewritten by `init`, and by `poweroff`/`reboot` (`utils::save_random_seed`).
- Time: the wall clock is set through root-only `/dev/clock` (`set NS [rtc]`; no syscall, so no ABI bump and no rustc/cargo rebuild), `/sys/clock` shows `wall_source`. `crates/sntp` + `/bin/sntp` (service `sntp`, enabled; `-s` step, `-w` write the RTC, `-f` force a big step, `-d` daemon, whose first step is unlimited). Test: `cargo xtask sntp-test` (fake NTP server `tools/ntp/testserver.py`).
- TLS: `programs/std/lib/tls` (rustls + `rustls-rustcrypto` + `webpki-roots`, plus PEM files in `/etc/ssl/certs`), used by `curl https://` (`-k`, `--cacert`; exit 60 for certificate problems and the message names the clock). `third_party/` has two patched crates wired by `[patch.crates-io]` in `programs/std/Cargo.toml` (`rustls-webpki` without the `ring` reference, `getrandom` with a rust_os backend) - see `third_party/README.md`; do not overwrite existing `vendor/` directories blindly (`vendor/cc-1.4.3` is patched). Test: `cargo xtask tls-test` (generates a CA with the `openssl` CLI, `tools/tls/testserver.py`).
- SSH: `programs/std/lib/ssh` (sans-IO `Server` and `Client`, `keys.rs` for OpenSSH key/known_hosts formats; host tests include loopback client/server) and `programs/std/bin/sshd` (service `ssh`, not enabled; host key `/etc/ssh/ssh_host_ed25519_key`; `sshd -k` prints the public key; `~/.ssh/authorized_keys` is used only if owned by the user/root and not group/world-writable). `login -f USER [-c COMMAND]` is what a session runs. An `sshd --session` has the socket as stdout: never `println!` there. Test: `cargo xtask ssh-test` (host OpenSSH with `SSH_ASKPASS`; `RUSTOS_SSH_LOG=DEBUG1` for ssh's own log; OpenSSH keeps the *first* value of an option, so harness defaults must not precede key options).
- SSH client side on rust_os: `ssh`, `ssh-keygen`, `scp` (`programs/std/bin`, protocol in `programs/std/lib/scpproto`; `scp -t/-f` are the server modes, so host `scp` needs `-O`: no SFTP). `utils::Opts` swallows options anywhere, so `ssh` parses its own arguments. Test: `cargo xtask ssh-client-test` (the guest's client against its own `sshd`; to another Linux machine only by hand). `tools/telnet/rtel.py --ssh` uses the host's `ssh`.
- Cargo's network: `curl-sys` in the on-target cargo carries a Rust libcurl subset (`tools/rustc/curl-shim.rs`, overlay in `patches/rustc/overlays`, `mod rustos_shim;` hunk in patch 015) that runs `/bin/curl -sS -i` per request, at most 8 at once per multi handle (cargo queues hundreds; unlimited, it ran out of its 256 handles). After editing it: copy it to the patched tree, rerun `tools/rustc/build-cargo.sh` (delete `build/curl-sys` if cargo does not notice). `cargo xtask cargo-fetch-test` runs the on-target cargo against a mock HTTPS registry (`tools/tls/registry.py`; `--real` = crates.io). Without a current rustc it only does `cargo fetch` (a stale rustc answers `-vV` from the test disk, never installed); with one it also builds and runs. `CURLINFO_PRIVATE` sits in the string range of curl's info numbers. Git dependencies still hit the `netstubs.c` stubs.
- Shell quirk found on the way: in the rust_os shell `$?` after `r=$(cmd)` is 0, not the substitution's status.

## GUI and graphics (ADR 0024, docs/GUI.md)
- `startgui` (= `programs/std/bin/guiserver`) takes `/dev/gpu` and `/dev/input`; apps `gterm`, `gmon` and more (below); toolkit `programs/std/lib/gui` (immediate mode). `guictl` drives a running GUI from a shell or SSH (`screenshot`, `move`, `click`, `type`, `quit`): use it to test on the laptop. A GUI started over SSH ends with the session, so run test steps in one script.
- Kernel: `gpu/mod.rs` (layer: validates, clips, owns surfaces, falls back), `gpu/soft.rs`, `gpu/intel/` (Gen9 blitter via execlists, flips, cursor), `input.rs`, `mouse.rs`. Nothing is touched until a device is used. `/sys/gpu` (includes engine registers and a read-only probe), `/sys/input`, `nogpu`, `norender` (no render engine: scaling and video on the CPU), `nomouse`. Ctrl-Alt-Esc (PS/2 and USB) takes the screen back.
- QEMU has no supported GPU: it exercises the software backend only. The Intel driver is tested on the laptop.
- Scaled/blended copies and video (ADR 0029): `Draw::{Blit,Video}`, on the render engine (`intel/renderer.rs`, `igpu/src/render.rs`; Intel's shaders in `shaders.rs`), else the CPU (`Surface::{blit_from,video_from}`); `gfxabi::pixels` is the reference. `gputest` compares and times (no screen needed, over SSH is fine); `/sys/gpu` has the engine's registers and why it is off. `/dev/gpu` is 0666: keep screen operations root-only and drawing limited to the caller's surfaces.
- `crates/gfxabi` (requests, events), `crates/igpu` (Gen9 formats). Host tests: `cargo test -p gfxabi -p igpu`; in `programs/std`: `cargo test --offline -p gui -p guiserver -p gterm -p guictl`.
- QEMU's `sendkey`/`mouse_move` in the monitor reach the guest's USB keyboard and PS/2 mouse; small mouse steps avoid pointer acceleration (2 px each with ~10 ms between, or events are lost; `mouse_button` 1 = left, 2 = right). `screendump` writes PPM.
- Desktop (ADR 0025): `gfiles`, `gtext`, `gview`, `gcalc`, `gsettings`, `gmon` (task manager); shared pieces in `lib/gui` (`ui`, `editor`, `chooser`, `prefs`, `icons`), `lib/syntax` (shared with rano) and `crates/picture` (PNG). The panel and Start menu are `guiserver/src/shell.rs`. Statistics: `/sys/{cpustat,gpustat,iostat,procstat}`; sensor MSRs only on real Intel (a missing MSR panics the kernel).
- `nanosleep` spins only for sleeps of 5 ms or less; longer ones end on a tick (up to 10 ms late).

## Local sockets and shared memory (ADR 0027, ABI v12)
- `kernel/src/vfs/unix.rs` (socket pairs, handle passing), `vfs/eventfd.rs`, `tmpfs::anonymous` (memfd), `ipc.rs` (syscalls 103-107 and the socket calls on a local socket). No named Unix sockets.
- Passing a socket is refused (`Loop`) only if it would close a cycle (`check_passable` searches the queues; WebKit passes connections that already have files queued); queued files are released from a list, not recursively. `HandleTable::{close,set}` return the old file: drop it outside the table's lock.
- Tests: `ipc_tests` in `user/ctest/ctest.c`.

## Web browser (ADR 0026, docs/BROWSER.md)
- WebKit (WPE 2.54.4) is ported; `docs/BROWSER.md` has the plan, status and next steps: **read it first and keep it current**. `browser` works in QEMU (window, HTTPS, JavaScript; `browser --screenshot URL FILE` without a window) and on the laptop. Started as root (from the desktop), it switches to user 900 (home `/var/browser`) before WebKit starts; there is no sandbox between its processes. Its sources are `tools/webkit/port/Source/{Browser,WebKit/UIProcess/rustos}`; it is one program that re-runs itself as the page and network processes.
- `tools/webkit/build.sh` (host; compiles in the `rustos-webkit` container, the `webkit-base` stage of `tools/docker/Dockerfile`) → `target/webkit`; tests: `cargo xtask jsc-test`, `webkit-deps-test`, `webkit-render-test`, `webkit-browser-test`; `cargo xtask vm-run 'CMD'` runs commands on a throwaway disk (use it instead of `tools/rustc/run-target.sh`, which deletes `target/root.img`).
- `tools/webkit/rustos-cc` / `rustos-c++` compile and link C/C++ for rust_os (static-PIE, rlibc, libc++ from `target/webkit/cxx`); WebKit changes are `patches/webkit` (`OS(RUSTOS)`, `PLATFORM(RUSTOS)`, `__rustos__`) plus the port's own files in `tools/webkit/port`; after editing `target/webkit/src`, run `tools/webkit/save-patches.sh` or the edits are lost.
- Painting is Cairo on the CPU (no OpenGL, so no Skia). `struct stat` in rlibc must keep its offsets: prebuilt LLVM inside rustc uses it (`st_rdev` sits in former padding).
- Gotchas: the kernel saves SSE state only (no AVX: programs must check `OSXSAVE`); `cargo xtask build` builds just the kernel, `std-build` rebuilds `libc.a`; use `JOBS=7` or less for WebKit.

## Sound and video (ADR 0028)
- `/dev/audio` (0666): each open is a 48 kHz stereo s16le stream; `read` returns how much was heard. `/dev/audioctl`, `/sys/audio`, `play`, `volume`. `kernel/src/audio/{mod,hda}.rs`, `crates/sound` (mixing, codec graph, WAV; `cargo test -p sound`). Nothing is touched until first use.
- The mixer pads with silence only when less than 20 ms is queued ahead, and waits up to 10 ms at a start: a program's write arrives in page-sized pieces.
- Test: `cargo xtask audio-test` (QEMU `intel-hda` records a WAV; checks pitch, level, length, no breaks).
- Browser media: Media Source + static FFmpeg (`tools/webkit/build-ffmpeg.sh`), engine in `tools/webkit/port/Source/WebCore/platform/rustos/media/`. `BROWSER_MEDIA_STATS=1`, `BROWSER_CONSOLE=1`. No AV1. AVFormat/engine files include `config.h` first.
- YouTube: repeated fresh, signed-out test sessions were followed by refusals after about a minute (`STREAM_PROTECTION_STATUS` 3; a stock Firefox on the same network too; signing in to a Google account on the laptop fixed it). Test media with a local page where possible and keep YouTube runs few.
- Element full screen: `ToServer::Fullscreen` to the desktop, `fullscreen.html` in `webkit-browser-test`.
- Open (docs/BROWSER.md): full-screen video drops frames, and the browser flickers now and then on YouTube.
- Video frames are converted (GPU where it can, ADR 0029) and painted on the CPU. A CSS blur behind a video is ruinous (YouTube's is hidden by a user style sheet in `BrowserView.cpp`).

## Touchpad (ADR 0030)
- I2C-HID Precision Touchpad on the Latitude 7490: `kernel/src/{i2c,i2chid,ec}.rs`, decoding and gestures in `crates/gfxabi/src/{hid,touchpad}.rs` (`cargo test -p gfxabi`, with recorded reports). QEMU has none: test on the laptop.
- The Dell embedded controller reads the same pad until `i2chid::hand_over` writes EC register 0x20 (the write counts, not the value). Signs of a second reader: empty reads, lost lifts/releases, pointer jumps.
- `/sys/touchpad` has the last 2048 reads with microsecond times; `/sys/input` the probe log and counters. To debug a gesture, record it there and replay it through `gfxabi` on the host.
- For a recording the user can follow, run a script as root over SSH that writes timed instructions to `/dev/console`, with `cat /dev/input >/dev/null &` to start the driver (no GUI, so nothing gets clicked).

## CPU clocks and hangs
- `cpustate::init_frequency` turns on Intel HWP (not under a hypervisor, so QEMU never runs it; `nohwp`). `/sys/cpu` shows it, `/sys/cpustat` has `awake_pct`.
- `watchdog.rs`: a CPU that takes no tick for 4 s gets an NMI and records where it is; `/sys/stuck` (`none` = healthy) and the log. Read it first when the machine is hot but idle or a program hangs.
- Scheduler rule: a woken task that is still switching away (`on_cpu`) is queued on that same CPU, and stealing skips it. No CPU may wait for another's switch: waits formed a ring and hung five CPUs (selftest "tasks woken while still leaving their cpu...").
- Laptop stress that found it: `stdtest memstress 320 16` (copy `target/userstd/x86_64-unknown-rustos/release/stdtest` over; run it in the foreground of the SSH session).

## Memory pressure (ADR 0031)
- No swap or compression. `/dev/oom` (write `first`) puts the writer ahead of the largest process for the OOM killer (`crates/mm/src/oom.rs`); the browser's page processes do. A process killed for another's allocation reports -9, the allocator itself 137.
- Anything a user program can trigger must not panic without memory: `KStack::new` is fallible, `sched::create_blocked` returns `Option`, `sched::spawn` (kernel threads) still panics.
- The browser unloads hidden tabs when `/sys/mem` runs low (`Window::checkMemory`); `BROWSER_LOW_MEMORY_MIB` forces it (`webkit-browser-test` does).
- The kernel heap is RAM/64 (32-256 MiB, `heap.rs`): it fills with per-page bookkeeping (block cache, tmpfs index, shared frames) and running out panics. tmpfs holds at most half of RAM. Both were found on the laptop, where filling `/tmp` panicked a 32 MiB heap.
- To make memory pressure by hand: `export HOLD_MIB=6000; stdtest hold &` (copy the test `stdtest` over); `stdtest oom` allocates until the OOM killer stops it.
- Editing `tools/webkit/port` makes `prepare.sh` unpack WebKit again (a full rebuild). For an incremental one: copy the changed files into `target/webkit/src` (which must otherwise match), run `tools/webkit/prepare.sh --stamp`, then `tools/webkit/run.sh tools/webkit/build-webkit.sh browser` and strip into `target/webkit/browser`.
