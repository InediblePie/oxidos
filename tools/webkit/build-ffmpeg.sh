#!/bin/bash
# FFmpeg's decoding libraries for rust_os, as static libraries in target/webkit/deps
# (docs/BROWSER.md): the codecs web video and audio come in, the containers they come in, scaling
# and colour conversion (swscale) and resampling (swresample). No encoders, no programs, no
# network code, and only the LGPL parts. Run in the build container after build-cxx.sh;
# `tools/webkit/prepare.sh` unpacks the source.
set -e
cd "$(dirname "$0")/../.."
R=$PWD
SRC=$R/target/webkit/deps-src/ffmpeg
B=$R/target/webkit/deps-src/build-ffmpeg
OUT=$R/target/webkit/deps
mkdir -p "$B" "$OUT"
cd "$B"
# AV1 is left out: FFmpeg has no software decoder of its own for it, so sites are told it is not
# supported and send VP9 or H.264. The x86 assembly picks SSE, AVX or AVX2 when the program runs.
[ -f ffbuild/config.mak ] || "$SRC/configure" --prefix="$OUT" --enable-cross-compile \
  --target-os=none --arch=x86_64 --x86asmexe=nasm \
  --cc="$R/tools/webkit/rustos-cc" --host-cc=clang --ar=llvm-ar --ranlib=llvm-ranlib --nm=llvm-nm --strip=llvm-strip \
  --enable-pic --enable-static --disable-shared --enable-pthreads \
  --disable-programs --disable-doc --disable-debug --disable-autodetect --disable-network \
  --disable-avdevice --disable-avfilter --disable-everything \
  --enable-decoder=h264,vp8,vp9,aac,opus,vorbis,mp3,flac,pcm_s16le \
  --enable-demuxer=mov,matroska,mp3,ogg,wav,aac,flac \
  --enable-parser=h264,vp8,vp9,aac,opus,vorbis,mpegaudio,flac \
  --enable-bsf=vp9_superframe_split,h264_mp4toannexb \
  --enable-protocol=file \
  --extra-cflags="-ffunction-sections -fdata-sections"
make -j"${JOBS:-7}"
make install >/dev/null
