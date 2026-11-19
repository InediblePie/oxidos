#!/bin/bash
# One build iteration of the LLVM cross build: prints the distinct errors (path-shortened) and the tail.
cd "$(dirname "$0")/../.."
R=$PWD
LOG=target/llvm/cross-iter.log
if [ $# -eq 0 ]; then set -- $(ninja -C target/llvm/cross -t targets all | sed -n 's|^\(lib/lib[A-Za-z0-9_+]*\.a\): .*|\1|p'); fi
ninja -C target/llvm/cross -k 0 "$@" > $LOG 2>&1
echo "exit=$?"
grep -E "error:" $LOG | sed "s|$R/||" | sort | uniq -c | sort -rn | head -${LINES_MAX:-40}
tail -1 $LOG
