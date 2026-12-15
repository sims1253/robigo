#!/usr/bin/env bash
# Reference LAPACK 3.12.1 and the reference BLAS it calls, built the way the
# GNU R 4.6.2 oracle's are, for robigo to load on any target
# (crates/robigo-rtcore/src/lapack.rs, ROBIGO_LAPACK).
#
#   scripts/lapack-build.sh [OUT_DIR]     # default: .robigo/lapack
#   ROBIGO_LAPACK=$(scripts/lapack-build.sh) robigo ...
#
# Prints the path of the liblapack.so.3 it built. The library finds its
# libblas.so.3 next to it (RUNPATH $ORIGIN), never the system one.
#
# The spec is the oracle image's LAPACK: Debian trixie's liblapack3 and
# libblas3 3.12.1-6, netlib's reference code (R's La_library() names
# /usr/lib/x86_64-linux-gnu/lapack/liblapack.so.3.12.1, and its BLAS is
# /usr/lib/x86_64-linux-gnu/blas/libblas.so.3.12.1). This script copies
# debian/rules for amd64 in everything that decides results:
#   - the same source: Debian's orig tarball, sha256-pinned below. Of
#     Debian's five patches, none touches library code (they change the
#     test suites, the docs and BLAS/Makefile dependencies, and
#     icamax-izamax-extended-precision adds -ffloat-store only on i386/m68k);
#   - INSTALL/make.inc.gfortran with FFLAGS = -O2 -frecursive and
#     FFLAGS_NOOPT = -O0 -frecursive (dlamch and friends), plus -fPIC and
#     BUILD_DEPRECATED=1. Debian's hardening flags (stack protector, CET,
#     branch protection) do not change results and are left out;
#   - libblas.so.3 from the BLAS objects, liblapack.so.3 linked against it.
# Two flags are added, so that every target and every gfortran computes what
# the oracle's library computes:
#   - -ffp-contract=off. gfortran's default fuses a*b+c into one FMA wherever
#     the target has one: never on x86_64's baseline (no FMA instruction),
#     always on aarch64, where the results then differ in the last bit;
#   - -fno-tree-loop-vectorize. glibc declares SIMD versions of cos, log and
#     friends to gfortran (finclude/math-vector-fortran.h), and a gfortran
#     newer than Debian's 14 vectorizes dlarnv/slarnv's loops into calls to
#     libmvec's _ZGV* functions, which are less accurate than the scalar
#     libm the oracle's library calls. The build fails if any _ZGV* call is
#     left. (Vectorized arithmetic is lane-wise IEEE, so it needs no flag.)
# On x86_64 neither changes a result (the ledger docs/ledger/g5/ holds the
# proof: tests/r/linalg, tests/rt/linalg and the corpora's linalg cases are
# byte-identical on both libraries).
#
# Needs gfortran and make. The tarball is cached in ~/.cache/robigo-research
# (ROBIGO_RESEARCH_CACHE overrides it); OUT_DIR is rebuilt only when this
# script's recipe changes (a stamp holds its hash).
set -euo pipefail
version=3.12.1
# Debian's lapack_3.12.1.orig.tar.gz (deb.debian.org, checked 2026-12-09)
sha256=2ca6407a001a474d4d4d35f3a61550156050c48016d949f0da0529c0aa052422
url=https://deb.debian.org/debian/pool/main/l/lapack/lapack_$version.orig.tar.gz
fflags="-O2 -frecursive -fPIC -ffp-contract=off -fno-tree-loop-vectorize"
fflags_noopt="-O0 -frecursive -fPIC -ffp-contract=off"

[ $# -le 1 ] || { echo "lapack-build: usage: lapack-build.sh [OUT_DIR]" >&2; exit 2; }
root=$(cd "$(dirname "$0")/.." && pwd)
out=$(realpath -m "${1:-$root/.robigo/lapack}")
cache=${ROBIGO_RESEARCH_CACHE:-$HOME/.cache/robigo-research}/lapack
tgz=$cache/lapack_$version.orig.tar.gz
FC=${FC:-gfortran}
command -v "$FC" >/dev/null || { echo "lapack-build: $FC not found (install gfortran)" >&2; exit 2; }
command -v nm >/dev/null || { echo "lapack-build: nm not found (install binutils)" >&2; exit 2; }

# the recipe: this script and the compiler; a change to either rebuilds
stamp=$( { cat "$0"; "$FC" --version | head -1; } | sha256sum | cut -c1-16)
if [ -f "$out/stamp" ] && [ "$(cat "$out/stamp")" = "$stamp" ] \
   && [ -f "$out/liblapack.so.3" ] && [ -f "$out/libblas.so.3" ]; then
  echo "$out/liblapack.so.3"
  exit 0
fi

mkdir -p "$cache"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "${stage:-}"' EXIT
if [ ! -f "$tgz" ]; then
  echo "lapack-build: downloading $url" >&2
  curl -fsSL --retry 3 -o "$tmp/dl" "$url"
  echo "$sha256  $tmp/dl" | sha256sum --check --status ||
    { echo "lapack-build: $url did not match the pinned sha256 $sha256" >&2; exit 1; }
  mv "$tmp/dl" "$tgz"
fi
echo "$sha256  $tgz" | sha256sum --check --status ||
  { echo "lapack-build: $tgz does not have the pinned sha256 $sha256; delete it to download again" >&2; exit 1; }

tar -xzf "$tgz" -C "$tmp"
src=$tmp/lapack-$version
sed -e "s%^FC  *=.*%FC = $FC%" \
    -e "s%^FFLAGS  *=.*%FFLAGS = $fflags%" \
    -e "s%^FFLAGS_NOOPT  *=.*%FFLAGS_NOOPT = $fflags_noopt%" \
    < "$src/INSTALL/make.inc.gfortran" > "$src/make.inc"
echo "BUILD_DEPRECATED=1" >> "$src/make.inc"
jobs=${CARGO_BUILD_JOBS:-$(nproc)}
echo "lapack-build: building BLAS and LAPACK $version with $("$FC" --version | head -1)" >&2
make -C "$src" -j"$jobs" blaslib lapacklib >"$tmp/make.log" 2>&1 ||
  { tail -40 "$tmp/make.log" >&2; echo "lapack-build: make failed" >&2; exit 1; }

# debian/rules: libblas.so from the BLAS objects, liblapack.so linked to it
lib=$tmp/lib
mkdir -p "$lib/blas" "$lib/lapack"
(cd "$lib/blas" && ar x "$src/librefblas.a")
(cd "$lib/lapack" && ar x "$src/liblapack.a")
"$FC" -shared -Wl,-soname=libblas.so.3 -o "$lib/libblas.so.3" "$lib"/blas/*.o
"$FC" -shared -Wl,-soname=liblapack.so.3 -o "$lib/liblapack.so.3" "$lib"/lapack/*.o \
  -L"$lib" -l:libblas.so.3 -Wl,-rpath,'$ORIGIN'

# Capture nm output first so missing/failing nm aborts under set -e, and omit
# grep -q so nm never dies from SIGPIPE under set -o pipefail.
undef=$(nm -D --undefined-only "$lib/libblas.so.3" "$lib/liblapack.so.3")
if printf '%s\n' "$undef" | grep '_ZGV' >/dev/null; then
  echo "lapack-build: the libraries call libmvec's vector math (_ZGV*); the oracle's call scalar libm" >&2
  exit 1
fi

mkdir -p "$(dirname "$out")"
stage=$(mktemp -d "$(dirname "$out")/.lapack-stage.XXXXXX")
cp "$lib/libblas.so.3" "$lib/liblapack.so.3" "$stage/"
echo "$stamp" > "$stage/stamp"
rm -rf "$out"
mv "$stage" "$out"
echo "$out/liblapack.so.3"
