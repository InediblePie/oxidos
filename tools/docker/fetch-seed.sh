#!/bin/sh
# Fetch the bootstrap seed (rustup-init and the Rust 1.100.0 components) before any Rust exists in
# the container, verifying each file against tools/sources.toml (ADR 0015). Everything after this
# uses the Rust helper (`cargo xtask fetch`), which also re-verifies these files.
# Usage: fetch-seed.sh SOURCES_TOML MIRROR_DIR NAME...
#   Files land at MIRROR_DIR/<URL path> (a rustup file:// mirror). Fails on any mismatch.
set -eu
toml=$1 mirror=$2
shift 2
for name in "$@"; do
  # The value of KEY in section [NAME] (the restricted TOML of sources.toml: key = "value").
  get() { awk -v s="[$name]" -v k="$1" '$0==s{f=1;next} /^\[/{f=0} f&&$1==k&&$2=="="{v=$3; gsub(/"/,"",v); print v; exit}' "$toml"; }
  url=$(get url) sha=$(get sha256)
  [ -n "$url" ] && [ -n "$sha" ] || { echo "fetch-seed: no url/sha256 for [$name]" >&2; exit 1; }
  case $url in https://*) ;; *) echo "fetch-seed: [$name]: not https" >&2; exit 1;; esac
  rel=${url#https://*/}
  out=$mirror/$rel
  mkdir -p "$(dirname "$out")"
  curl -fL --proto '=https' --tlsv1.2 --retry 5 --retry-all-errors --retry-delay 3 -sS -o "$out.part" "$url"
  have=$(sha256sum "$out.part" | cut -d' ' -f1)
  if [ "$have" != "$sha" ]; then
    rm -f "$out.part"
    echo "fetch-seed: [$name] $url: sha256 $have, pinned $sha" >&2
    exit 1
  fi
  mv "$out.part" "$out"
  echo "fetch-seed: $name ok ($sha)"
done
