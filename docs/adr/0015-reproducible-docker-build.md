# ADR 0015: A reproducible, from-source build in Docker

Status: DECIDED (2026-11-18)

## Context

Before its first commit the repository could only be built on one machine. The build needed
Arch packages (OVMF from `edk2-ovmf`, clang/lld 23 for libc++), a Limine binary branch cloned
unpinned at build time, a committed `std-port/lib/libunwind.a`, crates fetched from crates.io
during `-Zbuild-std`, and two Python/Rust edit scripts (`tools/rustc/patch-vendor.py`,
`xtask/src/stdport.rs` anchors) whose output depended on the state the tree was already in. A
fresh run of `patch-vendor.py` in fact produced a tree cargo refused to parse (a `cfg` key
written as `any(unix, target_os = "rustos")` in a vendored `Cargo.toml`); the compilers in use
had been built from a tree that had accumulated older script states.

## Decisions

### One container build, Docker and git the only host requirements
- `tools/docker/Dockerfile` (BuildKit multi-stage) builds everything from source: host
  clang/lld from rustc's own LLVM, libunwind and libc++ for rust_os, the LLVM cross libraries,
  Limine, OVMF, rustc and cargo for rust_os, the kernel, userland and every image. Entry points:
  `tools/docker/build.sh` (or `docker buildx build ... --target dist --output dist`) and
  `tools/docker/run.sh <xtask command>` (the `dev` image with the repository mounted).
- Stages: `base` (Debian, apt) -> `rust` (stage0 seed) -> `fetch` (all other sources) ->
  `llvm-src`, `host-llvm`, `cxxrt`, `llvm-cross`, `limine`, `ovmf` -> `os` -> `dist` / `dev`.
  Only `base`, `rust` and `fetch` have network access; every later `RUN` is `--network=none`.
- QEMU/KVM tests are not part of the image build (no `/dev/kvm` in BuildKit). They run on the
  host (`cargo xtask test`) or through `run.sh test` with `/dev/kvm` passed in; see
  `docs/BUILD.md`.
- Rejected: Nix/Guix (a second build language for a hobby project), a VM image (opaque), a
  `curl | sh` rustup (not pinned).

### Every input pinned and verified
- `tools/sources.toml` lists each download (url + sha256) or repository (git + commit, plus each
  submodule's commit). `cargo xtask fetch` is the one fetch helper: curl over https, verify,
  rename; cached copies are re-hashed; git pins are checked commit by commit; a mismatch is
  fatal. Before Rust exists the Dockerfile uses `tools/docker/fetch-seed.sh` (sha256sum of the
  same entries), and rustup installs from a `file://` mirror of the pinned files.
- The base image is pinned by digest; Debian packages by exact version from the
  snapshot.debian.org archive taken at the image's creation time.
- rustc's LLVM is used everywhere (host clang/lld too): it comes inside the pinned rustc source
  tarball, so the LLVM pin is that tarball's hash.
- Limine is built from its source release (it bundles its dependencies); OVMF from an edk2
  stable tag with every submodule pinned. `OVMF_CODE`/`OVMF_VARS` env overrides remain.
- `vendor/` holds every crate (workspace, `userstd`, and std's own dependencies for
  `-Zbuild-std`) via source replacement in `.cargo/config.toml`; builds run `--locked --offline`.
- No committed binaries. `libunwind.a` is built (`cargo xtask unwind`, `target/unwind`); its
  LLVM version check now reads `target/unwind/llvm-version`, written from the source.
- The inventory and how each pin was found: `docs/BUILD-INPUTS.md`.

### Upstream changes are patch files
- `patches/<component>/` with a `series`, `*.patch` (`patch -p1`), `SHA256SUMS`
  (`<pristine> <patched> <path>`, checked before and after) and `overlays` (whole project files
  copied in; never over an upstream file). Applied by `cargo xtask patch` (`xtask/src/patches.rs`)
  for `rust-std` (from `stdport::setup`) and `rustc` (from `tools/rustc/prepare.sh`).
- The conversion was checked byte for byte: `patches/rust-std` applied to pristine rust-src gives
  exactly the old anchored-edit output; `patches/rustc` minus `900-fix-cargo-cfg-literal-keys`
  gives exactly `patch-vendor.py`'s output on a fresh tree, and the fix makes cargo accept it.
  The edit logic was then removed (`patch-vendor.py` is no longer in the tree).

### Determinism
- `SOURCE_DATE_EPOCH=1794182400` (2026-11-09T00:00:00Z, the rustc 1.100.0 commit date) in the
  container; `rfstool` and the GPT writer take times and GUIDs from it (GUIDs: a hash of the
  epoch, the image name and a salt), the ustar/fat32/rfs writers already had no clock input.
- Build paths are mapped away: `tools/repro/rustc-wrapper` (`RUSTC_WRAPPER`) adds
  `--remap-path-prefix` for the repository, `CARGO_HOME` and the stage0 sysroot; C/C++ builds use
  `-ffile-prefix-map` (cmake scripts, `rustos-cc`/`rustos-cxx`, xtask's clang calls).
- Cache mounts hold only ccache objects and fetched files, both content-addressed/verified, and
  are disabled for the reproducibility check (`CCACHE=0`, `--no-cache`). cargo target
  directories are never cache mounts (cargo does not re-check directory-source crates).
- `dist/SHA256SUMS` covers every artifact. The check is: build twice from scratch, compare.
  First check (2026-11-18): two builds, all 32 `dist/` files byte-identical, rustc/cargo and LLVM
  included (`docs/BUILD.md`, "Reproducibility status").

### Licensing
- The project is MIT (`LICENSE`, "Copyright (c) 2026 rust_os contributors").
- `NOTICE` is generated (`cargo xtask notice`) from `tools/sources.toml`, the lock files and
  `vendor/`, and checked by the Docker build (`notice --check`). Limine (BSD-2-Clause plus
  bundled components) and edk2 (BSD-2-Clause-Patent) were confirmed from their sources.
- OS images carry `LICENSE`/`NOTICE` in `/usr/share/doc/rustos/` and the full license texts of
  everything they contain in `/usr/share/doc/rustos/licenses/` (`xtask/src/licenses.rs`).

## Consequences
- A cold build is long (LLVM twice, rustc, cargo); ccache makes rebuilds of the LLVM stages fast.
- Bumping Rust means: new pins in `tools/sources.toml` (manifest hashes), re-vendoring, rebasing
  `patches/` (fail-fast: the SHA256SUMS name the file whose pristine hash changed).
- The stage0 toolchain remains a prebuilt seed, and the kernel and `no_std` programs link its
  prebuilt `x86_64-unknown-none` `core`. Recorded as open in `docs/BUILD-INPUTS.md`.
