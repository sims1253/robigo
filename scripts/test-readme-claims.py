#!/usr/bin/env python3
"""Tests for scripts/readme-claims.py (and live verification of README.md)."""

import importlib.util
from pathlib import Path
import re
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("readme_claims", HERE / "readme-claims.py")
rc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rc)


class ReadmeClaims(unittest.TestCase):
    def test_current_readme_matches_measured_counts(self):
        errors = rc.check_readme(rc.README.read_text())
        self.assertEqual(errors, [], "\n".join(errors))

    def test_stale_ratchet_count_fails(self):
        text, n = re.subn(
            r"\*\*(\d[\d,]*)\*\*(\s+validated ratchet markers)",
            lambda m: f"**{int(m.group(1).replace(',', '')) + 1:,}**{m.group(2)}",
            rc.README.read_text(),
            count=1,
        )
        self.assertEqual(n, 1)
        errors = rc.check_readme(text)
        self.assertTrue(any("validated ratchet markers total" in e for e in errors), errors)

    def test_stale_builtin_count_fails(self):
        text, n = re.subn(
            r"\*\*(\d[\d,]*)(\s+of GNU R 4\.6\.2's \d[\d,]*\*\*)",
            lambda m: f"**{int(m.group(1).replace(',', '')) + 1}{m.group(2)}",
            rc.README.read_text(),
            count=1,
        )
        self.assertEqual(n, 1)
        errors = rc.check_readme(text)
        self.assertTrue(any("implemented builtins" in e for e in errors), errors)

    def test_missing_pattern_triggers_positive_control(self):
        with self.assertRaises(ValueError) as ctx:
            rc.check_readme("# Empty README\n")
        self.assertIn("positive control failed", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
