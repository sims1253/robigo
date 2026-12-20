#!/usr/bin/env bash
# Bundled libRblas.so and libRlapack.so built from GNU R 4.6.2's own
# src/extra/blas and src/modules/lapack (scripts/r-src.sh), for R_HOME/lib
# so robigo's LAPACK routines (solve(), qr(), eigen(), svd(), chol()) work
# on machines without system liblapack.so.3, libblas.so.3 or libgfortran5
# (crates/robigo-rtcore/src/lapack.rs).
#
#   scripts/rlapack-build.sh [OUT_DIR]
#
# Prints OUT_DIR (which holds libRblas.so and libRlapack.so). Without
# OUT_DIR, caches under ${ROBIGO_RESEARCH_CACHE:-~/.cache/robigo-research}/rlapack
# keyed by the R source pin, this script, host_cpu, FC and CC, so rt-home.sh
# rebuilds copy the two libraries in milliseconds.
#
# Flags match scripts/lapack-build.sh (-ffp-contract=off so aarch64 computes
# x86_64's bits; -fno-tree-loop-vectorize so gfortran emits scalar libm calls,
# never libmvec _ZGV*). libRlapack.so carries RUNPATH $ORIGIN to find its
# sibling libRblas.so and a hidden C implementation of gfortran's sole
# runtime symbol (_gfortran_concat_string) so neither library depends on
# libgfortran.so.5 at runtime.
# R: src/extra/blas/Makefile.in, src/modules/lapack/Makefile.in
set -euo pipefail
caller_pwd=$PWD
cd "$(dirname "$0")/.."

[ $# -le 1 ] || { echo "rlapack-build: usage: rlapack-build.sh [OUT_DIR]" >&2; exit 2; }

src=$(scripts/r-src.sh)
FC=${FC:-gfortran}
CC=${CC:-cc}
fc_bin=${FC%% *}
cc_bin=${CC%% *}
command -v "$fc_bin" >/dev/null || { echo "rlapack-build: $fc_bin not found (install gfortran)" >&2; exit 2; }
command -v "$cc_bin" >/dev/null || { echo "rlapack-build: $cc_bin not found" >&2; exit 2; }
command -v make >/dev/null || { echo "rlapack-build: make not found" >&2; exit 2; }
command -v nm >/dev/null || { echo "rlapack-build: nm not found (install binutils)" >&2; exit 2; }
command -v ldd >/dev/null || { echo "rlapack-build: ldd not found" >&2; exit 2; }
command -v flock >/dev/null || { echo "rlapack-build: flock not found (install util-linux)" >&2; exit 2; }
command -v realpath >/dev/null || { echo "rlapack-build: realpath not found (install coreutils)" >&2; exit 2; }

req_syms=$(sed -n 's/.*sym(handle, b"\([a-z0-9_]*\)\\0").*/\1/p' crates/robigo-rtcore/src/lapack.rs)
[ -n "$req_syms" ] || { echo "rlapack-build: failed to extract dlsym symbols from crates/robigo-rtcore/src/lapack.rs" >&2; exit 1; }

host_cpu=$(uname -m)
fc_ver=$( { "$fc_bin" --version || :; } 2>/dev/null | head -1 )
cc_ver=$( { "$cc_bin" --version || :; } 2>/dev/null | head -1 )
stamp=$( { basename "$src"; cat scripts/rlapack-build.sh; echo "$host_cpu"; echo "$FC"; echo "$CC"; echo "$fc_ver"; echo "$cc_ver"; printf '%s\n' "$req_syms"; } | sha256sum | cut -c1-16 )
cache=${ROBIGO_RESEARCH_CACHE:-$HOME/.cache/robigo-research}/rlapack
if [ $# -eq 1 ]; then
  case "$1" in
    /*) out=$(realpath -m "$1") ;;
    *) out=$(realpath -m "$caller_pwd/$1") ;;
  esac
else
  out="$cache/$host_cpu-$stamp"
fi

lock="$cache/locks/$(printf '%s' "$out" | sha256sum | cut -c1-16).lock"
mkdir -p "$(dirname "$out")" "$(dirname "$lock")"
exec 7> "$lock"
flock 7

if [ -f "$out/stamp" ] && [ "$(cat "$out/stamp")" = "$stamp" ] \
   && [ -f "$out/libRblas.so" ] && [ -f "$out/libRlapack.so" ]; then
  echo "$out"
  exit 0
fi

if [ -e "$out" ] && { [ ! -d "$out" ] || { [ -n "$(ls -A "$out")" ] \
   && { [ ! -f "$out/stamp" ] || [ ! -f "$out/libRblas.so" ] || [ ! -f "$out/libRlapack.so" ]; }; }; }; then
  echo "rlapack-build: $out exists and is not an rlapack-build output directory; remove it or choose another OUT_DIR" >&2
  exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "${stage:-}"' EXIT

fflags="-O2 -frecursive -fPIC -ffp-contract=off -fno-tree-loop-vectorize"
fflags_noopt="-O0 -frecursive -fPIC -ffp-contract=off"

# Hidden implementation of GCC libgfortran's _gfortran_concat_string
# (libgfortran/intrinsics/string_intrinsics_inc.c), the only libgfortran
# symbol referenced by GNU R's dlapack.f / cmplx.f (via ILAENV character
# concatenations). Keeping it hidden avoids any dependency on libgfortran.so.5
# on target machines without gfortran installed and never collides with a
# host libgfortran.
cat > "$tmp/gfortran_compat.c" << 'EOF'
#include <stddef.h>
#include <string.h>

__attribute__((visibility("hidden")))
void _gfortran_concat_string(size_t destlen, char *dest,
                             size_t len1, const char *s1,
                             size_t len2, const char *s2) {
    if (len1 >= destlen) {
        memcpy(dest, s1, destlen);
        return;
    }
    memcpy(dest, s1, len1);
    dest += len1;
    destlen -= len1;
    if (len2 >= destlen) {
        memcpy(dest, s2, destlen);
        return;
    }
    memcpy(dest, s2, len2);
    memset(dest + len2, ' ', destlen - len2);
}
EOF

cat > "$tmp/blas_xerbla.c" << 'EOF'
#include <stddef.h>
#include <stdio.h>

/* Fallback BLAS/LAPACK error handler (R: src/main/print.c:xerbla).
   robigo validates arguments in Rust (crates/robigo-rtbuiltins/src/lapack.rs)
   before calling LAPACK, so this is only reached on an unexpected internal
   illegal-argument report. Defining xerbla_ in libRblas.so keeps both
   libRblas.so and libRlapack.so self-contained (zero undefined symbols under
   ldd -r / LD_BIND_NOW). */
void xerbla_(const char *srname, const int *info, size_t srname_len) {
    int len = srname_len > 20 ? 20 : (int)srname_len;
    fprintf(stderr, " ** On entry to %.*s parameter number %2d had an illegal value\n",
            len, srname ? srname : "", info ? *info : 0);
}
EOF

mkdir -p "$tmp/blas" "$tmp/lapack" "$tmp/lib"

cat > "$tmp/Makefile" << EOF
FC = $FC
CC = $CC
FFLAGS = $fflags
FFLAGS_NOOPT = $fflags_noopt
BLAS_SRC = $src/src/extra/blas
LAPACK_SRC = $src/src/modules/lapack

BLAS_OBJS = blas/blas.o blas/cmplxblas.o blas/blas2.o blas/cmplxblas2.o blas/blas_xerbla.o
LAPACK_MOD_OBJS = lapack/la_constants.o lapack/la_xisnan.o
LAPACK_F90_OBJS = lapack/dlartg.o lapack/dlassq.o lapack/zlartg.o lapack/zlassq.o
LAPACK_F_OBJS = lapack/dlamch.o lapack/dgemmtr.o lapack/zgemmtr.o lapack/dlapack.o lapack/cmplx.o
LAPACK_OBJS = \$(LAPACK_MOD_OBJS) \$(LAPACK_F90_OBJS) \$(LAPACK_F_OBJS) lapack/gfortran_compat.o

all: lib/libRblas.so lib/libRlapack.so

blas/%.o: \$(BLAS_SRC)/%.f
	\$(FC) \$(FFLAGS) -c \$< -o \$@

blas/%.o: \$(BLAS_SRC)/%.f90
	\$(FC) \$(FFLAGS) -c \$< -o \$@

blas/blas_xerbla.o: blas_xerbla.c
	\$(CC) -O2 -fPIC -c \$< -o \$@

lapack/la_constants.o: \$(LAPACK_SRC)/la_constants.f90
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/la_xisnan.o: \$(LAPACK_SRC)/la_xisnan.f90 lapack/la_constants.o
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/dlartg.o: \$(LAPACK_SRC)/dlartg.f90 lapack/la_constants.o
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/zlartg.o: \$(LAPACK_SRC)/zlartg.f90 lapack/la_constants.o
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/dlassq.o: \$(LAPACK_SRC)/dlassq.f90 lapack/la_constants.o lapack/la_xisnan.o
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/zlassq.o: \$(LAPACK_SRC)/zlassq.f90 lapack/la_constants.o lapack/la_xisnan.o
	\$(FC) \$(FFLAGS) -Jlapack -c \$< -o \$@

lapack/dlamch.o: \$(LAPACK_SRC)/dlamch.f
	\$(FC) \$(FFLAGS_NOOPT) -c \$< -o \$@

lapack/%.o: \$(LAPACK_SRC)/%.f
	\$(FC) \$(FFLAGS) -c \$< -o \$@

lapack/gfortran_compat.o: gfortran_compat.c
	\$(CC) -O2 -fPIC -c \$< -o \$@

lib/libRblas.so: \$(BLAS_OBJS)
	\$(CC) -shared -Wl,-soname,libRblas.so -o \$@ \$(BLAS_OBJS) -lm

lib/libRlapack.so: \$(LAPACK_OBJS) lib/libRblas.so
	\$(CC) -shared -Wl,-soname,libRlapack.so -Wl,-rpath,'\$\$ORIGIN' -o \$@ \$(LAPACK_OBJS) -Llib -lRblas -lm
EOF

jobs=${CARGO_BUILD_JOBS:-$(nproc)}
echo "rlapack-build: building libRblas.so and libRlapack.so from GNU R 4.6.2 with ${fc_ver:-$FC}" >&2
make -C "$tmp" -j"$jobs" >"$tmp/make.log" 2>&1 ||
  { tail -40 "$tmp/make.log" >&2; echo "rlapack-build: make failed" >&2; exit 1; }

undef=$(nm -D --undefined-only "$tmp/lib/libRblas.so" "$tmp/lib/libRlapack.so")
if printf '%s\n' "$undef" | grep '_ZGV' >/dev/null; then
  echo "rlapack-build: the libraries call libmvec's vector math (_ZGV*); expected scalar libm" >&2
  exit 1
fi
if printf '%s\n' "$undef" | grep '_gfortran_' >/dev/null; then
  echo "rlapack-build: unexpected undefined _gfortran_ symbols in bundled LAPACK:" >&2
  printf '%s\n' "$undef" | grep '_gfortran_' >&2
  exit 1
fi

# Every LAPACK entry point robigo resolves with dlsym must be exported
# (derived from crates/robigo-rtcore/src/lapack.rs load_system_lapack above):
# a missing or renamed R source object must fail here, not as a dlsym miss on
# a target machine. Omit grep -q so printf never dies from SIGPIPE under
# set -o pipefail.
lapack_syms=$(nm -D --defined-only "$tmp/lib/libRlapack.so")
for sym in $req_syms; do
  printf '%s\n' "$lapack_syms" | grep -w "$sym" >/dev/null ||
    { echo "rlapack-build: libRlapack.so does not export $sym" >&2; exit 1; }
done

# Every undefined reference in libRblas.so and libRlapack.so must resolve
# against libRblas.so + libc/libm (RTLD_LAZY would otherwise defer a missing
# BLAS symbol to a runtime lookup error on a LAPACK-less target).
missing=$(LC_ALL=C ldd -r "$tmp/lib/libRblas.so" "$tmp/lib/libRlapack.so" 2>&1 | grep 'undefined symbol' || :)
if [ -n "$missing" ]; then
  printf '%s\n' "$missing" >&2
  echo "rlapack-build: bundled BLAS/LAPACK has unresolved symbol references" >&2
  exit 1
fi

stage=$(mktemp -d "$(dirname "$out")/.rlapack-stage.XXXXXX")
cp "$tmp/lib/libRblas.so" "$tmp/lib/libRlapack.so" "$stage/"
echo "$stamp" > "$stage/stamp"
rm -rf "$out"
mv "$stage" "$out"
echo "$out"
