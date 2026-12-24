# Building rust_os

Two ways to build: the Docker build (reproducible, needs only Docker with BuildKit and git) and a
host build (faster iteration, needs the tools listed in the README). Both use the same scripts
and the same pinned inputs (`tools/sources.toml`, [BUILD-INPUTS.md](BUILD-INPUTS.md)). Design:
ADR 0015.

## Docker

```bash
tools/docker/build.sh                 # -> dist/ (see below); logs and step timings in target/docker/
tools/docker/build.sh --dev           # also loads the `rustos-build` image (for run.sh)
DOCKER="sudo docker" tools/docker/build.sh   # if your user cannot reach the Docker daemon
tools/docker/build.sh --no-browser    # without the web browser (shorter)
JOBS=8 tools/docker/build.sh          # limit parallel LLVM and WebKit compiles (~1 GB RAM each; default nproc + 2)
```

On a machine with less than about 1.2 GB of RAM per core, set `JOBS`: the host clang build with
gcc runs out of memory otherwise (14 GB / 12 cores needed `JOBS=8`). `JOBS` does not change the
output. `dist/` is written as your user even when `DOCKER` uses sudo (the export is a tar stream).

or directly:

```bash
docker buildx build -f tools/docker/Dockerfile --target dist --output type=local,dest=dist .
docker buildx build -f tools/docker/Dockerfile --target dev --load -t rustos-build .
```

`dist/` then holds:

| Path | What |
|---|---|
| `images/rustos-usb.img` | the system on a GPT disk (ESP + `rustos-root`), for `dd` or QEMU |
| `images/rustos-installer.img` | the installer stick, with rustc and cargo for rust_os |
| `images/rustos-hwtest-installer.img` | the installer with the hardware test suite |
| `boot/` | `kernel`, `initramfs.tar`, `BOOTX64.EFI` (Limine), `limine.conf` |
| `apps/browser` | the web browser, also in the images as `/bin/browser` (not with `--no-browser`) |
| `toolchain/` | `rustc`, `cargo` (rust_os executables), `libunwind.a` |
| `firmware/` | `OVMF_CODE.fd`, `OVMF_VARS.fd` (QEMU, not part of the OS), licenses |
| `LICENSE`, `NOTICE` | the project's license and the third-party notices |
| `build-dpkg-versions.txt`, `build-rustc-version.txt` | the exact build environment |
| `SHA256SUMS` | hashes of all of the above |

Stages and what each builds are described at the top of `tools/docker/Dockerfile`. Network access
is limited to the stages that get inputs (apt from the dated Debian and Ubuntu snapshots, the
Rust seed, the pinned sources); everything else runs with `--network=none`.

The web browser (docs/BROWSER.md) is built by the `webkit-*` stages, in an Ubuntu image with
clang 21, after the compilers so that the two do not compete for memory. A change to rlibc that
alters `libc.a` rebuilds what is linked against it, with ccache (`rustos-ccache-webkit`) for
WebKit itself.

The cache mounts (`rustos-sources`: downloads, `rustos-ccache` and `rustos-ccache-webkit`: C/C++ objects) only speed things
up; their contents are verified or content-addressed. `CCACHE=0 tools/docker/build.sh --no-cache`
builds without any cache (the reproducibility check does).

### Running commands in the container

```bash
tools/docker/run.sh usb               # cargo xtask usb, with the repository at /build/rust_os
tools/docker/run.sh std-build
tools/docker/run.sh sh -c 'cargo test -p rfs'
```

`run.sh` runs as your user, so `target/` stays yours. The image carries the built LLVM, libunwind,
Limine, OVMF and rustc/cargo for rust_os under `/opt/rustos` (env `RUSTOS_*_DIR`, `RUSTC_MAIN`,
`CARGO_MAIN`), so `run.sh installer` does not rebuild the compilers. They stay valid as long as
`std-port/` and `crates/abi` are unchanged (xtask checks the std stamp and says so otherwise; then
`run.sh tools/rustc/build.sh` rebuilds them into `target/`). Do not share one `target/` between
host and container builds: the paths differ and cargo rebuilds everything.

## Tests (QEMU, on the host)

QEMU tests are not part of the image build: BuildKit has no `/dev/kvm`, and booting VMs is not
building. Run them on the host after a build:

```bash
cargo xtask test                  # kernel self-tests + shell/std/C tests, boots twice (~45 s with KVM)
cargo xtask usb-test              # the USB image: boot, write, power off, fsck, read back
cargo xtask installer-test        # install onto a blank disk, boot it, reinstall (~3 min)
cargo xtask hwtest-installer-test # the hardware test suite in QEMU
cargo test -p mm -p elf -p ustar -p vfspath -p blockcache -p rfs -p abi -p gpt -p accounts \
           -p shlang -p lineedit -p dynlink -p acpitab -p usb -p cfloat -p fat32 -p slab -p xtask   # host unit tests
```

or in the container, with KVM passed through when the host has it:

```bash
tools/docker/run.sh test          # uses /dev/kvm if present (run.sh adds --device /dev/kvm)
```

To boot the Docker-built images on the host: `OVMF_CODE=dist/firmware/OVMF_CODE.fd
OVMF_VARS=dist/firmware/OVMF_VARS.fd` with `cargo xtask usb-run`, or plain QEMU:

```bash
cp dist/firmware/OVMF_VARS.fd /tmp/vars.fd
qemu-system-x86_64 -machine q35 -m 2G -smp 4 -enable-kvm -cpu host \
  -drive if=pflash,format=raw,readonly=on,file=dist/firmware/OVMF_CODE.fd \
  -drive if=pflash,format=raw,file=/tmp/vars.fd \
  -drive if=none,id=d0,format=raw,file=dist/images/rustos-usb.img -device virtio-blk-pci,drive=d0,disable-legacy=on \
  -serial stdio
```

## Reproducibility

The check: two clean builds (`CCACHE=0 tools/docker/build.sh --no-cache --out dist-a`, again with
`--out dist-b`), then `diff dist-a/SHA256SUMS dist-b/SHA256SUMS`. The status per artifact is
recorded below.

### Reproducibility status

Checked 2026-11-18 (two builds on one machine, Docker 29 + buildx 0.39; the first with the ccache
mount, the second `CCACHE=0 --no-cache`): **all 32 files of `dist/` are byte-identical**, including
the three disk images, the kernel and initramfs, `BOOTX64.EFI`, OVMF, `libunwind.a` and rustc and
cargo for rust_os. No build-machine path (`/build/rust_os`, `/opt/cargo`, `/opt/rustup`) appears in
the artifacts. Not yet checked: builds on a different machine or CPU count (the LLVM and rustc
builds do not depend on `-j`, but this has not been tested), and builds outside Docker (host
builds are not expected to match: other paths and compilers).

The `dist` build measured on a 12-core, 14 GB machine with `JOBS=8` and no caches:
host clang/lld 29 min, LLVM cross libraries 6.5 min, rustc + cargo for rust_os (with the staged
toolchain) 5.5 min, sources fetch 5 min, OVMF 1.5 min, the three images 50 s, libunwind + libc++
20 s, Limine 3 s; about 50 min in all. With the ccache mount warm the LLVM stages are faster.

## Starting from scratch

```bash
tools/clean.sh --dry-run        # show what would go
tools/clean.sh                  # target/, workspace target/ dirs, dist/ (all host build output)
tools/clean.sh --keep-sources   # the same, but keep the verified downloads in target/sources
tools/clean.sh --docker         # also the rustos-build image and Docker's whole BuildKit cache
```

`--docker` prunes all of BuildKit's cache on the machine (layers and cache mounts), not only this
project's. Tracked files are never touched. A Docker build from nothing then needs no `clean`
at all: `tools/docker/build.sh --no-cache` with `CCACHE=0` ignores every cache.

## Host build notes

- Inputs are fetched on demand into `target/sources` (`cargo xtask fetch NAME`, or `--list`).
- `cargo xtask limine`, `cargo xtask ovmf`, `cargo xtask unwind` build the boot loader, the
  firmware and std's unwinder; `tools/llvm/build-host.sh`, `tools/cxxrt/build.sh`,
  `tools/llvm/build.sh`, `tools/rustc/build.sh`, `tools/rustc/build-cargo.sh` the compilers
  (docs/SELFHOST.md). The Docker stages run exactly these.
- Changing an upstream patch: edit the tree, regenerate with `tools/patches/mkpatch.sh`, then
  `cargo xtask patch-sums COMPONENT PRISTINE PATCHED` (BUILD-INPUTS.md "Upstream modifications").
- Updating crates: `cargo update`, then re-vendor (command in `.cargo/config.toml`) and
  `cargo xtask notice`.
