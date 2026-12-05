#!/bin/bash
# Cross-build LLVM (static libraries only, X86 target) for rust_os, M18d-4.
# Usage: tools/llvm/build.sh LLVM_SRC BUILD_DIR HOST_TBLGEN_DIR CXXRT_DIR [ninja targets...]
#   LLVM_SRC          llvm-project checkout at the tag matching rustc's LLVM (needs `llvm/` too)
#   HOST_TBLGEN_DIR   bin dir with native llvm-tblgen + llvm-min-tblgen (build them once from the
#                     same source with the host compiler: ninja llvm-tblgen llvm-min-tblgen)
#   CXXRT_DIR         output of tools/cxxrt/build.sh (include/c++/v1, lib/libc++.a)
# Needs: cmake (Debian's, or target/tools-venv, see tools/cxxrt/build.sh), ninja, clang (tools/llvm/build-host.sh). See docs/SELFHOST.md (18d-4) for status and the libc gaps found.
set -e
SRC=$(realpath "$1"); BUILD=$2; TBLGEN=$(realpath "$3"); RT=$(realpath "$4"); shift 4
R=$(cd "$(dirname "$0")/../.." && pwd)
PATH=$R/target/tools-venv/bin:$PATH
T=x86_64-unknown-none-elf
# No build-machine paths in the libraries (__FILE__, debug info): ADR 0015.
MAP="-ffile-prefix-map=$SRC=/llvm-project -ffile-prefix-map=$R=/rust_os -ffile-prefix-map=$(realpath -m "$BUILD")=/build"
FLAGS="-ffreestanding -fPIC -nostdlibinc -isystem $R/programs/runtime/rlibc/include $MAP"
CXXFLAGS="-ffreestanding -fPIC -nostdlibinc -nostdinc++ -isystem $RT/include/c++/v1 -isystem $R/programs/runtime/rlibc/include -fno-exceptions -fno-rtti $MAP"
# CMAKE_LAUNCHER=ccache: a compiler cache (content-hashed, so it never changes the output).
cmake -S "$SRC/llvm" -B "$BUILD" -G Ninja -DCMAKE_TOOLCHAIN_FILE="$R/tools/llvm/rustos.cmake" \
  ${CMAKE_LAUNCHER:+-DCMAKE_C_COMPILER_LAUNCHER=$CMAKE_LAUNCHER -DCMAKE_CXX_COMPILER_LAUNCHER=$CMAKE_LAUNCHER} \
  -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
  -DCMAKE_C_COMPILER_TARGET=$T -DCMAKE_CXX_COMPILER_TARGET=$T -DCMAKE_ASM_COMPILER_TARGET=$T \
  -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY -DCMAKE_BUILD_TYPE=Release \
  "-DCMAKE_C_FLAGS=$FLAGS" "-DCMAKE_CXX_FLAGS=$CXXFLAGS" \
  -DLLVM_NATIVE_TOOL_DIR="$TBLGEN" -DLLVM_TABLEGEN="$TBLGEN/llvm-tblgen" \
  -DLLVM_HOST_TRIPLE=$T -DLLVM_DEFAULT_TARGET_TRIPLE=x86_64-unknown-rustos \
  -DLLVM_TARGETS_TO_BUILD=X86 -DLLVM_BUILD_TOOLS=OFF -DLLVM_INCLUDE_TOOLS=OFF \
  -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_DOCS=OFF \
  -DLLVM_INCLUDE_UTILS=OFF -DLLVM_ENABLE_PLUGINS=OFF -DLLVM_ENABLE_BACKTRACES=OFF \
  -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF -DLLVM_ENABLE_TERMINFO=OFF \
  -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_LIBPFM=OFF -DLLVM_ENABLE_THREADS=ON \
  -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_PIC=ON -DLLVM_ENABLE_WARNINGS=OFF \
  -DLLVM_ENABLE_BINDINGS=OFF -DLLVM_ENABLE_OCAMLDOC=OFF -DLLVM_ENABLE_Z3_SOLVER=OFF \
  -DCMAKE_THREAD_LIBS_INIT= -DCMAKE_HAVE_LIBC_PTHREAD=ON -DCMAKE_USE_PTHREADS_INIT=ON -DCMAKE_HAVE_THREADS_LIBRARY= -DHAVE_LIBRT=OFF -DHAVE_LIBDL=OFF -DHAVE_CXX_ATOMICS_WITHOUT_LIB=ON -DHAVE_CXX_ATOMICS64_WITHOUT_LIB=ON -DHAVE_CXX_ATOMICS_WITH_LIB=OFF -DHAVE_CXX_ATOMICS64_WITH_LIB=OFF -DLLVM_COMPILER_CHECKED=ON -DLLVM_ENABLE_CURL=OFF -DLLVM_ENABLE_HTTPLIB=OFF -DLLVM_ENABLE_FFI=OFF
if [ $# -eq 0 ]; then
  # every static library (the cross-built llvm-tblgen cannot link here and is not needed)
  set -- $(ninja -C "$BUILD" -t targets all | sed -n 's|^\(lib/lib[A-Za-z0-9_+]*\.a\): .*|\1|p')
fi
ninja -C "$BUILD" ${JOBS:+-j"$JOBS"} -k 0 "$@"
