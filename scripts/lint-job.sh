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
  # Longest suites first so the parallel pool starts them immediately.
  "python3 scripts/test-scratch.py"
  "python3 scripts/test-rt-bc-mutate.py"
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

if [ -n "${LINT_JOB_CHECKS:-}" ]; then
  # Test hook: newline-separated stub commands exercising the bounded pool
  # (skip empty lines so a trailing newline does not add a phantom check).
  CHECKS=()
  while IFS= read -r line; do
    [ -n "$line" ] && CHECKS+=("$line")
  done <<< "$LINT_JOB_CHECKS"
fi

failed=()
# Run the first two checks (cargo fmt and scripts/lint.sh, which runs clippy
# across all cores) sequentially, then run the independent script suites in
# parallel bounded by nproc, printing each check's group as soon as it finishes
# (completion order, not CHECKS order; only the failure summary at the end is
# in CHECKS order, and each check's output stays buffered until it finishes).
for ((i = 0; i < 2 && i < ${#CHECKS[@]}; i++)); do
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
  max_jobs=$LINT_JOB_JOBS
elif command -v nproc >/dev/null 2>&1; then
  max_jobs=$(nproc)
else
  max_jobs=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
fi
[ "$max_jobs" -ge 1 ] 2>/dev/null || max_jobs=1

run_pids=()
run_idxs=()
reap_done() {
  local next_pids=() next_idxs=() j p idx c
  for ((j = 0; j < ${#run_pids[@]}; j++)); do
    p=${run_pids[$j]}
    idx=${run_idxs[$j]}
    if kill -0 "$p" 2>/dev/null; then
      next_pids+=("$p")
      next_idxs+=("$idx")
    else
      wait "$p" || true
      c=${CHECKS[$idx]}
      echo "::group::$c"
      cat "$log_dir/$idx.log"
      echo "::endgroup::"
    fi
  done
  run_pids=("${next_pids[@]+"${next_pids[@]}"}")
  run_idxs=("${next_idxs[@]+"${next_idxs[@]}"}")
}

for ((i = 2; i < ${#CHECKS[@]}; i++)); do
  while [ "${#run_pids[@]}" -ge "$max_jobs" ]; do
    reap_done
    if [ "${#run_pids[@]}" -ge "$max_jobs" ]; then
      sleep 0.05
    fi
  done
  c=${CHECKS[$i]}
  (
    # shellcheck disable=SC2086
    $c >"$log_dir/$i.log" 2>&1
    echo $? >"$log_dir/$i.rc"
  ) &
  run_pids+=($!)
  run_idxs+=("$i")
done
while [ "${#run_pids[@]}" -gt 0 ]; do
  reap_done
  if [ "${#run_pids[@]}" -gt 0 ]; then
    sleep 0.05
  fi
done

for ((i = 2; i < ${#CHECKS[@]}; i++)); do
  c=${CHECKS[$i]}
  rc=$(cat "$log_dir/$i.rc" 2>/dev/null || echo 1)
  if [ "$rc" -ne 0 ]; then
    failed+=("$c")
  fi
done

if [ ${#failed[@]} -gt 0 ]; then
  for c in "${failed[@]}"; do
    echo "::error::lint-job: $c failed"
  done
  exit 1
fi
echo "lint-job: all ${#CHECKS[@]} checks passed"
