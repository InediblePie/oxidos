#!/bin/bash
# Name the functions at run-time addresses of a static-PIE program that printed where its `main`
# was loaded (docs/BROWSER.md). Run in the build container:
#   tools/webkit/run.sh tools/webkit/symbolize.sh BIN MAIN_ADDRESS ADDRESS...
bin=$1; main=$2; shift 2
demangle=$(command -v llvm-cxxfilt c++filt | head -1); demangle=${demangle:-cat}
table=$(mktemp)
trap 'rm -f "$table"' EXIT
llvm-nm -n --defined-only "$bin" | awk '$2 ~ /^[tTwW]$/{print $1, $3}' > "$table"
link=$(awk '$2=="main"{print $1}' "$table")
base=$((main - 0x$link))
for a in "$@"; do
  # The last symbol at or before the address.
  want=$(printf '%016x' $((a - base)))
  printf '%s: ' "$a"
  awk -v want="$want" '($1 "") <= (want "") {name=$2; at=$1; next} {exit} END {print name}' "$table" | "$demangle"
done
