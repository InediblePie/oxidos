#!/bin/bash
# Name the addresses of a BROWSER_PROFILE report (docs/BROWSER.md). On the machine:
#   BROWSER_PROFILE=web browser ADDRESS 2> profile.log      (ROLE: browser, web or network)
# prints, every ten seconds, "profile main ADDRESS", "profile at ..." (where the main thread was)
# and "profile on stack ..." (code addresses found near the top of its stack, stale ones too).
# Then, on the host, with the unstripped program the browser was made from:
#   tools/webkit/run.sh tools/webkit/profile-report.sh target/webkit/webkit-build/bin/browser profile.log [LINES]
# Samples are delivered when the thread next enters or leaves the kernel, so a thread that spends
# its time in system calls is over-represented: read the "at" list for where, not for how long.
bin=$1 file=$2 lines=${3:-25}
main=0x$(grep '^profile main' "$file" | tail -1 | awk '{print $3}')
for kind in at 'on stack'; do
  echo "== $kind"
  entries=$(grep "^profile $kind " "$file" | tail -1 | sed 's/^[^:]*://' | tr ' ' '\n' | grep = | head -"$lines")
  addresses=$(echo "$entries" | sed 's/=.*//; s/^/0x/' | tr '\n' ' ')
  names=$(mktemp)
  "$(dirname "$0")/symbolize.sh" "$bin" "$main" $addresses | cut -d' ' -f2- > "$names"
  paste -d' ' <(echo "$entries" | sed 's/.*=//') "$names"
  rm -f "$names"
done
