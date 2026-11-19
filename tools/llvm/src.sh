#!/bin/bash
# The LLVM source for every LLVM build here (host clang/lld, libunwind/libc++, the cross build):
# src/llvm-project of the pinned rustc source tarball ([rustc-src] in tools/sources.toml), i.e.
# rust-lang/llvm-project at the commit rustc 1.100.0 is built with (LLVM 23.1.5). ADR 0015.
# Unpacks it into target/llvm/src (prints the path). An existing target/llvm/src that did not come
# from here is used as it is, with a warning (delete it to switch to the pinned source).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
D=$R/target/llvm/src
WANT=$(cd "$R" && awk '/^\[rustc-src\]/{f=1;next} /^\[/{f=0} f&&/^sha256 =/{gsub(/"/,"",$3); print $3}' tools/sources.toml)
if [ -d "$D" ]; then
  if [ "$(cat "$D/.rustos-source" 2>/dev/null)" != "$WANT" ]; then
    echo "src.sh: warning: $D is not the pinned LLVM source (rustc-src $WANT); delete it to unpack that one" >&2
  fi
  echo "$D"
  exit 0
fi
TAR=$(cd "$R" && cargo xtask fetch rustc-src)
mkdir -p "$D.tmp"
echo "src.sh: unpacking src/llvm-project from $TAR" >&2
tar xf "$TAR" -C "$D.tmp" --strip-components=3 --wildcards '*/src/llvm-project/*'
echo "$WANT" > "$D.tmp/.rustos-source"
mv "$D.tmp" "$D"
echo "$D"
