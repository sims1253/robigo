#!/usr/bin/env python3
"""Positive and negative controls for scripts/gen-exports.py and
scripts/check-exports.py (Part of #1275, Stage 2b)."""

import importlib.util
import io
import os
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, fname):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, fname))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


gen = load("gen_exports", "gen-exports.py")
chk = load("check_exports", "check-exports.py")


class CheckExportsTest(unittest.TestCase):
    def test_tree_is_clean_and_fresh(self):
        self.assertEqual(chk.check_tree(ROOT), [])

    def test_ver_rejects_global_wildcard(self):
        bad = "{\n  global:\n    *;\n  local:\n    _ZN*;\n};\n"
        _, errs = chk.parse_ver(bad)
        self.assertTrue(any("global: *;" in e for e in errs), errs)

    def test_ver_rejects_local_before_global(self):
        bad = "{\n  local:\n    *;\n  global:\n    Rf_eval;\n};\n"
        _, errs = chk.parse_ver(bad)
        self.assertTrue(errs)

    def test_ver_rejects_unsorted_and_duplicate(self):
        bad = "{\n  global:\n    b;\n    a;\n    a;\n  local:\n    *;\n};\n"
        _, errs = chk.parse_ver(bad)
        self.assertTrue(any("duplicate" in e for e in errs), errs)
        self.assertTrue(any("sorted" in e for e in errs), errs)

    def test_ver_accepts_valid_script(self):
        ok = gen.render_ver(["R_NilValue", "Rf_eval"])
        syms, errs = chk.parse_ver(ok)
        self.assertEqual(errs, [])
        self.assertEqual(syms, ["R_NilValue", "Rf_eval"])

    def test_exp_requires_leading_underscore(self):
        ok = gen.render_exp(["R_NilValue", "Rf_eval"])
        syms, errs = chk.parse_exp(ok)
        self.assertEqual(errs, [])
        self.assertEqual(syms, ["R_NilValue", "Rf_eval"])

        bad = "# comment\nRf_eval\n"
        _, errs = chk.parse_exp(bad)
        self.assertTrue(any("leading `_`" in e for e in errs), errs)

    def test_def_marks_data_and_library(self):
        ok = gen.render_def(["R_NilValue", "Rf_eval"], {"R_NilValue"}, library_name="R.dll")
        syms, data, errs = chk.parse_def(ok, expect_library="R.dll")
        self.assertEqual(errs, [])
        self.assertEqual(syms, ["R_NilValue", "Rf_eval"])
        self.assertEqual(data, {"R_NilValue"})

        _, _, errs = chk.parse_def("EXPORTS\n    Rf_eval BOGUS\n")
        self.assertTrue(errs)

        _, _, errs = chk.parse_def("EXPORTS\n    Rf_eval\n", expect_library="R.dll")
        self.assertTrue(any("LIBRARY R.dll" in e for e in errs), errs)

    def test_nm_gate_catches_robigo_and_rust_and_libdeflate_leaks(self):
        allow = ["R_NilValue", "Rf_eval", "robigo_cg"]
        allowed_robigo = {"robigo_cg"}

        clean_nm = chk.parse_nm_output(
            "0000000000001000 B R_NilValue\n"
            "0000000000002000 T Rf_eval\n"
            "0000000000000000 B robigo_cg\n"
            "0000000000003000 D _edata\n"
        )
        self.assertEqual(chk.check_nm_symbols(clean_nm, allow, allowed_robigo, "clean"), [])

        # Un-allowlisted robigo_* leak
        leaked_robigo = dict(clean_nm, robigo_rtapi_error="T")
        errs = chk.check_nm_symbols(leaked_robigo, allow, allowed_robigo, "leaked-robigo")
        self.assertTrue(any("un-allowlisted robigo_*" in e and "robigo_rtapi_error" in e for e in errs), errs)

        # robigo_libr_stub_* leak
        leaked_stub = dict(clean_nm, robigo_libr_stub_foo="T")
        errs = chk.check_nm_symbols(leaked_stub, allow, allowed_robigo, "leaked-stub")
        self.assertTrue(any("forbidden internal" in e and "robigo_libr_stub_foo" in e for e in errs), errs)

        # Rust mangled leak (_ZN and _R)
        leaked_rust = dict(clean_nm, _ZN4core3ptr1h="T", _RNvCs123_foo="T")
        errs = chk.check_nm_symbols(leaked_rust, allow, allowed_robigo, "leaked-rust")
        self.assertTrue(any("Rust internal" in e for e in errs), errs)

        # libdeflate leak
        leaked_deflate = dict(clean_nm, libdeflate_adler32="T")
        errs = chk.check_nm_symbols(leaked_deflate, allow, allowed_robigo, "leaked-deflate")
        self.assertTrue(any("libdeflate_adler32" in e for e in errs), errs)

        # Missing allowlisted symbol
        missing_nm = {"R_NilValue": "B", "robigo_cg": "B"}
        errs = chk.check_nm_symbols(missing_nm, allow, allowed_robigo, "missing")
        self.assertTrue(any("missing from binary" in e and "Rf_eval" in e for e in errs), errs)
        self.assertEqual(
            chk.check_nm_symbols(missing_nm, allow, allowed_robigo, "missing-ok", allow_missing=True), []
        )

    def test_header_robigo_symbols_match_expected_abi(self):
        hdr = gen.header_declared_robigo_symbols(ROOT)
        self.assertIn("robigo_cg", hdr)
        self.assertIn("robigo_rtapi_R_Home", hdr)
        self.assertIn("robigo_rtapi_num_math_threads", hdr)
        self.assertNotIn("robigo_rtapi_error", hdr)
        self.assertNotIn("robigo_libr_stub_called", hdr)

    def test_internal_entries_are_never_exported(self):
        ex = gen.collect_exports(ROOT)
        internal = set(ex["internal_entries"])
        self.assertIn("robigo_rtapi_error", internal)
        self.assertIn("robigo_rtapi_store", internal)
        self.assertIn("base_fortran_dtrco", internal)
        self.assertEqual(internal & set(ex["rtapi"]["all"]), set())
        self.assertEqual(internal & set(ex["libr"]["all"]), set())

    def test_darwin_nm_gU_parsing_and_leak_detection(self):
        allow = ["R_NilValue", "Rf_eval", "robigo_cg"]
        allowed_robigo = {"robigo_cg"}

        clean_macho = chk.parse_nm_output(
            "0000000100000000 T __mh_execute_header\n"
            "0000000100001000 T _main\n"
            "0000000100002000 T _Rf_eval\n"
            "0000000100008000 S _R_NilValue\n"
            "0000000100008008 S _robigo_cg\n",
            macho=True,
        )
        self.assertIn("Rf_eval", clean_macho)
        self.assertIn("_mh_execute_header", clean_macho)
        self.assertIn("main", clean_macho)
        self.assertEqual(chk.check_nm_symbols(clean_macho, allow, allowed_robigo, "clean-macho"), [])

        # Mach-O Rust mangled symbols have double leading underscore (__ZN*, __R*)
        leaked_macho = chk.parse_nm_output(
            "0000000100002000 T _Rf_eval\n"
            "0000000100008000 S _R_NilValue\n"
            "0000000100008008 S _robigo_cg\n"
            "0000000100003000 T __ZN4core3ptr1h\n"
            "0000000100003100 T __RNvCs123_foo\n"
            "0000000100003200 T _robigo_rtapi_error\n"
            "0000000100003300 T _robigo_libr_stub_foo\n",
            macho=True,
        )
        errs = chk.check_nm_symbols(leaked_macho, allow, allowed_robigo, "leaked-macho")
        self.assertTrue(any("Rust internal" in e and "_ZN4core3ptr1h" in e for e in errs), errs)
        self.assertTrue(any("un-allowlisted robigo_*" in e and "robigo_rtapi_error" in e for e in errs), errs)
        self.assertTrue(any("forbidden internal" in e and "robigo_libr_stub_foo" in e for e in errs), errs)

        # Platform command dispatch: Darwin uses `nm -gU`, Linux uses `nm -D --defined-only`
        fake_darwin = mock.Mock(returncode=0, stdout="0000000100002000 T _Rf_eval\n", stderr="")
        with mock.patch.object(chk.subprocess, "run", return_value=fake_darwin) as m_run:
            got = chk.read_nm_defined("/fake/robigo-rt", platform="darwin")
            m_run.assert_called_once_with(
                ["nm", "-gU", "/fake/robigo-rt"], capture_output=True, text=True, check=False
            )
            self.assertEqual(got, {"Rf_eval": "T"})

        fake_linux = mock.Mock(returncode=0, stdout="0000000000002000 T Rf_eval\n", stderr="")
        with mock.patch.object(chk.subprocess, "run", return_value=fake_linux) as m_run:
            got = chk.read_nm_defined("/fake/robigo-rt", platform="linux")
            m_run.assert_called_once_with(
                ["nm", "-D", "--defined-only", "/fake/robigo-rt"], capture_output=True, text=True, check=False
            )
            self.assertEqual(got, {"Rf_eval": "T"})

    def test_capi_symbols_macro_stops_at_continuation_end_without_blank_line(self):
        header = (
            "#define ROBIGO_CAPI_SYMBOLS(X) \\\n"
            "    X(R_AlphaSymbol, \"alpha\") \\\n"
            "    /* comment inside macro */ \\\n"
            "    X(R_BetaSymbol, \"beta\")\n"
            "#define OTHER_MACRO(X) \\\n"
            "    X(R_ShouldNotBeCaptured, \"nope\")\n"
        )
        syms = gen.parse_capi_symbols_from_text(header, "synthetic.h")
        self.assertEqual(syms, ["R_AlphaSymbol", "R_BetaSymbol"])

    def test_empty_libr_tsv_raises_clear_value_error(self):
        with tempfile.TemporaryDirectory() as d:
            tsv_dir = os.path.join(d, "crates", "robigo-rtapi")
            os.makedirs(tsv_dir)
            with open(os.path.join(tsv_dir, "libr-4.6.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write("# comment-only file\n\n")
            with self.assertRaisesRegex(ValueError, "no column header"):
                gen.parse_libr_tsv_stubs(d)

    def test_main_catches_nm_errors_without_traceback(self):
        err = io.StringIO()
        with mock.patch("sys.stderr", err):
            rc = chk.main(["--binary", "/nonexistent/robigo-binary"])
        self.assertEqual(rc, 1)
        self.assertIn("check-exports:", err.getvalue())

    def test_cli_check_modes_pass_on_clean_tree(self):
        self.assertEqual(gen.main(["--check"]), 0)
        self.assertEqual(chk.main([]), 0)


if __name__ == "__main__":
    unittest.main()
