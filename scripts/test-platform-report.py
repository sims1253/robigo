#!/usr/bin/env python3
"""Check scripts/platform-report.py on a log shaped like rt-ci.py's."""
import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("platform_report", HERE / "platform-report.py")
pr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pr)

RT_CI_LOG = """\
rt crates: robigo-rt
::group::the crates' tests (quick profile)
running 3 tests
test a::ok ... ok
test a::bad ... FAILED
test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s
::endgroup::
::error::rt: the crates' tests (quick profile) failed
::group::conformance (tests/rt)
ok   tests/rt/a/one.R
FAIL tests/rt/a/two.R
    first difference at line 3:
      GNU R:     [1] 0.1
      robigo-rt: [1] 0.10000000000000001
ok*  tests/r/b/three.R
    stderr differs:
none tests/rt/a/four.R
    no recording for GNU R 4.6.2

robigo-rt conformance against GNU R 4.6.2: 1/3 pass; 2 stdout, 1 stderr, 3 exit status match; 1 script(s) not recorded for 4.6.2
::endgroup::
::group::conformance under gctorture (E3)
FAIL tests/rt/a/two.R
    timed out
robigo-rt conformance against GNU R 4.6.2: 0/1 pass; 0 stdout, 0 stderr, 0 exit status match
::endgroup::
rt: step times (wall), slowest first:
    3.00 min  FAILED  conformance under gctorture (E3)
    1.00 min  FAILED  the crates' tests (quick profile)
    0.50 min  conformance (tests/rt)
"""

CORPUS_LOG = """\
fastr on robigo-rt [vm]: 90/100 pass; stdout 95, stderr 92, status 99 match; 0 new, 2 regressions
  REGRESSION fastr/x
"""


class PlatformReport(unittest.TestCase):
    def run_report(self, logs):
        tmp = tempfile.mkdtemp()
        paths = []
        for name, text in logs.items():
            p = os.path.join(tmp, name)
            with open(p, "w") as f:
                f.write(text)
            paths.append(p)
        out = os.path.join(tmp, "out")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(pr.main(["--out", out, *paths, os.path.join(tmp, "missing.log")]), 0)
        with open(os.path.join(out, "report.json")) as f:
            return out, json.load(f)

    def test_each_group_is_a_step_with_its_cases_tests_and_status(self):
        out, steps = self.run_report({"rt.log": RT_CI_LOG})
        self.assertEqual([s["title"] for s in steps],
                         ["the crates' tests (quick profile)", "conformance (tests/rt)",
                          "conformance under gctorture (E3)"])
        crates, conf, torture = steps
        self.assertEqual((crates["failed"], crates["tests_passed"], crates["tests_failed"], crates["failed_tests"]),
                         (True, 7, 1, ["a::bad"]))
        self.assertEqual((conf["failed"], conf["conformance"], conf["cases_failed"]),
                         (False, [1, 3], ["tests/rt/a/two.R", "tests/r/b/three.R", "tests/rt/a/four.R"]))
        self.assertTrue(torture["failed"])
        # each failing case's diff in a file of its own, under its step
        with open(os.path.join(out, "diffs", "02-conformance-tests-rt", "tests__rt__a__two.R.diff")) as f:
            self.assertIn("robigo-rt: [1] 0.10000000000000001", f.read())
        with open(os.path.join(out, "diffs", "03-conformance-under-gctorture-E3", "tests__rt__a__two.R.diff")) as f:
            self.assertEqual(f.read(), "    timed out\n")
        # ranked by the number of steps a case fails in
        with open(os.path.join(out, "report.md")) as f:
            md = f.read()
        ranked = md[md.index("## Failing conformance cases"):].splitlines()
        self.assertIn("2  `tests/rt/a/two.R`", ranked[2])

    def test_a_log_without_groups_is_one_step_named_after_its_file(self):
        _, steps = self.run_report({"corpora-vm.log": CORPUS_LOG})
        self.assertEqual(len(steps), 1)
        self.assertEqual(steps[0]["title"], "corpora-vm")
        self.assertEqual(steps[0]["corpora"],
                         [{"corpus": "fastr on robigo-rt [vm]", "pass": 90, "cases": 100, "regressions": 2}])


if __name__ == "__main__":
    unittest.main()
