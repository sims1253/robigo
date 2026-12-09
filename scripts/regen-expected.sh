#!/usr/bin/env bash
# Record GNU R's output for conformance tests (the oracle).
#   scripts/regen-expected.sh            # all tests missing a recording
#   scripts/regen-expected.sh --all      # all tests
#   scripts/regen-expected.sh FILE.R...  # specific tests
# Writes FILE.Rout (stdout), FILE.Rerr (stderr) and FILE.Rstatus (exit code).
#
# ROBIGO_R_VERSION selects the expected set (docs/verification.md,
# "Oracles"); the Rscript on PATH must be that version. 4.5.0, the
# default, records beside each script; another version V records into
# SUITE/R-V/ under the script's path relative to SUITE, plus FILE.Rsha,
# the script's sha256, so a script changed since is seen as stale.
# The suites are tests/r and, for robigo-rt's version only, tests/rt:
#   scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh tests/rt/smoke/one.R
set -uo pipefail
cd "$(dirname "$0")/.."
export LANGUAGE=en LC_ALL=C.UTF-8 TZ=UTC R_DEFAULT_PACKAGES=NULL
# Ambient R start-up variables cleared before calling Rscript (must match
# `STARTUP_VARS` in crates/robigo-conformance/src/lib.rs; checked by
# scripts/test-rt-ci.py). Note: unlike the container path (`oracle-run.sh`),
# a host-built oracle on PATH is clean only through this list.
STARTUP_VARS=(
  R_HOME
  R_ENVIRON
  R_ENVIRON_USER
  R_PROFILE
  R_PROFILE_USER
  R_LIBS
  R_LIBS_USER
  R_LIBS_SITE
  R_DEFAULT_PACKAGES
  R_SCRIPT_DEFAULT_PACKAGES
  R_HISTFILE
  R_HISTSIZE
  R_KEEP_PKG_SOURCE
  R_DEFAULT_SAVE_VERSION
  R_DEFAULT_SERIALIZE_VERSION
  R_TRANSLATIONS
  R_BATCH
  R_TESTS
  R_JIT_STRATEGY
  R_ENABLE_JIT
  R_MIN_JIT_SCORE
  R_DISABLE_BYTECODE
  R_COMPILE_PKGS
  _R_COMPILE_PKGS_
  R_COMPILER_OPTIMIZE
  R_COMPILER_SUPPRESS_ALL
  R_COMPILER_SUPPRESS_UNDEFINED
  R_COMPILER_SUPPRESS_NO_SUPER_ASSIGN_VAR
  ROBIGO_NUMERIC_OPTION
)
unset_startup=()
for v in "${STARTUP_VARS[@]}"; do
  unset_startup+=(-u "$v")
done
# The pinned versions (scripts/oracle-versions): `gated`, the old runtime's,
# whose recordings sit beside each script, and `rt`, robigo-rt's, the only
# one that records tests/rt.
. scripts/oracle-pins.sh
want=${ROBIGO_R_VERSION:-$gated}
if ! grep -qF "  R-$want.tar.gz" scripts/r-tarballs.sha256; then
  echo "error: R $want is not an oracle version (scripts/r-tarballs.sha256)" >&2
  exit 1
fi
# Only that version is the oracle: another would silently record its own
# behaviour. scripts/build-oracle.sh builds one if the system's differs.
# Ask the interpreter. The last line: R warns on stdout about a stale R_HOME.
version=$(env "${unset_startup[@]}" R_DEFAULT_PACKAGES=NULL Rscript --vanilla -e 'cat(format(getRversion()))' 2>/dev/null | tail -1)
if [ "$version" != "$want" ]; then
  echo "error: Rscript runs R ${version:-(none found)}, not $want; see scripts/build-oracle.sh" >&2
  exit 1
fi
# The suites this version records.
suites=(tests/r)
[ "$want" = "$rt" ] && suites+=(tests/rt)
# The recording's path without extension, for script $1.
target() {
  local suite=tests/r
  case "$1" in tests/rt/*) suite=tests/rt ;; esac
  if [ "$want" = "$gated" ] && [ "$suite" = tests/r ]; then
    printf '%s\n' "${1%.R}"
  else
    local rel=${1#"$suite"/}
    printf '%s/R-%s/%s\n' "$suite" "$want" "${rel%.R}"
  fi
}
files=()
if [ "${1:-}" = "--all" ]; then
  mapfile -t files < <(find "${suites[@]}" -name '*.R' | sort)
elif [ $# -gt 0 ]; then
  files=("$@")
else
  # missing, or (another version) recorded from an older script
  while IFS= read -r f; do
    out=$(target "$f")
    if [ ! -e "$out.Rout" ] || { [ -e "$out.Rsha" ] &&
       [ "$(sha256sum < "$f" | cut -d' ' -f1)" != "$(cat "$out.Rsha")" ]; }; then
      files+=("$f")
    fi
  done < <(find "${suites[@]}" -name '*.R' | sort)
fi
files=("${files[@]#./}")
# Check every path before recording any. tests/rt is robigo-rt's alone, so
# only its version records it. Another version's recordings mirror the
# suite: refuse `.`/`..`, which would write outside R-V/.
for f in "${files[@]}"; do
  case "/$f/" in
    /tests/rt/*)
      if [ "$want" != "$rt" ]; then
        echo "error: $f: tests/rt is recorded only for GNU R $rt (robigo-rt's oracle), not $want" >&2
        exit 1
      fi ;;
  esac
  [ "$want" = "$gated" ] && continue
  case "/$f/" in
    */./*|*/../*) ;;
    /tests/r/*.R/|/tests/rt/*.R/) continue ;;
  esac
  echo "error: $f is not a SUITE/**/*.R path relative to the repository (suites: ${suites[*]})" >&2
  exit 1
done
# Package C (tests/rt/capi/support/*.c) for the cases that load it from
# RT_CAPI_LIBS: built once for this GNU R (scripts/rt-capi-build.sh --gnur).
for f in "${files[@]}"; do
  case "$f" in
    tests/rt/capi/*|tests/rt/stress/*)
      capi_libs=$(mktemp -d)
      trap 'rm -rf "$capi_libs"' EXIT
      scripts/rt-capi-build.sh --gnur "$capi_libs" || exit 1
      export RT_CAPI_LIBS=$capi_libs
      break ;;
  esac
done
for f in "${files[@]}"; do
  base="${f%.R}"
  out=$(target "$f")
  mkdir -p "$(dirname "$out")"
  tz_env=(env "${unset_startup[@]}" -u TZDIR -u LOCPATH R_DEFAULT_PACKAGES=NULL)
  if [ -f "$base.tzdir" ]; then
    IFS= read -r tzdir < "$base.tzdir"
    tzdir=$(cd "$(dirname "$f")/$tzdir" && pwd -P) || exit 1
    tz_env+=("TZDIR=$tzdir")
  fi
  # a .locale sidecar: the LC_ALL the case runs under (robigo-conformance's
  # command reads it too)
  if [ -f "$base.locale" ]; then
    IFS= read -r loc < "$base.locale"
    tz_env+=("LC_ALL=$loc")
  fi
  # a case tagged glibc-locpath: LOCPATH names scripts/locale-path.sh's
  # directory (robigo-conformance's command sets it too); every other case
  # runs with an inherited LOCPATH removed
  # (a whole tag, as the runner splits the sidecar on whitespace)
  tags=
  if [ -f "$base.requires" ]; then tags=$(tr -s ' \t' '\n\n' < "$base.requires"); fi
  if grep -qx glibc-locpath <<< "$tags"; then
    if [ -z "${locpath:-}" ]; then
      locpath=$(scripts/locale-path.sh) || exit 1
    fi
    tz_env+=("LOCPATH=$locpath")
  fi
  "${tz_env[@]}" Rscript --vanilla "$f" > "$out.Rout" 2> "$out.Rerr"
  echo $? > "$out.Rstatus"
  if [ "$want" != "$gated" ]; then
    sha256sum < "$f" | cut -d' ' -f1 > "$out.Rsha"
  fi
done
echo "recorded ${#files[@]} test(s) with $(R --version | head -1)"
