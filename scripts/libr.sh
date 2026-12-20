#!/usr/bin/env bash
# libR.so / libR.dylib: robigo's runtime as GNU R's shared library, for
# applications that embed R (rpy2, C programs linked with -lR;
# docs/distribution.md, "Run R", "In process").
#
# Cargo builds `crates/robigo-libr` directly as a `cdylib` using the exact
# generated export allowlists (`crates/robigo-libr/libr-exports.{ver,exp}`)
# and section ordering (`crates/robigo-rtapi/rtapi-cold-text.ld`) configured
# in `crates/robigo-libr/build.rs`. This script builds that `cdylib` and
# stages it as `DIR/libR.so` (or `DIR/libR.dylib` on macOS).
#
#   scripts/libr.sh [--profile PROFILE] [--out DIR]
#       cargo build -p robigo-libr (default profile release), then stage
#       DIR/libR.so (default .robigo/lib); prints its path
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

profile=release
out=$root/.robigo/lib
while [ $# -gt 0 ]; do
  case "$1" in
    --profile | --out)
      [ $# -ge 2 ] || { echo "libr.sh: $1 needs a value" >&2; exit 2; }
      if [ "$1" = --profile ]; then profile=$2; else out=$2; fi
      shift 2 ;;
    *) echo "usage: scripts/libr.sh [--profile PROFILE] [--out DIR]" >&2; exit 2 ;;
  esac
done

cd "$root"
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
# (one build at a time in a shared target directory, as scripts/build.sh)
mkdir -p "$target"
if command -v flock >/dev/null 2>&1; then
  exec 9>"$target/.robigo-build.lock"
  flock 9
fi
cargo build --locked --profile "$profile" -p robigo-libr
# (cargo's directory for a profile: dev and test build into debug, bench
# into release)
case "$profile" in
  dev | test) dir=debug ;;
  bench) dir=release ;;
  *) dir=$profile ;;
esac
if [ "$(uname -s)" = Darwin ]; then
  src=$target/$dir/librobigo_libr.dylib
  libname=libR.dylib
else
  src=$target/$dir/librobigo_libr.so
  libname=libR.so
fi
[ -f "$src" ] || { echo "libr.sh: missing Cargo cdylib $src" >&2; exit 2; }
mkdir -p "$out"
cp -f "$src" "$out/$libname.tmp"
mv "$out/$libname.tmp" "$out/$libname"
echo "$out/$libname"
