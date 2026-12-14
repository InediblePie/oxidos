#!/bin/bash
# Cross-build LLVM's C++ runtime (libunwind, libc++abi, libc++) for rust_os against rlibc (M18d-1).
# Usage: tools/cxxrt/build.sh LLVM_SRC BUILD_DIR OUT_DIR [libunwind|all]
#   LLVM_SRC  the LLVM rustc uses (`rustc -vV | grep LLVM`): tools/llvm/src.sh unpacks the pinned
#             one (rust-lang/llvm-project from the rustc source tarball) into target/llvm/src
#   OUT_DIR   install prefix: lib/{libunwind.a,libc++.a,libc++abi.a}, include/c++/v1, and
#             `llvm-version` (read from LLVM_SRC; xtask checks it against rustc's LLVM)
#   The unwinder of the std port is `tools/cxxrt/build.sh "$(tools/llvm/src.sh)" target/unwind-build
#   target/unwind libunwind` (`cargo xtask unwind`; std-port/lib/README.md).
# Needs: cmake (Debian's, or `python3 -m venv target/tools-venv && target/tools-venv/bin/pip install
# cmake`), ninja, clang (tools/llvm/build-host.sh builds the pinned one), llvm-objcopy or objcopy.
#
# There is exactly ONE unwinder per program: libunwind.a is never merged into libc++abi/libc++
# (LIBCXXABI_ENABLE_STATIC_UNWINDER=OFF). C++ programs link `-lc++ -lunwind`; Rust programs use
# std's unwinder, which is this same libunwind.a (target/unwind, see std-port/lib/README.md), so a Rust program with C++ in it (rustc + LLVM) has one copy.
# libunwind is built thread-safe (pthread_rwlock from rlibc, or std's shim in pure-Rust programs).
# RUSTOS_CXX_FILESYSTEM=ON adds std::filesystem (the WebKit build wants it).
# libc++ embeds libc++abi (LIBCXX_ENABLE_STATIC_ABI_LIBRARY). Localization is ON (LLVM needs
# <sstream>, std::wstring, random_device) in libc++'s 'llvm-libc' mode: it needs only
# newlocale/uselocale/setlocale/localeconv from the C library (rlibc/src/misc.rs), C locale only.
set -e
SRC=$(realpath "$1"); BUILD=$2; OUT=$(realpath -m "$3"); WHAT=${4:-libunwind}
R=$(cd "$(dirname "$0")/../.." && pwd)
PATH=$R/target/tools-venv/bin:$PATH
T=x86_64-unknown-none-elf
# No build-machine paths in the objects (__FILE__ in libc++'s assertions, debug info): ADR 0015.
MAP="-ffile-prefix-map=$SRC=/llvm-project -ffile-prefix-map=$R=/rust_os -ffile-prefix-map=$(realpath -m "$BUILD")=/build"
FLAGS="-ffreestanding -fPIC -nostdlibinc -isystem $R/programs/runtime/rlibc/include $MAP"
COMMON=(-G Ninja -DCMAKE_SYSTEM_NAME=Generic -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++
  -DCMAKE_C_COMPILER_TARGET=$T -DCMAKE_CXX_COMPILER_TARGET=$T -DCMAKE_ASM_COMPILER_TARGET=$T
  -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY -DCMAKE_BUILD_TYPE=Release -DLLVM_INCLUDE_TESTS=OFF
  "-DCMAKE_C_FLAGS=$FLAGS" "-DCMAKE_CXX_FLAGS=$FLAGS ${RUSTOS_CXX_EXTRA:-}" "-DCMAKE_INSTALL_PREFIX=$OUT"
  -DLIBUNWIND_ENABLE_SHARED=OFF -DLIBUNWIND_ENABLE_THREADS=ON -DLIBUNWIND_USE_COMPILER_RT=OFF -DLIBUNWIND_INCLUDE_TESTS=OFF)
if [ "$WHAT" = libunwind ]; then
  cmake -S "$SRC/runtimes" -B "$BUILD" -DLLVM_ENABLE_RUNTIMES=libunwind "${COMMON[@]}"
else
  cmake -S "$SRC/runtimes" -B "$BUILD" -DLLVM_ENABLE_RUNTIMES="libunwind;libcxxabi;libcxx" "${COMMON[@]}" \
    -DLIBCXXABI_ENABLE_SHARED=OFF -DLIBCXXABI_ENABLE_THREADS=ON -DLIBCXXABI_USE_LLVM_UNWINDER=ON \
    -DLIBCXXABI_USE_COMPILER_RT=OFF -DLIBCXXABI_INCLUDE_TESTS=OFF -DLIBCXXABI_ENABLE_STATIC_UNWINDER=OFF \
    -DLIBCXX_ENABLE_SHARED=OFF -DRUNTIMES_USE_LIBC=llvm-libc -DLIBCXX_ENABLE_LOCALIZATION=ON -DLIBCXX_ENABLE_WIDE_CHARACTERS=ON \
    -DLIBCXX_ENABLE_FILESYSTEM=${RUSTOS_CXX_FILESYSTEM:-OFF} -DLIBCXX_ENABLE_RANDOM_DEVICE=ON -DLIBCXX_ENABLE_TIME_ZONE_DATABASE=OFF \
    -DLIBCXX_ENABLE_THREADS=ON -DLIBCXX_HAS_PTHREAD_API=ON -DLIBCXX_USE_COMPILER_RT=OFF \
    -DLIBCXX_INCLUDE_TESTS=OFF -DLIBCXX_INCLUDE_BENCHMARKS=OFF -DLIBCXX_CXX_ABI=libcxxabi \
    -DLIBCXX_ENABLE_STATIC_ABI_LIBRARY=ON -DLIBCXX_ENABLE_EXCEPTIONS=ON -DLIBCXX_ENABLE_RTTI=ON
fi
ninja -C "$BUILD" ${JOBS:+-j"$JOBS"}
cmake --install "$BUILD" > /dev/null
# Dependent-library notes (`.deplibs`, from `#pragma comment(lib, ...)`) would make linkers look
# for host libraries such as libpthread; rust_os has none. Debug info is not shipped.
OBJCOPY=$(command -v llvm-objcopy || command -v objcopy)
for a in "$OUT"/lib/*.a; do
  "$OBJCOPY" --remove-section .deplibs --strip-debug "$a"
done
# The LLVM version of the source (xtask refuses an unwinder whose version is not rustc's LLVM).
V=$SRC/cmake/Modules/LLVMVersion.cmake
ver() { sed -n "s/^ *set(LLVM_VERSION_$1 \([0-9]*\))/\1/p" "$V" | head -1; }
echo "$(ver MAJOR).$(ver MINOR).$(ver PATCH)" > "$OUT/llvm-version"
echo "installed into $OUT (LLVM $(cat "$OUT/llvm-version"))"
