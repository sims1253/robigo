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


def attempt(jobs, n=1):
    """{name: conclusion} as one attempt's jobs, as the API lists them."""
    return [{"name": k, "conclusion": v, "run_attempt": n} for k, v in jobs.items()]


GREEN = {"build": "success", "package-gate": "success", "rt": "success"}
RED_ELSEWHERE = {"build": "success", "package-gate": "success", "rt-release-crate-tests": "cancelled"}
BUILD_RED = {"build": "failure", "package-gate": "skipped"}
GATE_RED = {"build": "success", "package-gate": "failure"}
# (each of the two on its own: removing either from NEEDS fails a test)
BUILD_RED_GATE_GREEN = {"build": "failure", "package-gate": "success"}
GATE_LOOKALIKE = {"build": "success", "package-gate-summary": "success", "package-gate": "failure"}


class Pick(unittest.TestCase):
    def pick(self, runs, jobs, live=None):
        return pc.pick(runs, NOW, lambda i: attempt(jobs[i]), (live or (lambda i: True)))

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


class Probes(unittest.TestCase):
    """At most PROBES completed runs are probed, and the warning says so."""

    def test_the_probe_bound_holds_and_is_said(self):
        runs = [run(i, f"{i:040x}", conclusion="failure", hours_ago=i) for i in range(1, 61)]
        asked = []

        def jobs(i):
            asked.append(i)
            return attempt(BUILD_RED)
        chosen, warning = pc.pick(runs, NOW, jobs, lambda i: True)
        self.assertIsNone(chosen)
        self.assertEqual(asked, list(range(1, pc.PROBES + 1)))
        self.assertIn(f"(probed {pc.PROBES}, the bound of {pc.PROBES})", warning)

    def test_runs_still_going_do_not_count_against_it(self):
        runs = [run(i, f"{i:040x}", status="in_progress", hours_ago=i) for i in range(1, 51)]
        runs.append(run(99, "f" * 40, hours_ago=60))
        chosen, _ = pc.pick(runs, NOW, lambda i: attempt(GREEN), lambda i: True)
        self.assertEqual(chosen["id"], 99)

    def test_fewer_than_the_bound_says_how_many(self):
        runs = [run(i, f"{i:040x}", hours_ago=i) for i in (1, 2)]
        _, warning = pc.pick(runs, NOW, lambda i: attempt(BUILD_RED), lambda i: True)
        self.assertIn("(probed 2)", warning)


class GhFailure(unittest.TestCase):
    def test_a_failed_gh_says_what_gh_said(self):
        import tempfile
        from unittest import mock
        with tempfile.TemporaryDirectory() as d:
            gh = os.path.join(d, "gh")
            with open(gh, "w") as f:
                f.write("#!/bin/sh\necho 'API rate limit exceeded for installation' >&2\nexit 1\n")
            os.chmod(gh, 0o755)
            with mock.patch.dict(os.environ, {"PATH": d + os.pathsep + os.environ["PATH"]}), \
                    self.assertRaises(SystemExit) as e:
                pc.gh("repos/o/r/actions/runs/1/jobs", ".jobs[]")
        self.assertIn("API rate limit exceeded for installation", str(e.exception.code))
        self.assertIn("repos/o/r/actions/runs/1/jobs", str(e.exception.code))


class Attempts(unittest.TestCase):
    """A needed job counts as of the latest attempt that ran it."""

    def eligible(self, jobs):
        # (the API's row order is not promised: either way, the same answer)
        got = [pc.pick([run(1, "a", conclusion="failure")], NOW, lambda i: rows, lambda i: True)[0] is not None
               for rows in (jobs, list(reversed(jobs)))]
        self.assertEqual(got[0], got[1], jobs)
        return got[0]

    def test_a_rerun_of_another_job_keeps_the_run_eligible(self):
        # (attempt 2 reran only rt-release-crate-tests, and lists only it)
        jobs = attempt({"build": "success", "package-gate": "success", "rt": "failure"}) + \
            attempt({"rt": "failure"}, 2)
        self.assertTrue(self.eligible(jobs))

    def test_a_rerun_of_a_needed_job_that_failed_makes_it_ineligible(self):
        jobs = attempt({"build": "success", "package-gate": "success"}) + attempt({"package-gate": "failure"}, 2)
        self.assertFalse(self.eligible(jobs))

    def test_a_rerun_that_turned_a_needed_job_green_makes_it_eligible(self):
        jobs = attempt({"build": "success", "package-gate": "failure"}) + attempt({"package-gate": "success"}, 2)
        self.assertTrue(self.eligible(jobs))

    def test_a_needed_row_without_an_attempt_number_makes_it_ineligible(self):
        # (build green in attempt 2; a failed row of it without run_attempt
        # must not count as attempt 1)
        jobs = attempt({"build": "success", "package-gate": "success"}, 2) + \
            [{"name": "build", "conclusion": "failure"}]
        self.assertFalse(self.eligible(jobs))
        jobs = attempt({"package-gate": "success"}) + [{"name": "build", "conclusion": "success", "run_attempt": None}]
        self.assertFalse(self.eligible(jobs))
        # (an attempt number that is not an int: a boolean, a string)
        for bad in (True, "2"):
            jobs = attempt({"build": "success", "package-gate": "success"}) + \
                [{"name": "package-gate", "conclusion": "success", "run_attempt": bad}]
            self.assertFalse(self.eligible(jobs), bad)
        # (another job's row without one does not matter)
        jobs = attempt({"build": "success", "package-gate": "success"}) + [{"name": "rt", "conclusion": "failure"}]
        self.assertTrue(self.eligible(jobs))

    def test_no_combination_makes_a_commit_eligible_whose_need_last_ran_red(self):
        # every outcome of up to three attempts of each needed job (absent,
        # success, failure, cancelled, skipped): eligible exactly when each
        # needed job's latest attempt that ran it succeeded
        import itertools
        outcomes = (None, "success", "failure", "cancelled", "skipped")
        for build in itertools.product(outcomes, repeat=3):
            for gate in itertools.product(outcomes, repeat=3):
                jobs = [{"name": "build", "conclusion": c, "run_attempt": k + 1} for k, c in enumerate(build) if c] + \
                       [{"name": "package-gate", "conclusion": c, "run_attempt": k + 1}
                        for k, c in enumerate(gate) if c]
                last = [next((c for c in reversed(x) if c), None) for x in (build, gate)]
                self.assertEqual(self.eligible(jobs), last == ["success", "success"], (build, gate))


class Choose(unittest.TestCase):
    """choose() over a fake `gh api`: what it asks for, pages, and the bound."""

    def api(self, runs, jobs, artifacts):
        calls = []

        def api(path, jq, paginate=True):
            # (each listing's projection and paging, as the code must ask)
            calls.append((path, paginate))
            if "/workflows/ci.yml/runs?" in path:
                assert (jq, paginate) == (".workflow_runs[] | {id, head_sha, status, conclusion, created_at}",
                                          False), (jq, paginate)
                page = int(path.split("&page=")[1])
                return runs[(page - 1) * pc.PER_PAGE:page * pc.PER_PAGE]
            i = int(path.split("/runs/")[1].split("/")[0])
            if path.split("?")[0].endswith("/jobs"):
                assert (jq, paginate) == (".jobs[] | {name, conclusion, run_attempt}", True), (jq, paginate)
                return attempt(jobs[i])
            assert (jq, paginate) == (".artifacts[] | {name, expired}", True), (jq, paginate)
            return artifacts.get(i, [{"name": "robigo", "expired": False}])
        return api, calls

    def test_a_usable_run_past_the_first_page_is_found(self):
        # (120 newer runs, 100 still queued and 20 with a red build, then one
        # usable, created 9 days ago and rerun since: its artifact is live,
        # its age does not count; the queued ones cost no probe)
        runs = [run(200 - k, f"r{k}", status="queued" if k < 100 else "completed", conclusion="failure",
                    hours_ago=k + 1) for k in range(120)]
        runs.append(run(1, "a", hours_ago=9 * 24))
        jobs = {r["id"]: BUILD_RED for r in runs}
        jobs[1] = GREEN
        api, calls = self.api(runs, jobs, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")
        self.assertIn("more than a day", warning)
        lists = [p for p, paged in calls if "/workflows/ci.yml/runs?" in p]
        self.assertEqual(len(lists), 2)
        for p in lists:
            self.assertIn("branch=main&event=push&per_page=100&page=", p)
            self.assertNotIn("created", p)
        self.assertTrue(any("/jobs?filter=all&" in p for p, _ in calls))

    def test_the_bound_is_said_when_nothing_was_found(self):
        runs = [run(1000 - k, f"r{k}", conclusion="failure", hours_ago=k + 1) for k in range(400)]
        api, calls = self.api(runs, {r["id"]: BUILD_RED for r in runs}, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertIsNone(chosen)
        self.assertIn("among main's newest 300 ci.yml runs (the listing's bound)", warning)
        self.assertEqual(len([p for p, _ in calls if "/workflows/ci.yml/runs?" in p]), pc.PAGES)

    def test_a_short_listing_is_not_called_bounded(self):
        api, _ = self.api([run(1, "a", conclusion="failure")], {1: BUILD_RED}, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertIsNone(chosen)
        self.assertIn("among main's newest 1 ci.yml runs", warning)
        self.assertNotIn("bound", warning)

    def test_an_expired_artifact_is_read_from_the_api(self):
        runs = [run(2, "b"), run(1, "a", hours_ago=2)]
        api, _ = self.api(runs, {2: GREEN, 1: GREEN},
                          {2: [{"name": "robigo", "expired": True}, {"name": "other", "expired": False}]})
        chosen, _ = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")

    def test_no_green_run_listed_warns(self):
        api, _ = self.api([run(1, "a", conclusion="failure")], {1: RED_ELSEWHERE}, {})
        chosen, warning = pc.choose("o/r", NOW, api)
        self.assertEqual(chosen["head_sha"], "a")
        self.assertIn("no fully green ci.yml run among main's newest 1 ci.yml runs", warning)


if __name__ == "__main__":
    unittest.main()
