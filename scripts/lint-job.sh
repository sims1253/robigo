#!/usr/bin/env bash
# CI's `lint` job, the whole of it: the workflow's lint job runs this script
# and nothing else (scripts/test-rt-ci.py checks that), so a green run here is
# a green lint job. Run it before pushing.
#
#   scripts/lint-job.sh
#
# Every check runs, in the job's order, each in its own group; the end lists
# the ones that failed, and the exit status is 1 if any did. (scripts/lint.sh
# is one of the checks: clippy and the Sexp rule. The script suites below are
# the job's other steps, which lint.sh alone does not run.)
set -uo pipefail
# (no -e: every check runs after another fails; the cd must not, or the
# checks would run in the caller's directory and certify another tree)
cd "$(dirname "$0")/.." || exit 2

CHECKS=(
  "cargo fmt --check"
  "scripts/lint.sh"
  "python3 scripts/test_corpus.py"
  "python3 scripts/test-oracle-diff.py"
  # no tests/rt script changed after its recording (.Rsha), in a second
  # rather than in a conformance run's thirty minutes (#1237)
  "python3 scripts/oracle-diff.py --check conformance-rt"
  "python3 scripts/test-check-sexp-safety.py"
  "python3 scripts/test-check-address-keys.py"
  "python3 scripts/test-check-start-inputs.py"
  "python3 scripts/test-check-exports.py"
  "python3 scripts/test-wall13.py"
  "python3 scripts/test-pgo-build.py"
  "python3 scripts/test-prune-target.py"
  "python3 scripts/test-scratch.py"
  "python3 scripts/test-rt-bc-mutate.py"
  "python3 scripts/test-heap-image-mutate.py"
  "python3 scripts/test-readme-claims.py"
  "python3 scripts/test-script-modes.py"
  "python3 scripts/test-platform-report.py"
  "python3 scripts/test-wasi-conformance.py"
  # the crates.io set packages and builds out of the tree: no path-only
  # dependency, no build.rs or include! outside its crate (#1270)
  "python3 scripts/test-publish-crates.py"
  "python3 scripts/publish-crates.py check"
  "python3 scripts/test-dist.py"
)

failed=()
# Run the first two checks (cargo fmt and scripts/lint.sh, which runs clippy
# across all cores) sequentially, then run the independent script suites in
# parallel bounded by nproc while replaying each check's output in CHECKS order.
for i in 0 1; do
  c=${CHECKS[$i]}
  echo "::group::$c"
  # (word-split on purpose: each entry is a command and its arguments)
  # shellcheck disable=SC2086
  if ! $c; then
    failed+=("$c")
  fi
  echo "::endgroup::"
done

log_dir=$(mktemp -d)
trap 'rm -rf "$log_dir"' EXIT
if [ -n "${LINT_JOB_JOBS:-}" ]; then
  jobs=$LINT_JOB_JOBS
elif command -v nproc >/dev/null 2>&1; then
  jobs=$(nproc)
else
  jobs=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
fi
[ "$jobs" -ge 1 ] 2>/dev/null || jobs=1

pids=()
running=()
for ((i = 2; i < ${#CHECKS[@]}; i++)); do
  while [ "${#running[@]}" -ge "$jobs" ]; do
    next=()
    for p in "${running[@]}"; do
      if kill -0 "$p" 2>/dev/null; then
        next+=("$p")
      fi
    done
    running=("${next[@]+"${next[@]}"}")
    if [ "${#running[@]}" -ge "$jobs" ]; then
      sleep 0.05
    fi
  done
  c=${CHECKS[$i]}
  (
    # shellcheck disable=SC2086
    $c >"$log_dir/$i.log" 2>&1
    echo $? >"$log_dir/$i.rc"
  ) &
  pids+=($!)
  running+=($!)
done
for p in "${pids[@]}"; do
  wait "$p" || true
done

for ((i = 2; i < ${#CHECKS[@]}; i++)); do
  c=${CHECKS[$i]}
  echo "::group::$c"
  cat "$log_dir/$i.log"
  rc=$(cat "$log_dir/$i.rc" 2>/dev/null || echo 1)
  if [ "$rc" -ne 0 ]; then
    failed+=("$c")
  fi
  echo "::endgroup::"
done

if [ ${#failed[@]} -gt 0 ]; then
  for c in "${failed[@]}"; do
    echo "::error::lint-job: $c failed"
  done
  exit 1
fi
echo "lint-job: all ${#CHECKS[@]} checks passed"
