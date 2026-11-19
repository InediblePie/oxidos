#!/bin/bash
# Unpack the pinned rustc source ([rustc-src] in tools/sources.toml, hash-checked by
# `cargo xtask fetch`) into target/rustc-src and apply patches/rustc (ADR 0015).
# Patches cannot be applied twice, so when the patch set changed the tree is unpacked again from
# the tarball, and the compiler build directories are dropped: cargo never re-checks vendored
# (directory-source) crates, so their cached builds would be stale.
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
S=$R/target/rustc-src
STAMP=$(cd "$R" && cat patches/rustc/series patches/rustc/SHA256SUMS patches/rustc/overlays patches/rustc/*.patch \
  tools/rustc/x86_64_unknown_rustos.rs tools/rustc/libc-rustos.rs | sha256sum | cut -d' ' -f1)
if [ "$(cat "$S/.rustos-patches" 2>/dev/null)" = "$STAMP" ]; then
  exit 0
fi
TAR=$(cd "$R" && cargo xtask fetch rustc-src)
rm -rf "${S:?}.tmp"
mkdir -p "$S.tmp"
echo "prepare.sh: unpacking $TAR" >&2
tar xf "$TAR" -C "$S.tmp" --strip-components=1
(cd "$R" && cargo xtask patch rustc "$S.tmp")
echo "$STAMP" > "$S.tmp/.rustos-patches"
rm -rf "${S:?}" "$R/target/rustc-build" "$R/target/cargo-build-rel"
mv "$S.tmp" "$S"
