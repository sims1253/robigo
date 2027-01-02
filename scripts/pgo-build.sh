#!/usr/bin/env bash
# The Linux nightly binaries are profile-guided: about 13% fewer instructions
# across the benchmarks (docs/ledger/pgo.md).
#   scripts/pgo-build.sh profile [TARGET]   # writes .robigo/pgo/robigo.profdata
#   scripts/pgo-build.sh use [--profile NAME] [--emit-relocs] FILE [TARGET]  # builds with that profile
#   scripts/pgo-build.sh -p robigo-rtapi profile|use ...   # robigo-rt (G3; docs/g3.md §13)
#   scripts/pgo-build.sh -p robigo-libr use ...            # libR.so (uses robigo-cli's profile)
# `profile` runs the benchmark suite (scripts/perf.py) with the instrumented
# binary booting from the R_HOME tree it writes (scripts/rt-home-db.sh, from
# GNU R 4.6.2's sources): no GNU R is needed. The nightly profiles in
# trixie's container and builds on an older system (.github/workflows/nightly.yml).
# llvm-profdata comes from `rustup component add llvm-tools`, or from PATH
# with rustc's LLVM major version.
# Pull request perf gates stay without PGO: a profile that moves with every
# commit would swamp their 0.5% threshold.
#
# With -p robigo-rtapi the binary is robigo-rt, profiled (into
# .robigo/pgo-rt/robigo-rt.profdata) on what it is measured on:
#   - every row of benchmarks/rt/calls-rows.toml (perf-rt's rows), as
#     scripts/idiom-vs-r.py runs one, its body looped `n` times after its setup;
#   - benchmarks/suite's calls.R, fib.R and binarytrees.R (E1's programs);
#   - the boot (`robigo-rt -e 1`, five times);
#   - tests/rt and its ratcheted tests/r cases (the rt conformance runner,
#     ROBIGO_RT_BIN pointed at the instrumented binary; scripts/rt-home.sh's
#     R_HOME tree first, then scripts/rt-home-db.sh's, written by it: the
#     default boot's).
# docs/g3.md §13 compares wall time on this shipped build.
set -euo pipefail
cd "$(dirname "$0")/.."
host=$(rustc -vV | sed -n 's/^host: //p')
pkg=robigo-cli
if [ "${1:-}" = -p ]; then
  pkg=${2:?-p needs a package}
  shift 2
fi
case $pkg in
  robigo-cli | robigo-rtapi | robigo-libr) ;;
  *) echo "pgo-build.sh: -p robigo-cli, robigo-rtapi, or robigo-libr" >&2; exit 2 ;;
esac

# Append rustc flags to CARGO_ENCODED_RUSTFLAGS (\x1f-separated), preserving
# existing CARGO_ENCODED_RUSTFLAGS or splitting ambient RUSTFLAGS on whitespace
# (Cargo precedence: CARGO_ENCODED_RUSTFLAGS wins when set, even if empty).
# Disables incremental compilation so PGO flags apply cleanly and unsets
# RUSTFLAGS so Cargo honors CARGO_ENCODED_RUSTFLAGS verbatim.
append_encoded_rustflags() {
  local sep=$'\x1f' encoded="" flag
  local -a words=()
  if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = x ]; then
    encoded=$CARGO_ENCODED_RUSTFLAGS
  elif [ -n "${RUSTFLAGS:-}" ]; then
    # Split RUSTFLAGS on ASCII whitespace without pathname expansion.
    IFS=$' \t\n' read -r -d '' -a words < <(printf '%s\0' "$RUSTFLAGS") || true
    if [ ${#words[@]} -gt 0 ]; then
      for flag in "${words[@]}"; do
        [ -z "$flag" ] && continue
        if [ -n "$encoded" ]; then
          encoded+="$sep$flag"
        else
          encoded="$flag"
        fi
      done
    fi
  fi
  for flag in "$@"; do
    if [ -n "$encoded" ]; then
      encoded+="$sep$flag"
    else
      encoded="$flag"
    fi
  done
  CARGO_ENCODED_RUSTFLAGS=$encoded
  export CARGO_ENCODED_RUSTFLAGS
  export CARGO_INCREMENTAL=0
  unset RUSTFLAGS
}

# (the caller's `x=$(profdata_tool)` stops the script when this fails)
profdata_tool() {
  local t
  t=$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata
  [ -x "$t" ] || t=$(command -v llvm-profdata) || { echo "pgo-build.sh: no llvm-profdata" >&2; return 1; }
  echo "$t"
}

# Whether a conformance log shows cases run: the runner's summary line,
# which it prints for 0/0 too, and at least one per-case line ("ok", "ok*",
# "none" or "FAIL", padded to four, then the case's id)
ran_cases() {
  grep -q '^robigo-rt conformance against GNU R' "$1" && grep -qE '^(ok  |ok\* |none|FAIL) tests/' "$1"
}

# robigo-rt's training runs, with the instrumented binary $1
train_rt() {
  local bin=$1 work=$2
  # robigo-rt's R_HOME trees first: every run below boots from the
  # database tree (the default boot), which this binary writes
  scripts/rt-home.sh > /dev/null
  scripts/rt-home-db.sh --robigo-rt "$bin" > /dev/null
  mkdir -p "$work/rows"
  python3 - "$work/rows" <<'PY'
import os, sys, tomllib
sys.path.insert(0, "scripts")
from perf import rows_with_setups
doc = tomllib.load(open("benchmarks/rt/calls-rows.toml", "rb"))
for r in rows_with_setups(doc):
    with open(os.path.join(sys.argv[1], f"{r['name']}.R"), "w") as f:
        f.write(f"{r['setup']}\ng <- function() {{ for (i in 1:{r['n']}) {{ {r['body']} }}; NULL }}\ng()\n")
PY
  # (a row robigo-rt cannot run yet, d0-cbind say, trains what it reaches)
  local f failed=()
  for f in "$work"/rows/*.R benchmarks/suite/calls.R benchmarks/suite/fib.R benchmarks/suite/binarytrees.R; do
    # (ROBIGO_BENCHMARKS: where the capi rows' setup finds its C, as
    # scripts/idiom-vs-r.py sets it)
    env -u R_HOME ROBIGO_BENCHMARKS="$PWD/benchmarks" "$bin" "$f" > /dev/null 2>&1 || failed+=("$(basename "$f" .R)")
  done
  [ ${#failed[@]} -eq 0 ] || echo "pgo-build.sh: ${#failed[@]} program(s) stop with an error under robigo-rt: ${failed[*]}" >&2
  for _ in 1 2 3 4 5; do env -u R_HOME "$bin" -e 1 > /dev/null; done
  # the cases' outcome is the conformance gate's business; here they must run
  if ! ROBIGO_RT_BIN=$bin cargo test --release --locked -p robigo-rtapi --test conformance -- --exact rt_conformance \
    > "$work/conformance.log" 2>&1; then
    ran_cases "$work/conformance.log" ||
      { echo "pgo-build.sh: the rt conformance run ran no case (see $work/conformance.log)" >&2; return 1; }
    echo "pgo-build.sh: the rt conformance run did not pass (see $work/conformance.log); its cases trained" >&2
  fi
}

case "${1:-}" in
  profile)
    if [ "$pkg" = robigo-libr ]; then
      echo "pgo-build.sh: -p robigo-libr supports only 'use' (profile with robigo-cli)" >&2
      exit 2
    fi
    target=${2:-$host}
    profdata=$(profdata_tool)
    if [ "$pkg" = robigo-cli ]; then
      work=${PGO_DIR:-$PWD/.robigo/pgo}
      rm -rf "$work/raw" "$work/robigo.profdata"
      mkdir -p "$work/raw"
      # (more value-profile counters per site: the default four run out on
      # indirect VM/builtin/ALTREP dispatch, and LLVM then says so on stderr)
      (
        export CARGO_TARGET_DIR="$work/target"
        append_encoded_rustflags "-Cprofile-generate=$work/raw" "-Cllvm-args=-vp-counters-per-site=8"
        cargo build --release --locked -p robigo-cli --target "$target"
      )
      scripts/rt-home-db.sh --robigo-rt "$work/target/$target/release/robigo" > /dev/null
      python3 scripts/perf.py fetch
      python3 scripts/perf.py run --metric time --runs 1 --runtime robigo --jobs "$(nproc)" --timeout 300 --quiet \
        --robigo "$work/target/$target/release/robigo" --out "$work/training.json"
      python3 - "$work/training.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
ok = sum(1 for r in doc.get("results", {}).values() if r.get("robigo", {}).get("status") == 0)
if ok == 0:
    sys.exit("pgo-build.sh: PGO training ran 0 passing benchmarks")
PY
      "$profdata" merge -o "$work/robigo.profdata" "$work"/raw/*.profraw
    else
      work=${PGO_DIR:-$PWD/.robigo/pgo-rt}
      rm -rf "$work/raw" "$work/robigo-rt.profdata" "$work/rows"
      mkdir -p "$work/raw"
      # (more value-profile counters per site: the default four run out on
      # the evaluator's indirect calls, and LLVM then says so on stderr)
      (
        export CARGO_TARGET_DIR="$work/target"
        append_encoded_rustflags "-Cprofile-generate=$work/raw" "-Cllvm-args=-vp-counters-per-site=8"
        cargo build --release --locked -p robigo-rtapi --bin robigo-rt --target "$target"
      )
      train_rt "$work/target/$target/release/robigo-rt" "$work"
      "$profdata" merge -o "$work/robigo-rt.profdata" "$work"/raw/*.profraw
      echo "$work/robigo-rt.profdata"
    fi
    ;;
  use)
    shift
    cargo_profile=release
    emit_relocs=0
    positionals=()
    usage_use="usage: pgo-build.sh [-p robigo-cli|robigo-rtapi|robigo-libr] use [--profile NAME] [--emit-relocs] FILE [TARGET]"
    while [ $# -gt 0 ]; do
      case "$1" in
        --profile)
          if [ $# -lt 2 ] || [ -z "$2" ]; then
            echo "pgo-build.sh: --profile needs a profile name" >&2
            exit 2
          fi
          cargo_profile=$2
          shift 2
          ;;
        --profile=*)
          cargo_profile=${1#--profile=}
          if [ -z "$cargo_profile" ]; then
            echo "pgo-build.sh: --profile needs a profile name" >&2
            exit 2
          fi
          shift
          ;;
        --emit-relocs)
          emit_relocs=1
          shift
          ;;
        --)
          shift
          while [ $# -gt 0 ]; do
            positionals+=("$1")
            shift
          done
          ;;
        -*)
          echo "pgo-build.sh: unknown option for 'use': $1" >&2
          echo "$usage_use" >&2
          exit 2
          ;;
        *)
          positionals+=("$1")
          shift
          ;;
      esac
    done
    if [ ${#positionals[@]} -lt 1 ] || [ ${#positionals[@]} -gt 2 ]; then
      echo "$usage_use" >&2
      exit 2
    fi
    profile=${positionals[0]}
    target=${positionals[1]:-$host}
    if [ "$cargo_profile" = release ]; then
      cargo_profile_args=(--release)
    else
      cargo_profile_args=(--profile "$cargo_profile")
    fi
    pgo_flags=("-Cprofile-use=$(realpath -- "$profile")")
    if [ "$emit_relocs" -eq 1 ]; then
      pgo_flags+=("-Clink-arg=-Wl,--emit-relocs")
    fi
    (
      append_encoded_rustflags "${pgo_flags[@]}"
      if [ "$pkg" = robigo-cli ]; then
        cargo build "${cargo_profile_args[@]}" --locked -p robigo-cli --target "$target"
      elif [ "$pkg" = robigo-rtapi ]; then
        # (rustc's -Cprofile-use warns of no function the profile misses, so a
        # stale profile still builds; regenerate it with the commit it ships)
        cargo build "${cargo_profile_args[@]}" --locked -p robigo-rtapi --bin robigo-rt --target "$target"
      else
        cargo build "${cargo_profile_args[@]}" --locked -p robigo-libr --lib --target "$target"
      fi
    )
    ;;
  *)
    # the header comment: line 2 up to the first line that is not a comment
    awk 'NR > 1 && !/^#/ { exit } NR > 1' "$0" >&2
    exit 2
    ;;
esac
