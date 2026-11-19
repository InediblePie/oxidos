#!/bin/bash
# Build Limine's x86-64 UEFI loader (BOOTX64.EFI) from the pinned source release ([limine] in
# tools/sources.toml, hash-checked by `cargo xtask fetch`), with Limine's own build system:
# `./configure --enable-uefi-x86-64` then `make` (INSTALL.md of the release). ADR 0015.
# Usage: tools/limine/build.sh [OUT_DIR]   (default target/limine-uefi; writes OUT_DIR/BOOTX64.EFI and
#        OUT_DIR/licenses/ with Limine's and its bundled components' license texts)
# Needs: make, nasm, clang + lld + llvm-objcopy/objdump/readelf (tools/llvm/build-host.sh).
# The release tarball already contains what ./bootstrap would download (no git, no network here).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(realpath -m "${1:-$R/target/limine-uefi}")
# LIMINE_TARBALL: a copy already verified by `cargo xtask fetch limine` (the Docker build).
TAR=${LIMINE_TARBALL:-$(cd "$R" && cargo xtask fetch limine)}
# The linker: ld.lld from PATH (tools/llvm/build-host.sh's in Docker), else the one the pinned
# Rust toolchain ships (llvm-tools: gcc-ld/ld.lld runs rust-lld as ld.lld).
[ -d "$R/target/llvm/host/bin" ] && [ -e "$R/target/llvm/host/bin/ld.lld" ] && PATH=$R/target/llvm/host/bin:$PATH
LD=ld.lld
if ! command -v ld.lld >/dev/null; then
  LD=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld
  [ -x "$LD" ] || { echo "limine/build.sh: no ld.lld (install lld, or run tools/llvm/build-host.sh)" >&2; exit 1; }
fi
B=$R/target/limine-build
rm -rf "${B:?}"
mkdir -p "$B/src"
tar xf "$TAR" -C "$B/src" --strip-components=1
cd "$B/src"
# Limine's makefiles honour SOURCE_DATE_EPOCH from its `timestamps` file; the build directory
# path is mapped away so the output does not depend on where it was built.
# TOOLCHAIN_FOR_TARGET unset = clang + llvm-objcopy/objdump/readelf (Limine's configure default).
./configure --enable-uefi-x86-64 LD_FOR_TARGET="$LD" \
  CFLAGS_FOR_TARGET="-O2 -pipe -ffile-prefix-map=$B/src=/limine" >&2
make -j"$(nproc)" >&2
mkdir -p "$OUT/licenses"
cp bin/BOOTX64.EFI "$OUT/BOOTX64.EFI"
cp COPYING "$OUT/licenses/COPYING"
cp 3RDPARTY.md "$OUT/licenses/3RDPARTY.md"
cp -r LICENSES "$OUT/licenses/LICENSES"
for d in flanterm freestnd-c-hdrs limine-protocol picoefi; do
  for f in LICENSE COPYING; do
    [ -f "$d/$f" ] && cp "$d/$f" "$OUT/licenses/$d-$f"
  done
done
cat version > "$OUT/version"
echo "$OUT/BOOTX64.EFI"
