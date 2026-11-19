#!/bin/bash
# Build the host (x86_64 Linux) LLVM tools from the pinned LLVM source (ADR 0015): clang, lld and the
# binutils replacements every C/C++/assembly step of the build uses (rlibc's C tests, libunwind,
# libc++, the LLVM cross build, rustc's C++ shims, Limine), plus llvm-tblgen/llvm-min-tblgen for
# the cross build (tools/llvm/build.sh HOST_TBLGEN_DIR = BUILD_DIR/bin).
# Usage: tools/llvm/build-host.sh LLVM_SRC BUILD_DIR    (the tools end up in BUILD_DIR/bin)
# JOBS=N limits parallel compiles (clang objects need ~1 GB each with gcc).
# Needs: cmake, ninja, a C++17 host compiler (CC/CXX, default gcc/g++), python3.
# Same LLVM as rustc's on purpose: libc++ 23 supports only recent clang releases, and one LLVM
# version everywhere keeps object files and bitcode compatible.
set -e
SRC=$(realpath "$1"); BUILD=$2
cmake -S "$SRC/llvm" -B "$BUILD" -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_C_COMPILER="${CC:-gcc}" -DCMAKE_CXX_COMPILER="${CXX:-g++}" \
  ${CMAKE_LAUNCHER:+-DCMAKE_C_COMPILER_LAUNCHER=$CMAKE_LAUNCHER -DCMAKE_CXX_COMPILER_LAUNCHER=$CMAKE_LAUNCHER} \
  -DLLVM_ENABLE_PROJECTS="clang;lld" -DLLVM_TARGETS_TO_BUILD=X86 \
  -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_DOCS=OFF \
  -DCLANG_INCLUDE_TESTS=OFF -DCLANG_INCLUDE_DOCS=OFF -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_BINDINGS=OFF \
  -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF -DLLVM_ENABLE_TERMINFO=OFF \
  -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_LIBPFM=OFF -DLLVM_ENABLE_CURL=OFF -DLLVM_ENABLE_HTTPLIB=OFF \
  -DLLVM_ENABLE_FFI=OFF -DLLVM_ENABLE_Z3_SOLVER=OFF -DLLVM_PARALLEL_LINK_JOBS="${LINK_JOBS:-2}" \
  -DCLANG_DEFAULT_LINKER=lld \
  "-DCMAKE_C_FLAGS=-ffile-prefix-map=$SRC=/llvm-project" "-DCMAKE_CXX_FLAGS=-ffile-prefix-map=$SRC=/llvm-project"
ninja -C "$BUILD" ${JOBS:+-j"$JOBS"} clang lld llvm-tblgen llvm-min-tblgen clang-tblgen \
  llvm-ar llvm-ranlib llvm-nm llvm-objcopy llvm-objdump llvm-readelf llvm-strip llvm-size llvm-config
# The usual tool names (strip/objcopy/ar ... are links made by the llvm-objcopy/llvm-ar targets).
cd "$BUILD/bin"
for t in ar ranlib nm objcopy objdump readelf strip size; do
  [ -e "llvm-$t" ] || { echo "build-host.sh: llvm-$t missing" >&2; exit 1; }
done
[ -e ld.lld ] || ln -sf lld ld.lld
[ -e clang++ ] || ln -sf clang clang++
echo "host LLVM tools in $BUILD/bin"
