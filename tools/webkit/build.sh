#!/bin/bash
# Everything from the pinned sources to target/webkit (`jsc`, the libraries, the browser; docs/BROWSER.md). Run on the host; the
# compiling happens in the rustos-webkit container. JOBS (default 7) limits parallel compiles.
set -e
cd "$(dirname "$0")/../.."
tools/webkit/prepare.sh
tools/llvm/src.sh >/dev/null
cargo xtask std-build >/dev/null # libc.a, crt1.o
docker image inspect rustos-webkit >/dev/null 2>&1 || tools/webkit/run.sh --image
[ -f target/webkit/cxx/lib/libc++.a ] || tools/webkit/run.sh tools/webkit/build-cxx.sh
[ -f target/webkit/icu-out/lib/libicuuc.a ] || tools/webkit/run.sh tools/webkit/build-icu.sh
tools/webkit/run.sh tools/webkit/build-jsc.sh
[ -f target/webkit/deps/lib/libcairo.a ] && [ -f target/webkit/deps-test ] || tools/webkit/run.sh tools/webkit/build-deps.sh
[ -f target/webkit/deps/lib/libavcodec.a ] || tools/webkit/run.sh tools/webkit/build-ffmpeg.sh
tools/webkit/run.sh llvm-strip -o target/webkit/jsc target/webkit/jsc-build/bin/jsc
tools/webkit/run.sh tools/webkit/build-webkit.sh browser renderpage
tools/webkit/run.sh llvm-strip -o target/webkit/browser target/webkit/webkit-build/bin/browser
echo "built target/webkit/jsc and target/webkit/browser (images include it, see docs/BROWSER.md)"
