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
#   vdesc, vns           Meta/package.rds and Meta/nsInfo.rds of all base
#                        packages
#   bib, dict, NEWS      share/bibliographies, share/dictionaries, doc/NEWS.rds
#   docs                 Rdobjects, package metadata, and help indices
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
real_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$1")"
  else
    python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$1"
  fi
}
# not scripts/rt-home.sh's tree, which this one is copied from (and whose
# lock rt-home.sh takes below: the same file would deadlock)
if [ "$(abs_path "$out")" = "$(abs_path "${RT_HOME_TREE:-.robigo/rt-home}")" ]; then
  echo "rt-home-db.sh: $out is scripts/rt-home.sh's tree, the source of this one" >&2
  exit 2
fi
# one build of the tree at a time (another's rm and mv would interleave
# with this one's), as scripts/build.sh locks its target (the mkdir is
# the mktemp's below too)
mkdir -p "$(dirname "$out")"
lock_dir=
tmp=
cleanup() {
  [ -n "$tmp" ] && rm -rf "$tmp"
  [ -n "$lock_dir" ] && rmdir "$lock_dir" 2>/dev/null || true
}
trap cleanup EXIT
if command -v flock >/dev/null 2>&1; then
  exec 9> "$out.lock"
  flock 9
else
  lock_dir="$out.lock.d"
  while ! mkdir "$lock_dir" 2>/dev/null; do
    sleep 0.1
  done
fi
src_tree=$(scripts/rt-home.sh ${RT_HOME_TREE:+"$RT_HOME_TREE"})
# the source tree held while it is read (its stamp, the copy below): a
# shared lock on rt-home.sh's, which a rebuild of it takes exclusively
if command -v flock >/dev/null 2>&1; then
  exec 8> "$src_tree.lock"
  flock -s 8
fi
rsrc=$(real_path "$(scripts/r-src.sh)")
stamp="$(cat "$src_tree/.rt-home") $(sha256_hash "$0" | cut -c1-16) $(sha256_hash "$bin" | cut -c1-16)"
# (fresh only with its translation cache beside it: a tree whose cache was
# lost, by hand or between the two moves below, is built again)
# and with the files a start reads (base's loader, each database and its
# index): a tree that lost one, by hand, is built again (checked here, under
# the lock, not by the callers)
# (each a regular file, not empty: -s alone accepts a directory)
# (a translation cache for every package's code database: rtc_pkgs)
rtc_pkgs="base compiler tools utils grDevices graphics grid stats methods splines parallel stats4"
whole() {
  local p
  for p in $rtc_pkgs; do
    [ -f "$out-cache/$p.rtc" ] && [ -s "$out-cache/$p.rtc" ] || return 1
  done
  for f in "$out/library/base/R/base" "$out/library/base/R/base.rdb" "$out/library/base/R/base.rdx" \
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
           "$out/doc/NEWS.rds" \
           "$out/doc/NEWS.2.rds" \
           "$out/doc/NEWS.3.rds" \
           "$out/library/base/help/base.rdb" \
           "$out/library/datasets/help/datasets.rdb" \
           "$out/bin/R" \
           "$out/bin/Rscript"; do
    [ -f "$f" ] && [ -s "$f" ] || return 1
  done
  [ -x "$out/bin/R" ] && [ -x "$out/bin/Rscript" ] || return 1
}
tree_start_images_ready() {
  if [ "$(uname -s)" != Linux ] || [ "${ROBIGO_BUILD_TREE_START_IMAGES:-1}" = 0 ]; then
    return 0
  fi
  local abs_out
  abs_out=$(abs_path "$out")
  if [ "$(basename "$abs_out")" = rt-home-db ] && [ "$(basename "$(dirname "$abs_out")")" = .robigo ]; then
    [ -d "$out-cache/start" ] && [ -n "$(find "$out-cache/start" -name '*.rsi' -print -quit 2>/dev/null)" ]
  else
    return 0
  fi
}
if [ -f "$out/.rt-home-db" ] && [ "$(cat "$out/.rt-home-db")" = "$stamp" ] && whole && tree_start_images_ready; then
  echo "$out"
  exit 0
fi
tmp=$(real_path "$(mktemp -d "$(dirname "$out")/.rt-home-db.XXXXXX")")
# the install layout robigo-rt finds its R_HOME by: bin/robigo-rt, lib/robigo
mkdir -p "$tmp/bin" "$tmp/lib/robigo"
# (the tree's contents into a fresh directory: a symlinked tree is read,
# never written)
cp -a "$src_tree/." "$tmp/lib/robigo/"
# (copied: the source tree's lock released)
if command -v flock >/dev/null 2>&1; then
  exec 8>&-
fi
rm -f "$tmp/lib/robigo/.rt-home"
rt_bin=$tmp/bin/robigo-rt
case "$bin" in
  *.exe) rt_bin=$tmp/bin/robigo-rt.exe ;;
esac
cp "$bin" "$rt_bin"
if [ -f "$(dirname "$bin")/R.dll" ]; then
  cp "$(dirname "$bin")/R.dll" "$tmp/bin/R.dll"
fi
# (the copy is what builds the tree: the binary the stamp names, or the
# build stops)
[ "$(sha256_hash "$rt_bin" | cut -c1-16)" = "${stamp##* }" ] ||
  { echo "rt-home-db.sh: $bin changed while the tree was being built" >&2; exit 1; }
lib=$tmp/lib/robigo/library
version=4.6.2
base_pkgs="base tools compiler datasets utils grDevices graphics grid stats methods splines stats4 parallel"
# each package's configured DESCRIPTION (DESCRIPTION.in, config.status's),
# the build directory's that mkdesc reads
for p in $base_pkgs; do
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
  # (the translation cache's and start-image controls too: a caller's would
  # make every step's session a writer or verifier; the cache steps set their
  # own after)
  env -u R_HOME -u R_LIBS -u R_LIBS_USER -u R_LIBS_SITE \
    -u ROBIGO_TRANSLATION_CACHE -u ROBIGO_TRANSLATION_CACHE_WRITE -u ROBIGO_TRANSLATION_CACHE_STATS \
    -u ROBIGO_START_IMAGE -u ROBIGO_START_IMAGE_DEBUG -u ROBIGO_START_IMAGE_WRITE_TREE \
    HOME="$tmp/home" ROBIGO_RT_BOOT="$boot" "$@" "$rt_bin" --vanilla --no-echo > /dev/null
}
# R: src/library/translations/Makefile.in all (its mkdesc runs no R: the
# Makefile sets no R_EXE): the message catalogues (inst/*) and the
# configured DESCRIPTION; base's .popath names the directory when it is
# there as makebasedb.R runs
mkdir -p "$lib/translations"
cp -R "$rsrc/src/library/translations/inst/." "$lib/translations/"
sed -e "s/@VERSION@/$version/g" "$rsrc/src/library/translations/DESCRIPTION.in" > "$lib/translations/DESCRIPTION"
# R: share/make/basepkg.mk mkdesc2 (base-all and tools-all; PKG_BUILT_STAMP empty)
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) built_ostype=windows ;;
  *) built_ostype=unix ;;
esac
for p in base tools; do
  echo "Built: R $version; ; $(TZ=UTC date); $built_ostype" >> "$lib/$p/DESCRIPTION"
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
if [ -n "${RT_HOME_DB_JOBS:-}" ]; then
  db_jobs=$RT_HOME_DB_JOBS
  if ! [ "$db_jobs" -ge 1 ] 2>/dev/null; then
    echo "rt-home-db.sh: ignoring invalid RT_HOME_DB_JOBS=$RT_HOME_DB_JOBS, using 1" >&2
    db_jobs=1
  fi
else
  if command -v nproc >/dev/null 2>&1; then
    db_jobs=$(nproc)
  elif command -v sysctl >/dev/null 2>&1; then
    db_jobs=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
  else
    db_jobs=4
  fi
  [ "$db_jobs" -ge 1 ] 2>/dev/null || db_jobs=1
  # Each worker is a full robigo-rt runtime process: cap the auto-detected
  # default so many-core machines do not multiply peak memory; RT_HOME_DB_JOBS overrides.
  if [ "$db_jobs" -gt 8 ]; then db_jobs=8; fi
fi

# Run a list of items in parallel with up to $db_jobs concurrent workers,
# invoking `fn item` for each. Compatible with macOS bash 3.2 (no `wait -n`).
run_pool() {
  local fn=$1
  shift
  [ "$#" -gt 0 ] || return 0
  local pids=() items=() running=() item p i rc=0
  for item in "$@"; do
    while [ "${#running[@]}" -ge "$db_jobs" ]; do
      local next=()
      for p in "${running[@]}"; do
        if kill -0 "$p" 2>/dev/null; then
          next+=("$p")
        fi
      done
      running=("${next[@]+"${next[@]}"}")
      if [ "${#running[@]}" -ge "$db_jobs" ]; then
        sleep 0.05
      fi
    done
    "$fn" "$item" &
    pids+=($!)
    items+=("$item")
    running+=($!)
  done
  local failed=()
  for i in "${!pids[@]}"; do
    if ! wait "${pids[i]}"; then
      failed+=("${items[i]}")
    fi
  done
  if [ "${#failed[@]}" -gt 0 ]; then
    printf 'rt-home-db.sh: %s failed: %s\n' "$fn" "${failed[*]}" >&2
    rc=1
  fi
  return "$rc"
}

build_pkg_lazy() {
  local pkg=$1 f
  (cd "$tmp/src/$pkg" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
    rexe rdb RT_OUT="$lib/$pkg" R_DEFAULT_PACKAGES=NULL TZ=UTC)
  echo "tools:::makeLazyLoading(\"$pkg\")" |
    rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C TZ=UTC
  for f in "$pkg.rdb" "$pkg.rdx"; do
    [ -s "$lib/$pkg/R/$f" ] || { echo "rt-home-db.sh: makeLazyLoading wrote no $f" >&2; return 1; }
  done
}

build_datasets() {
  local f
  (cd "$tmp/src/datasets" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
    rexe rdb RT_OUT="$lib/datasets" R_DEFAULT_PACKAGES=NULL TZ=UTC)
  rm -f "$lib/datasets/data/Rdata."*
  echo 'tools:::data2LazyLoadDB("datasets", compress=3)' |
    rexe rdb R_DEFAULT_PACKAGES=NULL LC_ALL=C
  install -m 644 "$rsrc/src/library/datasets/data/morley.tab" "$lib/datasets/data/morley.tab"
  for f in Rdata.rdb Rdata.rdx; do
    [ -s "$lib/datasets/data/$f" ] || { echo "rt-home-db.sh: data2LazyLoadDB wrote no $f" >&2; return 1; }
  done
}

build_methods() {
  local f
  (cd "$tmp/src/methods" && echo "tools:::.install_package_description('.', Sys.getenv('RT_OUT'))" |
    rexe rdb RT_OUT="$lib/methods" R_DEFAULT_PACKAGES=NULL TZ=UTC)
  rm -f "$lib/methods/Meta/nsInfo.rds" "$lib/methods/R/methods.rdb"
  echo 'invisible(loadNamespace("methods"))' |
    rexe rdb _R_COMPILE_PKGS_=1 R_COMPILER_SUPPRESS_ALL=1 R_DEFAULT_PACKAGES=NULL LC_ALL=C TZ=UTC
  install -m 644 "$rsrc/share/R/nspackloader.R" "$lib/methods/R/methods"
  for f in methods.rdb methods.rdx; do
    [ -s "$lib/methods/R/$f" ] || { echo "rt-home-db.sh: loadNamespace(\"methods\") wrote no $f" >&2; return 1; }
  done
}

build_wave1_item() {
  case "$1" in
    grDevices) build_pkg_lazy grDevices ;;
    datasets) build_datasets ;;
    bib)
      echo 'tools:::.install_R_bibliographies_as_RDS(Sys.getenv("RT_BIB"))' |
        rexe rdb RT_BIB="$tmp/lib/robigo/share/bibliographies" R_DEFAULT_PACKAGES=tools,utils LC_ALL=C ;;
    dict)
      echo 'tools:::.install_R_dictionaries_as_RDS(Sys.getenv("RT_DICT"))' |
        rexe rdb RT_DICT="$tmp/lib/robigo/share/dictionaries" R_DEFAULT_PACKAGES=tools LC_ALL=C ;;
    NEWS | NEWS.2 | NEWS.3)
      echo 'options(warn=1); saveRDS(tools:::prepare_Rd(tools::parse_Rd(Sys.getenv("RT_NEWS_RD"), macros = Sys.getenv("RT_MACROS")), stages = "install", warningCalls = FALSE), Sys.getenv("RT_OUT"))' |
        rexe rdb RT_NEWS_RD="$rsrc/doc/$1.Rd" RT_MACROS="$tmp/lib/robigo/share/Rd/macros/system.Rd" RT_OUT="$tmp/lib/robigo/doc/$1.rds" R_DEFAULT_PACKAGES=NULL LC_ALL=C
      [ -s "$tmp/lib/robigo/doc/$1.rds" ] || { echo "rt-home-db.sh: $1.rds build failed" >&2; return 1; } ;;
    *) echo "rt-home-db.sh: build_wave1_item: unknown item '$1'" >&2; return 1 ;;
  esac
}

build_wave4_item() {
  case "$1" in
    methods) build_methods ;;
    splines | parallel) build_pkg_lazy "$1" ;;
    *) echo "rt-home-db.sh: build_wave4_item: unknown item '$1'" >&2; return 1 ;;
  esac
}

build_rd_pkg() {
  echo 'tools:::.install_package_Rd_objects(file.path(Sys.getenv("RT_SRC"), Sys.getenv("RT_PKG")), file.path(Sys.getenv("RT_OUT"), Sys.getenv("RT_PKG")))' |
    rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKG="$1" R_DEFAULT_PACKAGES=NULL LC_ALL=C
}

build_idx_pkg() {
  echo 'tools:::.writePkgIndices(file.path(Sys.getenv("RT_SRC"), Sys.getenv("RT_PKG")), file.path(Sys.getenv("RT_OUT"), Sys.getenv("RT_PKG")))' |
    rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKG="$1" R_DEFAULT_PACKAGES=utils LC_ALL=C
}

# R: share/make/vars.mk R_PKGS_BASE1 dependency DAG parallelized by wave:
#   Wave 1 (depend only on base, tools, utils): grDevices, datasets,
#          bibliographies, dictionaries, NEWS, NEWS.2, NEWS.3
#   Wave 2 (depend on grDevices, utils): graphics, grid
#   Wave 3 (depends on grDevices, graphics, utils): stats
#   Wave 4 (depend on stats/graphics/utils/tools/compiler): methods, splines, parallel
#   Wave 5 (depends on methods, graphics, stats): stats4
run_pool build_wave1_item grDevices datasets NEWS NEWS.2 NEWS.3 bib dict
run_pool build_pkg_lazy graphics grid
build_pkg_lazy stats
run_pool build_wave4_item methods splines parallel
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
echo 'tools:::.vinstall_package_descriptions_as_RDS(Sys.getenv("RT_OUT"), Sys.getenv("RT_PKGS"))' |
  rexe rdb RT_OUT="$lib" RT_PKGS="$base_pkgs" R_DEFAULT_PACKAGES=tools LC_ALL=C
rm -f "$lib/tools/Meta/nsInfo.rds"
echo 'tools:::.vinstall_package_namespaces_as_RDS(Sys.getenv("RT_OUT"), Sys.getenv("RT_PKGS"))' |
  rexe rdb RT_OUT="$lib" RT_PKGS="$base_pkgs" R_DEFAULT_PACKAGES=tools LC_ALL=C
# R: src/library/Makefile.in docs (Rdobjects, metadata, help-indices) for all base packages
# Largest packages first so workers finish with minimal tail straggler.
rd_pkgs=(base stats utils methods tools graphics grDevices grid parallel datasets splines stats4 compiler)
for p in $base_pkgs; do
  case " ${rd_pkgs[*]} " in
    *" $p "*) ;;
    *) echo "rt-home-db.sh: $p is in base_pkgs but missing from rd_pkgs (no Rd objects/indices built)" >&2; exit 1 ;;
  esac
done
for p in "${rd_pkgs[@]}"; do
  case " $base_pkgs " in
    *" $p "*) ;;
    *) echo "rt-home-db.sh: $p is in rd_pkgs but missing from base_pkgs" >&2; exit 1 ;;
  esac
done
run_pool build_rd_pkg "${rd_pkgs[@]}"
echo 'tools:::.vinstall_package_indices(Sys.getenv("RT_SRC"), Sys.getenv("RT_OUT"), Sys.getenv("RT_PKGS"))' |
  rexe rdb RT_SRC="$rsrc/src/library" RT_OUT="$lib" RT_PKGS="$base_pkgs" R_DEFAULT_PACKAGES=tools LC_ALL=C
run_pool build_idx_pkg "${rd_pkgs[@]}"
[ -s "$lib/datasets/Meta/data.rds" ] || { echo "rt-home-db.sh: .vinstall_package_indices wrote no Meta/data.rds" >&2; exit 1; }
[ -s "$lib/base/help/base.rdb" ] || { echo "rt-home-db.sh: .install_package_Rd_objects wrote no base/help/base.rdb" >&2; exit 1; }
# Keep demo/ mtime >= R/ mtime (as GNU R's install does; utils/filetest checks `-nt R demo`)
for pkg in base grDevices graphics stats; do
  [ -d "$lib/$pkg/demo" ] || { echo "rt-home-db.sh: no demo/ for $pkg (rt-home.sh copied none)" >&2; exit 1; }
  touch "$lib/$pkg/demo"
done
# where the tree was built, which its databases record (.Library, the
# namespaces' path) as GNU R's record its build tree: for
# scripts/rt-rdb-compare.sh's path mapping
echo "$tmp/lib/robigo" > "$tmp/lib/robigo/.rt-home-db-built-at"
# what built it (scripts/rt-builder.sh), for scripts/rt-rdb-compare.sh
scripts/rt-builder.sh "$rt_bin" "$(real_path "$bin")" > "$tmp/lib/robigo/.rt-home-db-builder"
# robigo-rt's translation cache (C1, crates/robigo-rt/src/tcache.rs): every
# closure of every package's code database (R/<pkg>.rdb; rtc_pkgs, checked
# against the tree's databases below) translated by this binary, and the
# promise codes this start forces, written beside the tree, never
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
# (rtc_pkgs is every package with a code database: one the tree gains
# without a cache fails the build here)
for f in "$lib"/*/R/*.rdb; do
  p=$(basename "$f" .rdb)
  [ "$f" = "$lib/$p/R/$p.rdb" ] || continue
  case " $rtc_pkgs " in
    *" $p "*) ;;
    *) echo "rt-home-db.sh: $p's database is not in rtc_pkgs (its translation cache)" >&2; exit 1 ;;
  esac
done
# (each package's namespace loaded, with its bindings forced; the writer
# then translates every closure of every namespace read from the tree's
# databases: robigo_rt::compile::translate_for_cache)
force='for (p in strsplit(Sys.getenv("RT_PKGS"), " ", fixed = TRUE)[[1L]]) { ns <- asNamespace(p); for (n in ls(ns, all.names = TRUE)) tryCatch(get(n, envir = ns), error = function(e) NULL) }'
echo "$force" | rexe rdb RT_PKGS="$rtc_pkgs" ROBIGO_TRANSLATION_CACHE_WRITE=1 R_DEFAULT_PACKAGES=NULL ||
  { echo "rt-home-db.sh: writing the translation cache failed" >&2; exit 1; }
for p in $rtc_pkgs; do
  [ -s "$cache/$p.rtc" ] || { echo "rt-home-db.sh: the translation cache has no $p.rtc" >&2; exit 1; }
done
echo "$force" | rexe rdb RT_PKGS="$rtc_pkgs" ROBIGO_TRANSLATION_CACHE=verify R_DEFAULT_PACKAGES=NULL ||
  { echo "rt-home-db.sh: the translation cache differs from fresh translations" >&2; exit 1; }
rm -rf "$out" "$out-cache"
mv "$tmp/lib/robigo" "$out"
mv "$cache" "$out-cache"
chmod 0755 "$out" "$out-cache"
# Stage 4 (docs/namespace-snapshot.md): build canonical `--vanilla` tree start
# images (`default-6`, `utils,stats`, `NULL`) into `<R_HOME>-cache/start/` on
# Linux when `$out` sits at `<checkout>/.robigo/rt-home-db` (so `$bin` boots
# from `$out` via `ROBIGO_RT_CHECKOUT`). Skipped on non-Linux or when
# `ROBIGO_BUILD_TREE_START_IMAGES=0`.
if [ "$(uname -s)" = Linux ] && [ "${ROBIGO_BUILD_TREE_START_IMAGES:-1}" != 0 ]; then
  abs_out=$(abs_path "$out")
  if [ "$(basename "$abs_out")" = rt-home-db ] && [ "$(basename "$(dirname "$abs_out")")" = .robigo ]; then
    checkout_dir=$(dirname "$(dirname "$abs_out")")
    bin_real=$(real_path "$bin")
    checkout_env=()
    # Only pass ROBIGO_RT_CHECKOUT when BIN lives outside `$checkout_dir` (e.g.
    # rt-test-tree.sh pointing at cargo's target dir); when BIN is already
    # `$checkout_dir/.robigo/bin/robigo`, leave ROBIGO_RT_CHECKOUT unset so
    # plain `.robigo/bin/robigo` invocations match the tree image manifest.
    if [ "$(dirname "$(dirname "$bin_real")")" != "$checkout_dir/.robigo" ]; then
      checkout_env=(ROBIGO_RT_CHECKOUT="$checkout_dir")
    else
      checkout_env=(-u ROBIGO_RT_CHECKOUT)
    fi
    tree_img_cmd=(
      env -u R_HOME -u R_LIBS -u R_LIBS_USER -u R_LIBS_SITE
      -u R_DEFAULT_PACKAGES -u R_PROFILE -u R_PROFILE_USER -u R_ENVIRON -u R_ENVIRON_USER
      -u R_ENABLE_JIT -u R_GCTORTURE -u ROBIGO_GCTORTURE -u ROBIGO_GC_MOVE
      -u ROBIGO_GC_FREEZE -u ROBIGO_GC_FREEZE_CHECK -u ROBIGO_RETRY_TORTURE
      -u ROBIGO_FAIL_ALLOC_AT -u ROBIGO_TORTURE_AFTER_START -u ROBIGO_BOOT_VERBOSE
      -u ROBIGO_START_INPUTS -u ROBIGO_START_INPUTS_COMPARE
      -u ROBIGO_NUMERIC
      -u ROBIGO_TRANSLATION_CACHE -u ROBIGO_TRANSLATION_CACHE_WRITE -u ROBIGO_TRANSLATION_CACHE_VERIFY
      -u ROBIGO_START_IMAGE_DEBUG -u PAGER -u ROBIGO_RT_BOOT
      "${checkout_env[@]}"
      LC_ALL=C.UTF-8 LANG=C.UTF-8
      ROBIGO_START_IMAGE=1 ROBIGO_START_IMAGE_WRITE_TREE=1
    )
    build_tree_start_image() {
      case "$1" in
        default-6)
          "${tree_img_cmd[@]}" "$bin" --vanilla -e 1 > /dev/null ||
            { echo "rt-home-db.sh: writing default-6 tree start image failed" >&2; return 1; } ;;
        utils,stats)
          "${tree_img_cmd[@]}" R_DEFAULT_PACKAGES=utils,stats "$bin" --vanilla -e 1 > /dev/null ||
            { echo "rt-home-db.sh: writing utils,stats tree start image failed" >&2; return 1; } ;;
        NULL)
          "${tree_img_cmd[@]}" R_DEFAULT_PACKAGES=NULL "$bin" --vanilla -e 1 > /dev/null ||
            { echo "rt-home-db.sh: writing NULL tree start image failed" >&2; return 1; } ;;
        *)
          echo "rt-home-db.sh: build_tree_start_image: unknown image '$1'" >&2; return 1 ;;
      esac
    }
    # Build the 3 canonical start images in parallel, bounded by $db_jobs
    # (each writes to its own content-hashed .rsi path via atomic temp-file
    # rename; run_pool waits for every worker before returning on failure).
    run_pool build_tree_start_image default-6 utils,stats NULL
  fi
fi
echo "$out"
