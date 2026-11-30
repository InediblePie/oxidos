#!/bin/bash
# Remove every build output so the next build starts from scratch (ADR 0015).
#   tools/clean.sh                  target/, the std workspaces' target/, dist/ (all host build output)
#   tools/clean.sh --keep-sources   ... but keep target/sources (the verified downloads, ~350 MB)
#   tools/clean.sh --docker         also the `rustos-build` image and ALL of Docker's BuildKit cache
#                                   (layers and cache mounts: ccache, fetched sources); note this
#                                   is machine-wide, it clears other projects' build cache too
#   tools/clean.sh --dry-run        only show what would be removed
# Nothing in the repository's tracked files is touched. Env: DOCKER (default `docker`).
# Afterwards a fresh build is `tools/docker/build.sh` (Docker) or the host commands in docs/BUILD.md.
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
DOCKER=${DOCKER:-docker}
KEEP=0 DOCK=0 DRY=0
for a in "$@"; do
  case $a in
    --keep-sources) KEEP=1;;
    --docker) DOCK=1;;
    --dry-run|-n) DRY=1;;
    -h|--help) sed -n '2,10p' "$0"; exit 0;;
    *) echo "clean.sh: unknown option $a (see --help)" >&2; exit 2;;
  esac
done
run() { if [ "$DRY" = 1 ]; then echo "would run: $*"; else "$@"; fi; }

for d in "$R/target" "$R/userstd/target" "$R/programs/std/target" "$R/dist"; do
  [ -e "$d" ] || continue
  echo "clean: ${d#$R/} ($(du -sh "$d" 2>/dev/null | cut -f1))"
  if [ "$d" = "$R/target" ] && [ "$KEEP" = 1 ] && [ -d "$d/sources" ]; then
    # Everything in target/ except the downloads.
    find "$d" -mindepth 1 -maxdepth 1 ! -name sources -print0 | while IFS= read -r -d '' e; do run rm -rf "$e"; done
  else
    run rm -rf "$d"
  fi
done
# Leftovers of interrupted downloads/comparison builds outside target/.
for d in "$R"/dist-*/ "$R"/dist.tmp "$R"/dist-*.tmp; do
  [ -e "$d" ] && { echo "clean: ${d#$R/}"; run rm -rf "$d"; }
done

if [ "$DOCK" = 1 ]; then
  if $DOCKER image inspect rustos-build >/dev/null 2>&1; then
    echo "clean: docker image rustos-build"
    run $DOCKER image rm rustos-build
  fi
  echo "clean: docker buildx cache (all of it)"
  run $DOCKER buildx prune --all --force
fi
[ "$DRY" = 1 ] && echo "clean: dry run, nothing removed" || echo "clean: done"
