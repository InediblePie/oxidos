#!/bin/bash
# WebKit's JSCOnly port (WTF, JavaScriptCore, the `jsc` shell) for rust_os, into
# target/webkit/jsc-build (docs/BROWSER.md). Run in the build container, after build-cxx.sh and
# build-icu.sh; `tools/webkit/prepare.sh` unpacks and patches the source first.
set -e
cd "$(dirname "$0")/../.."
R=$PWD
B=$R/target/webkit/${JSC_BUILD:-jsc-build}
ICU=$R/target/webkit/icu-out
# Some of WebKit's generators preprocess with $CC (or /usr/bin/gcc, which the container lacks).
export CC=/usr/local/bin/clang
if [ ! -f "$B/build.ninja" ]; then
  cmake -S target/webkit/src -B "$B" -G Ninja -DCMAKE_TOOLCHAIN_FILE="$R/tools/webkit/rustos.cmake" \
    -DPORT=JSCOnly -DCMAKE_BUILD_TYPE=Release -DENABLE_STATIC_JSC=ON -DUSE_SYSTEM_MALLOC=ON \
    -DENABLE_JIT=ON -DENABLE_DFG_JIT=ON -DENABLE_FTL_JIT=ON -DENABLE_C_LOOP=OFF -DENABLE_WEBASSEMBLY=ON \
    -DENABLE_SAMPLING_PROFILER=OFF -DENABLE_REMOTE_INSPECTOR=OFF -DENABLE_API_TESTS=OFF -DENABLE_TOOLS=OFF \
    -DDEVELOPER_MODE=OFF -DUSE_HEADER_MAPS=OFF -DUSE_THIN_ARCHIVES=OFF -DCMAKE_FIND_ROOT_PATH="$ICU" -DICU_ROOT="$ICU" "$@"
fi
ninja -C "$B" -k "${KEEP_GOING:-1}" -j"${JOBS:-7}" jsc
