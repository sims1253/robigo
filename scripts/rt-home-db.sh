#!/usr/bin/env bash
# robigo-rt's R_HOME tree with the lazy-load databases (L5's boot, the
# switch ROBIGO_RT_BOOT=rdb): scripts/rt-home.sh's tree, then the steps of
# GNU R's build (src/library/Makefile.in's R target) that install base and
# the compiler package, in their order, each run by the robigo-rt that
# boots from the tree (its R_EXE; the tree's base the source until base's
# database is written, ROBIGO_RT_BOOT=stage0, then the database):
#   translations-all     the message catalogues and DESCRIPTION
#   base-all, tools-all  mkdesc2: DESCRIPTION with the shell's Built line;
#                        tools' description installed by R
#   compiler-all         mkdesc (DESCRIPTION, Meta/package.rds), then
#                        mklazycomp: tools:::makeLazyLoading("compiler"),
#                        the closures written as byte code (compiler.rdb,
#                        .rdx; R/compiler the namespace loader)
#   base-mklazycomp      makebasedb.R (base.rdb, .rdx), baseloader.R
#                        installed as library/base/R/base
#   base-mkdesc          base's description installed by R
#   tools-mklazycomp     makeLazyLoading("tools") (tools.rdb, .rdx)
#   vdesc, vns           Meta/package.rds and Meta/nsInfo.rds of base,
#                        tools, compiler, datasets and utils
# Not run: the R target's dictionaries.
# The tree is rebuilt when the source tree, this script or the binary
# changes (the stamp holds the three).
#   scripts/rt-home-db.sh --robigo-rt BIN [DIR]   # default .robigo/rt-home-db
# RT_HOME_TREE names scripts/rt-home.sh's tree to copy (default its own,
# .robigo/rt-home): a tool that builds both trees outside the checkout
# (scripts/rt-startup.py) passes the one it built.
# BIN is required (never a default target's binary, which another build may
# have written): the tree records what built it in .rt-home-db-builder
# (scripts/rt-builder.sh: path, sha256, build ID, commit), which
# scripts/rt-rdb-compare.sh reports.
set -euo pipefail
cd "$(dirname "$0")/.."
usage() { echo "usage: scripts/rt-home-db.sh --robigo-rt BIN [DIR]" >&2; exit 2; }
[ "${1:-}" = --robigo-rt ] && [ $# -ge 2 ] && [ -n "$2" ] || usage
bin=$2
shift 2
[ $# -le 1 ] || usage
[ -x "$bin" ] || { echo "rt-home-db.sh: no robigo-rt at $bin (cargo build --release -p robigo-rtapi)" >&2; exit 2; }
# (it must carry its commit: checked before anything is built)
scripts/rt-builder.sh "$bin" > /dev/null
out=${1:-.robigo/rt-home-db}
# (no trailing slash or /.: the lock is the tree's sibling, whatever the
# spelling)
while [ "$out" != / ] && { [ "${out%/}" != "$out" ] || [ "${out%/.}" != "$out" ]; }; do
  out=${out%/}
  out=${out%/.}
done
[ -n "$out" ] || out=/
# not scripts/rt-home.sh's tree, which this one is copied from (and whose
# lock rt-home.sh takes below: the same file would deadlock)
if [ "$(realpath -m "$out")" = "$(realpath -m "${RT_HOME_TREE:-.robigo/rt-home}")" ]; then
  echo "rt-home-db.sh: $out is scripts/rt-home.sh's tree, the source of this one" >&2
  exit 2
fi
# one build of the tree at a time (another's rm and mv would interleave
# with this one's), as scripts/build.sh locks its target (the mkdir is
# the mktemp's below too)
mkdir -p "$(dirname "$out")"
exec 9> "$out.lock"
flock 9
src_tree=$(scripts/rt-home.sh ${RT_HOME_TREE:+"$RT_HOME_TREE"})
# the source tree held while it is read (its stamp, the copy below): a
# shared lock on rt-home.sh's, which a rebuild of it takes exclusively
exec 8> "$src_tree.lock"
flock -s 8
rsrc=$(scripts/r-src.sh)
stamp="$(cat "$src_tree/.rt-home") $(sha256sum "$0" | cut -c1-16) $(sha256sum "$bin" | cut -c1-16)"
# (fresh only with its translation cache beside it: a tree whose cache was
# lost, by hand or between the two moves below, is built again)
# and with the files a start reads (base's loader, each database and its
# index): a tree that lost one, by hand, is built again (checked here, under
# the lock, not by the callers)
# (each a regular file, not empty: -s alone accepts a directory)
whole() {
  for f in "$out-cache/base.rtc" "$out-cache/compiler.rtc" "$out-cache/utils.rtc" \
           "$out-cache/grDevices.rtc" "$out-cache/graphics.rtc" "$out-cache/grid.rtc" \
           "$out-cache/stats.rtc" "$out-cache/methods.rtc" \
           "$out/library/base/R/base" "$out/library/base/R/base.rdb" "$out/library/base/R/base.rdx" \
           "$out/library/compiler/R/compiler.rdb" "$out/library/compiler/R/compiler.rdx" \
           "$out/library/tools/R/tools.rdb" "$out/library/tools/R/tools.rdx" \
           "$out/library/utils/R/utils.rdb" "$out/library/utils/R/utils.rdx" \
           "$out/library/grDevices/R/grDevices.rdb" "$out/library/grDevices/R/grDevices.rdx" \
           "$out/library/graphics/R/graphics.rdb" "$out/library/graphics/R/graphics.rdx" \
           "$out/library/grid/R/grid.rdb" "$out/library/grid/R/grid.rdx" \
           "$out/library/stats/R/stats.rdb" "$out/library/stats/R/stats.rdx" \
           "$out/library/methods/R/methods.rdb" "$out/library/methods/R/methods.rdx" \
           "$out/library/splines/R/splines.rdb" "$out/library/splines/R/splines.rdx" \
           "$out/library/stats4/R/stats4.rdb" "$out/library/stats4/R/stats4.rdx" \
           "$out/library/parallel/R/parallel.rdb" "$out/library/parallel/R/parallel.rdx" \
           "$out/library/datasets/data/Rdata.rdb" "$out/library/datasets/data/Rdata.rdx" \
           "$out/library/datasets/Meta/data.rds" \
           "$out/bin/Rscript"; do
    [ -f "$f" ] && [ -s "$f" ] || return 1
  done
  [ -x "$out/bin/Rscript" ] || return 1
}
if [ -f "$out/.rt-home-db" ] && [ "$(cat "$out/.rt-home-db")" = "$stamp" ] && whole; then
  echo "$out"
  exit 0
fi
tmp=$(realpath "$(mktemp -d "$(dirname "$out")/.rt-home-db.XXXXXX")")
trap 'rm -rf "$tmp"' EXIT
# the install layout robigo-rt finds its R_HOME by: bin/robigo-rt, lib/robigo
mkdir -p "$tmp/bin" "$tmp/lib/robigo"
# (the tree's contents into a fresh directory: a symlinked tree is read,
# never written)
cp -a "$src_tree/." "$tmp/lib/robigo/"
# (copied: the source tree's lock released)
exec 8>&-
rm -f "$tmp/lib/robigo/.rt-home"
cp "$bin" "$tmp/bin/robigo-rt"
# (the copy is what builds the tree: the binary the stamp names, or the
# build stops)
[ "$(sha256sum "$tmp/bin/robigo-rt" | cut -c1-16)" = "${stamp##* }" ] ||
  { echo "rt-home-db.sh: $bin changed while the tree was being built" >&2; exit 1; }
lib=$tmp/lib/robigo/library
version=4.6.2
# each package's configured DESCRIPTION (DESCRIPTION.in, config.status's),
# the build directory's that mkdesc reads
for p in base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel; do
  mkdir -p "$tmp/src/$p"
  cp "$lib/$p/DESCRIPTION" "$tmp/src/$p/DESCRIPTION"
done
# R_EXE: `[VAR=VALUE...] bin/R --vanilla --no-echo`, the script on stdin,
# the boot the tree's base (`rexe BOOT VAR=VALUE... < script`). A path
# the script needs comes in RT_OUT (Sys.getenv), never inside the R text. HOME is an empty
# directory, as in the oracle image's build: the system profile's
# .libPaths() (whose environment base.rdb holds) adds R_LIBS_USER's
# directory when it exists, which on a developer's machine it may
mkdir -p "$tmp/home"
rexe() {
  local boot=$1
  shift
  # (the translation cache's controls too: a caller's would make every
  # step's session a writer; the two cache steps set their own after)
  env -u R_HOME -u R_LIBS -u R_LIBS_USER -u R_LIBS_SITE \
    -u ROBIGO_TRANSLATION_CACHE -u ROBIGO_TRANSLATION_CACHE_WRITE -u ROBIGO_TRANSLATION_CACHE_STATS \
    HOME="$tmp/home" ROBIGO_RT_BOOT="$boot" "$@" "$tmp/bin/robigo-rt" --vanilla --no-echo > /dev/null
}
# R: src/library/translations/Makefile.in all (its mkdesc runs no R: the
# Makefile sets no R_EXE): the message catalogues (inst/*) and the
# configured DESCRIPTION; base's .popath names the directory when it is
# there as makebasedb.R runs
mkdir -p "$lib/translations"
cp -R "$rsrc/src/library/translations/inst/." "$lib/translations/"
sed -e "s/@VERSION@/$version/g" "$rsrc/src/library/translations/DESCRIPTION.in" > "$lib/translations/DESCRIPTION"
# R: share/make/basepkg.mk mkdesc2 (base-all and tools-all; PKG_BUILT_STAMP
# empty, R_OSTYPE unix)
for p in base tools; do
  echo "Built: R $version; ; $(TZ=UTC date); unix" >> "$lib/$p/DESCRIPTION"
done
# R: src/library/tools/Makefile.in all (its last command; tools' R_EXE is
# `R_ENABLE_JIT=0 TZ=UTC bin/R --vanilla --no-echo`: no compiler yet)
(cd "$tmp/src/tools" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe stage0 RT_OUT="$lib/tools" R_DEFAULT_PACKAGES=NULL R_ENABLE_JIT=0 TZ=UTC)
# R: src/library/compiler/Makefile.in (R_EXE = R_ENABLE_JIT=0 TZ=UTC bin/R
# --vanilla --no-echo): all's mkdesc (share/make/basepkg.mk) then
# mklazycomp (share/make/lazycomp.mk; mkR1's all.R is rt-home.sh's
# library/compiler/R/compiler already)
(cd "$tmp/src/compiler" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe stage0 RT_OUT="$lib/compiler" R_DEFAULT_PACKAGES=NULL R_ENABLE_JIT=0 TZ=UTC)
echo 'tools:::makeLazyLoading("compiler")' |
  rexe stage0 _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C R_ENABLE_JIT=0 TZ=UTC
for f in compiler.rdb compiler.rdx; do
  [ -s "$lib/compiler/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
done
# R: src/library/base/Makefile.in ($(top_builddir)/library/$(pkg)/R/$(pkg).rdb)
# (R_EXE is `TZ=UTC bin/R --vanilla --no-echo`; the boot is GNU R's,
# R_ReplFile of the source base)
rexe stage0 TZ=UTC _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C \
  < "$rsrc/src/library/base/makebasedb.R"
for f in base.rdb base.rdx; do
  [ -s "$lib/base/R/$f" ] || { echo "rt-home-db.sh: makebasedb.R wrote no $f" >&2; exit 1; }
done
install -m 644 "$rsrc/src/library/base/baseloader.R" "$lib/base/R/base"
# R: src/library/tools/Makefile.in ($(top_builddir)/library/tools/R/tools.rdb):
# pack tools into a lazy-load database as GNU R does, so callers like
# utils::getS3method and utils::data do not re-parse 2.15 MB of raw R source.
(cat "$rsrc/src/library/tools/R/makeLazyLoad.R"; echo 'makeLazyLoading("tools")') |
  rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C
for f in tools.rdb tools.rdx; do
  [ -s "$lib/tools/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
done
# R: share/make/vars.mk R_PKGS_BASE1 builds utils before datasets (datasets'
# data2LazyLoadDB uses utils::read.table for .tab files).
# R: src/library/utils/Makefile.in all (mkdesc, sysdata, mklazycomp)
(cd "$tmp/src/utils" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe rdb RT_OUT="$lib/utils" R_DEFAULT_PACKAGES=NULL TZ=UTC)
echo 'tools:::sysdata2LazyLoadDB(Sys.getenv("RT_SYSDATA"), Sys.getenv("RT_OUT"))' |
  rexe rdb RT_SYSDATA="$rsrc/src/library/utils/R/sysdata.rda" RT_OUT="$lib/utils/R" R_DEFAULT_PACKAGES=NULL LC_ALL=C
echo 'tools:::makeLazyLoading("utils")' |
  rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C
for f in utils.rdb utils.rdx; do
  [ -s "$lib/utils/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
done
# R: share/make/vars.mk R_PKGS_BASE1 order: utils, grDevices, graphics, grid, stats, datasets, methods
for pkg in grDevices graphics grid stats; do
  (cd "$tmp/src/$pkg" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
    rexe rdb RT_OUT="$lib/$pkg" R_DEFAULT_PACKAGES=NULL TZ=UTC)
  echo "tools:::makeLazyLoading(\"$pkg\")" |
    rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C TZ=UTC
  for f in "$pkg.rdb" "$pkg.rdx"; do
    [ -s "$lib/$pkg/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
  done
done
# R: src/library/datasets/Makefile.in all (mkdesc, data2LazyLoadDB, morley.tab)
(cd "$tmp/src/datasets" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe rdb RT_OUT="$lib/datasets" R_DEFAULT_PACKAGES=NULL TZ=UTC)
rm -f "$lib/datasets/data/Rdata."*
echo 'tools:::data2LazyLoadDB("datasets", compress=3)' |
  rexe rdb R_DEFAULT_PACKAGES=NULL LC_ALL=C
install -m 644 "$rsrc/src/library/datasets/data/morley.tab" "$lib/datasets/data/morley.tab"
for f in Rdata.rdb Rdata.rdx; do
  [ -s "$lib/datasets/data/$f" ] || { echo "rt-home-db.sh: data2LazyLoadDB wrote no $f" >&2; exit 1; }
done
# R: src/library/Makefile.in bibliographies + dictionaries + doc/NEWS.rds
echo 'tools:::.install_R_bibliographies_as_RDS(Sys.getenv("RT_BIB"))' |
  rexe rdb RT_BIB="$tmp/lib/robigo/share/bibliographies" R_DEFAULT_PACKAGES=tools,utils LC_ALL=C
echo 'tools:::.install_R_dictionaries_as_RDS(Sys.getenv("RT_DICT"))' |
  rexe rdb RT_DICT="$tmp/lib/robigo/share/dictionaries" R_DEFAULT_PACKAGES=tools LC_ALL=C
echo 'options(warn=1); saveRDS(tools:::prepare_Rd(tools::parse_Rd(Sys.getenv("RT_NEWS_RD"), macros = Sys.getenv("RT_MACROS")), stages = "install", warningCalls = FALSE), Sys.getenv("RT_OUT"))' |
  rexe rdb RT_NEWS_RD="$rsrc/doc/NEWS.Rd" RT_MACROS="$tmp/lib/robigo/share/Rd/macros/system.Rd" RT_OUT="$tmp/lib/robigo/doc/NEWS.rds" R_DEFAULT_PACKAGES=NULL LC_ALL=C
[ -s "$tmp/lib/robigo/doc/NEWS.rds" ] || { echo "rt-home-db.sh: NEWS.rds build failed" >&2; exit 1; }
# R: src/library/methods/Makefile.in (mkdesc, RfilesLazy: loadNamespace writes
# methods.rdb/.rdx via ...onLoad, then install share/R/nspackloader.R)
(cd "$tmp/src/methods" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe rdb RT_OUT="$lib/methods" R_DEFAULT_PACKAGES=NULL TZ=UTC)
rm -f "$lib/methods/Meta/nsInfo.rds" "$lib/methods/R/methods.rdb"
echo 'invisible(loadNamespace("methods"))' |
  rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C TZ=UTC
install -m 644 "$rsrc/share/R/nspackloader.R" "$lib/methods/R/methods"
for f in methods.rdb methods.rdx; do
  [ -s "$lib/methods/R/$f" ] || { echo "rt-home-db.sh: loadNamespace(\"methods\") wrote no $f" >&2; exit 1; }
done
# R: src/library/splines/Makefile.in, src/library/parallel/Makefile.in (DEFPKGS = NULL)
for pkg in splines parallel; do
  (cd "$tmp/src/$pkg" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
    rexe rdb RT_OUT="$lib/$pkg" R_DEFAULT_PACKAGES=NULL TZ=UTC)
  echo "tools:::makeLazyLoading(\"$pkg\")" |
    rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C TZ=UTC
  for f in "$pkg.rdb" "$pkg.rdx"; do
    [ -s "$lib/$pkg/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
  done
done
# R: src/library/stats4/Makefile.in (DEFPKGS = "methods,graphics,stats")
(cd "$tmp/src/stats4" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe rdb RT_OUT="$lib/stats4" R_DEFAULT_PACKAGES=NULL TZ=UTC)
echo 'tools:::makeLazyLoading("stats4")' |
  rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES="methods,graphics,stats" LC_ALL=C TZ=UTC
for f in stats4.rdb stats4.rdx; do
  [ -s "$lib/stats4/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; exit 1; }
done
# R: src/library/Makefile.in R: base's mkdesc (base's R_EXE, `TZ=UTC
# bin/R --vanilla --no-echo`), then the descriptions and parsed NAMESPACE
# files as RDS
(cd "$tmp/src/base" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
  rexe rdb RT_OUT="$lib/base" R_DEFAULT_PACKAGES=NULL TZ=UTC)
echo 'tools:::.vinstall_package_descriptions_as_RDS(Sys.getenv("RT_OUT"), "base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel")' |
  rexe rdb RT_OUT="$lib" R_DEFAULT_PACKAGES=tools LC_ALL=C
rm -f "$lib/tools/Meta/nsInfo.rds"
echo 'tools:::.vinstall_package_namespaces_as_RDS(Sys.getenv("RT_OUT"), "base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel")' |
  rexe rdb RT_OUT="$lib" R_DEFAULT_PACKAGES=tools LC_ALL=C
# R: src/library/Makefile.in docs (Rdobjects, metadata, help-indices) for all base packages
echo 'pkgs <- strsplit(Sys.getenv("RT_PKGS"), " ", fixed = TRUE)[[1L]]; for (p in pkgs) tools:::.install_package_Rd_objects(file.path(Sys.getenv("RT_SRC"), p), file.path(Sys.getenv("RT_OUT"), p))' |
  rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKGS="base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel" R_DEFAULT_PACKAGES=NULL LC_ALL=C
echo 'tools:::.vinstall_package_indices(Sys.getenv("RT_SRC"), Sys.getenv("RT_OUT"), Sys.getenv("RT_PKGS"))' |
  rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKGS="base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel" R_DEFAULT_PACKAGES=tools LC_ALL=C
echo 'pkgs <- strsplit(Sys.getenv("RT_PKGS"), " ", fixed = TRUE)[[1L]]; for (p in pkgs) tools:::.writePkgIndices(file.path(Sys.getenv("RT_SRC"), p), file.path(Sys.getenv("RT_OUT"), p))' |
  rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKGS="base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel" R_DEFAULT_PACKAGES=utils LC_ALL=C
[ -s "$lib/datasets/Meta/data.rds" ] || { echo "rt-home-db.sh: .vinstall_package_indices wrote no Meta/data.rds" >&2; exit 1; }
[ -s "$lib/base/help/base.rdb" ] || { echo "rt-home-db.sh: .install_package_Rd_objects wrote no base/help/base.rdb" >&2; exit 1; }
# Keep demo/ mtime >= R/ mtime (as GNU R's install does; utils/filetest checks `-nt R demo`)
for pkg in base grDevices graphics stats; do
  touch "$lib/$pkg/demo"
done
# where the tree was built, which its databases record (.Library, the
# namespaces' path) as GNU R's record its build tree: for
# scripts/rt-rdb-compare.sh's path mapping
mkdir -p "$tmp/lib/robigo/bin/exec"
cat > "$tmp/lib/robigo/bin/R" <<'RWRAPPER'
#!/bin/sh
# Minimal R front-end wrapper for robigo-rt package building (R CMD INSTALL / SHLIB).
set -e
here=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
bin=${ROBIGO_RT_BIN:-${ROBIGO:-$(dirname "$here")/bin/robigo-rt}}
if [ ! -x "$bin" ]; then
  echo "rt-home-db bin/R: set ROBIGO_RT_BIN (no robigo-rt at $bin)" >&2
  exit 2
fi
export R_HOME="$here"
export R_SHARE_DIR="$here/share"
export R_INCLUDE_DIR="$here/include"
export R_DOC_DIR="$here/doc"
if [ "${1:-}" = "CMD" ]; then
  shift
  sub=${1:-}
  shift || true
  case "$sub" in
    INSTALL)
      exec "$bin" --vanilla --no-echo -e 'tools:::.install_packages(commandArgs(TRUE))' --args "$@"
      ;;
    SHLIB)
      exec "$bin" --vanilla --no-echo -e 'tools:::.shlib_internal(commandArgs(TRUE))' --args "$@"
      ;;
    *)
      echo "rt-home-db bin/R: unsupported CMD '$sub'" >&2
      exit 2
      ;;
  esac
fi
exec "$bin" "$@"
RWRAPPER
chmod +x "$tmp/lib/robigo/bin/R"
echo "$tmp/lib/robigo" > "$tmp/lib/robigo/.rt-home-db-built-at"
# what built it (scripts/rt-builder.sh), for scripts/rt-rdb-compare.sh
scripts/rt-builder.sh "$tmp/bin/robigo-rt" "$(realpath "$bin")" > "$tmp/lib/robigo/.rt-home-db-builder"
# robigo-rt's translation cache (C1, crates/robigo-rt/src/tcache.rs): every
# closure of base's and the compiler's databases translated by this binary,
# and the promise codes this start forces, written beside the tree, never
# inside R_HOME: <prefix>/lib/robigo-cache, R_HOME's path with "-cache"
# (.robigo/rt-home-db-cache for this checkout's tree), so the .rdb files
# stay GNU R's bytes. Then its verify pass: each entry against a fresh
# translation, after the stamp a start checks the cache against is
# written; a difference fails the tree. A start never writes the cache. The
# writer takes the place and the stamp from the tree (R_HOME, its
# .rt-home-db), so the stamp is written first; a failure removes the tree.
cache=$tmp/lib/robigo-cache
mkdir -p "$cache"
echo "$stamp" > "$tmp/lib/robigo/.rt-home-db"
force='for (p in c("base", "compiler", "utils", "grDevices", "graphics", "grid", "stats", "methods")) { ns <- asNamespace(p); for (n in ls(ns, all.names = TRUE)) tryCatch(get(n, envir = ns), error = function(e) NULL) }'
echo "$force" | rexe rdb ROBIGO_TRANSLATION_CACHE_WRITE=1 R_DEFAULT_PACKAGES=NULL ||
  { echo "rt-home-db.sh: writing the translation cache failed" >&2; exit 1; }
for f in base.rtc compiler.rtc utils.rtc grDevices.rtc graphics.rtc grid.rtc stats.rtc methods.rtc; do
  [ -s "$cache/$f" ] || { echo "rt-home-db.sh: the translation cache has no $f" >&2; exit 1; }
done
echo "$force" | rexe rdb ROBIGO_TRANSLATION_CACHE=verify R_DEFAULT_PACKAGES=NULL ||
  { echo "rt-home-db.sh: the translation cache differs from fresh translations" >&2; exit 1; }
rm -rf "$out" "$out-cache"
mv "$tmp/lib/robigo" "$out"
mv "$cache" "$out-cache"
echo "$out"
