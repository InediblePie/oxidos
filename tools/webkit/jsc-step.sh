#!/bin/bash
# Development loop: rebuild libc, continue the JSC build and summarise the errors.
cd "$(dirname "$0")/../.."
timeout 590 cargo xtask std-build > target/webkit/xtask.log 2>&1 || { grep -E '^error' -A8 target/webkit/xtask.log | head -30; exit 1; }
KEEP_GOING=0 timeout ${1:-580} tools/webkit/run.sh tools/webkit/build-jsc.sh > target/webkit/jsc.log 2>&1
echo "exit $?; failed: $(grep -cE '^FAILED' target/webkit/jsc.log)"
grep -E 'error:' target/webkit/jsc.log | sed 's/^[^ ]*: \(fatal \)\?error/\1error/' | sort | uniq -c | sort -rn | head -${2:-30}
grep -E '^\[' target/webkit/jsc.log | tail -1 | cut -c1-200
