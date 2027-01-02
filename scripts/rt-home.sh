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
#   share/robigo/             robigo's: the C++ tests' features of
#                             bin/robigo-probe (scripts/rhome/cxx-features.cc)
#   etc/Renviron              etc/Makefile.in's: Renviron.in with robigo's own
#                             R_LIBS_USER / R_LIBS_SITE (apart from GNU R's)
#                             and host_cpu's R_PLATFORM
#   lib/libRblas.so,          GNU R's bundled BLAS and LAPACK (src/extra/blas,
#   lib/libRlapack.so         src/modules/lapack; scripts/rlapack-build.sh)
#                             when gfortran is installed, loaded as fallback
#                             when no system liblapack.so.3 is present
#   include/Rmath.h           src/include/Makefile's Rmath.h: config.status's
#                             Rmath.h0 from Rmath.h0.in (@PACKAGE_VERSION@, and
#                             @RMATH_HAVE_WORKING_LOG1P@ as configure finds it
#                             on the oracle image: glibc's log1p works)
#   library/PKG/libs/         empty directory for every base package with
#                             built-in pure-Rust native routines in robigo-rtapi
#                             (zero base-package .so files under library/;
#                             optional grDevices/libs/cairo.so is built when
#                             cairo/pangocairo is installed; libs/ exists so
#                             base::library.dynam's normalizePath succeeds)
#   COPYING, doc/*, bin/pager, library/base/CITATION, library/*/demo/*
#                             GNU R's installed docs, pager wrapper, citation,
#                             and base-package demos (Makefile.in, doc/Makefile.in)
#   etc/Makeconf, etc/ldpaths etc/Makefile.in's, config.status's from the
#                             .in files with scripts/rhome/Makeconf.vars; the
#                             toolchain's values are found where a package is
#                             built (bin/robigo-probe, Makeconf.head.mk)
#   bin/Rcmd, bin/INSTALL, ... src/scripts/Makefile.in's install-cmds: the R CMD
#                             tools, GNU R's own; bin/R and bin/Rscript run the
#                             robigo binary (scripts/rhome/launcher.in)
#   include/                  robigo's C API headers, GNU R's under include/gnur
# The tree is rebuilt when the tarball's tree, this script or scripts/rhome
# changes (the stamp holds their hashes).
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
lock_dir=
cleanup() {
  [ -n "${tmp:-}" ] && rm -rf "$tmp"
  [ -n "$lock_dir" ] && rmdir "$lock_dir" 2>/dev/null || true
}
trap cleanup EXIT
if command -v flock >/dev/null 2>&1; then
  exec 8> "$out.lock"
  flock 8
else
  lock_dir="$out.lock.d"
  while ! mkdir "$lock_dir" 2>/dev/null; do
    sleep 0.1
  done
fi
sha256_hash() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}
host_os=$(uname -s)
case "$host_os" in
  Darwin)
    dylib_ext=dylib
    r_ostype=unix
    ;;
  MINGW* | MSYS* | CYGWIN*)
    dylib_ext=dll
    r_ostype=windows
    ;;
  *)
    dylib_ext=so
    r_ostype=unix
    ;;
esac
src=$(scripts/r-src.sh)
version=4.6.2
# configure's WHICH on the oracle image (Sys.which's body there)
which_path=/usr/bin/which
# Public C-API headers copied into include/ for CRAN package builds (R CMD SHLIB / INSTALL).
# When cairo/pangocairo is installed, optional grDevices/libs/cairo.so also uses internal headers + cc.
cc=${CC:-cc}
cc_bin=${cc%% *}
fc=${FC:-gfortran}
fc_bin=${fc%% *}
has_cairo=0
if pkg-config --exists cairo pangocairo 2>/dev/null; then
  has_cairo=1
fi
has_rlapack=0
case "$fc_bin" in
  *gfortran*)
    if command -v "$fc_bin" >/dev/null 2>&1 && command -v "$cc_bin" >/dev/null 2>&1; then
      has_rlapack=1
    fi
    ;;
esac
headers=(crates/robigo-rtapi/include crates/robigo-rtcore/include)
layout=""
if [ "$has_cairo" -eq 1 ]; then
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
  headers=(crates/robigo-rtapi/internal "${headers[@]}" "$layout")
fi
hfiles=()
for d in "${headers[@]}"; do
  hs=()
  while IFS= read -r h; do
    hs+=("$h")
  done < <(find "$d" -maxdepth 1 -name '*.h' -type f | LC_ALL=C sort)
  [ "${#hs[@]}" -gt 0 ] || { echo "rt-home.sh: no headers in $d" >&2; exit 1; }
  hfiles+=("${hs[@]}")
done
if [ "$has_cairo" -eq 1 ]; then
  hdr_hash=$( (cat "${hfiles[@]}" && "$cc" --version) | sha256_hash | cut -c1-16)
else
  hdr_hash=$(cat "${hfiles[@]}" | sha256_hash | cut -c1-16)
fi
# (scripts/rhome, all of it: etc/Makeconf's and bin/'s sources)
rhome_hash=$(cd scripts/rhome && find . -type f | LC_ALL=C sort | while IFS= read -r f; do sha256_hash "$f"; done | sha256_hash | cut -c1-16)
# etc/Makeconf's values that configure sets by this machine's CPU
# (Makeconf.<host_cpu>.vars: the tree is built where its binary runs), so
# a tree is this CPU's (cpu= in the stamp)
host_cpu=$(uname -m)
case "$host_cpu" in arm64) host_cpu=aarch64 ;; esac
if [ ! -f "scripts/rhome/Makeconf.$host_cpu.vars" ]; then
  echo "rt-home.sh: robigo: etc/Makeconf for host_cpu '$host_cpu' is not implemented yet (no scripts/rhome/Makeconf.$host_cpu.vars)" >&2
  exit 1
fi
if [ "$has_rlapack" -eq 1 ]; then
  rlapack_hash=$( { sha256_hash scripts/rlapack-build.sh
      printf '%s\n' "$fc" "$cc"
      { "$fc_bin" --version || :; } 2>/dev/null | head -1
      { "$cc_bin" --version || :; } 2>/dev/null | head -1; } | sha256_hash | cut -c1-16 )
else
  rlapack_hash=none
fi
stamp="$(basename "$src") $(sha256_hash "$0" | cut -c1-16) $rhome_hash $hdr_hash cairo=$has_cairo rlapack=$rlapack_hash cpu=$host_cpu"
if [ -f "$out/.rt-home" ] && [ "$(cat "$out/.rt-home")" = "$stamp" ] && [ -x "$out/bin/Rscript" ]; then
  echo "$out"
  exit 0
fi
tmp=$(mktemp -d "${out%/*}/.rt-home.XXXXXX" 2>/dev/null || { mkdir -p "${out%/*}"; mktemp -d "${out%/*}/.rt-home.XXXXXX"; })
lib=$src/src/library
desc() { sed -e "s/@VERSION@/$version/g" "$lib/$1/DESCRIPTION.in" > "$tmp/library/$1/DESCRIPTION"; }
mkdir -p "$tmp/library/base/R"
# shellcheck disable=SC2046 # the file list, as the Makefile's RSRC
(cd "$lib/base" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R "R/$r_ostype"/*.R)) |
  sed -e "s:@WHICH@:$which_path:" > "$tmp/library/base/R/base"
cat "$lib/profile/Common.R" "$lib/profile/Rprofile.$r_ostype" > "$tmp/library/base/R/Rprofile"
cp -p "$lib/base/inst/CITATION" "$tmp/library/base/CITATION"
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
# R: src/library/translations/Makefile.in all
mkdir -p "$tmp/library/translations"
cp -R "$lib/translations/inst/." "$tmp/library/translations/"
desc translations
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
(cd "$lib/utils" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R "R/$r_ostype"/*.R)) > "$tmp/library/utils/R/utils"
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
(cd "$lib/grDevices" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R "R/$r_ostype"/*.R)) > "$tmp/library/grDevices/R/grDevices"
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
(cd "$lib/parallel" && LC_COLLATE=C cat $(LC_COLLATE=C ls R/*.R "R/$r_ostype"/*.R)) > "$tmp/library/parallel/R/parallel"
cp -p "$lib/parallel/inst/doc"/* "$tmp/library/parallel/doc/"
# R: share/make/basepkg.mk (demo directories for base, grDevices, graphics, stats)
for pkg in base grDevices graphics stats; do
  mkdir -p "$tmp/library/$pkg/demo"
  cp -p "$lib/$pkg/demo"/* "$tmp/library/$pkg/demo/"
done
# R: Makefile.in (top-level COPYING), doc/Makefile.in (INSTFILES + NON_SVN_INSTFILES),
# and doc/html/Makefile.in (INSTFILES + NON_SVN_INSTFILES + index.html + INSTDIRS)
cp -p "$src/COPYING" "$tmp/COPYING"
mkdir -p "$tmp/doc/html"
for f in AUTHORS COPYING COPYRIGHTS CRAN_mirrors.csv BioC_mirrors.csv \
         KEYWORDS KEYWORDS.db THANKS NEWS.0 NEWS.1 NEWS.2 NEWS.3 \
         FAQ RESOURCES NEWS NEWS.pdf; do
  cp -p "$src/doc/$f" "$tmp/doc/$f"
done
for f in NEWS.2.html NEWS.3.html R.css Rlogo.svg Rlogo.pdf Search.html SearchOn.html \
         favicon.ico left.jpg logo.jpg right.jpg up.jpg about.html packages-head-utf8.html \
         mathjax-config.js katex-config.js katex-check.js R-nav.css prism.css prism.js \
         orcid.svg ror.svg resources.html NEWS.html; do
  cp -p "$src/doc/html/$f" "$tmp/doc/html/$f"
done
cp -p "$src/doc/html/index-default.html" "$tmp/doc/html/index.html"
cp -p -R "$src/doc/html/katex" "$tmp/doc/html/katex"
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
# Renviron.in, with robigo's own R_LIBS_USER and R_LIBS_SITE so robigo
# never installs into or loads binary-incompatible packages from GNU R's
# libraries on a machine that has both. R_PLATFORM follows host_cpu
# (matching robigo-rtbuiltins' version::platform()).
case "$host_os" in
  Darwin)
    r_platform="${host_cpu}-apple-darwin"
    r_gzipcmd='/usr/bin/gzip -n'
    r_bzipcmd='/usr/bin/bzip2'
    r_browser='/usr/bin/open'
    r_pager='/usr/bin/less'
    r_pdfviewer='/usr/bin/open'
    r_sed='/usr/bin/sed'
    r_tar='/usr/bin/tar'
    r_strip_shared='strip -x'
    r_strip_static='strip -S'
    ;;
  MINGW* | MSYS* | CYGWIN*)
    r_platform=x86_64-w64-mingw32
    r_gzipcmd='gzip -n'
    r_bzipcmd='bzip2'
    r_browser=''
    r_pager='less'
    r_pdfviewer=''
    r_sed='sed'
    r_tar='tar'
    r_strip_shared='strip --strip-unneeded'
    r_strip_static='strip --strip-debug'
    ;;
  *)
    case "$host_cpu" in
      x86_64) r_platform=x86_64-pc-linux-gnu ;;
      *) r_platform="${host_cpu}-unknown-linux-gnu" ;;
    esac
    r_gzipcmd='/bin/gzip -n'
    r_bzipcmd='/bin/bzip2'
    r_browser='xdg-open'
    r_pager='/usr/bin/pager'
    r_pdfviewer='/usr/bin/xdg-open'
    r_sed='/bin/sed'
    r_tar='/bin/tar'
    r_strip_shared='strip --strip-unneeded'
    r_strip_static='strip --strip-debug'
    ;;
esac
libs_user="R_LIBS_USER=\${R_LIBS_USER:-'~/R/robigo-%p-library/%v'}"
libs_site="R_LIBS_SITE=\${R_LIBS_SITE:-'/usr/local/lib/robigo/site-library:%S'}"
mkdir -p "$tmp/etc"
cp -p "$src/etc/repositories" "$tmp/etc/repositories"
sed -e 's|@configure_input@|etc/Renviron.  Generated from Renviron.in by configure.|' \
  -e "s|@R_PLATFORM@|$r_platform|" -e 's|@R_PAPERSIZE@|letter|' -e 's|@R_PRINTCMD@|/usr/bin/lpr|' \
  -e 's|@R_RD4PDF@|times,inconsolata,hyper|' -e 's|@TEXI2DVICMD@|texi2dvi|' -e "s|@R_GZIPCMD@|$r_gzipcmd|" \
  -e 's|@R_UNZIPCMD@|/usr/bin/unzip|' -e 's|@R_ZIPCMD@|/usr/bin/zip|' -e "s|@R_BZIPCMD@|$r_bzipcmd|" \
  -e "s|@R_BROWSER@|$r_browser|" -e "s|@PAGER@|$r_pager|" -e "s|@R_PDFVIEWER@|$r_pdfviewer|" \
  -e 's|@LN_S@|ln -s|' -e 's|@MAKE@|make|' -e "s|@SED@|$r_sed|" -e "s|@TAR@|$r_tar|" \
  -e "s|@STRIP_SHARED_LIB@|$r_strip_shared|" -e "s|@STRIP_STATIC_LIB@|$r_strip_static|" \
  -e "s|^R_LIBS_USER=.*|$libs_user|" \
  -e "s|^R_LIBS_SITE=.*|$libs_site|" \
  "$src/etc/Renviron.in" > "$tmp/etc/Renviron"
# every configure token substituted and robigo's library lines in place
if grep -qE '@[A-Za-z_]+@' "$tmp/etc/Renviron"; then
  grep -oE '@[A-Za-z_]+@' "$tmp/etc/Renviron" | sed 's/^/rt-home.sh: etc\/Renviron keeps /' >&2
  exit 1
fi
grep -qxF "$libs_user" "$tmp/etc/Renviron" ||
  { echo "rt-home.sh: Renviron.in's R_LIBS_USER line is not where rt-home.sh expects it" >&2; exit 1; }
grep -qxF "$libs_site" "$tmp/etc/Renviron" ||
  { echo "rt-home.sh: Renviron.in's R_LIBS_SITE line is not where rt-home.sh expects it" >&2; exit 1; }
mkdir -p "$tmp/include"
sed -e "s/@PACKAGE_VERSION@/$version/" -e "s/@RMATH_HAVE_WORKING_LOG1P@/# define HAVE_WORKING_LOG1P 1/" \
  "$src/src/include/Rmath.h0.in" > "$tmp/include/Rmath.h"
# Pure-Rust built-in base packages (M8 L4): empty libs/ directories so
# base::library.dynam's normalizePath(DLLpath, "/", TRUE) succeeds with
# zero base-package .so files on disk under library/.
for pkg in tools utils methods grDevices graphics grid stats splines parallel; do
  mkdir -p "$tmp/library/$pkg/libs"
done
# R: src/library/grDevices/src/cairo/Makefile.in — optional external cairo.so module loaded by R_cairoCdynload
if [ "$has_cairo" -eq 1 ]; then
  cairo_headers=("${headers[@]}")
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
      "${cairo_headers[@]/#/-I}" -I"$src/src/include" -I"$tmp/include" -I"$src/src/main" \
      -I"$src/src/modules/X11" -I"$lib/grDevices/src/cairo" \
      ${cairo_cflags[@]+"${cairo_cflags[@]}"} ${bmp_cflags[@]+"${bmp_cflags[@]}"} \
      -c "$f" -o "$tmp/build/cairo/$(basename "$f" .c).o"
  done
  if [ "$host_os" = Darwin ]; then
    "$cc" -dynamiclib -Wl,-headerpad_max_install_names -undefined dynamic_lookup \
      -o "$tmp/library/grDevices/libs/cairo.so" "$tmp/build/cairo"/*.o \
      ${bmp_libs[@]+"${bmp_libs[@]}"} ${cairo_libs[@]+"${cairo_libs[@]}"} -lm
  else
    "$cc" -shared -o "$tmp/library/grDevices/libs/cairo.so" "$tmp/build/cairo"/*.o \
      ${bmp_libs[@]+"${bmp_libs[@]}"} ${cairo_libs[@]+"${cairo_libs[@]}"} -lm
  fi
  printf '%s\n' "${cairo_caps[@]}" > "$tmp/library/grDevices/libs/cairo.caps"
  rm -rf "$tmp/build"
fi
# R: src/extra/blas/Makefile.in, src/modules/lapack/Makefile.in — bundled
# libRblas and libRlapack so solve(), qr(), eigen() work on machines
# without system liblapack (crates/robigo-rtcore/src/lapack.rs).
if [ "$has_rlapack" -eq 1 ]; then
  if rlapack_dir=$(FC="$fc" CC="$cc" scripts/rlapack-build.sh); then
    mkdir -p "$tmp/lib"
    cp -p "$rlapack_dir/libRblas.$dylib_ext" "$rlapack_dir/libRlapack.$dylib_ext" "$tmp/lib/"
  else
    # Mark the failure in the stamp so the next invocation misses the cache
    # and retries instead of permanently caching a tree without libRlapack.
    stamp="$stamp rlapack-build-failed=1"
    echo "rt-home.sh: bundled BLAS/LAPACK build failed for FC='$fc'; shipping without lib/libRlapack.$dylib_ext" >&2
  fi
fi
# Package-build support (R CMD INSTALL / R CMD SHLIB): Makeconf and public headers.
# include/ is GNU R 4.6.2's header set, as R_INCLUDE_DIR is in an installed R
# (install.R warns without its R.h), with robigo's Rinternals.h, Rconfig.h,
# Rversion.h and robigo_capi.h over it; GNU R's own are also under
# include/gnur/, which Makeconf's R_INCLUDES puts second, for #include_next.
mkdir -p "$tmp/include/gnur/R_ext" "$tmp/include/R_ext"
cp -p "$src/src/include/"*.h "$tmp/include/gnur/"
cp -p "$src/src/include/R_ext/"*.h "$tmp/include/gnur/R_ext/"
cp -p "$tmp/include/Rmath.h" "$tmp/include/gnur/Rmath.h"
cp -p "$tmp/include/gnur/"*.h "$tmp/include/"
cp -p "$tmp/include/gnur/R_ext/"*.h "$tmp/include/R_ext/"
cp -p crates/robigo-rtapi/include/*.h "$tmp/include/"
# R.h where GNU R's R CMD INSTALL looks for it (install.R warns "R include
# directory is empty" without it); its own includes resolve as above.
cp -p "$src/src/include/R.h" "$tmp/include/"
cp -p crates/robigo-rtcore/include/robigo_capi.h "$tmp/include/"
# R: etc/Makefile.in (config.status's etc/Makeconf and etc/ldpaths), with
# scripts/rhome's values: Makeconf.vars, those configure sets by this
# machine's CPU (Makeconf.<host_cpu>.vars, host_cpu above), and the
# toolchain's found where a package is built (scripts/rhome/Makeconf.head.mk,
# bin/robigo-probe)
makeconf_vars=(--vars scripts/rhome/Makeconf.vars --vars "scripts/rhome/Makeconf.$host_cpu.vars")
case "$host_os" in
  Darwin)
    makeconf_vars+=(--vars scripts/rhome/Makeconf.darwin.vars)
    shlibpath_var=DYLD_FALLBACK_LIBRARY_PATH
    ;;
  MINGW* | MSYS* | CYGWIN*)
    # No shlibpath_var: the Windows etc/ldpaths is written verbatim below.
    makeconf_vars+=(--vars scripts/rhome/Makeconf-windows.vars)
    ;;
  *)
    shlibpath_var=LD_LIBRARY_PATH
    ;;
esac
python3 scripts/rhome/configure.py "$src/etc/Makeconf.in" "$tmp/etc/Makeconf.gnur" "${makeconf_vars[@]}"
cat scripts/rhome/Makeconf.head.mk "$tmp/etc/Makeconf.gnur" > "$tmp/etc/Makeconf"
if [ "$r_ostype" = windows ]; then
  cat scripts/rhome/Makeconf-windows.tail.mk >> "$tmp/etc/Makeconf"
fi
rm "$tmp/etc/Makeconf.gnur"
if [ "$r_ostype" = windows ]; then
  # On Windows, R.dll lives beside the executables in <prefix>/bin and
  # libRlapack.dll/libRblas.dll load by absolute path; do not prepend C:/...
  # to POSIX PATH (the drive-letter colon would split PATH in MSYS2 sh).
  cat > "$tmp/etc/ldpaths" <<'LDPATHS'
: ${R_LD_LIBRARY_PATH=${R_HOME}/lib}
export R_LD_LIBRARY_PATH
LDPATHS
else
  python3 scripts/rhome/configure.py "$src/etc/ldpaths.in" "$tmp/etc/ldpaths" \
    JAVA_HOME= R_ARCH= R_JAVA_LD_LIBRARY_PATH= R_LD_LIBRARY_PATH= "Rshlibpath_var=$shlibpath_var"
fi
# R: src/scripts/Makefile.in install-cmds: the R CMD tools, GNU R's own
# (SCRIPTS_S as they are, SCRIPTS_B configured), which bin/Rcmd runs; the
# front ends (bin/R, bin/Rscript) run the robigo binary, which does what GNU
# R's R script and Rscript do (crates/robigo-rtapi/src/cli.rs). LINK (GNU
# libtool front-end linking) and javareconf (Java) say they are not implemented.
# bin/exec holds GNU R's binary; install.R globs it for sub-architectures,
# so it exists, empty: one architecture.
mkdir -p "$tmp/bin/exec"
for f in BATCH COMPILE INSTALL REMOVE Rd2pdf Rdconv Rdiff Rprof SHLIB Stangle Sweave build check config; do
  install -m 755 "$src/src/scripts/$f" "$tmp/bin/$f"
done
rcmd_shell=/bin/sh
[ "$r_ostype" = windows ] && rcmd_shell=sh
python3 scripts/rhome/configure.py "$src/src/scripts/Rcmd.in" "$tmp/bin/Rcmd" "R_SHELL=$rcmd_shell" PACKAGE_VERSION=$version
if [ "$r_ostype" = windows ]; then
  # On Windows/NTFS, zip extraction does not preserve POSIX execute bits and
  # MSYS2 `test -x` returns false for GNU R's bin/{INSTALL,config,SHLIB,...}
  # scripts (which lack a `#!` line), causing Rcmd to fall back to PATH
  # (e.g. coreutils `install.exe` on case-insensitive NTFS). Check `test -f`
  # and invoke `${R_HOME}/bin/*` scripts explicitly through `sh`.
  sed \
    -e 's/^R_OSTYPE="unix"$/R_OSTYPE="windows"/' \
    -e 's|if test -x "\${R_HOME}/bin/\${1}"; then|if test -f "${R_HOME}/bin/${1}"; then|' \
    -e 's|^exec "\${cmd}" \${extra} "\${@}"$|case "${cmd}" in "${R_HOME}/bin/"*) exec sh "${cmd}" ${extra} "${@}" ;; *) exec "${cmd}" ${extra} "${@}" ;; esac|' \
    "$tmp/bin/Rcmd" > "$tmp/bin/Rcmd.tmp"
  mv "$tmp/bin/Rcmd.tmp" "$tmp/bin/Rcmd"
  grep -qF 'R_OSTYPE="windows"' "$tmp/bin/Rcmd" || { echo "rt-home.sh: failed to patch R_OSTYPE in Rcmd" >&2; exit 1; }
  grep -qF 'if test -f "${R_HOME}/bin/${1}"; then' "$tmp/bin/Rcmd" || { echo "rt-home.sh: failed to patch test -f in Rcmd" >&2; exit 1; }
  grep -qF 'exec sh "${cmd}"' "$tmp/bin/Rcmd" || { echo "rt-home.sh: failed to patch exec sh in Rcmd" >&2; exit 1; }
fi
python3 scripts/rhome/configure.py "$src/src/scripts/mkinstalldirs.in" "$tmp/bin/mkinstalldirs" R_SHELL=/bin/sh
python3 scripts/rhome/configure.py "$src/src/scripts/rtags.in" "$tmp/bin/rtags" ECHO_C= ECHO_N=-n
python3 scripts/rhome/configure.py scripts/rhome/notimpl.in "$tmp/bin/LINK" CMD=LINK \
  'WHY=GNU libtool front-end linking is not supported; use cc \$(R CMD config --cppflags) ... \$(R CMD config --ldflags)'
python3 scripts/rhome/configure.py scripts/rhome/notimpl.in "$tmp/bin/javareconf" CMD=javareconf \
  "WHY=robigo has no Java configuration"
python3 scripts/rhome/configure.py scripts/rhome/launcher.in "$tmp/bin/R" NAME=R FRONT=--r-front \
  "WHAT=R script (src/scripts/R.sh.in) and bin/exec/R"
python3 scripts/rhome/configure.py scripts/rhome/launcher.in "$tmp/bin/Rscript" NAME=Rscript FRONT=--rscript-front \
  "WHAT=Rscript (src/unix/Rscript.c)"
install -m 755 scripts/rhome/robigo-probe "$tmp/bin/robigo-probe"
# the C++ tests' features, which the probe puts after each standard's
# __cplusplus test (R: m4/cxx.m4, as configure has them)
mkdir -p "$tmp/share/robigo"
install -m 644 scripts/rhome/cxx-features.cc "$tmp/share/robigo/cxx-features.cc"
chmod 755 "$tmp/bin/Rcmd" "$tmp/bin/mkinstalldirs" "$tmp/bin/rtags" "$tmp/bin/LINK" "$tmp/bin/javareconf" \
  "$tmp/bin/R" "$tmp/bin/Rscript"
# R: src/scripts/pager.in (falls back to cat when etc/Renviron's PAGER is absent on host)
cat > "$tmp/bin/pager" <<'PAGERWRAPPER'
#!/bin/sh
pager=${PAGER:-cat}
# unquoted on purpose (src/scripts/pager.in parity): PAGER may carry arguments
# ("less -R"); metacharacters/missing programs surface as shell errors, not cat.
command -v ${pager%% *} >/dev/null 2>&1 || pager=cat
if test -n "${1:-}"; then
  exec $pager < "$1"
else
  exec $pager
fi
PAGERWRAPPER
chmod +x "$tmp/bin/pager"
echo "$stamp" > "$tmp/.rt-home"
rm -rf "$out"
mv "$tmp" "$out"
tmp=
echo "$out"
