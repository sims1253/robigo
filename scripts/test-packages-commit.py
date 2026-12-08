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
# (each of the two on its own: removing either from NEEDS fails a test)
BUILD_RED_GATE_GREEN = {"build": "failure", "package-gate": "success"}
GATE_LOOKALIKE = {"build": "success", "package-gate-summary": "success", "package-gate": "failure"}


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

    def test_a_red_build_is_passed_over_even_with_a_green_gate(self):
        runs = [run(2, "b", conclusion="failure"), run(1, "a")]
        chosen, _ = self.pick(runs, {2: BUILD_RED_GATE_GREEN, 1: GREEN})
        self.assertEqual(chosen["head_sha"], "a")

    def test_a_job_named_like_the_gate_does_not_stand_for_it(self):
        runs = [run(2, "b", conclusion="failure"), run(1, "a")]
        chosen, _ = self.pick(runs, {2: GATE_LOOKALIKE, 1: GREEN})
        self.assertEqual(chosen["head_sha"], "a")

    def test_runs_are_ordered_by_creation_not_by_the_list(self):
        runs = [run(1, "a", hours_ago=5), run(2, "b", hours_ago=2)]
        chosen, _ = self.pick(runs, {1: GREEN, 2: GREEN})
        self.assertEqual(chosen["head_sha"], "b")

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


class Choose(unittest.TestCase):
    """choose() over a fake `gh api --paginate`: what it asks for, and a
    usable run beyond the first page."""

    def api(self, runs, jobs, artifacts):
        calls = []

        def api(path, jq):
            calls.append(path)
            if "/workflows/ci.yml/runs?" in path:
                return runs
            i = int(path.split("/runs/")[1].split("/")[0])
            if path.split("?")[0].endswith("/jobs"):
                return [{"name": k, "conclusion": v} for k, v in jobs[i].items()]
            return artifacts.get(i, [{"name": "robigo", "expired": False}])
        return api, calls

    def test_a_usable_run_past_the_first_page_is_found(self):
        # (gh --paginate returns every page's runs as one list: 120 newer
        # runs with a red build, then one usable)
        runs = [run(200 - k, f"r{k}", conclusion="failure", hours_ago=k + 1) for k in range(120)]
        runs.append(run(1, "a", hours_ago=150))
        jobs = {r["id"]: BUILD_RED for r in runs}
        jobs[1] = GREEN
        api, calls = self.api(runs, jobs, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")
        self.assertIn("more than a day", warning)
        self.assertIn("per_page=100", calls[0])
        self.assertIn("created=>=2026-12-02T03:00:00Z", calls[0])
        self.assertIn("branch=main&event=push", calls[0])

    def test_an_expired_artifact_is_read_from_the_api(self):
        runs = [run(2, "b"), run(1, "a", hours_ago=2)]
        api, _ = self.api(runs, {2: GREEN, 1: GREEN},
                          {2: [{"name": "robigo", "expired": True}, {"name": "other", "expired": False}]})
        chosen, _ = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")

    def test_no_green_run_in_the_window_warns(self):
        api, _ = self.api([run(1, "a", conclusion="failure")], {1: RED_ELSEWHERE}, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")
        self.assertIn("no fully green ci.yml run on main in the last 7 days", warning)


if __name__ == "__main__":
    unittest.main()
