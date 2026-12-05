#!/bin/bash
# Build cargo for rustos (M18e) -> prints the path of the static-PIE `cargo`.
# Needs what tools/rustc/build.sh needs (the patched source in target/rustc-src, made by
# tools/rustc/prepare.sh; `cargo xtask toolchain`, `cargo build -p rld`). The network C libraries are not built (no sockets yet); tools/rustc/netstubs.c
# supplies the symbols the Rust -sys crates declare, all failing at runtime.
set -e
R=$(cd "$(dirname "$0")/../.." && pwd); S=$R/target/rustc-src; B=$R/target/cargo-build-rel
U=${RUSTOS_UNWIND_DIR:-$R/target/unwind}/lib
$R/tools/rustc/prepare.sh
cargo xtask std-setup >/dev/null
LIBC=$R/target/user-so/rlibc/x86_64-unknown-rustos/release/libc.a
clang --target=x86_64-unknown-none-elf -O1 -fPIE -nostdlibinc -isystem $R/programs/runtime/rlibc/include -w -c $R/tools/rustc/netstubs.c -o $R/target/netstubs.o
export RUSTC_BOOTSTRAP=1 __CARGO_TESTS_ONLY_SRC_ROOT=$R/target/rustos-std/library
export CC_x86_64_unknown_rustos=$R/tools/rustc/rustos-cc AR_x86_64_unknown_rustos=ar CFLAGS_x86_64_unknown_rustos=""
export LIBZ_SYS_STATIC=1
export RUSTFLAGS="-L native=$U -C linker=$R/target/debug/rld -C link-arg=--dynamic-linker=/lib/ld-rustos.so -C link-arg=-L$R/target/user-dyn/lib -C link-arg=-l:ld-rustos.so -C link-arg=$R/target/netstubs.o -C link-arg=$LIBC"
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_OPT_LEVEL=2
cd $S/src/tools/cargo
CARGO_TARGET_DIR=$B cargo build --release --offline --bin cargo -Zbuild-std=std,panic_unwind \
  -Zbuild-std-features=compiler-builtins-mem,panic-unwind -Zjson-target-spec --target $R/std-port/x86_64-unknown-rustos.json >&2
# The std (and syscall ABI) cargo was built against; see tools/rustc/build.sh.
cp $R/target/rustos-std/stamp $B/x86_64-unknown-rustos/release/cargo.std-stamp
echo $B/x86_64-unknown-rustos/release/cargo
