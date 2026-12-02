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
version=$(Rscript --vanilla -e 'cat(format(getRversion()))' 2>/dev/null | tail -1)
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
# A recording's fingerprint (.Rsha): the script's SHA-256, or with a .env
# sidecar beside it, robigo-rsha-v2's (scripts/case-env.sh --fingerprint,
# robigo-conformance's recording_fingerprint), so that a changed sidecar
# makes the recording stale.
fingerprint() {
  "$(dirname "$0")/case-env.sh" --fingerprint "$1"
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
       [ "$(fingerprint "$f")" != "$(cat "$out.Rsha")" ]; }; then
      files+=("$f")
    fi
  done < <(find "${suites[@]}" -name '*.R' | sort)
fi
files=("${files[@]#./}")
# Check every path before recording any. tests/rt is robigo-rt's alone, so
# only its version records it. Another version's recordings mirror the
# suite: refuse `.`/`..`, which would write outside R-V/.
for f in "${files[@]}"; do
  # a start-up sidecar only beside a tests/rt case: GNU R 4.5.0's
  # recordings (tests/r) carry no fingerprint (the runner refuses it too)
  if [ -f "${f%.R}.env" ]; then
    case "/$f/" in
      /tests/rt/*) ;;
      *) echo "error: $f: a .env sidecar is for tests/rt cases only" >&2; exit 1 ;;
    esac
  fi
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
  tz_env=(env -u TZDIR)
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
  # a .env sidecar: the start-up variables the case sets for itself,
  # checked by scripts/case-env.sh (robigo-conformance's case_env reads it
  # the same way); each must reach GNU R (an Rscript wrapper that does not
  # forward it would record without it): checked before recording
  if [ -f "$base.env" ]; then
    vars=$("$(dirname "$0")/case-env.sh" "$base.env") || exit 1
    while IFS= read -r line; do
      [ -n "$line" ] || continue
      name=${line%%=*}
      # whether it is set, then its value, on lines of their own (a value
      # can be no marker), and the probe must succeed
      want_probe=$(printf 'set:\n%s' "${line#*=}")
      if ! got=$("${tz_env[@]}" "$line" Rscript --vanilla -e \
          "v <- Sys.getenv('$name', unset = NA); cat(if (is.na(v)) 'unset' else paste0('set:\\n', v), '\\n', sep = '')") ||
         [ "$got" != "$want_probe" ]; then
        echo "error: $base.env: $name does not reach GNU R's process (it sees: $(printf '%s' "$got" | tr '\n' ' ')); record with scripts/oracle-run.sh, or regenerate the Rscript wrapper (scripts/build-oracle.sh --image)" >&2
        exit 1
      fi
      tz_env+=("$line")
    done <<< "$vars"
  fi
  "${tz_env[@]}" Rscript --vanilla "$f" > "$out.Rout" 2> "$out.Rerr"
  echo $? > "$out.Rstatus"
  if [ "$want" != "$gated" ]; then
    fingerprint "$f" > "$out.Rsha"
  fi
done
echo "recorded ${#files[@]} test(s) with $(R --version | head -1)"
