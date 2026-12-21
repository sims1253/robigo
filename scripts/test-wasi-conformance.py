#!/usr/bin/env python3
"""Unit tests for scripts/wasi-conformance.py's manifest parser."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "wasi-conformance.py"

spec = importlib.util.spec_from_file_location("wasi_conformance", SCRIPT)
assert spec is not None and spec.loader is not None
wc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wc)


class TestParseManifest(unittest.TestCase):
    def write_manifest(self, text: str) -> Path:
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        p = Path(td.name) / "skip.txt"
        p.write_text(text, encoding="utf-8")
        return p

    def test_default_manifest_is_valid(self):
        cats, cases = wc.parse_manifest(wc.DEFAULT_MANIFEST)
        self.assertGreater(len(cats), 0)
        self.assertGreater(len(cases), 0)
        self.assertEqual(sum(len(c) for _, c in cats.values()), len(cases))

    def test_empty_manifest(self):
        p = self.write_manifest("# comment only\n\n")
        cats, cases = wc.parse_manifest(p)
        self.assertEqual(len(cats), 0)
        self.assertEqual(cases, [])

    def test_missing_manifest_raises_value_error(self):
        with self.assertRaises(ValueError):
            wc.parse_manifest(ROOT / "tests" / "does-not-exist-wasi-skip.txt")

    def test_case_before_header_rejected(self):
        p = self.write_manifest("tests/rt/capi/dotcode.R\n")
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)

    def test_duplicate_category_rejected(self):
        p = self.write_manifest(
            "# [cat] first\ntests/rt/capi/dotcode.R\n# [cat] second\ntests/rt/capi/eval.R\n"
        )
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)

    def test_duplicate_case_rejected(self):
        p = self.write_manifest(
            "# [cat] desc\ntests/rt/capi/dotcode.R\ntests/rt/capi/dotcode.R\n"
        )
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)

    def test_unsorted_cases_rejected(self):
        p = self.write_manifest(
            "# [cat] desc\ntests/rt/capi/eval.R\ntests/rt/capi/dotcode.R\n"
        )
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)

    def test_empty_category_rejected(self):
        p = self.write_manifest("# [cat] empty\n")
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)

    def test_nonexistent_case_rejected(self):
        p = self.write_manifest("# [cat] missing\ntests/rt/nonexistent-case.R\n")
        with self.assertRaises(ValueError):
            wc.parse_manifest(p)


if __name__ == "__main__":
    unittest.main()
