# Build inputs

Every input of the rust_os build that does not live in this repository, what it is used for, how
its pin was found, and how it is verified. The machine-readable pins are in `tools/sources.toml`
(fetched and verified by `cargo xtask fetch`, `xtask/src/sources.rs`) and in
`tools/docker/Dockerfile` / `tools/docker/apt-packages.txt`. Design: ADR 0015. Third-party
licenses: `NOTICE`.

Nothing in the repository is a binary build input. The one prebuilt seed is the Rust 1.100.0
toolchain from the Rust project (rustc needs a rustc), pinned by hash.

Accepted exception: `vendor/` holds crates exactly as published on crates.io, and two of them ship
non-source files: `wit-bindgen-0.62.0` (prebuilt wasm `.a`/`.o`/`.wasm` helpers, used only when
std is built for WASI targets) and `spinning_top-0.2.5` (a PNG in its docs). They are pinned by
`Cargo.lock`/`.cargo-checksum.json`, never compiled or linked into rust_os, and cannot be removed
without breaking cargo's checksum verification of the vendored crates.

## Container base

| Input | Pin | How found | Verified by |
|---|---|---|---|
| Debian base image | `debian:trixie-20261104-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2` (Debian 13.7) | newest dated `trixie-*-slim` tag on Docker Hub on 2026-11-18; digest of its manifest list | Docker (content-addressed pull by digest) |
| Debian packages | `tools/docker/apt-packages.txt`, exact `name=version`, from `snapshot.debian.org/archive/{debian,debian-security}/20261104T212339Z` | snapshot timestamp = the base image's creation time (`2026-11-04T21:23:39Z`), so the image and the archive agree; versions from `apt-cache policy` in that snapshot | apt: archive signature (keyring in the image) and per-package hashes. The installed set (with dependencies) is written to `/usr/share/rustos-dpkg-versions.txt` and to `dist/build-dpkg-versions.txt` |

The packages: gcc/g++ 14 and binutils (host compiler for clang/lld and edk2 BaseTools), make,
cmake, ninja, python3, nasm, acpica-tools (iasl), uuid-dev (edk2), git, curl, ca-certificates,
xz-utils, patch, file, ccache. The `dev` image adds qemu-system-x86 and qemu-utils.

## Rust stage0 (the bootstrap seed)

| Input | Pin | How found | Verified by |
|---|---|---|---|
| `rustup-init` 1.29.3 | sha256 `b1c8cb14…6c55` | `static.rust-lang.org/rustup/archive/1.29.3/x86_64-unknown-linux-gnu/rustup-init.sha256`, matched against the download | `tools/docker/fetch-seed.sh` (before any Rust exists), `cargo xtask fetch` |
| channel manifest `channel-rust-1.100.0.toml` and its `.sha256` | sha256 `3051e859…9258` / `7759a37e…475e` | the published `.sha256` next to the manifest | as above; rustup also checks the manifest against the `.sha256` |
| rustc, cargo, rust-std (x86_64-unknown-linux-gnu, x86_64-unknown-none), rust-src, llvm-tools, rustfmt, clippy, all `dist/2026-11-12/*-1.100.0-*.tar.xz` | sha256 each (`tools/sources.toml`) | the `xz_hash` of each package in the pinned manifest | as above; rustup installs them from a local `file://` mirror and re-checks them against the manifest |

rustup is installed with `--profile minimal` plus exactly those components. The toolchain is
used to build xtask, the kernel and userland (with `-Zbuild-std` for `x86_64-unknown-rustos`),
and as stage0 for the rust_os rustc. Prebuilt parts that end up in OS images: the
`x86_64-unknown-none` `core`/`alloc`/`compiler_builtins` rlibs (kernel and `no_std` programs, and
copied into the on-target toolchain's sysroot), see "Not built from source" below.

## Sources built in the container

| Input | Pin | How found | Used for |
|---|---|---|---|
| `rustc-1.100.0-src.tar.xz` | sha256 `90dab90b…63b2` | the `[artifacts.source-code]` `hash-sha256` of the pinned channel manifest (the tarball's published `.sha256` agrees) | rustc and cargo for rust_os (with `patches/rustc`), and the LLVM source |
| LLVM 23.1.5 = `rust-lang/llvm-project` `0a5579eb649d3634a9c30ac873300cc2944fa070` | inside the rustc tarball (`src/llvm-project`), so pinned by its hash | the `src/llvm-project` submodule entry of rust-lang/rust at tag 1.100.0 (GitHub contents API: `type: submodule`, that `sha`); `cmake/Modules/LLVMVersion.cmake` says 23.1.5 | host clang/lld/binutils (`tools/llvm/build-host.sh`), libunwind and libc++/libc++abi for rust_os (`tools/cxxrt/build.sh`), the LLVM libraries for rust_os (`tools/llvm/build.sh`) |
| Limine 9.6.7 source release `limine-9.6.7.tar.xz` (codeberg.org/Limine/Limine) | sha256 `0ba5cfbc…9564`; tag object `1f9314cc…c5b3` recorded | the 9.x release current on 2026-11-18 (the kernel uses the 9.x protocol, `limine` crate 0.5); sha256 of the downloaded release asset | `BOOTX64.EFI` (`tools/limine/build.sh`), replacing the clone of the `v9.x-binary` branch |
| `iwlwifi-8265-36.ucode` and `LICENCE.iwlwifi_firmware` (linux-firmware, tag 20261124) | sha256 in `tools/sources.toml` | the firmware version OpenBSD's `iwm` driver uses for the 8265; hashes of the files at that tag | `/lib/firmware` in OS images (copied unmodified, not built) |
| `dejavu-fonts-ttf-2.37.tar.bz2` (github.com/dejavu-fonts, release `version_2_37`) | sha256 in `tools/sources.toml` | the last DejaVu release; hash of the downloaded release asset on 2026-12-12 | four faces and their license in `/usr/share/fonts/dejavu` (unmodified) |
| edk2 `edk2-stable202608` = `2970e5699ba6267f3384ffab20f96647578aebc8` and its 13 submodules | each commit in `[edk2.submodules]` | newest stable tag; the submodule commits are the gitlinks of that commit (`git ls-tree`) | `OVMF_CODE.fd`/`OVMF_VARS.fd` for QEMU (`tools/edk2/build.sh`), replacing the host's distribution OVMF |
| crates.io crates | `vendor/` (committed), checked against `Cargo.lock`, `programs/std/Cargo.lock`, `userstd/Cargo.lock` and rust-src's `library/Cargo.lock` | `cargo vendor` (command in `.cargo/config.toml`) | everything Rust; builds use `--locked --offline` |

Git sources are verified by commit id (git checks object hashes): `cargo xtask fetch edk2` checks
HEAD, each submodule's gitlink against the pin, each submodule's HEAD, and a clean tree. Files are
verified by sha256 after download and again whenever a cached copy is used; a mismatch is fatal.

## Upstream modifications

Changes to upstream code are patch files applied by `cargo xtask patch COMPONENT TREE`
(`xtask/src/patches.rs`), never edit scripts:

- `patches/rust-std/`: the std port's changes to rust-src's `library/` (`std`, `unwind`,
  `panic_unwind`); `std-port/sys` and `std-port/os` are overlays (whole project files).
- `patches/rustc/`: rustc, cargo and the vendored crates of the rustc tarball (one patch per
  crate or compiler unit, `series` gives the order); overlays add the target spec
  (`tools/rustc/x86_64_unknown_rustos.rs`) and libc's `rustos.rs`.

Each directory has `SHA256SUMS` with lines `<pristine> <patched> <path>` (`-` = absent): every
touched file is checked before and after `patch -p1`. Overlays must not replace upstream files.
Regenerate the sums with `cargo xtask patch-sums COMPONENT PRISTINE PATCHED` after changing a
patch.

## Not built from source (open)

- The Rust 1.100.0 stage0 toolchain (above), and with it the prebuilt `x86_64-unknown-none`
  `core`/`alloc`/`compiler_builtins` the kernel and the `no_std` programs link. Building those
  with `-Zbuild-std` too would remove the last prebuilt code from OS images; it is a build change
  with a (small) code-generation difference, so it is left for a later ADR.
- Debian's gcc/binutils build the host clang; no Debian code is linked into OS images.

## The web browser port (docs/BROWSER.md)

Built by the `webkit-*` stages of `tools/docker/Dockerfile` (left out with `BROWSER=0`), or on
the host by `tools/webkit/build.sh`. All are `tools/sources.toml` entries; `cacert`, the root
certificates, is in every image whether or not the browser is.

| Input | Version | How the hash was checked |
|---|---|---|
| `webkit` | WPE WebKit 2.54.4 | git commit of the tag `wpewebkit-2.54.4` (sparse checkout; the release tarball lacks the curl backend) |
| `icu` | 79.1 | `SHASUM512.txt` of the release |
| `zlib` | 1.4 | computed from the download (GitHub release asset) |
| `libpng` | 1.6.59 | computed from the download (SourceForge) |
| `libjpeg-turbo` | 3.2.1 | computed from the download (GitHub release asset) |
| `libwebp` | 1.6.0 | computed from the download |
| `freetype` | 2.15.0 | computed from the download (SourceForge) |
| `harfbuzz` | 15.2.0 | computed from the download (GitHub release asset) |
| `libxml2` | 2.15.4 | `libxml2-2.15.4.sha256sum` of the release |
| `sqlite` | 3.55.0 | SHA3-256 on sqlite.org/download.html |
| `openssl` | 3.5.10 | `openssl-3.5.10.tar.gz.sha256` of the release |
| `curl` | 8.24.0 | computed from the download |
| `nghttp2` | 1.71.0 | computed from the download (GitHub release asset) |
| `brotli` | 1.2.0 | git commit of the tag |
| `libpsl` | 0.21.5 | computed from the download (GitHub release asset) |
| `pixman` | 0.46.4 | `.sha512` of the release |
| `cairo` | 1.18.6 | `.sha256sum` of the release |
| `fontconfig` | 2.16.0 | computed from the download |
| `ffmpeg` | 8.1.4 | computed from the download; release signature (key FCF986EA15E6E293A5644F10B4322F04D67658D8) checked when pinned |
| `cacert` | 2026-12-03 | `cacert-2026-12-03.pem.sha256` on curl.se |

The hashes marked "computed" pin what was downloaded; their upstream signatures were not checked.

The build container is the `webkit-base` stage of `tools/docker/Dockerfile`: `ubuntu:26.04` by digest, packages from
`snapshot.ubuntu.com` at a fixed time (clang 21, which the pinned LLVM 23 libc++ needs; the Debian
image of the main build has clang 19). The exact package versions are recorded in the image
(`/usr/share/rustos-webkit-versions.txt`) but not listed in the repository.

