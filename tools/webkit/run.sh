#!/bin/bash
# Run a command in the WebKit build container, with the repository at /build/rust_os and your user
# id (docs/BROWSER.md).   tools/webkit/run.sh --image   builds the image first.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
if [ "${1:-}" = --image ]; then exec docker build -t rustos-webkit -f "$R/tools/docker/Dockerfile" --target webkit-base "$R"; fi
exec docker run --rm -i --network=none --user "$(id -u):$(id -g)" -e HOME=/tmp -e JOBS="${JOBS:-7}" -e KEEP_GOING -e JSC_BUILD \
  -v "$R:/build/rust_os" -w /build/rust_os rustos-webkit "$@"
