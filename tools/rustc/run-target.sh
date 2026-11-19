#!/bin/bash
# Boot rustos with the toolchain installed (/usr/bin/rustc, /usr/bin/cargo, /usr/lib/rustos), run
# the given shell commands, power off. QEMU exits when the last command is done.
# usage: tools/rustc/run-target.sh 'cmd1' 'cmd2' ...   (env RUSTC_MAIN/CARGO_MAIN override the binaries;
#   RUSTOS_DISK_BINS="name=path ..." adds files to /root; LOG=file streams the raw serial output
#   there instead of printing it at the end; WAIT=secs is the time allowed before poweroff, default 30)
R=$(cd "$(dirname "$0")/../.." && pwd); cd $R
export RUSTOS_MEM=${RUSTOS_MEM:-3G} RUSTOS_TOOLCHAIN=1 RUSTOS_DISK_MIB=${RUSTOS_DISK_MIB:-700}
rm -f target/root.img
if [ -n "$LOG" ]; then
  ( sleep 22; for c in "$@"; do printf '%s\r' "$c"; done; sleep ${WAIT:-30}; printf 'poweroff\r'; sleep 20 ) \
    | timeout 3000 cargo xtask run --headless > "$LOG" 2>&1
else
  ( sleep 22; for c in "$@"; do printf '%s\r' "$c"; done; printf 'poweroff\r'; sleep ${WAIT:-30} ) \
    | timeout 3000 cargo xtask run --headless 2>&1 | sed 's/\x1b\[[0-9;=?]*[a-zA-Z]//g' | sed -n '/Welcome/,$p'
fi
