#!/usr/bin/env python3
"""Check scripts/ci-check.py, the rule behind ci.yml's required `Check` job."""
import importlib.util
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("ci_check", HERE / "ci-check.py")
chk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chk)

JOBS = ["select", "lint", "miri", "oracle-data", "rt", "rt-crate-modes", "rt-crate-torture", "rt-start-torture", "rt-gctorture", "rt-gctorture-move", "rt-feature-builds", "rt-no-jit", "rt-builtin-diff", "rt-debug-assertions", "rt-release-crate-tests", "rt-arm", "rt-wasm", "build", "perf-base", "test",
        "corpora", "cran", "package-gate", "perf", "perf-rt"]


def needs(heavy="true", runtime="true", rt_sel="true", perf_sel="true", mode=None, **results):
    d = {j: {"result": "success", "outputs": {}} for j in JOBS}
    d["select"]["outputs"] = {"heavy": heavy, "runtime": runtime, "rt": rt_sel, "perf": perf_sel,
                              "mode": mode or ("full" if heavy == "true" or rt_sel == "true" else "light")}
    for k, v in results.items():
        d[k.replace("_", "-")]["result"] = v
    return d


def passes(n, pull_request=True):
    return all(ok for _, _, ok in chk.verdicts(n, pull_request))


SKIP_HEAVY = {j.replace("-", "_"): "skipped" for j in chk.HEAVY}


class Rule(unittest.TestCase):
    def test_all_green(self):
        self.assertTrue(passes(needs()))

    def test_light_pull_request_skips_heavy_jobs(self):
        self.assertTrue(passes(needs("false", "false", "false", "false", rt="skipped",
                                     perf_base="skipped", **SKIP_HEAVY)))

    def test_the_main_only_jobs_skip_on_pull_requests_and_must_run_on_main(self):
        self.assertTrue(chk.MAIN_ONLY <= set(JOBS))
        self.assertIn("rt-arm", chk.MAIN_ONLY)
        self.assertIn("rt-wasm", chk.MAIN_ONLY)
        for job in chk.MAIN_ONLY:
            k = job.replace("-", "_")
            self.assertTrue(passes(needs(**{k: "skipped"}), pull_request=True), job)
            self.assertFalse(passes(needs(**{k: "skipped"}), pull_request=False), job)
            for pr in (True, False):
                self.assertFalse(passes(needs(**{k: "failure"}), pull_request=pr), job)
                self.assertFalse(passes(needs(**{k: "cancelled"}), pull_request=pr), job)

    def test_the_main_only_list_is_the_workflow_s(self):
        # a job is in MAIN_ONLY exactly when its `if` in ci.yml keeps it off
        # pull requests (progress, main's record, is not in Check's needs):
        # a job that stopped running there without being listed, or a listed
        # one that runs, is a mismatch
        wf = (HERE.parent / ".github/workflows/ci.yml").read_text()
        off = set()
        for block in re.split(r"\n(?=  [a-z0-9_-]+:\n)", wf[wf.index("\njobs:\n"):]):
            m = re.match(r"  ([a-z0-9_-]+):\n", block)
            cond = re.search(r"^    if: (.*)$", block, re.M)
            if m and cond and "github.event_name != 'pull_request'" in cond.group(1):
                off.add(m.group(1))
        self.assertEqual(off, chk.MAIN_ONLY | {"progress"})
        needs_line = re.search(r"^    needs: \[(select, lint, .*)\]$", wf, re.M).group(1)
        self.assertEqual(sorted(needs_line.split(", ")), sorted(JOBS))

    def test_rt_pull_request_runs_rt_and_skips_heavy_jobs(self):
        self.assertTrue(passes(needs("false", "false", "true", "false", **SKIP_HEAVY)))
        self.assertFalse(passes(needs("false", "false", "true", "false", rt="skipped", **SKIP_HEAVY)))
        self.assertFalse(passes(needs("false", "false", "true", "false", rt="failure", **SKIP_HEAVY)))

    def test_perf_jobs_gate_on_select_perf_for_pull_requests_and_always_run_on_main(self):
        # Compliance PR (mode=full, heavy=true, perf=false): skips perf-base, perf, perf-rt, and MAIN_ONLY
        skip_main_only = {j.replace("-", "_"): "skipped" for j in chk.MAIN_ONLY}
        self.assertTrue(passes(needs("true", "true", "true", "false",
                                     perf_base="skipped", perf="skipped", perf_rt="skipped",
                                     **skip_main_only), pull_request=True))
        # On a compliance PR, non-perf heavy jobs still must run
        self.assertFalse(passes(needs("true", "true", "true", "false", test="skipped"), pull_request=True))
        self.assertFalse(passes(needs("true", "true", "true", "false", corpora="skipped"), pull_request=True))
        # Perf PR (perf=true): skipping perf-base, perf, or perf-rt fails loudly
        for job in ("perf_base", "perf", "perf_rt"):
            self.assertFalse(passes(needs("true", "true", "true", "true", **{job: "skipped"}), pull_request=True), job)
            self.assertFalse(passes(needs("true", "true", "true", "true", **{job: "failure"}), pull_request=True), job)
            self.assertFalse(passes(needs("true", "true", "true", "true", **{job: "cancelled"}), pull_request=True), job)
        # Missing `perf` output from `select` fails loudly if perf jobs skip
        for job in ("perf_base", "perf", "perf_rt"):
            n = needs("true", "true", "true", "true", **{job: "skipped"})
            del n["select"]["outputs"]["perf"]
            self.assertFalse(passes(n, pull_request=True), job)
        # Main push (pull_request=False): perf and perf-rt MUST run (even if select.perf were false);
        # perf-base skips on main because main measures no PR base; rt-arm & rt-wasm MUST run.
        self.assertTrue(passes(needs(perf_base="skipped"), pull_request=False))
        for job in ("perf", "perf_rt", "rt_arm", "rt_wasm"):
            self.assertFalse(passes(needs("true", "true", "true", "true", **{job: "skipped"}), pull_request=False), job)
            self.assertFalse(passes(needs("true", "true", "true", "false", **{job: "skipped"}), pull_request=False), job)

    def test_oracle_data_runs_with_rt(self):
        # L1's rdb data and A4's GNU R records: skipped only with rt
        self.assertFalse(passes(needs("false", "false", "true", "false", oracle_data="skipped", **SKIP_HEAVY)))
        self.assertFalse(passes(needs(oracle_data="failure")))
        self.assertTrue(passes(needs("false", "false", "false", "false", rt="skipped",
                                     oracle_data="skipped", **SKIP_HEAVY)))

    def test_rt_skipped_without_reason_fails(self):
        self.assertFalse(passes(needs(rt="skipped")))
        n = needs("false", "false", rt="skipped", **SKIP_HEAVY)
        del n["select"]["outputs"]["rt"]
        self.assertFalse(passes(n))

    def test_heavy_job_skipped_without_reason_fails(self):
        self.assertFalse(passes(needs(corpora="skipped")))
        self.assertFalse(passes(needs("true", "false", perf="skipped")))

    def test_always_on_jobs_may_never_skip(self):
        for j in ("lint", "select"):
            self.assertFalse(passes(needs("false", "false", **{j.replace("-", "_"): "skipped"})), j)

    def test_failure_and_cancel_fail(self):
        self.assertFalse(passes(needs(lint="failure")))
        self.assertFalse(passes(needs(perf="cancelled")))

    def test_failed_build_fails_even_though_dependents_skip(self):
        self.assertFalse(passes(needs(**{**SKIP_HEAVY, "build": "failure"})))

    def test_failed_select_fails(self):
        n = needs(**SKIP_HEAVY, select="failure")
        n["select"]["outputs"] = {}
        self.assertFalse(passes(n))

    def test_perf_base_runs_with_perf_on_pull_requests(self):
        # main measures no base; a light or non-perf pull request runs no perf
        self.assertTrue(passes(needs(perf_base="skipped"), pull_request=False))
        self.assertTrue(passes(needs("false", "false", "false", "false", perf_base="skipped", **SKIP_HEAVY)))
        self.assertTrue(passes(needs("true", "true", "true", "false", perf_base="skipped",
                                     perf="skipped", perf_rt="skipped")))
        # a pull request with perf must have built its base
        self.assertFalse(passes(needs(perf_base="skipped")))
        self.assertFalse(passes(needs(perf_base="failure")))

    def test_rt_shards_follow_rt(self):
        # the PR-active rt shards (scripts/rt-ci.py --shard): each is
        # required where rt is, may be skipped only where rt may (rt mode
        # false), and fails the check when it fails. rt-arm and rt-wasm are
        # main-only (tested in test_the_main_only_jobs_skip_on_pull_requests_and_must_run_on_main).
        for job in ("rt_crate_modes", "rt_builtin_diff", "rt_debug_assertions"):
            self.assertFalse(passes(needs("false", "false", "true", "false", **{job: "skipped"}, **SKIP_HEAVY)), job)
            self.assertFalse(passes(needs(**{job: "failure"})), job)
            self.assertFalse(passes(needs(**{job: "cancelled"})), job)
        self.assertTrue(passes(needs("false", "false", "false", "false", rt="skipped", rt_crate_modes="skipped",
                                     rt_crate_torture="skipped", rt_start_torture="skipped", rt_gctorture="skipped",
                                     rt_gctorture_move="skipped", rt_feature_builds="skipped", rt_no_jit="skipped",
                                     rt_builtin_diff="skipped", rt_debug_assertions="skipped",
                                     rt_arm="skipped", rt_wasm="skipped",
                                     oracle_data="skipped", **SKIP_HEAVY)))

    def test_cli(self):
        def run(n, *args):
            return subprocess.run([sys.executable, str(HERE / "ci-check.py"), *args], capture_output=True,
                                  text=True, env={**os.environ, "NEEDS": json.dumps(n)})
        p = run(needs(), "--pull-request")
        self.assertEqual(p.returncode, 0, p.stdout)
        p = run(needs(test="failure"), "--pull-request")
        self.assertEqual(p.returncode, 1)
        self.assertIn("not passed: test", p.stdout)

    def test_stacked_pull_request_skips_all_but_select_lint_and_rt_and_fails(self):
        skip = {**SKIP_HEAVY, "perf_base": "skipped"}
        n = needs("false", "false", "true", "false", **skip)
        n["select"]["outputs"]["stacked"] = "true"
        self.assertTrue(passes(n))                  # every skip is explained...
        for job in ("rt", "rt-crate-modes", "rt-builtin-diff", "rt-debug-assertions", "lint", "oracle-data"):      # ...but not these
            m = needs("false", "false", "true", "false", **{**skip, job.replace("-", "_"): "skipped"})
            m["select"]["outputs"]["stacked"] = "true"
            self.assertFalse(passes(m), job)
        p = subprocess.run([sys.executable, str(HERE / "ci-check.py"), "--pull-request"], capture_output=True,
                           text=True, env={**os.environ, "NEEDS": json.dumps(n)})
        self.assertEqual(p.returncode, 1)           # ...and Check still fails: a retarget starts no run
        self.assertIn("stacked pull request", p.stdout)
        # not stacked (heavy=true, perf=true), the same skips are not explained
        self.assertFalse(passes(needs("true", "true", "true", "true", **skip)))

    def test_the_release_crate_tests_run_on_main_and_may_be_skipped_on_pull_requests(self):
        skipped = needs(rt_release_crate_tests="skipped")
        self.assertTrue(passes(skipped, pull_request=True))
        self.assertFalse(passes(skipped, pull_request=False))       # main: it must run
        self.assertTrue(passes(needs("true", "true", "false", rt_release_crate_tests="skipped"), pull_request=False))
        self.assertFalse(passes(needs(rt_release_crate_tests="failure"), pull_request=False))
        self.assertFalse(passes(needs(rt_release_crate_tests="failure"), pull_request=True))

    def test_a_cancelled_run_fails_check(self):
        # every need cancelled (a run cancelled by hand, or superseded): red
        n = {j: {"result": "cancelled", "outputs": {}} for j in JOBS}
        self.assertFalse(passes(n))
        self.assertFalse(passes(n, pull_request=False))
        self.assertFalse(passes(needs(rt="cancelled")))

    def test_check_runs_always_and_pull_request_runs_share_one_group(self):
        # Check runs in a cancelled run too (never skipped: a skipped required
        # check passes), so a run cancelled before every need passed
        # (superseded or by hand) is red on its cancelled needs
        wf = (HERE.parent / ".github/workflows/ci.yml").read_text()
        self.assertIn("    name: Check\n    if: ${{ always() }}\n", wf)
        # a pull request's runs share one group that cancels the older run at
        # once; main's push runs share one that never cancels a started run
        # (a newer push replaces only the pending one); a manual dispatch has
        # its own
        self.assertIn("  group: ci-${{ github.event_name == 'push' && 'main' || github.event_name == 'pull_request' "
                      "&& format('pr-{0}', github.event.pull_request.number) || github.run_id }}\n"
                      "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n", wf)
        self.assertEqual(wf.split("\non:\n", 1)[1].split("\n  pull_request:", 1)[0],
                         "  push:\n    branches: [main]", "push runs are main's alone")
        # (the group cancels: no job of the run does it any more, by the API,
        # by gh, or with the permission it would need)
        self.assertNotIn("/cancel", wf)
        self.assertNotIn("gh run cancel", wf)
        self.assertNotIn("actions: write", wf)

    def test_workflow_needs_every_gating_job(self):
        import re
        wf = (HERE.parent / ".github/workflows/ci.yml").read_text()
        m = re.search(r"(?m)^  check:\n(?:    .*\n)*?    needs: \[([^\]]*)\]", wf)
        self.assertIsNotNone(m, "ci.yml has no check job with needs: [...]")
        listed = {j.strip() for j in m.group(1).split(",")}
        jobs = set(re.findall(r"(?m)^  ([a-z][a-z-]*):\n", wf.split("\njobs:\n", 1)[1])) - {"check", "progress"}
        self.assertEqual(listed, jobs)
        self.assertEqual(set(JOBS), jobs)


if __name__ == "__main__":
    unittest.main()
