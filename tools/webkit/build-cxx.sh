#!/bin/bash
# libc++ for the WebKit port: tools/cxxrt/build.sh with std::filesystem, into target/webkit/cxx.
# Run in the build container (tools/webkit/run.sh tools/webkit/build-cxx.sh); needs
# tools/llvm/src.sh run first, and rlibc's headers.
set -e
cd "$(dirname "$0")/../.."
[ -d target/llvm/src ] || { echo "run tools/llvm/src.sh first" >&2; exit 1; }
# std::filesystem::remove_all: the variant that needs no openat()/fdopendir().
RUSTOS_CXX_FILESYSTEM=ON RUSTOS_CXX_EXTRA=-DREMOVE_ALL_USE_DIRECTORY_ITERATOR \
  exec bash tools/cxxrt/build.sh target/llvm/src target/webkit/cxx-build target/webkit/cxx all
