#!/bin/bash
# Make (or refresh) one patch file of a patch series from two trees (ADR 0015).
# Usage: tools/patches/mkpatch.sh PRISTINE MODIFIED UNIT OUT.patch [EXCLUDE...]
#   PRISTINE, MODIFIED  roots of the unpacked upstream tree and of your edited copy
#   UNIT                subdirectory the patch covers (e.g. vendor/libc-0.2.189), relative to both
#   EXCLUDE             file name patterns left out (`diff -x`), e.g. overlay files
# MKPATCH_EXISTING=1 leaves out files that exist only in MODIFIED (a series whose new files are
# all overlays, like rust-std's: `patches/rust-std/overlays`).
# The output is `patch -p1` format with a/ b/ prefixes and no timestamps, so regenerating an
# unchanged patch gives the same bytes. Afterwards run `cargo xtask patch-sums COMPONENT` to
# refresh the checksums file.
set -e
A=$1; B=$2; U=$3; OUT=$4; shift 4
X=()
for e in "$@"; do X+=(-x "$e"); done
# diff exits 1 when the trees differ: that is the normal case here.
FLAGS=-ruN
[ "${MKPATCH_EXISTING:-0}" = 1 ] && FLAGS=-ru
rc=0
LC_ALL=C TZ=UTC diff $FLAGS "${X[@]}" "$A/$U" "$B/$U" > "$OUT.raw" || rc=$?
[ $rc -le 1 ] || { echo "mkpatch: diff failed ($rc)" >&2; exit 1; }
grep -v '^Only in ' "$OUT.raw" > "$OUT.tmp" || true
rm -f "$OUT.raw"
# Rewrite the tree roots to a/ and b/ and drop the timestamps diff puts after a tab.
awk -v a="$A/" -v b="$B/" '
  function strip(s, root) { if (index(s, root) == 1) return substr(s, length(root) + 1); return s }
  /^diff -ru/ { n = split($0, f, " "); print "diff -ruN a/" strip(f[n-1], a) " b/" strip(f[n], b); next }
  /^--- / { sub(/\t.*/, ""); print "--- a/" strip(substr($0, 5), a); next }
  /^\+\+\+ / { sub(/\t.*/, ""); print "+++ b/" strip(substr($0, 5), b); next }
  { print }
' "$OUT.tmp" > "$OUT"
rm -f "$OUT.tmp"
