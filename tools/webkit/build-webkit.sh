#!/bin/bash
# WebKit's RustOS port for rust_os, into target/webkit/webkit-build
# (docs/BROWSER.md). Run in the build container, after build-cxx.sh, build-icu.sh and
# build-deps.sh; `tools/webkit/prepare.sh` unpacks and patches the source first.
#   build-webkit.sh [NINJA TARGET...]   default: WebCore
set -e
cd "$(dirname "$0")/../.."
R=$PWD
B=$R/target/webkit/webkit-build
ICU=$R/target/webkit/icu-out
DEPS=$R/target/webkit/deps
export CC=/usr/local/bin/clang
# The find modules ask pkg-config first; only our libraries may answer.
export PKG_CONFIG_LIBDIR=$DEPS/lib/pkgconfig PKG_CONFIG_PATH=
WEBKIT=${ENABLE_WEBKIT:-ON}
if [ ! -f "$B/build.ninja" ] || ! grep -qs "^ENABLE_WEBKIT:[A-Z]*=$WEBKIT$" "$B/CMakeCache.txt"; then
  cmake -S target/webkit/src -B "$B" -G Ninja -DCMAKE_TOOLCHAIN_FILE="$R/tools/webkit/rustos.cmake" \
    -DPORT=RustOS -DCMAKE_BUILD_TYPE=Release -DENABLE_WEBKIT="$WEBKIT" -DENABLE_TOOLS=OFF \
    -DUSE_SYSTEM_MALLOC=ON -DDEVELOPER_MODE=OFF -DENABLE_API_TESTS=OFF -DUSE_HEADER_MAPS=OFF -DUSE_THIN_ARCHIVES=OFF \
    -DCMAKE_PREFIX_PATH="$DEPS;$ICU" -DCMAKE_PREFIX_PATH_RUSTOS="$DEPS" -DCMAKE_FIND_ROOT_PATH="$DEPS;$ICU" -DICU_ROOT="$ICU"
fi
[ $# -gt 0 ] || set -- WebCore
ninja -C "$B" -k "${KEEP_GOING:-1}" -j"${JOBS:-7}" "$@"
