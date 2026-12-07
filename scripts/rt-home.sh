#!/usr/bin/env bash
# robigo-rt's R_HOME tree (m2m3-plan F7b, option A): made from the pinned
# GNU R 4.6.2 tarball's tree (scripts/r-src.sh) as GNU R's own build makes
# its library before the databases exist, so that robigo-rt evaluates base
# from source (L2's stage 0, main.c's R_ReplFile of library/base/R/base) and
# loads namespaces from source (loadNamespace's sys.source of
# library/PKG/R/PKG). L4's build adds the databases to the same tree.
#   scripts/rt-home.sh [DIR]    # default .robigo/rt-home
# What each file is, after the build rule that makes it:
#   library/base/R/base       basepkg.mk mkRbase: `cat $(RSRC)` (R/*.R, R/unix/*.R
#                             in LC_COLLATE=C order), @WHICH@ substituted
#   library/base/R/Rprofile   profile/Makefile: Common.R then Rprofile.unix
#   library/PKG/DESCRIPTION   DESCRIPTION.in with @VERSION@ (config.status)
#   library/PKG/NAMESPACE     the package's NAMESPACE
#   library/PKG/R/PKG         mkR1/mkRbase's all.R, for compiler and tools
#   share/                    share/Makefile.in's install-sources: R/*.R,
#                             bibliographies/*.R, dictionaries/*.txt,
#                             encodings/*, java/*, licenses/*, make/*.mk,
#                             Rd/macros/*, sh/*.sh, texmf/bibtex/{bib,bst}/*,
#                             texmf/tex/latex/* (no zoneinfo: the oracle's
#                             configure uses the system's; install-sources2's
#                             .rds files are made by R, L4's build)
#   etc/Renviron              etc/Makefile.in's: Renviron.in with configure's
#                             values on the oracle image (and its Debian line)
#   include/Rmath.h           src/include/Makefile's Rmath.h: config.status's
#                             Rmath.h0 from Rmath.h0.in (@PACKAGE_VERSION@, and
#                             @RMATH_HAVE_WORKING_LOG1P@ as configure finds it
#                             on the oracle image: glibc's log1p works)
#   library/tools/libs/tools.so
#                             tools' native code (src/library/tools/src, its
#                             Makefile.in's flags: -DHAVE_CONFIG_H and
#                             C_VISIBILITY), built against robigo's headers for
#                             GNU R's natives (crates/robigo-rtapi/internal,
#                             docs/g3.md §10) and the C API's, then the
#                             tarball's public ones and the tree's include/:
#                             nothing from an installed R
# The tree is rebuilt when the tarball's tree or this script changes (the
# stamp holds both hashes).
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-.robigo/rt-home}
# (no trailing slash or /.: the lock is the tree's sibling)
while [ "$out" != / ] && { [ "${out%/}" != "$out" ] || [ "${out%/.}" != "$out" ]; }; do
  out=${out%/}
  out=${out%/.}
done
[ -n "$out" ] || out=/
# one build of the tree at a time (another's rm and mv would interleave
# with this one's, or swap the tree under scripts/rt-home-db.sh's copy)
mkdir -p "$(dirname "$out")"
exec 8> "$out.lock"
flock 8
src=$(scripts/r-src.sh)
version=4.6.2
# configure's WHICH on the oracle image (Sys.which's body there)
which_path=/usr/bin/which
# robigo_layout.h, which robigo-heap's build writes (its out_dir: the one
# build script run of robigo-heap's; cargo's errors stay on stderr)
layout=$(cargo build -q --release --locked -p robigo-heap --message-format=json | python3 -c '
import json, sys
dirs = []
for line in sys.stdin:
    m = json.loads(line)
    if m.get("reason") == "build-script-executed" and "/robigo-heap#" in m.get("package_id", ""):
        dirs.append(m["out_dir"] + "/include")
if len(dirs) != 1:
    sys.exit(f"rt-home.sh: {len(dirs)} build script runs of robigo-heap, not one")
print(dirs[0])
')
[ -f "$layout/robigo_layout.h" ] || { echo "rt-home.sh: no robigo_layout.h from robigo-heap's build" >&2; exit 1; }
cc=${CC:-cc}
fc=${FC:-gfortran}
headers=(crates/robigo-rtapi/internal crates/robigo-rtapi/include crates/robigo-rtcore/include "$layout")
# the natives' inputs: the headers, in C order whatever the caller's locale
# (the stamp is their hash), and the compilers (the sources are the
# tarball's, named by its directory)
hfiles=()
for d in "${headers[@]}"; do
  mapfile -t hs < <(find "$d" -maxdepth 1 -name '*.h' -type f | LC_ALL=C sort)
  [ "${#hs[@]}" -gt 0 ] || { echo "rt-home.sh: no headers in $d" >&2; exit 1; }
  hfiles+=("${hs[@]}")
done
natives=$( (cat "${hfiles[@]}" && "$cc" --version && "$fc" --version) | sha256sum | cut -c1-16)
stamp="$(basename "$src") $(sha256sum "$0" | cut -c1-16) $natives"
if [ -f "$out/.rt-home" ] && [ "$(cat "$out/.rt-home")" = "$stamp" ] && [ -x "$out/bin/Rscript" ]; then
  echo "$out"
  exit 0
fi
tmp=$(mktemp -d "${out%/*}/.rt-home.XXXXXX" 2>/dev/null || { mkdir -p "${out%/*}"; mktemp -d "${out%/*}/.rt-home.XXXXXX"; })
trap 'rm -rf "$tmp"' EXIT
lib=$src/src/library
desc() { sed -e "s/@VERSION@/$version/g" "$lib/$1/DESCRIPTION.in" > "$tmp/library/$1/DESCRIPTION"; }
mkdir -p "$tmp/library/base/R"
# shellcheck disable=SC2046 # the file list, as the Makefile's RSRC
(cd "$lib/base" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R R/unix/*.R)) |
  sed -e "s:@WHICH@:$which_path:" > "$tmp/library/base/R/base"
cat "$lib/profile/Common.R" "$lib/profile/Rprofile.unix" > "$tmp/library/base/R/Rprofile"
desc base
for pkg in compiler tools graphics grid; do
  mkdir -p "$tmp/library/$pkg/R"
  desc "$pkg"
  cp "$lib/$pkg/NAMESPACE" "$tmp/library/$pkg/NAMESPACE"
  # shellcheck disable=SC2046
  (cd "$lib/$pkg" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R)) > "$tmp/library/$pkg/R/$pkg"
done
# R: src/library/grid/Makefile.in (INSTDIRS = doc; native code is pure Rust in robigo-rtapi,
# libs/ exists so base::library.dynam's normalizePath(DLLpath, "/", TRUE) succeeds)
mkdir -p "$tmp/library/grid/doc" "$tmp/library/grid/libs"
cp -p "$lib/grid/inst/doc"/* "$tmp/library/grid/doc/"
# R: src/library/datasets/Makefile.in
mkdir -p "$tmp/library/datasets/data"
desc datasets
cp "$lib/datasets/NAMESPACE" "$tmp/library/datasets/NAMESPACE"
cp "$lib/datasets/data"/* "$tmp/library/datasets/data/"
# R: src/library/utils/Makefile.in
mkdir -p "$tmp/library/utils/R"
desc utils
cp "$lib/utils/NAMESPACE" "$tmp/library/utils/NAMESPACE"
# shellcheck disable=SC2046
(cd "$lib/utils" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R R/unix/*.R)) > "$tmp/library/utils/R/utils"
for d in Sweave doc misc; do
  mkdir -p "$tmp/library/utils/$d"
  cp "$lib/utils/inst/$d"/* "$tmp/library/utils/$d/"
done
iconv -l > "$tmp/library/utils/iconvlist" 2> /dev/null || touch "$tmp/library/utils/iconvlist"
# grDevices: R/*.R and R/unix/*.R, plus inst/{afm,enc,fonts,icc} (afm/*.afm gzipped)
mkdir -p "$tmp/library/grDevices/R"
desc grDevices
cp "$lib/grDevices/NAMESPACE" "$tmp/library/grDevices/NAMESPACE"
# shellcheck disable=SC2046
(cd "$lib/grDevices" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R R/unix/*.R)) > "$tmp/library/grDevices/R/grDevices"
for sub in afm enc fonts/Roboto fonts/Montserrat/static icc; do
  mkdir -p "$tmp/library/grDevices/$sub"
  cp -p "$lib/grDevices/inst/$sub"/* "$tmp/library/grDevices/$sub/"
done
gzip -9f "$tmp/library/grDevices/afm"/*.afm
# R: src/library/stats/Makefile.in (mkR1, front, instdirs)
mkdir -p "$tmp/library/stats/R" "$tmp/library/stats/doc"
desc stats
cp "$lib/stats/NAMESPACE" "$tmp/library/stats/NAMESPACE"
# shellcheck disable=SC2046
(cd "$lib/stats" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R)) > "$tmp/library/stats/R/stats"
for f in COPYRIGHTS.modreg SOURCES.ts; do
  cp -p "$lib/stats/$f" "$tmp/library/stats/$f"
done
cp -p "$lib/stats/inst/doc"/* "$tmp/library/stats/doc/"
# R: src/library/methods/Makefile.in (mkR2: prepends `.packageName <- "methods"`)
mkdir -p "$tmp/library/methods/R"
desc methods
cp "$lib/methods/NAMESPACE" "$tmp/library/methods/NAMESPACE"
{
  echo '.packageName <- "methods"'
  # shellcheck disable=SC2046
  (cd "$lib/methods" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R))
} > "$tmp/library/methods/R/methods"
# R: src/library/splines/Makefile.in (mkR1; pure-Rust native routines in robigo-rtapi, no .so)
mkdir -p "$tmp/library/splines/R" "$tmp/library/splines/libs"
desc splines
cp "$lib/splines/NAMESPACE" "$tmp/library/splines/NAMESPACE"
# shellcheck disable=SC2046
(cd "$lib/splines" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R)) > "$tmp/library/splines/R/splines"
# R: src/library/stats4/Makefile.in (mkR2: prepends `.packageName <- "stats4"`)
mkdir -p "$tmp/library/stats4/R"
desc stats4
cp "$lib/stats4/NAMESPACE" "$tmp/library/stats4/NAMESPACE"
{
  echo '.packageName <- "stats4"'
  # shellcheck disable=SC2046
  (cd "$lib/stats4" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R))
} > "$tmp/library/stats4/R/stats4"
# R: src/library/parallel/Makefile.in (mkR1, instdirs=doc; pure-Rust native routines in robigo-rtapi, no .so)
mkdir -p "$tmp/library/parallel/R" "$tmp/library/parallel/doc" "$tmp/library/parallel/libs"
desc parallel
cp "$lib/parallel/NAMESPACE" "$tmp/library/parallel/NAMESPACE"
# shellcheck disable=SC2046
(cd "$lib/parallel" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R R/unix/*.R)) > "$tmp/library/parallel/R/parallel"
cp -p "$lib/parallel/inst/doc"/* "$tmp/library/parallel/doc/"
# R: share/Makefile.in install-sources: each glob in its order, expanded once
# against the tarball's share/ (installdirs makes each one's directory)
share_globs=('R/*.R' 'bibliographies/*.R' 'dictionaries/*.txt' 'encodings/*' 'java/*' 'licenses/*'
  'make/*.mk' 'Rd/macros/*' 'sh/*.sh' 'texmf/bibtex/bib/*' 'texmf/bibtex/bst/*' 'texmf/tex/latex/*')
for g in "${share_globs[@]}"; do
  mkdir -p "$tmp/share/${g%/*}"
  # shellcheck disable=SC2206 # the glob, as the Makefile's `for f in $(srcdir)/$g`
  files=("$src"/share/$g)
  for f in "${files[@]}"; do
    # (an unmatched glob stays itself, which is no file)
    [ -f "$f" ] || { echo "rt-home.sh: share/$g: '${f#"$src"/}' is not a regular file of the tarball" >&2; exit 1; }
  done
  cp -p "${files[@]}" "$tmp/share/${g%/*}/"
done
# R: etc/Makefile.in's Renviron, config.status's etc/Renviron from
# Renviron.in, with configure's values on the oracle image; then the line
# Debian's line (set_R_LIBS_USER_and_SITE_in_Renviron.patch), written and
# then checked as this one string
libs_site="R_LIBS_SITE=\${R_LIBS_SITE:-'/usr/local/lib/R/site-library:%S'}"
# Debian's set_R_LIBS_USER_and_SITE_in_Renviron.patch changes, as the image
# reproduces it (.github/ci-image/oracle.Dockerfile)
mkdir -p "$tmp/etc"
cp -p "$src/etc/repositories" "$tmp/etc/repositories"
sed -e 's|@configure_input@|etc/Renviron.  Generated from Renviron.in by configure.|' \
  -e 's|@R_PLATFORM@|x86_64-pc-linux-gnu|' -e 's|@R_PAPERSIZE@|letter|' -e 's|@R_PRINTCMD@|/usr/bin/lpr|' \
  -e 's|@R_RD4PDF@|times,inconsolata,hyper|' -e 's|@TEXI2DVICMD@|texi2dvi|' -e 's|@R_GZIPCMD@|/bin/gzip -n|' \
  -e 's|@R_UNZIPCMD@|/usr/bin/unzip|' -e 's|@R_ZIPCMD@|/usr/bin/zip|' -e 's|@R_BZIPCMD@|/bin/bzip2|' \
  -e 's|@R_BROWSER@|xdg-open|' -e 's|@PAGER@|/usr/bin/pager|' -e 's|@R_PDFVIEWER@|/usr/bin/xdg-open|' \
  -e 's|@LN_S@|ln -s|' -e 's|@MAKE@|make|' -e 's|@SED@|/bin/sed|' -e 's|@TAR@|/bin/tar|' \
  -e 's|@STRIP_SHARED_LIB@|strip --strip-unneeded|' -e 's|@STRIP_STATIC_LIB@|strip --strip-debug|' \
  -e "s|^R_LIBS_SITE=.*|$libs_site|" \
  "$src/etc/Renviron.in" > "$tmp/etc/Renviron"
# every configure token substituted and Debian's line in place, or the
# file is not the oracle's
if grep -qE '@[A-Za-z_]+@' "$tmp/etc/Renviron"; then
  grep -oE '@[A-Za-z_]+@' "$tmp/etc/Renviron" | sed 's/^/rt-home.sh: etc\/Renviron keeps /' >&2
  exit 1
fi
grep -qxF "$libs_site" "$tmp/etc/Renviron" ||
  { echo "rt-home.sh: Renviron.in's R_LIBS_SITE line is not where rt-home.sh expects it" >&2; exit 1; }
mkdir -p "$tmp/include"
sed -e "s/@PACKAGE_VERSION@/$version/" -e "s/@RMATH_HAVE_WORKING_LOG1P@/# define HAVE_WORKING_LOG1P 1/" \
  "$src/src/include/Rmath.h0.in" > "$tmp/include/Rmath.h"
mkdir -p "$tmp/build/tools" "$tmp/library/tools/libs"
for f in "$lib/tools/src"/*.c; do
  "$cc" -std=gnu11 -O2 -fPIC -fvisibility=hidden -DHAVE_CONFIG_H "${headers[@]/#/-I}" -I"$src/src/include" \
    -I"$tmp/include" -I"$lib/tools/src" -c "$f" -o "$tmp/build/tools/$(basename "$f" .c).o"
done
"$cc" -shared -o "$tmp/library/tools/libs/tools.so" "$tmp/build/tools"/*.o
# R: src/library/utils/src/Makefile.in (SOURCES_C, PKG_CPPFLAGS, PKG_CFLAGS)
mkdir -p "$tmp/build/utils" "$tmp/library/utils/libs"
for f in init io size sock stubs utils hashtab; do
  "$cc" -std=gnu11 -O2 -fPIC -fvisibility=hidden -DHAVE_CONFIG_H "${headers[@]/#/-I}" -I"$src/src/include" \
    -I"$tmp/include" -I"$src/src/main" -I"$lib/utils/src" -c "$lib/utils/src/$f.c" -o "$tmp/build/utils/$f.o"
done
"$cc" -shared -o "$tmp/library/utils/libs/utils.so" "$tmp/build/utils"/*.o -llzma
# grDevices: pure-Rust built-in in robigo-rtapi (M8 L4; no grDevices.so on disk).
mkdir -p "$tmp/library/grDevices/libs"
# R: src/library/grDevices/src/cairo/Makefile.in — cairo.so module loaded by R_cairoCdynload
if pkg-config --exists cairo pangocairo 2>/dev/null; then
  mkdir -p "$tmp/build/cairo"
  cairo_defs=(-DHAVE_WORKING_CAIRO=1 -DHAVE_PANGOCAIRO=1)
  # shellcheck disable=SC2207
  cairo_cflags=($(pkg-config --cflags cairo pangocairo))
  # shellcheck disable=SC2207
  cairo_libs=($(pkg-config --libs cairo pangocairo))
  bmp_defs=()
  bmp_cflags=()
  bmp_libs=()
  cairo_caps=(cairo)
  if pkg-config --exists libpng 2>/dev/null; then
    bmp_defs+=(-DHAVE_PNG=1)
    cairo_caps+=(png)
    # shellcheck disable=SC2207
    bmp_cflags+=($(pkg-config --cflags libpng))
    # shellcheck disable=SC2207
    bmp_libs+=($(pkg-config --libs libpng))
  fi
  if pkg-config --exists libjpeg 2>/dev/null; then
    bmp_defs+=(-DHAVE_JPEG=1)
    cairo_caps+=(jpeg)
    # shellcheck disable=SC2207
    bmp_cflags+=($(pkg-config --cflags libjpeg))
    # shellcheck disable=SC2207
    bmp_libs+=($(pkg-config --libs libjpeg))
  fi
  if pkg-config --exists libtiff-4 2>/dev/null; then
    bmp_defs+=(-DHAVE_TIFF=1)
    cairo_caps+=(tiff)
    # shellcheck disable=SC2207
    bmp_cflags+=($(pkg-config --cflags libtiff-4))
    # shellcheck disable=SC2207
    bmp_libs+=($(pkg-config --libs libtiff-4))
  fi
  for f in "$lib/grDevices/src/cairo/cairoBM.c" "$src/src/modules/X11/rbitmap.c"; do
    "$cc" -std=gnu11 -O2 -fPIC -DHAVE_CONFIG_H \
      "${cairo_defs[@]}" -DHAVE_CAIRO_SVG=1 -DHAVE_CAIRO_PDF=1 -DHAVE_CAIRO_PS=1 ${bmp_defs[@]+"${bmp_defs[@]}"} \
      "${headers[@]/#/-I}" -I"$src/src/include" -I"$tmp/include" -I"$src/src/main" \
      -I"$src/src/modules/X11" -I"$lib/grDevices/src/cairo" \
      ${cairo_cflags[@]+"${cairo_cflags[@]}"} ${bmp_cflags[@]+"${bmp_cflags[@]}"} \
      -c "$f" -o "$tmp/build/cairo/$(basename "$f" .c).o"
  done
  "$cc" -shared -o "$tmp/library/grDevices/libs/cairo.so" "$tmp/build/cairo"/*.o ${bmp_libs[@]+"${bmp_libs[@]}"} ${cairo_libs[@]+"${cairo_libs[@]}"} -lm
  printf '%s\n' "${cairo_caps[@]}" > "$tmp/library/grDevices/libs/cairo.caps"
fi
# graphics: pure-Rust built-in in robigo-rtapi (M8 L4; empty libs/ dir for library.dynam's normalizePath, no graphics.so on disk).
mkdir -p "$tmp/library/graphics/libs"
# R: src/library/stats/src/Makefile.in (SOURCES_C, SOURCES_F)
mkdir -p "$tmp/build/stats" "$tmp/library/stats/libs"
for f in init.c kmeans.c \
  ansari.c bandwidths.c chisqsim.c d2x2xk.c fexact.c kendall.c ks.c \
  line.c smooth.c \
  prho.c swilk.c \
  ksmooth.c loessc.c monoSpl.c isoreg.c Srunmed.c \
  dblcen.c distance.c hclust-utils.c \
  nls.c rWishart.c \
  HoltWinters.c PPsum.c arima.c burg.c filter.c \
  mAR.c pacf.c starma.c stl.c port.c family.c sbart.c \
  approx.c loglin.c lowess.c massdist.c splines.c lm.c \
  complete_cases.c cov.c deriv.c fft.c fourier.c model.c optim.c optimize.c \
  integrate.c random.c distn.c zeroin.c rcont.c influence.c permdist.c; do
  "$cc" -std=gnu11 -O2 -fPIC -fvisibility=hidden -DHAVE_CONFIG_H "${headers[@]/#/-I}" -I"$src/src/include" \
    -I"$tmp/include" -I"$lib/stats/src" -c "$lib/stats/src/$f" -o "$tmp/build/stats/${f%.c}.o"
done
for f in bsplvd.f bvalue.f bvalus.f loessf.f ppr.f qsbart.f \
  sgram.f sinerp.f sslvrg.f stxwx.f \
  hclust.f kmns.f \
  eureka.f portsrc.f lminfl.f; do
  "$fc" -O2 -fPIC -fvisibility=hidden -c "$lib/stats/src/$f" -o "$tmp/build/stats/${f%.f}.o"
done
"$cc" -shared -o "$tmp/library/stats/libs/stats.so" "$tmp/build/stats"/*.o -llapack -lblas -lgfortran -lm
# R: src/library/methods/src/Makefile.in (SOURCES_C)
mkdir -p "$tmp/build/methods" "$tmp/library/methods/libs"
for f in do_substitute_direct.c init.c methods_list_dispatch.c \
  slot.c class_support.c tests.c utils.c; do
  "$cc" -std=gnu11 -O2 -fPIC -fvisibility=hidden -DHAVE_CONFIG_H "${headers[@]/#/-I}" -I"$src/src/include" \
    -I"$tmp/include" -I"$lib/methods/src" -c "$lib/methods/src/$f" -o "$tmp/build/methods/${f%.c}.o"
done
"$cc" -shared -o "$tmp/library/methods/libs/methods.so" "$tmp/build/methods"/*.o
rm -rf "$tmp/build"
# Package-build support (R CMD INSTALL / R CMD SHLIB): Makeconf and public headers
# (robigo's Rinternals.h/Rconfig.h/Rversion.h/robigo_capi.h + GNU R 4.6.2's
# under include/gnur/ for #include_next).
mkdir -p "$tmp/include/gnur/R_ext"
cp -p "$src/src/include/"*.h "$tmp/include/gnur/"
cp -p "$src/src/include/R_ext/"*.h "$tmp/include/gnur/R_ext/"
cp -p "$tmp/include/Rmath.h" "$tmp/include/gnur/Rmath.h"
cp -p crates/robigo-rtapi/include/*.h "$tmp/include/"
cp -p crates/robigo-rtcore/include/robigo_capi.h "$tmp/include/"
cat > "$tmp/etc/Makeconf" <<'MAKECONF'
include $(R_SHARE_DIR)/make/vars.mk
AR = ar
BLAS_LIBS = -lblas
CC = gcc
CFLAGS = -g -O2
CC17 = gcc -std=gnu17
C17FLAGS = -g -O2
CC23 = gcc
C23FLAGS = -g -O2
CC90 = gcc -std=gnu90
C90FLAGS = -g -O2
CC99 = gcc -std=gnu99
C99FLAGS = -g -O2
CPICFLAGS = -fPIC
CPPFLAGS = -I/usr/local/include
C_VISIBILITY = -fvisibility=hidden
CXX = g++ -std=gnu++17
CXXFLAGS = -g -O2
CXXPICFLAGS = -fPIC
CXX11 = g++
CXX11FLAGS = -g -O2
CXX11PICFLAGS = -fPIC
CXX11STD = -std=gnu++11
CXX14 = g++
CXX14FLAGS = -g -O2
CXX14PICFLAGS = -fPIC
CXX14STD = -std=gnu++14
CXX17 = g++
CXX17FLAGS = -g -O2
CXX17PICFLAGS = -fPIC
CXX17STD = -std=gnu++17
CXX20 = g++
CXX20FLAGS = -g -O2
CXX20PICFLAGS = -fPIC
CXX20STD = -std=gnu++20
CXX_VISIBILITY = -fvisibility=hidden
DYLIB_EXT = .so
DYLIB_LD = $(CC)
DYLIB_LDFLAGS = -shared
DYLIB_LINK = $(DYLIB_LD) $(DYLIB_LDFLAGS) $(LDFLAGS)
ECHO = echo
ECHO_C =
ECHO_N = -n
ECHO_T =
FC = gfortran
FCFLAGS = -g -O2
FPICFLAGS = -fPIC
FLIBS = -lgfortran -lm
LAPACK_LIBS = -llapack
LDFLAGS =
LIBM = -lm
LIBR = 
LIBR0 = 
LIBR1 = 
LIBS = -lm
MAIN_LD = $(CC)
MAIN_LDFLAGS = -Wl,--export-dynamic
MAIN_LINK = $(MAIN_LD) $(MAIN_LDFLAGS) $(LDFLAGS)
MKINSTALLDIRS = $(R_HOME)/bin/mkinstalldirs
RANLIB = ranlib
R_XTRA_CFLAGS =
R_XTRA_CPPFLAGS = -I"$(R_INCLUDE_DIR)" -I"$(R_INCLUDE_DIR)/gnur" -DNDEBUG
R_XTRA_CXXFLAGS =
R_XTRA_FFLAGS =
SHLIB_CFLAGS =
SHLIB_CXXFLAGS =
SHLIB_CXXLD = $(CXX)
SHLIB_CXXLDFLAGS = -shared
SHLIB_CXX11LD = $(CXX11) $(CXX11STD)
SHLIB_CXX11LDFLAGS = -shared
SHLIB_CXX14LD = $(CXX14) $(CXX14STD)
SHLIB_CXX14LDFLAGS = -shared
SHLIB_CXX17LD = $(CXX17) $(CXX17STD)
SHLIB_CXX17LDFLAGS = -shared
SHLIB_CXX20LD = $(CXX20) $(CXX20STD)
SHLIB_CXX20LDFLAGS = -shared
SHLIB_EXT = .so
SHLIB_FFLAGS =
SHLIB_LD = $(CC)
SHLIB_LDFLAGS = -shared
SHLIB_LIBADD = 
SHLIB_LINK = $(SHLIB_LD) $(SHLIB_LDFLAGS) $(LIBR0) $(LDFLAGS)
STRIP_SHARED_LIB = strip --strip-unneeded
STRIP_STATIC_LIB = strip --strip-debug
ALL_CFLAGS = $(PKG_CFLAGS) $(CPICFLAGS) $(SHLIB_CFLAGS) $(CFLAGS)
ALL_CPPFLAGS = -I"$(R_INCLUDE_DIR)" -I"$(R_INCLUDE_DIR)/gnur" -DNDEBUG $(PKG_CPPFLAGS) $(CLINK_CPPFLAGS) $(CPPFLAGS)
ALL_CXXFLAGS = $(PKG_CXXFLAGS) $(CXXPICFLAGS) $(SHLIB_CXXFLAGS) $(CXXFLAGS)
ALL_FFLAGS = $(PKG_FFLAGS) $(FPICFLAGS) $(SHLIB_FFLAGS) $(FFLAGS)
ALL_LIBS = $(PKG_LIBS) $(SHLIB_LIBADD) $(LIBR) $(LIBINTL)
.SUFFIXES: .c .cc .cpp .d .f .f90 .f95 .m .mm .M .o
.c.o:
	$(CC) $(ALL_CPPFLAGS) $(ALL_CFLAGS) -c $< -o $@
.cc.o:
	$(CXX) $(ALL_CPPFLAGS) $(ALL_CXXFLAGS) -c $< -o $@
.cpp.o:
	$(CXX) $(ALL_CPPFLAGS) $(ALL_CXXFLAGS) -c $< -o $@
.f.o:
	$(FC) $(ALL_FFLAGS) -c $< -o $@
MAKECONF
mkdir -p "$tmp/bin"
cat > "$tmp/bin/Rscript" <<'RSCRIPTWRAPPER'
#!/bin/sh
# Minimal Rscript wrapper for robigo-rt (e.g. parallel::makeCluster PSOCK workers).
set -e
here=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
bin=${ROBIGO_RT_BIN:-${ROBIGO:-$(dirname "$here")/bin/robigo-rt}}
if [ ! -x "$bin" ]; then
  echo "rt-home bin/Rscript: set ROBIGO_RT_BIN (no robigo-rt at $bin)" >&2
  exit 2
fi
export R_HOME="$here"
export R_SHARE_DIR="$here/share"
export R_INCLUDE_DIR="$here/include"
export R_DOC_DIR="$here/doc"
exec "$bin" "$@"
RSCRIPTWRAPPER
chmod +x "$tmp/bin/Rscript"
echo "$stamp" > "$tmp/.rt-home"
rm -rf "$out"
mv "$tmp" "$out"
trap - EXIT
echo "$out"
