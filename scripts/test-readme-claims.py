#!/usr/bin/env python3
"""Tests for scripts/readme-claims.py (and live verification of README.md)."""

import contextlib
import functools
import importlib.util
import io
from pathlib import Path
import re
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("readme_claims", HERE / "readme-claims.py")
rc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rc)
# Measure the tree once: the cases below check the same tree many times.
rc.measure_ratchet_total = functools.cache(rc.measure_ratchet_total)
rc.count_pass_files = functools.cache(rc.count_pass_files)

CLAIMS = {c.label: c for c in rc.claims()}
RATCHET = "validated ratchet markers total"
TESTS_RT = "tests/rt passing-rt markers"
HAVE = "implemented builtins (baseline)"
NAMES = "GNU R 4.6.2 names.c entries"


def shift(text, label, delta):
    """Move the count README claims for `label` by `delta` (keeping its format)."""
    m = re.search(CLAIMS[label].pattern, text)
    assert m, label
    n = int(m.group(1).replace(",", "")) + delta
    return text[: m.start(1)] + f"{n:,}" + text[m.end(1):]


class ReadmeClaims(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # The measured truth, written into README's text: every count equal.
        cls.equal, _ = rc.update_readme(rc.README.read_text(encoding="utf-8"))

    def test_current_readme_holds(self):
        errors, _ = rc.check_readme(rc.README.read_text(encoding="utf-8"))
        self.assertEqual(errors, [], "\n".join(errors))

    def test_equal_passes_exact_and_floor(self):
        self.assertEqual(rc.check_readme(self.equal), ([], []))
        self.assertEqual(rc.check_readme(self.equal, exact=True), ([], []))

    def test_behind_passes_and_reports_lag(self):
        text = shift(shift(self.equal, RATCHET, -3), TESTS_RT, -1)
        errors, behind = rc.check_readme(text)
        self.assertEqual(errors, [])
        self.assertEqual(len(behind), 2, behind)
        self.assertTrue(any(b.startswith(RATCHET) and b.endswith("(behind by 3)") for b in behind), behind)
        self.assertTrue(any(b.startswith(TESTS_RT) and b.endswith("(behind by 1)") for b in behind), behind)

    def test_behind_fails_exact(self):
        errors, behind = rc.check_readme(shift(self.equal, RATCHET, -1), exact=True)
        self.assertEqual(behind, [])
        self.assertEqual(len(errors), 1, errors)
        self.assertTrue(errors[0].startswith(RATCHET), errors)

    def test_every_floor_ahead_fails(self):
        for label, claim in CLAIMS.items():
            with self.subTest(label=label):
                errors, behind = rc.check_readme(shift(self.equal, label, +1))
                self.assertEqual(len(errors), 1, errors)
                self.assertTrue(errors[0].startswith(label), errors)
                self.assertEqual(behind, [])

    def test_exact_claim_behind_fails(self):
        self.assertTrue(CLAIMS[NAMES].exact)
        errors, behind = rc.check_readme(shift(self.equal, NAMES, -1))
        self.assertEqual(len(errors), 1, errors)
        self.assertTrue(errors[0].startswith(NAMES), errors)
        self.assertEqual(behind, [])

    def test_only_names_total_is_exact(self):
        self.assertEqual([label for label, c in CLAIMS.items() if c.exact], [NAMES])

    def test_update_rewrites_exactly_the_counts(self):
        stale = shift(shift(shift(self.equal, RATCHET, -1234), TESTS_RT, -2), HAVE, +1)
        new, changes = rc.update_readme(stale)
        self.assertEqual(new, self.equal)
        self.assertEqual(len(changes), 3, changes)
        self.assertTrue(any(c.startswith(RATCHET) for c in changes), changes)
        # Outside the three numbers nothing moved.
        strip = lambda t: re.sub(r"\d[\d,]*", "#", t)  # noqa: E731
        self.assertEqual(strip(new), strip(stale))
        # Idempotent, and then the exact check passes.
        self.assertEqual(rc.update_readme(new), (new, []))
        self.assertEqual(rc.check_readme(new, exact=True), ([], []))

    def test_update_keeps_thousands_separators(self):
        stale = shift(self.equal, RATCHET, -1)
        self.assertRegex(stale, r"\*\*\d{1,3}(,\d{3})+\*\*\s+validated ratchet markers")
        new, _ = rc.update_readme(stale)
        self.assertRegex(new, r"\*\*\d{1,3}(,\d{3})+\*\*\s+validated ratchet markers")

    def test_main_update_writes_the_file(self):
        stale = shift(self.equal, TESTS_RT, -5)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "README.md"
            path.write_text(stale, encoding="utf-8")
            old_readme, old_argv = rc.README, sys.argv
            rc.README = path
            try:
                out = io.StringIO()
                sys.argv = ["readme-claims.py", "--update"]
                with contextlib.redirect_stdout(out):
                    self.assertEqual(rc.main(), 0)
                self.assertIn(f"updated {TESTS_RT}", out.getvalue())
                self.assertEqual(path.read_text(encoding="utf-8"), self.equal)
                sys.argv = ["readme-claims.py", "--exact"]
                with contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(rc.main(), 0)
                path.write_text(shift(self.equal, RATCHET, +1), encoding="utf-8")
                sys.argv = ["readme-claims.py"]
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    self.assertEqual(rc.main(), 1)
            finally:
                rc.README, sys.argv = old_readme, old_argv

    def test_missing_pattern_triggers_positive_control(self):
        with self.assertRaises(ValueError) as ctx:
            rc.check_readme("# Empty README\n")
        self.assertIn("positive control failed", str(ctx.exception))

    def test_duplicate_pattern_triggers_positive_control(self):
        text = self.equal + "\nAgain: `12` `capi`\n"
        with self.assertRaises(ValueError) as ctx:
            rc.update_readme(text)
        self.assertIn("matched 2 times", str(ctx.exception))

    def test_zero_measurement_triggers_positive_control(self):
        with tempfile.TemporaryDirectory() as tmp:
            empty = Path(tmp) / "passing-rt"
            empty.mkdir()
            with self.assertRaises(ValueError) as ctx:
                rc.count_pass_files(empty)
            self.assertIn("zero .pass markers", str(ctx.exception))
            with self.assertRaises(ValueError) as ctx:
                rc.count_pass_files(Path(tmp) / "absent")
            self.assertIn("missing directory", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
