#!/usr/bin/env bash
# libR.so: robigo's runtime as GNU R's shared library, for applications
# that embed R (rpy2, C programs linked with -lR; docs/distribution.md,
# "Run R", "In process"). crates/robigo-libr's static archive (the whole
# runtime, the C API and GNU R's embedding API) linked as a shared object
# with its generated exact export allowlist
# (crates/robigo-libr/libr-exports.ver: only the C API, embedding API,
# C data/TLS and weak stubs are exported; `local: *;` hides everything else)
# and section order (rtapi-cold-text.ld), SONAME libR.so as GNU R's. An install
# puts it where GNU R's is, R_HOME/lib/libR.so.
#
#   scripts/libr.sh [--profile PROFILE] [--out DIR]
#       cargo build -p robigo-libr (default profile release), then link
#       DIR/libR.so (default .robigo/lib); prints its path
#   scripts/libr.sh --link ARCHIVE OUT
#       link only: ARCHIVE (librobigo_libr*.a) into OUT (the tests' way,
#       crates/robigo-cli/tests/embedding.rs)
#
# The link refuses an undefined symbol (--no-undefined): every reference
# resolves in the library or the C libraries named below. Its own calls
# bind inside it (-Bsymbolic-functions: no PLT detour through an exported
# name); data keeps the default binding, so an executable's copy
# relocation of a global such as R_Interactive stays the one R reads.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

link() {
  local archive=$1 out=$2
  [ -f "$archive" ] || { echo "libr.sh: no archive $archive" >&2; exit 2; }
  mkdir -p "$(dirname "$out")"
  # The archive whole (--whole-archive: nothing in it references the
  # exports), without the C test stand-ins of robigo-heap and robigo-rtcore
  # (src/test_routines.c), which only their tests reference and the
  # executable's link leaves out: a copy with those members deleted.
  local tmp
  tmp=$(mktemp -d)
  # shellcheck disable=SC2064 # (the path now: the trap runs after link returns)
  trap "rm -rf '$tmp'; rm -f '$out.tmp'" EXIT
  cp "$archive" "$tmp/libr.a"
  # (the whole list read before any member goes: under pipefail a grep
  # that stops at its first match leaves ar a closed pipe, and the loop
  # would end with stand-ins left in)
  local m
  ${AR:-ar} t "$tmp/libr.a" | { grep -- '-test_routines\.o$' || true; } > "$tmp/drop"
  while IFS= read -r m; do
    ${AR:-ar} d "$tmp/libr.a" "$m"
  done < "$tmp/drop"
  archive=$tmp/libr.a
  local host_os
  host_os=$(uname -s)
  if [ "$host_os" = Darwin ]; then
    ${CC:-cc} -dynamiclib -o "$out.tmp" \
      -Wl,-install_name,@rpath/libR.dylib \
      -Wl,-headerpad_max_install_names \
      -Wl,-force_load,"$archive" \
      -Wl,-exported_symbols_list,"$root/crates/robigo-libr/libr-exports.exp" \
      -liconv -lm
    mv "$out.tmp" "$out"
    return 0
  fi
  # the linker rustc links the executable with (its rust-lld, as
  # `-fuse-ld=lld` through the gcc-ld shim): the same reading of the
  # version script and the section script, so the library's exports are
  # the executable's (GNU ld refuses the script's local-before-global)
  local gccld
  gccld=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/gcc-ld
  [ -x "$gccld/ld.lld" ] || { echo "libr.sh: no rust-lld at $gccld (rustup component of the toolchain)" >&2; exit 2; }
  # (the C libraries the executable links, its DT_NEEDED: the system
  # liblzma and libpcre2-8 of the -sys crates, which link them dynamically
  # and so are not in the archive, then what rustc names for the standard
  # library (`--print native-static-libs`; glibc 2.34+ has libpthread,
  # libdl, librt and libutil in libc). --no-undefined fails the link when
  # a crate adds one.)
  ${CC:-cc} -shared -o "$out.tmp" -B"$gccld" -fuse-ld=lld \
    -Wl,-soname,libR.so \
    -Wl,--whole-archive "$archive" -Wl,--no-whole-archive \
    -Wl,--version-script="$root/crates/robigo-libr/libr-exports.ver" \
    -Wl,--no-undefined-version \
    -Wl,-T,"$root/crates/robigo-rtapi/rtapi-cold-text.ld" \
    -Wl,-z,pack-relative-relocs -Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack \
    -Wl,--gc-sections -Wl,-O1 -Wl,--build-id -Wl,-Bsymbolic-functions -Wl,--no-undefined \
    -Wl,--as-needed -llzma -lpcre2-8 -lgcc_s -lutil -lrt -lpthread -lm -ldl -lc
  mv "$out.tmp" "$out"
}

if [ "${1:-}" = --link ]; then
  [ $# -eq 3 ] || { echo "usage: scripts/libr.sh --link ARCHIVE OUT" >&2; exit 2; }
  link "$2" "$3"
  exit 0
fi

profile=release
out=$root/.robigo/lib
while [ $# -gt 0 ]; do
  case "$1" in
    --profile | --out)
      [ $# -ge 2 ] || { echo "libr.sh: $1 needs a value" >&2; exit 2; }
      if [ "$1" = --profile ]; then profile=$2; else out=$2; fi
      shift 2 ;;
    *) echo "usage: scripts/libr.sh [--profile PROFILE] [--out DIR] | --link ARCHIVE OUT" >&2; exit 2 ;;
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
  libname=libR.dylib
else
  libname=libR.so
fi
link "$target/$dir/librobigo_libr.a" "$out/$libname"
echo "$out/$libname"
