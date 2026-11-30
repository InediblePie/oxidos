# rustos (working name)

License: MIT (see `LICENSE`); third-party components: `NOTICE`.

A Unix-philosophy hobby OS in Rust for x86_64. See [docs/DESIGN.md](docs/DESIGN.md) and [docs/ROADMAP.md](docs/ROADMAP.md).

## Building everything (Docker)

The reproducible build needs only Docker (with BuildKit/buildx) and git:

```bash
tools/docker/build.sh          # dist/: images, kernel, rustc/cargo for rust_os, OVMF, SHA256SUMS
tools/docker/build.sh --dev    # also the `rustos-build` image for tools/docker/run.sh
tools/docker/run.sh usb        # any xtask command inside that image
```

Everything is built from pinned, hash-checked sources ([docs/BUILD-INPUTS.md](docs/BUILD-INPUTS.md),
ADR 0015); running the QEMU tests and the details are in [docs/BUILD.md](docs/BUILD.md).

## Prerequisites for a host build (Arch Linux)

```bash
sudo pacman -S qemu-full gdb git cmake ninja nasm acpica gcc
```

Rust comes from `rustup`; `rust-toolchain.toml` pins the channel and installs the `x86_64-unknown-none` target on first use. No `xorriso` or `mtools` is needed: QEMU boots a FAT directory (`target/esp`) directly. The firmware and the bootloader are built from source on first use (`cargo xtask ovmf`, `cargo xtask limine`; Limine needs the clang/lld from `tools/llvm/build-host.sh`), and so is std's unwinder (`cargo xtask unwind`).

## Commands

```bash
cargo xtask build            # build the kernel (add --release)
cargo xtask limine           # build Limine (BOOTX64.EFI) from its pinned source into target/limine-uefi
cargo xtask image            # assemble the UEFI ESP directory in target/esp
cargo xtask run              # boot in QEMU with OVMF; serial output on your terminal
cargo xtask run --headless   # no QEMU window
cargo xtask run --gdb        # wait for GDB on :1234
```

The OS's programs and libraries are in [`programs/`](programs/README.md), one cargo package each; the build picks up new ones by itself.

`std` programs (threads, TLS, futex sync, fs, spawn) build via `cargo xtask std-build`; see `std-port/README.md`.

Using the system (logging in, the shell, the commands, users, installing): [docs/USERGUIDE.md](docs/USERGUIDE.md). QEMU uses KVM when `/dev/kvm` is available (`RUSTOS_KVM=0` turns it off).

Quit QEMU with Ctrl-A then X when using `-serial stdio` in a terminal, or close the window.

QEMU uses the OVMF built by `cargo xtask ovmf` (target/ovmf); set `OVMF_CODE` and `OVMF_VARS` to use other firmware.

## Expected M0 result

`cargo xtask run --headless` prints `rustos: hello from the kernel (M0)` on the serial console.

## Background mode / debugging

```bash
cargo xtask start [--gdb]    # daemonized QEMU, serial in target/qemu/serial.log
cargo xtask monitor "info registers"
cargo xtask serial
cargo xtask screenshot
cargo xtask stop
```

## Tests

```bash
cargo xtask test    # boots QEMU with the selftest feature; passes if every in-kernel test passes
```

## Installing
```bash
cargo xtask installer           # target/rustos-installer.img: a bootable rust_os system for a USB stick
cargo xtask hwtest-installer    # the same, but it runs the hardware tests at every boot (and so does what it installs)
sudo dd if=target/rustos-installer.img of=/dev/sdX bs=4M conv=fsync status=progress
```

The stick is a complete rust_os system: boot it (UEFI, Secure Boot off), then `install` lists the
disks and `install disk0` wipes disk0 and copies the system onto it. Its root partition is `/`, as on
Unix (`/bin /lib /etc /boot /usr /home /root /var`); see docs/adr/0012-disk-root.md.

**Development toolchain.** Installer images include rustc and cargo for rust_os (in
`/usr/lib/rustos`, with `/usr/bin/rustc` and `/usr/bin/cargo`), so the installed machine can build
Rust programs and the OS itself. That needs them built first (once; rustc needs the LLVM and C++
runtime cross builds before it, all described in docs/SELFHOST.md; the Docker build does all of it):

```bash
tools/rustc/build.sh          # rustc for rust_os
tools/rustc/build-cargo.sh    # cargo for rust_os
```

To build a stick without the toolchain (much smaller): `RUSTOS_TOOLCHAIN=0 cargo xtask installer`.
To leave it off a single installation: `install --no-toolchain disk0`. Other images (`cargo xtask run`,
`test`, `usb`) leave the toolchain out unless `RUSTOS_TOOLCHAIN=1`.
