#!/usr/bin/env python3
"""The `Check` job of .github/workflows/ci.yml: pass only when every job passed
or was skipped for a reason `select` gave (docs/verification.md, CI).

    NEEDS='${{ toJSON(needs) }}' scripts/ci-check.py [--pull-request]

Branch protection requires `Check` alone, so splitting or adding jobs needs
no ruleset change. A failed or cancelled job fails it, and so does a skip
nobody asked for: GitHub counts a skipped required check as passing.
"""
import json
import os
import sys

# Skipped when `select` reports heavy=false: the change cannot affect the binary.
HEAVY = {"build", "test", "corpora", "cran", "package-gate", "perf", "perf-rt"}

# Performance gate jobs: on main and workflow_dispatch they always run; on a
# pull request they run only when `select` sets perf=true (perf label,
# JIT/VM/heap/benchmark/perf-infra path, or fail-safe fallback).
PERF = {"perf", "perf-rt"}

# Never run on a pull request: main's pushes and a manual dispatch only (the
# header of ci.yml says why). There they must run, like every other job. The
# corpora's `vm` tier is main-only too, as an axis of `corpora`'s matrix.
MAIN_ONLY = {"miri", "package-gate", "rt-crate-torture", "rt-start-torture", "rt-gctorture", "rt-gctorture-move",
             "rt-feature-builds", "rt-no-jit", "rt-release-crate-tests", "rt-arm", "rt-wasm"}


def allowed_skip(job, sel, pull_request):
    if job in MAIN_ONLY and pull_request:
        return True
    if sel.get("stacked") == "true" and job in HEAVY:
        # a stacked pull request (select's `stacked`) skips every job in HEAVY:
        # only select, lint and rt (with oracle-data) run there
        return True
    if job in PERF:
        return sel.get("heavy") == "false" or (pull_request and sel.get("perf") == "false")
    if job in HEAVY:
        return sel.get("heavy") == "false"
    if job in ("rt", "rt-crate-modes", "rt-crate-torture", "rt-start-torture", "rt-gctorture", "rt-gctorture-move", "rt-feature-builds", "rt-no-jit", "rt-builtin-diff",
               "rt-debug-assertions", "rt-release-crate-tests", "rt-arm", "rt-wasm", "oracle-data"):
        # G3's runtime crates (with L1's rdb data and A4's GNU R records in
        # oracle-data): skipped only when nothing heavy/rt changed.
        return sel.get("rt") == "false"
    if job == "perf-base":
        # perf's base build: pull requests running perf only
        return not pull_request or sel.get("heavy") == "false" or sel.get("perf") == "false"
    return False


def verdicts(needs, pull_request):
    """(job, result, ok) for every job in `needs`."""
    sel = (needs.get("select") or {}).get("outputs") or {}
    rows = []
    for job, r in sorted(needs.items()):
        result = r.get("result")
        ok = result == "success" or (result == "skipped" and allowed_skip(job, sel, pull_request))
        rows.append((job, result, ok))
    return rows


def main(argv):
    pull_request = "--pull-request" in argv
    rows = verdicts(json.loads(os.environ["NEEDS"]), pull_request)
    for job, result, ok in rows:
        print(f"{'ok ' if ok else 'BAD'} {job}: {result}")
    bad = [job for job, _, ok in rows if not ok]
    if bad:
        print(f"::error::not passed: {', '.join(bad)}")
        return 1
    sel = (json.loads(os.environ["NEEDS"]).get("select") or {}).get("outputs") or {}
    if sel.get("stacked") == "true":
        # a retarget starts no run: green here would let it merge into main untested
        print("::error::stacked pull request: the heavy jobs did not run. Retarget it to main, then push "
              "(or close and reopen it) for the full run")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
