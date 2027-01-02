#!/usr/bin/env bash
# Build robigo (release) and copy the binary to .robigo/bin/robigo.
#
# Worktrees share cargo's target directory (~/.cache/cargo-target), so the
# release binary there belongs to whichever worktree built last. The build
# and the copy run under one lock, so every worktree gets its own binary;
# scripts/corpus.py and scripts/perf.py use it.
#   scripts/build.sh [--quick | --dist] [cargo build args...]
# --quick uses the quick profile: fast rebuilds for iterating, never for
# performance numbers (Cargo.toml).
# --dist uses the dist profile: full cross-crate fat LTO and stripped symbols
# (Cargo.toml).
set -euo pipefail
cd "$(dirname "$0")/.."
profile=release
while [ $# -gt 0 ]; do
  case "$1" in
    --quick|--dist)
      if [ "$profile" != "release" ]; then
        echo "scripts/build.sh: pass at most one of --quick or --dist" >&2
        exit 2
      fi
      profile=${1#--}
      shift
      ;;
    *)
      break
      ;;
  esac
done
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
mkdir -p .robigo/bin "$target"
exec 9>"$target/.robigo-build.lock"
flock 9
cargo build --profile "$profile" -p robigo-cli "$@"
cp "$target/$profile/robigo" .robigo/bin/robigo.tmp
mv .robigo/bin/robigo.tmp .robigo/bin/robigo
