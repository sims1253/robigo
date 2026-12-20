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
host_os=$(uname -s)
is_windows=0
case "$host_os" in
  Darwin)
    dylib_ext=dylib
    ;;
  MINGW* | MSYS* | CYGWIN*)
    dylib_ext=dll
    is_windows=1
    ;;
  *)
    dylib_ext=so
    ;;
esac
sha256_hash() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}
abs_path() {
  python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$1"
}
command -v "$fc_bin" >/dev/null || { echo "rlapack-build: $fc_bin not found (install gfortran)" >&2; exit 2; }
command -v "$cc_bin" >/dev/null || { echo "rlapack-build: $cc_bin not found" >&2; exit 2; }
command -v make >/dev/null || { echo "rlapack-build: make not found" >&2; exit 2; }
command -v nm >/dev/null || { echo "rlapack-build: nm not found (install binutils)" >&2; exit 2; }
if [ "$is_windows" -eq 1 ]; then
  command -v objdump >/dev/null || { echo "rlapack-build: objdump not found (install binutils)" >&2; exit 2; }
elif [ "$host_os" != Darwin ]; then
  command -v ldd >/dev/null || { echo "rlapack-build: ldd not found" >&2; exit 2; }
fi

req_syms=$(sed -n 's/.*sym(handle, b"\([a-z0-9_]*\)\\0").*/\1/p' crates/robigo-rtcore/src/lapack.rs)
[ -n "$req_syms" ] || { echo "rlapack-build: failed to extract dlsym symbols from crates/robigo-rtcore/src/lapack.rs" >&2; exit 1; }

host_cpu=$(uname -m)
case "$host_cpu" in arm64) host_cpu=aarch64 ;; esac
fc_ver=$( { "$fc_bin" --version || :; } 2>/dev/null | head -1 )
cc_ver=$( { "$cc_bin" --version || :; } 2>/dev/null | head -1 )
stamp=$( { basename "$src"; cat scripts/rlapack-build.sh; echo "$host_os"; echo "$host_cpu"; echo "$FC"; echo "$CC"; echo "$fc_ver"; echo "$cc_ver"; printf '%s\n' "$req_syms"; } | sha256_hash | cut -c1-16 )
cache=${ROBIGO_RESEARCH_CACHE:-$HOME/.cache/robigo-research}/rlapack
if [ $# -eq 1 ]; then
  case "$1" in
    /*) out=$(abs_path "$1") ;;
    *) out=$(abs_path "$caller_pwd/$1") ;;
  esac
else
  out="$cache/$host_cpu-$stamp"
fi

lock="$cache/locks/$(printf '%s' "$out" | sha256_hash | cut -c1-16).lock"
mkdir -p "$(dirname "$out")" "$(dirname "$lock")"
lock_dir=
if command -v flock >/dev/null 2>&1; then
  exec 7> "$lock"
  flock 7
else
  lock_dir="$lock.d"
  while ! mkdir "$lock_dir" 2>/dev/null; do
    sleep 0.1
  done
  trap 'rmdir "$lock_dir" 2>/dev/null || true' EXIT
fi

if [ -f "$out/stamp" ] && [ "$(cat "$out/stamp")" = "$stamp" ] \
   && [ -f "$out/libRblas.$dylib_ext" ] && [ -f "$out/libRlapack.$dylib_ext" ]; then
  echo "$out"
  exit 0
fi

if [ -e "$out" ] && { [ ! -d "$out" ] || { [ -n "$(ls -A "$out")" ] \
   && { [ ! -f "$out/stamp" ] || [ ! -f "$out/libRblas.$dylib_ext" ] || [ ! -f "$out/libRlapack.$dylib_ext" ]; }; }; }; then
  echo "rlapack-build: $out exists and is not an rlapack-build output directory; remove it or choose another OUT_DIR" >&2
  exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "${stage:-}"; [ -n "$lock_dir" ] && rmdir "$lock_dir" 2>/dev/null || true' EXIT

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

#ifndef _WIN32
__attribute__((visibility("hidden")))
#endif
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
   illegal-argument report. Defining xerbla_ in libRblas keeps both
   libRblas and libRlapack self-contained (zero undefined symbols). */
void xerbla_(const char *srname, const int *info, size_t srname_len) {
    int len = srname_len > 20 ? 20 : (int)srname_len;
    fprintf(stderr, " ** On entry to %.*s parameter number %2d had an illegal value\n",
            len, srname ? srname : "", info ? *info : 0);
}
EOF

mkdir -p "$tmp/blas" "$tmp/lapack" "$tmp/lib"

if [ "$is_windows" -eq 1 ]; then
  # Copy Fortran sources into relative subdirectories so MinGW/MSYS make never
  # chokes on drive-letter colons (`C:/...`) or POSIX `/c/...` paths in rules.
  mkdir -p "$tmp/src_blas" "$tmp/src_lapack"
  cp -p "$src/src/extra/blas/"*.f "$src/src/extra/blas/"*.f90 "$tmp/src_blas/" 2>/dev/null || true
  cp -p "$src/src/modules/lapack/"*.f "$src/src/modules/lapack/"*.f90 "$tmp/src_lapack/" 2>/dev/null || true
  blas_src_var="src_blas"
  lapack_src_var="src_lapack"
  blas_link='$(CC) -shared -static-libgcc -Wl,--export-all-symbols -Wl,--out-implib,lib/libRblas.dll.a -o $@ $(BLAS_OBJS) -lm'
  lapack_link='$(CC) -shared -static-libgcc -Wl,--export-all-symbols -Wl,--exclude-symbols,_gfortran_concat_string -o $@ $(LAPACK_OBJS) -Llib -lRblas -lm'
elif [ "$host_os" = Darwin ]; then
  blas_src_var="$src/src/extra/blas"
  lapack_src_var="$src/src/modules/lapack"
  blas_link='$(CC) -dynamiclib -Wl,-install_name,@loader_path/libRblas.dylib -Wl,-headerpad_max_install_names -o $@ $(BLAS_OBJS) -lm'
  lapack_link='$(CC) -dynamiclib -Wl,-install_name,@loader_path/libRlapack.dylib -Wl,-headerpad_max_install_names -o $@ $(LAPACK_OBJS) -Llib -lRblas -lm'
else
  blas_src_var="$src/src/extra/blas"
  lapack_src_var="$src/src/modules/lapack"
  blas_link='$(CC) -shared -Wl,-soname,libRblas.so -o $@ $(BLAS_OBJS) -lm'
  lapack_link='$(CC) -shared -Wl,-soname,libRlapack.so -Wl,-rpath,'\''$$ORIGIN'\'' -o $@ $(LAPACK_OBJS) -Llib -lRblas -lm'
fi

cat > "$tmp/Makefile" << EOF
FC = $FC
CC = $CC
FFLAGS = $fflags
FFLAGS_NOOPT = $fflags_noopt
BLAS_SRC = $blas_src_var
LAPACK_SRC = $lapack_src_var

BLAS_OBJS = blas/blas.o blas/cmplxblas.o blas/blas2.o blas/cmplxblas2.o blas/blas_xerbla.o
LAPACK_MOD_OBJS = lapack/la_constants.o lapack/la_xisnan.o
LAPACK_F90_OBJS = lapack/dlartg.o lapack/dlassq.o lapack/zlartg.o lapack/zlassq.o
LAPACK_F_OBJS = lapack/dlamch.o lapack/dgemmtr.o lapack/zgemmtr.o lapack/dlapack.o lapack/cmplx.o
LAPACK_OBJS = \$(LAPACK_MOD_OBJS) \$(LAPACK_F90_OBJS) \$(LAPACK_F_OBJS) lapack/gfortran_compat.o

all: lib/libRblas.$dylib_ext lib/libRlapack.$dylib_ext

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

lib/libRblas.$dylib_ext: \$(BLAS_OBJS)
	$blas_link

lib/libRlapack.$dylib_ext: \$(LAPACK_OBJS) lib/libRblas.$dylib_ext
	$lapack_link
EOF

if [ -n "${CARGO_BUILD_JOBS:-}" ]; then
  jobs=$CARGO_BUILD_JOBS
elif command -v nproc >/dev/null 2>&1; then
  jobs=$(nproc)
else
  jobs=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
fi
echo "rlapack-build: building libRblas.$dylib_ext and libRlapack.$dylib_ext from GNU R 4.6.2 with ${fc_ver:-$FC}" >&2
make -C "$tmp" -j"$jobs" >"$tmp/make.log" 2>&1 ||
  { tail -40 "$tmp/make.log" >&2; echo "rlapack-build: make failed" >&2; exit 1; }

if [ "$is_windows" -eq 1 ]; then
  undef=$(objdump -p "$tmp/lib/libRblas.dll" "$tmp/lib/libRlapack.dll" | awk '/There is an import table/,/There is an export table/')
elif [ "$host_os" = Darwin ]; then
  undef=$(nm -u "$tmp/lib/libRblas.dylib" "$tmp/lib/libRlapack.dylib")
else
  undef=$(nm -D --undefined-only "$tmp/lib/libRblas.so" "$tmp/lib/libRlapack.so")
fi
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
if [ "$is_windows" -eq 1 ]; then
  lapack_syms=$(objdump -p "$tmp/lib/libRlapack.dll")
elif [ "$host_os" = Darwin ]; then
  lapack_syms=$(nm -gU "$tmp/lib/libRlapack.dylib" | sed 's/.* _//')
else
  lapack_syms=$(nm -D --defined-only "$tmp/lib/libRlapack.so")
fi
for sym in $req_syms; do
  printf '%s\n' "$lapack_syms" | grep -w "$sym" >/dev/null ||
    { echo "rlapack-build: libRlapack.$dylib_ext does not export $sym" >&2; exit 1; }
done

# Every undefined reference in libRblas and libRlapack must resolve against
# libRblas + system libs (on macOS two-level namespace ld64 and on Windows PE
# linkers already reject undefined symbols at link time; also verify no
# libgfortran dependency).
if [ "$is_windows" -eq 1 ]; then
  if objdump -p "$tmp/lib/libRblas.dll" "$tmp/lib/libRlapack.dll" | grep -i 'DLL Name:.*libgfortran' >/dev/null; then
    echo "rlapack-build: bundled BLAS/LAPACK unexpectedly depends on libgfortran" >&2
    exit 1
  fi
elif [ "$host_os" = Darwin ]; then
  if otool -L "$tmp/lib/libRblas.dylib" "$tmp/lib/libRlapack.dylib" | grep 'libgfortran' >/dev/null; then
    echo "rlapack-build: bundled BLAS/LAPACK unexpectedly depends on libgfortran" >&2
    exit 1
  fi
else
  missing=$(LC_ALL=C ldd -r "$tmp/lib/libRblas.so" "$tmp/lib/libRlapack.so" 2>&1 | grep 'undefined symbol' || :)
  if [ -n "$missing" ]; then
    printf '%s\n' "$missing" >&2
    echo "rlapack-build: bundled BLAS/LAPACK has unresolved symbol references" >&2
    exit 1
  fi
fi

stage=$(mktemp -d "$(dirname "$out")/.rlapack-stage.XXXXXX")
cp "$tmp/lib/libRblas.$dylib_ext" "$tmp/lib/libRlapack.$dylib_ext" "$stage/"
echo "$stamp" > "$stage/stamp"
rm -rf "$out"
mv "$stage" "$out"
echo "$out"
