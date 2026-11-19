#!/bin/bash
# `cargo check` of cargo for the rustos target (M18e survey); prints the distinct errors and the tail.
# Same environment as tools/rustc/build-cargo.sh. Log: target/cargo-check.log.
R=$(cd "$(dirname "$0")/../.." && pwd)
"$R/tools/rustc/prepare.sh" || exit 1
(cd "$R" && cargo xtask std-setup >/dev/null) || exit 1
export RUSTC_BOOTSTRAP=1 __CARGO_TESTS_ONLY_SRC_ROOT=$R/target/rustos-std/library
export CC_x86_64_unknown_rustos=$R/tools/rustc/rustos-cc AR_x86_64_unknown_rustos=ar CFLAGS_x86_64_unknown_rustos=""
export LIBZ_SYS_STATIC=1
export RUSTFLAGS="-L native=${RUSTOS_UNWIND_DIR:-$R/target/unwind}/lib"
LOG=$R/target/cargo-check.log
cd "$R/target/rustc-src/src/tools/cargo"
CARGO_TARGET_DIR=$R/target/cargo-build cargo check --offline --keep-going "$@" -Zbuild-std=std,panic_unwind -Zbuild-std-features=compiler-builtins-mem,panic-unwind -Zjson-target-spec --target "$R/std-port/x86_64-unknown-rustos.json" > "$LOG" 2>&1
grep -E "^error" "$LOG" | sort | uniq -c | sort -rn | head -30
tail -2 "$LOG" | cut -c1-200
