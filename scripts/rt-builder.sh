#!/usr/bin/env bash
# What a robigo-rt binary is, for the trees it builds to record
# (scripts/rt-home-db.sh, scripts/rt-base-build.sh) and
# scripts/rt-rdb-compare.sh to report: its path, sha256, GNU build ID and
# the commit it was built from (the marker build.rs embeds:
# `robigo-rt-commit:<sha>`, the commit checked out at the build; an edit
# not committed shows only in the sha256). Fails when the binary carries
# no commit (built before the marker, or not a robigo-rt).
#   scripts/rt-builder.sh BIN [AS] > FILE
# BIN is the executable that ran (a tree's build runs its own copy: the one
# identified); AS the path to record (default BIN's), the binary as given.
set -euo pipefail
[ $# -ge 1 ] && [ $# -le 2 ] && [ -n "$1" ] || { echo "usage: scripts/rt-builder.sh BIN [AS]" >&2; exit 2; }
[ -x "$1" ] && [ -f "$1" ] || { echo "rt-builder.sh: no executable at $1" >&2; exit 2; }
bin=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$1")
as=${2:-$bin}
commit=$(grep -a -o -m1 'robigo-rt-commit:[0-9a-f]\{40\}' "$bin" | head -1 | cut -d: -f2) || true
[ -n "$commit" ] || { echo "rt-builder.sh: $bin carries no robigo-rt-commit marker: not a robigo-rt this checkout can identify" >&2; exit 1; }
# (best effort: no readelf, or no note, is "none")
build_id=$( { readelf -n "$bin" 2>/dev/null || true; } | sed -n 's/^ *Build ID: *//p' | head -1)
case "$build_id" in *[!0-9a-f]* | ?) build_id= ;; esac
if command -v sha256sum >/dev/null 2>&1; then
  bin_sha=$(sha256sum "$bin" | cut -d' ' -f1)
else
  bin_sha=$(shasum -a 256 "$bin" | cut -d' ' -f1)
fi
echo "path: $as"
echo "sha256: $bin_sha"
echo "build-id: ${build_id:-none}"
echo "commit: $commit"
