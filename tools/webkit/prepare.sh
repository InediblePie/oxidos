#!/bin/bash
# Unpack the pinned sources for the browser build into target/webkit: WebKit with patches/webkit
# applied (target/webkit/src) and ICU (target/webkit/icu). Runs on the host (docs/BROWSER.md).
# Patches cannot be applied twice, so when the patch set changes the WebKit tree is unpacked again
# (edits made in target/webkit/src are lost: turn them into patches first, see the doc).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
W=$R/target/webkit
mkdir -p "$W"
STAMP=$(cd "$R" && { sed -n '/^\[webkit\]/,/^$/p' tools/sources.toml; cat patches/webkit/series patches/webkit/SHA256SUMS patches/webkit/overlays patches/webkit/*.patch
  find tools/webkit/port -type f | LC_ALL=C sort | xargs cat; } | sha256sum | cut -d' ' -f1)
# save-patches.sh: the tree already holds what the patch set says.
if [ "${1:-}" = --stamp ]; then echo "$STAMP" > "$W/src/.rustos-patches"; exit; fi
if [ "$(cat "$W/src/.rustos-patches" 2>/dev/null)" != "$STAMP" ]; then
  GIT=$(cd "$R" && cargo xtask fetch webkit)
  rm -rf "$W/src.tmp" && mkdir -p "$W/src.tmp"
  echo "prepare.sh: copying $GIT" >&2
  tar c -C "$GIT" --exclude=.git . | tar x -C "$W/src.tmp"
  (cd "$R" && cargo xtask patch webkit "$W/src.tmp")
  echo "$STAMP" > "$W/src.tmp/.rustos-patches"
  rm -rf "$W/src" "$W/jsc-build"
  mv "$W/src.tmp" "$W/src"
fi
if [ ! -d "$W/icu" ]; then
  TAR=$(cd "$R" && cargo xtask fetch icu)
  tar xf "$TAR" -C "$W"
fi
# The libraries WebCore needs (build-deps.sh), one directory each, without the version in the name.
for dep in zlib libpng libjpeg-turbo libwebp freetype harfbuzz libxml2 sqlite \
    openssl curl nghttp2 brotli libpsl pixman cairo fontconfig ffmpeg; do
  [ -d "$W/deps-src/$dep" ] && continue
  SRC=$(cd "$R" && cargo xtask fetch "$dep")
  rm -rf "$W/deps-src/$dep.tmp" && mkdir -p "$W/deps-src/$dep.tmp"
  if [ -d "$SRC" ]; then # a git checkout
    tar c -C "$SRC" --exclude=.git . | tar x -C "$W/deps-src/$dep.tmp"
  else
    tar xf "$SRC" -C "$W/deps-src/$dep.tmp" --strip-components=1
  fi
  mv "$W/deps-src/$dep.tmp" "$W/deps-src/$dep"
done
