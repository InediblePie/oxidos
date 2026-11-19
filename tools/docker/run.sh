#!/bin/bash
# Run an xtask command (or any command) in the build container, with this repository mounted at
# /build/rust_os and your user id, so files in target/ stay yours (ADR 0015).
#   tools/docker/build.sh --dev           # once: builds the `rustos-build` image
#   tools/docker/run.sh usb               # = cargo xtask usb, in the container
#   tools/docker/run.sh test              # needs /dev/kvm (passed in when present); else TCG, slow
#   tools/docker/run.sh sh -c '...'       # anything else that is not an xtask command
# Env: DOCKER (default `docker`), RUSTOS_IMAGE (default rustos-build).
# The container's target/ is the repository's target/: do not mix host and container builds of the
# same directory (paths differ, cargo rebuilds everything). Use CARGO_TARGET_DIR-free host builds or
# a separate clone.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
DOCKER=${DOCKER:-docker}
IMAGE=${RUSTOS_IMAGE:-rustos-build}
[ $# -gt 0 ] || { sed -n '2,12p' "$0"; exit 2; }
ARGS=(--rm -i --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$R:/build/rust_os" -w /build/rust_os)
[ -t 0 ] && ARGS+=(-t)
[ -e /dev/kvm ] && ARGS+=(--device /dev/kvm --group-add "$(stat -c %g /dev/kvm)")
case $1 in
  sh|bash|cargo|make|tools/*|./*|/*) exec $DOCKER run "${ARGS[@]}" "$IMAGE" "$@";;
  *) exec $DOCKER run "${ARGS[@]}" "$IMAGE" cargo xtask "$@";;
esac
