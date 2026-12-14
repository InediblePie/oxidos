#!/bin/bash
# Turn the edits made in target/webkit/src into the patch set (docs/BROWSER.md). The last patch of
# the series, 0003-port-rustos.patch, holds every change to an upstream file that the earlier ones
# do not; it is written again from scratch each time. New files are not patches: they live in
# tools/webkit/port (patches/webkit/overlays) and are edited there, then copied into the tree
# with `--sync`, which this script does first.
#   save-patches.sh          copy the port files in, rewrite 0003 and the checksums
#   save-patches.sh --sync   only copy the port files in
set -e
cd "$(dirname "$0")/../.."
W=target/webkit
cp -r tools/webkit/port/Source/. $W/src/Source/
[ "${1:-}" = --sync ] && exit
GIT=$(cargo xtask fetch webkit)
# pristine: the pinned source. base: the same with the earlier patches applied.
if [ "$(cat $W/pristine/.commit 2>/dev/null)" != "$(git -C "$GIT" rev-parse HEAD)" ]; then
  rm -rf $W/pristine $W/base && mkdir -p $W/pristine
  tar c -C "$GIT" --exclude=.git . | tar x -C $W/pristine
  git -C "$GIT" rev-parse HEAD > $W/pristine/.commit
fi
if [ ! -d $W/base ]; then
  cp -a $W/pristine $W/base.tmp
  for p in $(grep -v '^0003-' patches/webkit/series); do patch -s -p1 -d $W/base.tmp < "patches/webkit/$p"; done
  mv $W/base.tmp $W/base
fi
MKPATCH_EXISTING=1 tools/patches/mkpatch.sh $W/base $W/src Source patches/webkit/0003-port-rustos.patch __pycache__ '*.orig'
grep -q '^0003-port-rustos.patch$' patches/webkit/series || echo 0003-port-rustos.patch >> patches/webkit/series
cargo xtask patch-sums webkit $W/pristine $W/src
tools/webkit/prepare.sh --stamp
grep -c '^diff ' patches/webkit/0003-port-rustos.patch | sed 's/$/ upstream files changed by 0003/'
