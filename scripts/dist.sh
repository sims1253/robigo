#!/usr/bin/env bash
# The release tarball: robigo's install prefix, as the nightly ships it
# (docs/distribution.md, Install):
#   bin/robigo          the binary
#   bin/R, bin/Rscript  links to it: the R and Rscript front ends, for tools
#                       that look for them on PATH (cli.rs picks the front end
#                       by the name it is run as, and finds lib/robigo from the
#                       binary's own path, so the prefix can live anywhere)
#   lib/robigo          its R_HOME: scripts/rt-home-db.sh's tree (the 13 base
#                       packages' databases, include/, etc/Makeconf, GNU R's
#                       R CMD tools in bin/, and lib/libR.{so,dylib})
#   lib/robigo-cache    the tree's translation cache, beside it
#   README.md, LICENSE
#
#   scripts/dist.sh [--tree DIR] [--libr FILE | --no-libr] BIN OUT.tar.gz
#
# The tarball unpacks to one directory, OUT's name without .tar.gz. The tree
# is built for BIN (scripts/rt-home-db.sh --robigo-rt BIN: GNU R 4.6.2's
# sources, scripts/r-src.sh), or with --tree taken as it is from DIR (and
# DIR-cache), which must be the tree BIN built (its stamp names BIN's
# sha256): CI's jobs unpack the build job's trees and build nothing. Unless
# --no-libr is given, libR.so (Linux) or libR.dylib (macOS) is staged into
# lib/robigo/lib/ from --libr FILE (or auto-discovered beside BIN / in
# ../lib) and verified with scripts/check-exports.py --target libr. On macOS,
# bin/robigo is compiled as a thin launcher linked against @rpath/libR.dylib
# so bin/robigo, bin/R, bin/Rscript, and native packages linked with `-lR`
# share one runtime instance. The staged prefix is smoke-tested with an empty
# environment before it is packed; scripts/dist-test.py is the full test of
# an unpacked tarball.
set -euo pipefail
cd "$(dirname "$0")/.."
usage() { echo "usage: scripts/dist.sh [--tree DIR] [--libr FILE | --no-libr] BIN OUT.tar.gz" >&2; exit 2; }
tree=
libr=
no_libr=0
while [ $# -gt 0 ]; do
  case "$1" in
    --tree)
      [ $# -ge 2 ] || usage
      # without its trailing slashes: DIR-cache is beside DIR
      tree=${2%"${2##*[!/]}"}
      [ -n "$tree" ] || usage
      shift 2 ;;
    --libr)
      [ $# -ge 2 ] || usage
      libr=$2
      shift 2 ;;
    --no-libr)
      no_libr=1
      shift ;;
    -*)
      usage ;;
    *)
      break ;;
  esac
done
[ $# -eq 2 ] || usage
if [ "$no_libr" -eq 1 ] && [ -n "$libr" ]; then usage; fi
bin=$1
out=$2
case "$out" in *.tar.gz) ;; *) usage ;; esac
[ -x "$bin" ] || { echo "dist.sh: no binary at $bin" >&2; exit 2; }
host_os=$(uname -s)
if [ "$host_os" = Darwin ]; then
  dylib_ext=dylib
else
  dylib_ext=so
fi
if [ "$no_libr" -eq 0 ] && [ -z "$libr" ]; then
  bin_dir=$(dirname "$bin")
  for cand in \
    "$bin_dir/librobigo_libr.$dylib_ext" \
    "$bin_dir/libR.$dylib_ext" \
    "$bin_dir/../lib/libR.$dylib_ext"; do
    if [ -f "$cand" ]; then
      libr=$cand
      break
    fi
  done
  if [ -z "$libr" ]; then
    echo "dist.sh: no libR.$dylib_ext found beside $bin (build with scripts/libr.sh or pass --libr FILE)" >&2
    exit 2
  fi
fi
if [ -n "$libr" ] && [ ! -f "$libr" ]; then
  echo "dist.sh: no libR at $libr" >&2
  exit 2
fi
if [ -z "$tree" ]; then
  tree=$(scripts/rt-home-db.sh --robigo-rt "$bin" | tail -n 1)
else
  # the tree BIN built, whole: the stamp's last field is BIN's sha256
  # (scripts/rt-home-db.sh)
  if [ ! -f "$tree/.rt-home-db" ] || [ ! -d "$tree-cache" ]; then
    echo "dist.sh: $tree is not a tree of scripts/rt-home-db.sh with its cache beside it" >&2; exit 2
  fi
  stamp=$(cat "$tree/.rt-home-db")
  if command -v sha256sum >/dev/null 2>&1; then
    bin_sha=$(sha256sum "$bin" | cut -c1-16)
  else
    bin_sha=$(shasum -a 256 "$bin" | cut -c1-16)
  fi
  [ "${stamp##* }" = "$bin_sha" ] ||
    { echo "dist.sh: $tree was not built by $bin (scripts/rt-home-db.sh --robigo-rt $bin)" >&2; exit 2; }
fi
name=$(basename "$out" .tar.gz)
outdir=$(dirname "$out")
mkdir -p "$outdir"
staging=$(mktemp -d "$outdir/.dist.XXXXXX")
trap 'rm -rf "$staging" "$out.tmp"' EXIT
p=$staging/$name
mkdir -p "$p/bin" "$p/lib"
cp "$bin" "$p/bin/robigo"
ln -s robigo "$p/bin/R"
ln -s robigo "$p/bin/Rscript"
cp -a "$tree" "$p/lib/robigo"
cp -a "$tree-cache" "$p/lib/robigo-cache"
rm -rf "$p/lib/robigo-cache/start"
cp README.md LICENSE LICENSE-LAPACK THIRD_PARTY_LICENSES.md "$p/"
if [ -n "$libr" ]; then
  mkdir -p "$p/lib/robigo/lib"
  cp "$libr" "$p/lib/robigo/lib/libR.$dylib_ext"
  chmod 0755 "$p/lib/robigo/lib/libR.$dylib_ext"
  python3 scripts/check-exports.py --binary "$p/lib/robigo/lib/libR.$dylib_ext" --target libr --stats
  if [ "$host_os" = Darwin ]; then
    install_id=$(otool -D "$p/lib/robigo/lib/libR.dylib" | tail -n 1)
    if [ "$install_id" != "@rpath/libR.dylib" ]; then
      echo "dist.sh: libR.dylib install_name is '$install_id', expected '@rpath/libR.dylib'" >&2
      exit 1
    fi
    if otool -L "$p/lib/robigo/lib/libR.dylib" | grep -E '(/opt/homebrew|/usr/local/opt|/usr/local/Cellar)' >/dev/null; then
      echo "dist.sh: libR.dylib links a non-system Homebrew library:" >&2
      otool -L "$p/lib/robigo/lib/libR.dylib" >&2
      exit 1
    fi
    # On macOS, Mach-O two-level namespace binds packages linked with `-lR` to
    # `@rpath/libR.dylib`. Replace `bin/robigo` with a thin launcher linked
    # against `libR.dylib` (rpath `@executable_path/../lib/robigo/lib`) so
    # `bin/robigo`, `bin/R`, `bin/Rscript`, and native packages share one
    # runtime instance instead of loading a second runtime.
    commit_marker=$(grep -a -o -m1 'robigo-rt-commit:[0-9a-f]\{40\}' "$bin" | head -1 || true)
    if [ -z "$commit_marker" ]; then
      sha=$(git rev-parse HEAD 2>/dev/null || true)
      [ -n "$sha" ] && commit_marker="robigo-rt-commit:${sha}"
    fi
    [ -n "$commit_marker" ] || {
      echo "dist.sh: $bin carries no robigo-rt-commit marker and this is not a git checkout; the launcher cannot be identified by rt-builder.sh" >&2
      exit 2
    }
    cat > "$staging/launcher.c" <<EOF
extern void robigo_cli_main(void);
const char robigo_rt_commit_marker[] = "${commit_marker}";
int main(void) {
    (void)robigo_rt_commit_marker[0];
    robigo_cli_main();
    return 0;
}
EOF
    "${CC:-clang}" -O2 "$staging/launcher.c" \
      -L"$p/lib/robigo/lib" -lR \
      -Wl,-rpath,@executable_path/../lib/robigo/lib \
      -Wl,-headerpad_max_install_names \
      -o "$p/bin/robigo"
    if otool -L "$p/bin/robigo" | grep -E '(/opt/homebrew|/usr/local/opt|/usr/local/Cellar)' >/dev/null; then
      echo "dist.sh: bin/robigo launcher links a non-system Homebrew library:" >&2
      otool -L "$p/bin/robigo" >&2
      exit 1
    fi
  elif command -v readelf >/dev/null 2>&1; then
    readelf -d "$p/lib/robigo/lib/libR.so" | grep -q 'SONAME.*\[libR\.so\]' || {
      echo "dist.sh: libR.so does not carry SONAME libR.so" >&2
      exit 1
    }
  fi
fi
# a smoke test of the staged prefix, R_HOME and every other variable unset:
# smoke CMD... sets got to CMD's stdout, or names CMD, its exit status and
# its stderr and stops
smoke() {
  local status=0
  got=$("$@" 2> "$staging/smoke.err") || status=$?
  if [ "$status" -ne 0 ]; then
    echo "dist.sh: smoke test failed: '$*' exited with status $status; its stderr:" >&2
    cat "$staging/smoke.err" >&2
    exit 1
  fi
}
"$p/bin/robigo" --version
smoke env -i PATH=/usr/bin:/bin HOME="$staging" "$p/bin/robigo" --vanilla -e 'cat(1+1, "\n")'
[ "$got" = "2 " ] || { echo "dist.sh: smoke test failed: got '$got'" >&2; exit 1; }
smoke env -i PATH=/usr/bin:/bin HOME="$staging" "$p/bin/Rscript" -e 'cat(R.home(), "\n")'
[ "$got" = "$(cd "$p/lib/robigo" && pwd -P) " ] ||
  { echo "dist.sh: bin/Rscript's R.home() is '$got', not lib/robigo" >&2; exit 1; }
# Stage 4 (docs/namespace-snapshot.md): build canonical tree start images
# into `<prefix>/lib/robigo-cache/start/` for a real Linux tree (with
# base.rdb) so a fresh unpack at the matching path hits the tree image on its
# very first run (and an unpack elsewhere misses cleanly and falls back to the
# user cache).
if [ "$(uname -s)" = Linux ] && [ "${ROBIGO_BUILD_TREE_START_IMAGES:-1}" != 0 ] &&
   [ -f "$p/lib/robigo/library/base/R/base.rdb" ]; then
  chmod 0755 "$p/lib/robigo" "$p/lib/robigo-cache"
  tree_home="${HOME:-$staging}"
  tree_img_env=(
    env -i PATH=/usr/bin:/bin HOME="$tree_home" LC_ALL=C.UTF-8 LANG=C.UTF-8 TZ=UTC
    ROBIGO_START_IMAGE=1 ROBIGO_START_IMAGE_WRITE_TREE=1
  )
  "${tree_img_env[@]}" "$p/bin/robigo" --vanilla -e 1 > /dev/null
  "${tree_img_env[@]}" R_DEFAULT_PACKAGES=utils,stats "$p/bin/robigo" --vanilla -e 1 > /dev/null
  "${tree_img_env[@]}" R_DEFAULT_PACKAGES=NULL "$p/bin/robigo" --vanilla -e 1 > /dev/null
  "${tree_img_env[@]}" "$p/bin/Rscript" --vanilla -e 1 > /dev/null
  if [ ! -f "$tree_home/.Rprofile" ]; then
    "${tree_img_env[@]}" "$p/bin/Rscript" -e 1 > /dev/null
  fi
  printf '%s\n' "$(cd "$p" && pwd -P)" > "$p/lib/robigo-cache/start/.built-at"
  chmod 0644 "$p/lib/robigo-cache/start/.built-at"
  smoke env -i PATH=/usr/bin:/bin HOME="$tree_home" LC_ALL=C.UTF-8 LANG=C.UTF-8 TZ=UTC \
    XDG_CACHE_HOME=/nonexistent ROBIGO_START_IMAGE=1 ROBIGO_START_IMAGE_DEBUG=1 \
    "$p/bin/robigo" --vanilla -e 'cat(1+1, "\n")'
  [ "$got" = "2 " ] || { echo "dist.sh: tree start-image smoke test got '$got'" >&2; exit 1; }
  grep -q 'hit tree ' "$staging/smoke.err" || {
    echo "dist.sh: staged prefix did not hit its own tree start image; stderr:" >&2
    cat "$staging/smoke.err" >&2
    exit 1
  }
fi
tar -czf "$out.tmp" -C "$staging" "$name"
mv "$out.tmp" "$out"
echo "$out"
