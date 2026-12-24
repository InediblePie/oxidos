#!/bin/bash
# Build everything in Docker (ADR 0015): writes dist/ (images, kernel, toolchain, firmware,
# SHA256SUMS) and, with --dev, also loads the `rustos-build` image tools/docker/run.sh uses.
# Needs only Docker with BuildKit (buildx) and this repository.
#   tools/docker/build.sh [--dev] [--no-cache] [--no-browser] [--out DIR]
# --no-browser leaves out the web browser (WebKit, by far the slowest part).
# Env: DOCKER (default `docker`; e.g. "sudo docker"), JOBS=N (LLVM and WebKit compile jobs; ~1 GB RAM each),
# CCACHE=0 disables the compiler cache mount
# (the reproducibility check builds with CCACHE=0 and --no-cache). Stage logs and timings go to
# target/docker/.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
DOCKER=${DOCKER:-docker}
OUT=$R/dist DEV=0 EXTRA=() BROWSER=1
while [ $# -gt 0 ]; do
  case $1 in
    --dev) DEV=1;;
    --no-cache) EXTRA+=(--no-cache);;
    --no-browser) BROWSER=0;;
    --out) OUT=$(realpath -m "$2"); shift;;
    *) echo "usage: $0 [--dev] [--no-cache] [--no-browser] [--out DIR]" >&2; exit 2;;
  esac
  shift
done
mkdir -p "$R/target/docker"
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
LOG=$R/target/docker/build-$STAMP.log
B=($DOCKER buildx build -f "$R/tools/docker/Dockerfile" --progress=plain --build-arg CCACHE="${CCACHE:-1}" --build-arg JOBS="${JOBS:-}" --build-arg BROWSER="$BROWSER" "${EXTRA[@]}")
echo "build.sh: log in $LOG"
# The artifacts come out as a tar stream unpacked by this user: a local exporter run through sudo
# would leave a root-owned dist/. Progress goes to stderr, so it is logged separately.
rm -rf "$OUT.tmp"
mkdir -p "$OUT.tmp"
"${B[@]}" --target dist --output type=tar,dest=- "$R" 2> >(tee "$LOG" >&2) | tar -x -C "$OUT.tmp"
rm -rf "$OUT"
mv "$OUT.tmp" "$OUT"
if [ "$DEV" = 1 ]; then
  "${B[@]}" --target dev --load -t rustos-build "$R" 2>&1 | tee "$R/target/docker/build-$STAMP-dev.log"
fi
# Per-step durations of the dist build from BuildKit's plain progress ("#N DONE 12.3s" after
# "#N [stage x/y] ..."; cached steps have no DONE time worth reporting).
awk '/^#[0-9]+ \[/{n=$1; sub(/^#[0-9]+ /,""); name[n]=substr($0,1,100)} /^#[0-9]+ CACHED/{cached[$1]=1}
     /^#[0-9]+ DONE /{if (($1 in name) && !($1 in cached)) printf "%9s  %s\n", $3, name[$1]}' "$LOG" \
  | sort -rn > "$R/target/docker/timings.txt"
(cd "$OUT" && sha256sum -c --quiet SHA256SUMS) || { echo "build.sh: $OUT/SHA256SUMS does not verify" >&2; exit 1; }
echo "build.sh: step timings in target/docker/timings.txt; artifacts in $OUT"
