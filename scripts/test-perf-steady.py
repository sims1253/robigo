#!/usr/bin/env python3
"""Unit tests for steady-state (startup-excluded) reporting in scripts/perf.py."""
import io
import json
import math
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import perf  # noqa: E402


class SteadyStateMetricsTests(unittest.TestCase):
    def test_compute_dominated_exact_ratios(self):
        m = perf.steady_state_metrics(
            total_ro=1_000_000,
            total_gn=2_000_000,
            start_ro=100_000,  # 10%
            start_gn=200_000,  # 10%
        )
        self.assertEqual(m["ro_steady"], 900_000)
        self.assertEqual(m["gn_steady"], 1_800_000)
        self.assertAlmostEqual(m["steady_ratio"], 0.5)
        self.assertAlmostEqual(m["ro_start_pct"], 10.0)
        self.assertAlmostEqual(m["gn_start_pct"], 10.0)
        self.assertFalse(m["startup_dominated"])
        self.assertFalse(m["non_positive"])
        self.assertEqual(m["flags"], [])

    def test_exact_threshold_not_flagged(self):
        m = perf.steady_state_metrics(1000, 1000, 200, 200, threshold_pct=20.0)
        self.assertFalse(m["startup_dominated"])
        self.assertEqual(m["flags"], [])

    def test_above_threshold_flagged_either_runtime(self):
        m_ro = perf.steady_state_metrics(1000, 1000, 201, 100, threshold_pct=20.0)
        self.assertTrue(m_ro["startup_dominated"])
        self.assertEqual(m_ro["flags"], ["startup>20%"])

        m_gn = perf.steady_state_metrics(1000, 1000, 100, 250, threshold_pct=20.0)
        self.assertTrue(m_gn["startup_dominated"])
        self.assertEqual(m_gn["flags"], ["startup>20%"])

    def test_startup_ge_total_avoids_invalid_ratio(self):
        m = perf.steady_state_metrics(100, 500, 120, 100)
        self.assertEqual(m["ro_steady"], -20)
        self.assertEqual(m["gn_steady"], 400)
        self.assertIsNone(m["steady_ratio"])
        self.assertTrue(m["non_positive"])
        self.assertIn("startup>=total", m["flags"])
        self.assertIn("startup>20%", m["flags"])

    def test_oracle_failed_suppresses_ratio(self):
        m = perf.steady_state_metrics(1000, 2000, 100, 100, oracle_ok=False)
        self.assertIsNone(m["steady_ratio"])


class ExtractStartupTests(unittest.TestCase):
    def test_accepts_per_package_flat_and_wrapped_shapes(self):
        per_pkg = {"utils,stats": {"robigo": {"instr": 42, "status": 0}, "gnur": {"instr": 84, "status": 0}}}
        self.assertEqual(perf.extract_startup_instr(per_pkg, "robigo", "utils,stats"), 42)
        self.assertEqual(perf.extract_startup_instr(per_pkg, "gnur", "utils,stats"), 84)
        self.assertIsNone(perf.extract_startup_instr(per_pkg, "robigo", "NULL"))

        wrapped = {"metric": "instr", "startup": per_pkg}
        self.assertEqual(perf.extract_startup_instr(wrapped, "robigo", "utils,stats"), 42)

        flat_int = {"robigo": 100, "gnur": 200}
        self.assertEqual(perf.extract_startup_instr(flat_int, "robigo"), 100)
        self.assertEqual(perf.extract_startup_instr(flat_int, "gnur"), 200)

    def test_ignores_failed_startup_entries(self):
        bad = {
            "utils,stats": {
                "robigo": {"instr": 42, "status": 1},
                "gnur": {"error": "timeout"},
            }
        }
        self.assertIsNone(perf.extract_startup_instr(bad, "robigo", "utils,stats"))
        self.assertIsNone(perf.extract_startup_instr(bad, "gnur", "utils,stats"))


class ReportSteadyStateTests(unittest.TestCase):
    def sample_doc(self):
        return {
            "metric": "instr",
            "startup": {
                "utils,stats": {
                    "robigo": {"instr": 50_000_000, "status": 0},
                    "gnur": {"instr": 100_000_000, "status": 0},
                }
            },
            "results": {
                # compute-dominated: ro start=50M/250M=20.0%, gn start=100M/1000M=10.0%
                # steady: ro=200M, gn=900M => 200/900 = 0.2222; e2e: 250/1000 = 0.25
                "robigo/compute": {
                    "robigo": {"instr": 250_000_000, "status": 0},
                    "gnur": {"instr": 1_000_000_000, "status": 0},
                },
                # startup-dominated: ro start=50M/100M=50%, gn start=100M/300M=33.3%
                # steady: ro=50M, gn=200M => 0.25; e2e: 100/300 = 0.3333
                "robigo/small": {
                    "robigo": {"instr": 100_000_000, "status": 0},
                    "gnur": {"instr": 300_000_000, "status": 0},
                },
                # wrong output: excluded from all geomeans
                "robigo/wrong": {
                    "robigo": {"instr": 60_000_000, "status": 0},
                    "gnur": {"instr": 200_000_000, "status": 0},
                    "wrong": True,
                },
            },
        }

    def test_default_report_unchanged(self):
        out = io.StringIO()
        with redirect_stdout(out):
            perf.report(self.sample_doc(), False)
        text = out.getvalue()
        self.assertIn("instructions: robigo/GNU R geometric mean", text)
        self.assertNotIn("steady-state", text)
        self.assertNotIn("startup-dominated", text)

    def test_steady_state_report_markdown_and_geomeans(self):
        out = io.StringIO()
        with redirect_stdout(out):
            perf.report(self.sample_doc(), True, steady_state=True, suite_pkgs={"robigo": "utils,stats"})
        text = out.getvalue()
        self.assertIn("| benchmark | robigo instr | GNU R instr | e2e ratio | robigo steady | GNU R steady | steady ratio | ro start% | gn start% | |", text)
        expected_e2e = math.exp((math.log(0.25) + math.log(1 / 3)) / 2)
        expected_steady = math.exp((math.log(200 / 900) + math.log(50 / 200)) / 2)
        self.assertIn(f"end-to-end instructions: robigo/GNU R geometric mean {expected_e2e:.3f} over 2 correct programs", text)
        self.assertIn(f"steady-state instructions (startup-excluded): robigo/GNU R geometric mean {expected_steady:.3f} over 2 correct programs", text)
        self.assertIn(f"compute-dominated steady-state (startup <= 20%): robigo/GNU R geometric mean {200/900:.3f} over 1 correct programs", text)
        self.assertIn("startup-dominated (>20% of total, 1): robigo/small", text)
        self.assertIn("wrong output", text)
        self.assertIn("not counted (1): robigo/wrong", text)

    def test_cmd_report_missing_baseline_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "perf.json"
            p.write_text(json.dumps({
                "metric": "instr",
                "results": {"robigo/a": {"robigo": {"instr": 100, "status": 0}, "gnur": {"instr": 200, "status": 0}}},
            }))
            err = io.StringIO()
            with redirect_stderr(err):
                rc = perf.cmd_report(SimpleNamespace(
                    file=str(p), markdown=False, steady_state=True,
                    startup_json=None, robigo_startup=None, gnur_startup=None,
                    startup_threshold=20.0,
                ))
            self.assertEqual(rc, 2)
            self.assertIn("no startup baseline found", err.getvalue())

    def test_cmd_report_cli_overrides_and_startup_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "perf.json"
            p.write_text(json.dumps({
                "metric": "instr",
                "results": {
                    "robigo/a": {
                        "robigo": {"instr": 1000, "status": 0},
                        "gnur": {"instr": 2000, "status": 0},
                    }
                },
            }))
            sj = Path(tmp) / "startup.json"
            sj.write_text(json.dumps({
                "metric": "instr",
                "startup": {
                    "utils,stats": {
                        "robigo": {"instr": 100, "status": 0},
                        "gnur": {"instr": 200, "status": 0},
                    }
                },
            }))
            out = io.StringIO()
            with redirect_stdout(out):
                rc = perf.cmd_report(SimpleNamespace(
                    file=str(p), markdown=False, steady_state=True,
                    startup_json=str(sj), robigo_startup=None, gnur_startup=None,
                    startup_threshold=20.0,
                ))
            self.assertEqual(rc, 0)
            self.assertIn("0.500", out.getvalue())

            out2 = io.StringIO()
            with redirect_stdout(out2):
                rc2 = perf.cmd_report(SimpleNamespace(
                    file=str(p), markdown=False, steady_state=True,
                    startup_json=None, robigo_startup=500, gnur_startup=1000,
                    startup_threshold=20.0,
                ))
            self.assertEqual(rc2, 0)
            self.assertIn("startup>20%", out2.getvalue())


class MeasureStartupTests(unittest.TestCase):
    def test_startup_command_matches_vanilla_e_1(self):
        self.assertEqual(perf.startup_command("robigo", "/bin/robigo"), ["/bin/robigo", "--vanilla", "-e", "1"])
        with patch.dict("os.environ", {"RSCRIPT_BIN": "/opt/R/bin/exec/R"}):
            self.assertEqual(
                perf.startup_command("gnur", "/bin/robigo"),
                ["/opt/R/bin/exec/R", "--vanilla", "--no-echo", "--no-restore", "-e", "1"],
            )

    def test_cmd_run_only_measures_startup_when_requested(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "perf.json"
            args = SimpleNamespace(
                suite=None, filter=None, robigo="binary", runtime="both",
                jobs=1, metric="instr", runs=1, timeout=1,
                quiet=True, out=str(out_path), merge=False, oracle=None,
                measure_startup=True,
            )
            fake_startup = {"utils,stats": {"robigo": {"instr": 10, "status": 0}, "gnur": {"instr": 20, "status": 0}}}
            with patch.object(perf, "programs", return_value=[("robigo/case", "robigo", "1", "utils,stats")]), \
                 patch.object(perf, "robigo_path", return_value="binary"), \
                 patch.object(perf, "run_one", return_value={"instr": 100, "out": "", "status": 0}), \
                 patch.object(perf, "measure_startup_baselines", return_value=fake_startup) as ms, \
                 redirect_stdout(io.StringIO()), \
                 patch("sys.stderr", io.StringIO()):
                perf.cmd_run(args)
            ms.assert_called_once()
            doc = json.loads(out_path.read_text())
            self.assertEqual(doc["startup"], fake_startup)

    def test_cmd_startup_preserves_comma_separated_packages(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "startup.json"
            seen = []

            def fake_subproc(cmd, cwd=None, env=None, capture_output=None, timeout=None):
                seen.append((cmd, env.get("R_DEFAULT_PACKAGES")))
                return subprocess.CompletedProcess(cmd, 0, stdout=b"", stderr=b"==1== I   refs:      123,456\n")

            args = SimpleNamespace(
                metric="instr", runtime="robigo", packages=["utils,stats"],
                runs=1, timeout=10, robigo="/bin/robigo", rt=False, out=str(out_path),
            )
            with patch.object(perf, "robigo_path", return_value="/bin/robigo"), \
                 patch.object(perf, "run_env", side_effect=lambda runtime, binp, pk, **kw: {"R_DEFAULT_PACKAGES": pk}), \
                 patch.object(perf.subprocess, "run", side_effect=fake_subproc):
                rc = perf.cmd_startup(args)
            self.assertEqual(rc, 0)
            self.assertEqual(seen[0][1], "utils,stats")
            self.assertEqual(seen[0][0][-3:], ["--vanilla", "-e", "1"])
            doc = json.loads(out_path.read_text())
            self.assertEqual(doc["startup"]["utils,stats"]["robigo"]["instr"], 123456)

    def test_cmd_run_inherits_gnur_startup_from_oracle(self):
        with tempfile.TemporaryDirectory() as tmp:
            oracle_path = Path(tmp) / "oracle.json"
            oracle_path.write_text(json.dumps({
                "startup": {"utils,stats": {"gnur": {"instr": 55, "status": 0}}},
                "results": {"robigo/case": {"gnur": {"instr": 200, "status": 0, "out": ""}}},
            }))
            out_path = Path(tmp) / "perf.json"
            args = SimpleNamespace(
                suite=None, filter=None, robigo="binary", runtime="robigo",
                jobs=1, metric="instr", runs=1, timeout=1,
                quiet=True, out=str(out_path), merge=False, oracle=str(oracle_path),
                measure_startup=True,
            )
            with patch.object(perf, "programs", return_value=[("robigo/case", "robigo", "1", "utils,stats")]), \
                 patch.object(perf, "robigo_path", return_value="binary"), \
                 patch.object(perf, "run_one", return_value={"instr": 100, "out": "", "status": 0}), \
                 patch.object(perf, "measure_startup_baselines", return_value={"utils,stats": {"robigo": {"instr": 10, "status": 0}}}), \
                 redirect_stdout(io.StringIO()), \
                 patch("sys.stderr", io.StringIO()):
                perf.cmd_run(args)
            doc = json.loads(out_path.read_text())
            self.assertEqual(doc["startup"]["utils,stats"]["robigo"]["instr"], 10)
            self.assertEqual(doc["startup"]["utils,stats"]["gnur"]["instr"], 55)

    def test_cmd_run_inherits_gnur_startup_from_oracle_when_local_failed(self):
        with tempfile.TemporaryDirectory() as tmp:
            oracle_path = Path(tmp) / "oracle.json"
            oracle_path.write_text(json.dumps({
                "startup": {"utils,stats": {"gnur": {"instr": 55, "status": 0}}},
                "results": {"robigo/case": {"gnur": {"instr": 200, "status": 0, "out": ""}}},
            }))
            for label, local_gn in (
                ("error", {"error": "Rscript not found", "default_packages": "utils,stats"}),
                ("nonzero", {"instr": 99, "status": 1, "default_packages": "utils,stats"}),
            ):
                with self.subTest(label=label):
                    out_path = Path(tmp) / f"perf-{label}.json"
                    args = SimpleNamespace(
                        suite=None, filter=None, robigo="binary", runtime="both",
                        jobs=1, metric="instr", runs=1, timeout=1,
                        quiet=True, out=str(out_path), merge=False, oracle=str(oracle_path),
                        measure_startup=True,
                    )
                    local_startup = {
                        "utils,stats": {
                            "robigo": {"instr": 10, "status": 0},
                            "gnur": local_gn,
                        }
                    }
                    with patch.object(perf, "programs", return_value=[("robigo/case", "robigo", "1", "utils,stats")]), \
                         patch.object(perf, "robigo_path", return_value="binary"), \
                         patch.object(perf, "run_one", return_value={"instr": 100, "out": "", "status": 0}), \
                         patch.object(perf, "measure_startup_baselines", return_value=local_startup), \
                         redirect_stdout(io.StringIO()), \
                         patch("sys.stderr", io.StringIO()):
                        perf.cmd_run(args)
                    doc = json.loads(out_path.read_text())
                    self.assertEqual(doc["startup"]["utils,stats"]["robigo"]["instr"], 10)
                    self.assertEqual(doc["startup"]["utils,stats"]["gnur"], {"instr": 55, "status": 0})

    def test_cmd_run_merge_preserves_startup_entries(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "perf.json"
            out_path.write_text(json.dumps({
                "metric": "instr",
                "results": {
                    "robigo/case": {"gnur": {"instr": 200, "status": 0, "out": ""}},
                },
                "startup": {
                    "utils,stats": {
                        "robigo": {"instr": 11, "status": 0},
                        "gnur": {"instr": 55, "status": 0},
                    },
                    "base": {
                        "gnur": {"instr": 44, "status": 0},
                    },
                },
            }))
            args = SimpleNamespace(
                suite=None, filter=None, robigo="binary", runtime="robigo",
                jobs=1, metric="instr", runs=1, timeout=1,
                quiet=True, out=str(out_path), merge=True, oracle=None,
                measure_startup=True,
            )
            with patch.object(perf, "programs", return_value=[("robigo/case", "robigo", "1", "utils,stats")]), \
                 patch.object(perf, "robigo_path", return_value="binary"), \
                 patch.object(perf, "run_one", return_value={"instr": 100, "out": "", "status": 0}), \
                 patch.object(perf, "measure_startup_baselines", return_value={"utils,stats": {"robigo": {"instr": 10, "status": 0}}}), \
                 redirect_stdout(io.StringIO()), \
                 patch("sys.stderr", io.StringIO()):
                perf.cmd_run(args)
            doc = json.loads(out_path.read_text())
            self.assertEqual(doc["startup"]["utils,stats"]["robigo"]["instr"], 10)
            self.assertEqual(doc["startup"]["utils,stats"]["gnur"]["instr"], 55)
            self.assertEqual(doc["startup"]["base"]["gnur"]["instr"], 44)

            # Without --measure-startup, --merge still preserves prior startup entries.
            args_no_measure = SimpleNamespace(**{**vars(args), "measure_startup": False})
            with patch.object(perf, "programs", return_value=[("robigo/case", "robigo", "1", "utils,stats")]), \
                 patch.object(perf, "robigo_path", return_value="binary"), \
                 patch.object(perf, "run_one", return_value={"instr": 90, "out": "", "status": 0}), \
                 redirect_stdout(io.StringIO()), \
                 patch("sys.stderr", io.StringIO()):
                perf.cmd_run(args_no_measure)
            doc2 = json.loads(out_path.read_text())
            self.assertEqual(doc2["startup"]["utils,stats"]["robigo"]["instr"], 10)
            self.assertEqual(doc2["startup"]["utils,stats"]["gnur"]["instr"], 55)
            self.assertEqual(doc2["startup"]["base"]["gnur"]["instr"], 44)


if __name__ == "__main__":
    unittest.main()
