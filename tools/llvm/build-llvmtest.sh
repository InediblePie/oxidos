#!/bin/bash
# Build the on-target LLVM smoke test (user/llvmtest) -> target/llvmtest (~40 MiB, static-PIE).
# Needs the artifacts of tools/cxxrt/build.sh (target/llvm/cxxrt) and tools/llvm/build.sh
# (target/llvm/cross, target/llvm/src) and `cargo build -p rld`; libc.a comes from `cargo xtask toolchain`.
set -e
cd "$(dirname "$0")/../.."
L=${RUSTOS_LLVM_DIR:-target/llvm}
LIBC=${LIBC:-target/toolchain/lib/libc.a}; CRT=${CRT:-target/toolchain/lib/crt1.o}
CXX=(clang++ --target=x86_64-unknown-none-elf -std=c++17 -O1 -fPIE -fno-exceptions -fno-rtti -nostdinc++ -nostdlibinc
  -isystem $L/cxxrt/include/c++/v1 -isystem programs/runtime/rlibc/include -I $L/src/llvm/include -I $L/cross/include -w)
"${CXX[@]}" -c user/llvmtest/llvmtest.cpp -o target/llvmtest.o
cargo build -q -p rld
target/debug/rld -o target/llvmtest -L $L/cross/lib -L $L/cxxrt/lib $CRT target/llvmtest.o \
  $L/cross/lib/libLLVM*.a -l:libc++.a -l:libunwind.a $LIBC --gc-sections
ls -la target/llvmtest
