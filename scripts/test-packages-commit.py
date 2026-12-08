#!/usr/bin/env python3
"""Unit tests of scripts/packages-commit.py: which main commit the nightly
package suite measures, from a fake list of ci.yml runs."""
import datetime
import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("packages_commit", os.path.join(HERE, "packages-commit.py"))
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)

NOW = datetime.datetime(2026, 12, 9, 3, 0, tzinfo=datetime.timezone.utc)


def run(i, sha, status="completed", conclusion="success", hours_ago=1):
    t = NOW - datetime.timedelta(hours=hours_ago)
    return {"id": i, "head_sha": sha, "status": status, "conclusion": conclusion,
            "created_at": t.strftime("%Y-%m-%dT%H:%M:%SZ")}


GREEN = {"build": "success", "package-gate": "success", "rt": "success"}
RED_ELSEWHERE = {"build": "success", "package-gate": "success", "rt-release-crate-tests": "cancelled"}
BUILD_RED = {"build": "failure", "package-gate": "skipped"}
GATE_RED = {"build": "success", "package-gate": "failure"}


class Pick(unittest.TestCase):
    def pick(self, runs, jobs, live=None):
        return pc.pick(runs, NOW, jobs.__getitem__, (live or (lambda i: True)))

    def test_a_green_run_is_taken(self):
        chosen, warning = self.pick([run(1, "a")], {1: GREEN})
        self.assertEqual((chosen["id"], chosen["conclusion"]), (1, "success"))
        self.assertIsNone(warning)

    def test_a_red_run_whose_build_and_gate_passed_is_taken_and_says_so(self):
        runs = [run(2, "b", conclusion="cancelled"), run(1, "a", hours_ago=40)]
        chosen, warning = self.pick(runs, {2: RED_ELSEWHERE, 1: GREEN})
        self.assertEqual((chosen["head_sha"], chosen["conclusion"]), ("b", "cancelled"))
        self.assertIn("more than a day", warning)

    def test_a_red_build_or_gate_is_passed_over(self):
        runs = [run(3, "c", conclusion="failure"), run(2, "b", conclusion="failure"), run(1, "a")]
        chosen, _ = self.pick(runs, {3: BUILD_RED, 2: GATE_RED, 1: GREEN})
        self.assertEqual(chosen["head_sha"], "a")

    def test_a_run_still_going_is_passed_over(self):
        # (no conclusion to record yet; the next night takes it)
        runs = [run(2, "b", status="in_progress", conclusion=None), run(1, "a")]
        chosen, warning = self.pick(runs, {2: GREEN, 1: GREEN})
        self.assertEqual(chosen["head_sha"], "a")
        self.assertIsNone(warning)

    def test_a_run_whose_binary_expired_is_passed_over(self):
        runs = [run(2, "b"), run(1, "a")]
        chosen, _ = self.pick(runs, {2: GREEN, 1: GREEN}, live=lambda i: i != 2)
        self.assertEqual(chosen["head_sha"], "a")

    def test_no_usable_run(self):
        chosen, warning = self.pick([run(1, "a", conclusion="failure")], {1: BUILD_RED})
        self.assertIsNone(chosen)
        self.assertIn("no fully green", warning)

    def test_a_green_run_a_day_old_warns(self):
        _, warning = self.pick([run(1, "a", hours_ago=25)], {1: GREEN})
        self.assertIn("more than a day", warning)


if __name__ == "__main__":
    unittest.main()
