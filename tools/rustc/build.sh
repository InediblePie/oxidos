#!/bin/bash
# Build rustc for rustos (M18d-5) -> prints the path of the static-PIE `rustc_main`.
# Needs: target/llvm/{src,cross,cxxrt} (docs/SELFHOST.md 18d-4), target/unwind (libunwind.a),
# `cargo xtask toolchain` (libc.a, patched std), `cargo build -p rld`. The source is the pinned
# rustc tarball with patches/rustc applied (tools/rustc/prepare.sh; ADR 0015).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd); S=$R/target/rustc-src; B=$R/target/rustc-build
U=${RUSTOS_UNWIND_DIR:-$R/target/unwind}/lib
$R/tools/rustc/prepare.sh
cargo xtask std-setup >/dev/null
LIBC=$R/target/user-so/rlibc/x86_64-unknown-rustos/release/libc.a
export RUSTC_BOOTSTRAP=1 __CARGO_TESTS_ONLY_SRC_ROOT=$R/target/rustos-std/library
export CFG_RELEASE=1.100.0 CFG_RELEASE_CHANNEL=stable CFG_VERSION="1.100.0 (0ef1bc386 2026-11-09)" CFG_VER_DATE=2026-11-09 CFG_VER_HASH=0ef1bc386059596dada8fb65b50425aab2ea637a
export CFG_DEFAULT_CODEGEN_BACKEND=llvm
export CFG_COMPILER_HOST_TRIPLE=x86_64-unknown-rustos CFG_LIBDIR_RELATIVE=lib RUSTC_INSTALL_BINDIR=bin
export LLVM_CONFIG=$R/tools/rustc/llvm-config REAL_LIBRARY_PATH_VAR=LD_LIBRARY_PATH
export CXX_x86_64_unknown_rustos=$R/tools/rustc/rustos-cxx CC_x86_64_unknown_rustos=$R/tools/rustc/rustos-cc AR_x86_64_unknown_rustos=ar
export LLVM_USE_LIBCXX=1 LLVM_STATIC_STDCPP=${RUSTOS_LLVM_DIR:-$R/target/llvm}/cxxrt/lib/libc++.a
# rld links: the C library (libc.a) for the LLVM objects, and the interpreter (ld-rustos.so) for
# dlopen: rustc is a dynamic executable so that it can load proc-macro crates. One unwinder:
# std's libunwind (libc++ is built without its own copy, tools/cxxrt/build.sh).
export RUSTFLAGS="-L native=$U -C linker=$R/target/debug/rld -C link-arg=--dynamic-linker=/lib/ld-rustos.so -C link-arg=-L$R/target/user-dyn/lib -C link-arg=-l:ld-rustos.so -C link-arg=$LIBC"
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_OPT_LEVEL=2
cd $S
CARGO_TARGET_DIR=$B cargo build --release --offline -p rustc-main --features llvm -Zbuild-std=std,panic_unwind \
  -Zbuild-std-features=compiler-builtins-mem,panic-unwind -Zjson-target-spec --target $R/std-port/x86_64-unknown-rustos.json >&2
BIN=$(ls -t $B/x86_64-unknown-rustos/release/build/rustc-main/*/out/rustc_main | head -1)
# The std (and so the syscall ABI) this rustc was built against; xtask refuses to install a
# compiler whose std is older than the current one (it would pass the kernel wrong structures).
cp $R/target/rustos-std/stamp $BIN.std-stamp
echo $BIN
