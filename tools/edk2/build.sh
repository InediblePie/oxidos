#!/bin/bash
# Build the OVMF firmware QEMU boots (OvmfPkgX64) from the pinned edk2 source ([edk2] in
# tools/sources.toml: a stable tag's commit plus its submodules, verified by `cargo xtask fetch`),
# with edk2's own instructions: build BaseTools, `. edksetup.sh`, then
# `build -a X64 -t GCC -p OvmfPkg/OvmfPkgX64.dsc`. ADR 0015.
# Usage: tools/edk2/build.sh [OUT_DIR]   (default target/ovmf: OVMF_CODE.fd, OVMF_VARS.fd, License.txt)
# Needs: gcc, make, nasm, iasl (acpica-tools), uuid-dev, python3.
# The fetched checkout is never modified: the build runs on a copy (edk2 writes into its tree).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(realpath -m "${1:-$R/target/ovmf}")
# EDK2_SRC: a checkout already verified by `cargo xtask fetch edk2` (the Docker build).
SRC=${EDK2_SRC:-$(cd "$R" && cargo xtask fetch edk2)}
W=$R/target/edk2-build
rm -rf "${W:?}"
mkdir -p "$W"
cp -a "$SRC/." "$W/edk2"
cd "$W/edk2"
export PYTHON_COMMAND=python3 WORKSPACE=$W/edk2
make -C BaseTools -j"$(nproc)" >&2
# edksetup.sh reads unset variables and its own arguments: not under `set -e -u`.
set +e
. ./edksetup.sh BaseTools >&2
set -e
# RELEASE: no debug strings or source paths in the image. The 4 MiB flash layout is the default.
build -a X64 -t GCC -b RELEASE -n "$(nproc)" -p OvmfPkg/OvmfPkgX64.dsc >&2
FV=$W/edk2/Build/OvmfX64/RELEASE_GCC/FV
mkdir -p "$OUT"
cp "$FV/OVMF_CODE.fd" "$FV/OVMF_VARS.fd" "$OUT/"
cp License.txt "$OUT/License.txt"
# The license files of edk2's submodules (some are compiled into the firmware: dist/firmware).
rm -rf "$OUT/licenses"
git -C "$SRC" config -f .gitmodules --get-regexp 'submodule\..*\.path' | while read -r _ p; do
  [ -d "$SRC/$p" ] || continue
  for f in "$SRC/$p"/*; do
    case $(basename "$f" | tr A-Z a-z) in
      licen[cs]e*|copying*|copyright*|notice*|authors*)
        mkdir -p "$OUT/licenses/$p" && cp "$f" "$OUT/licenses/$p/";;
    esac
  done
done
echo "$OUT"
