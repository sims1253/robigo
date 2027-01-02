#!/usr/bin/env python3
"""Check the CI job selection (scripts/ci-select.py, scripts/ci-selection.toml)."""
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

spec = importlib.util.spec_from_file_location("ci_select", HERE / "ci-select.py")
sel = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sel)

RULES, PERF_CFG = sel.load()


def pick(*paths, labels=()):
    mode, runtime, perf, rows = sel.decide(list(paths), RULES, PERF_CFG, labels=labels)
    return mode, runtime, perf, rows


class Selection(unittest.TestCase):
    def test_docs_and_repo_metadata_only_are_light(self):
        for p in ("docs/verification.md", "docs/ledger/test-infra.md", "docs/foo.md",
                  "README.md", "AGENTS.md", "LICENSE", ".gitignore"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("light", False, False, "no-binary-effect"), p)
        self.assertEqual(pick(".githooks/pre-push")[:3], ("light", False, False))

    def test_non_ci_workflows_are_light(self):
        for p in (".github/workflows/agent-context.yml",
                  ".github/workflows/pr-delta.yml",
                  ".github/workflows/publish.yml"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("light", False, False, "non-ci-workflows"), p)

    def test_lint_only_test_scripts_are_light(self):
        for p in ("scripts/test-scratch.py", "scripts/test_corpus.py",
                  "scripts/test-wasi-conformance.py", "scripts/test-script-modes.py",
                  "scripts/test-dist.py", "scripts/test-readme-claims.py"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("light", False, False, "lint-only-tests"), p)

    def test_markdown_under_crates_is_runtime(self):
        # a markdown file under crates/ can be build/runtime input
        # (e.g. include_str!), so the runtime rule must win over a light *.md rule
        for p in ("crates/x/README.md", "crates/robigo-rt/src/note.md"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", True, False, "runtime"), p)

    def test_tests_run_heavy_jobs(self):
        # tests/** feeds test/corpora/parse/cran/smoke: a wrong marker or case
        # that only adds files must not pass CI
        cases = [
            ("tests/r/strings/escape.R", "tests"),
            ("tests/r/passing/strings/escape.R.pass", "tests"),
            ("tests/corpora/fastr/passing/x.pass", "tests"),
            ("tests/parse/fastr/case.R", "tests"),
            ("tests/cran/expected.json", "tests"),
            ("tests/cran/packages.tsv", "tests"),
        ]
        for p, rule in cases:
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", False, False, rule), p)

    def test_package_inputs_run_the_package_gate(self):
        cases = [
            "tests/packages/passing/rlang/a/b.pass",
            "tests/packages/markers/rlang/a/b.pass",
            "tests/packages/expected/rlang.jsonl.gz",
            "tests/packages/canary/DESCRIPTION",
            "tests/packages/canary/R/canary.R",
            "tests/packages/canary/tests/testthat/test-canary.R",
            "tests/packages/selection.tsv",
            "tests/packages/rv.lock",
        ]
        for p in cases:
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", True, False, "package-gate-inputs"), p)

    def test_rt_crates_and_tests_run_full_ci_after_flip(self):
        # Post-M7 flip: robigo-cli links G3's runtime crates, so changes to them
        # change the robigo binary and run full CI (runtime = True).
        for p, want_perf in (
            ("crates/robigo-rt/src/lib.rs", False),
            ("crates/robigo-rt/src/base.rs", False),
            ("crates/robigo-rtcore/Cargo.toml", False),
            ("crates/robigo-rtbuiltins/src/arith.rs", False),
            ("crates/robigo-rtapi/src/lib.rs", False),
            ("crates/robigo-rtapi/src/graphics/engine.rs", False),
            ("crates/robigo-heap/src/gc.rs", True),
            ("crates/robigo-heap/shim.c", True),
            ("crates/robigo-heap-derive/src/lib.rs", False),
        ):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", True, want_perf, "runtime"), p)
        for p in ("tests/rt/calls/plain.R", "tests/rt/passing-rt/calls/plain.R.pass",
                  "tests/rt/R-4.6.2/calls/plain.Rout", "tests/r/passing-rt/strings/x.R.pass",
                  "tests/r/R-4.6.2/strings/x.Rout", "tests/builtin-diff/rows.toml"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", False, False, "tests"), p)
        for p in ("scripts/builtin-diff.py", "scripts/builtin-diff/gen.R", "scripts/test-builtin-diff.py"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", False, False, "gates-and-infra"), p)

    def test_runtime_changes_run_everything_and_mark_runtime(self):
        for p in ("crates/robigo-rt/src/eval.rs", "crates/robigo-syntax/src/lib.rs",
                  "Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", True, False, "runtime"), p)

    def test_perf_paths_and_labels(self):
        for p in (
            "crates/robigo-rt/src/native_jit/loops.rs",
            "crates/robigo-rt/src/vm.rs",
            "crates/robigo-rt/src/vm/dispatch.rs",
            "crates/robigo-heap/src/gc.rs",
            "benchmarks/suite/fib.R",
            "benchmarks/selection.toml",
            "scripts/perf.py",
            "scripts/perf-select.py",
            "scripts/test-perf-rt-bars.py",
            "scripts/rss.py",
            "scripts/rt-startup.py",
            "scripts/wall-check.py",
            ".github/ci-image/oracle-apt.txt",
            ".github/workflows/ci.yml",
        ):
            mode, _, perf, _ = pick(p)
            self.assertEqual((mode, perf), ("full", True), p)
        # Compliance PR without `perf` label skips perf; with `perf` label runs perf.
        self.assertEqual(pick("crates/robigo-rtapi/src/graphics/engine.rs")[:3], ("full", True, False))
        self.assertEqual(pick("crates/robigo-rtapi/src/graphics/engine.rs", labels=("perf",))[:3],
                         ("full", True, True))
        # Docs-only / non-CI-workflow PR stays light with perf=False even if labeled `perf`.
        self.assertEqual(pick("docs/verification.md", labels=("perf",))[:3], ("light", False, False))
        self.assertEqual(pick(".github/workflows/publish.yml", labels=("perf",))[:3], ("light", False, False))

    def test_runtime_producing_scripts_run_full_ci(self):
        for p in ("scripts/build.sh",):
            mode, runtime, _, rows = pick(p)
            self.assertEqual((mode, runtime, rows[0][1]), ("full", True, "package-gate-inputs"), p)

    def test_gate_definition_runs_the_package_gate(self):
        # a change to the gate or its workflow/action must run the gate
        for p in ("scripts/package-suite.py", "scripts/test-package-suite.py",
                  "scripts/pkglib.py", "scripts/test-pkglib.py",
                  ".github/actions/setup/action.yml",
                  ".github/actions/package-cache/action.yml",
                  ".github/ci-image/Dockerfile", ".github/ci-image/apt.txt", "scripts/ci-image.sh",
                  ".github/workflows/ci.yml", ".github/workflows/packages.yml",
                  "scripts/ci-select.py", "scripts/ci-selection.toml", "scripts/test-ci-select.py"):
            mode, runtime, _, rows = pick(p)
            self.assertEqual((mode, runtime, rows[0][1]), ("full", True, "package-gate-inputs"), p)

    def test_other_gate_scripts_and_ci_run_heavy_but_not_the_package_gate(self):
        for p, want_perf in (
            ("scripts/corpus.py", False),
            ("scripts/perf.py", True),
            ("scripts/ratchet.py", False),
            (".github/workflows/nightly.yml", False),
            (".github/workflows/platforms.yml", False),
            ("benchmarks/selection.toml", True),
        ):
            mode, runtime, perf, rows = pick(p)
            self.assertEqual((mode, runtime, perf, rows[0][1]), ("full", False, want_perf, "gates-and-infra"), p)

    def test_mixed_paths(self):
        self.assertEqual(pick("docs/verification.md", "crates/robigo-rt/src/vm.rs")[:3], ("full", True, True))
        self.assertEqual(pick("tests/r/x.R", "scripts/corpus.py")[:3], ("full", False, False))
        # a package-gate input mixed with light files still runs full
        self.assertEqual(pick("docs/foo.md", "tests/packages/rv.lock")[:3], ("full", True, False))
        self.assertEqual(pick("tests/r/x.R", "scripts/build.sh")[:3], ("full", True, False))
        # compliance + perf path enables perf
        self.assertEqual(pick("crates/robigo-rtapi/src/graphics/engine.rs", "benchmarks/suite/fib.R")[:3],
                         ("full", True, True))

    def test_unknown_path_runs_everything(self):
        mode, runtime, perf, rows = pick("something-new.txt")
        self.assertEqual((mode, runtime, perf), ("full", True, True))
        self.assertIsNone(rows[0][1])

    def test_one_unknown_among_safe_runs_everything(self):
        self.assertEqual(pick("docs/a.md", "weird/file")[:3], ("full", True, True))

    def test_empty_diff_runs_everything(self):
        self.assertEqual(pick()[:3], ("full", True, True))

    def test_glob(self):
        g = sel.glob_re
        self.assertTrue(g("docs/**").match("docs/ledger/a.md"))
        self.assertTrue(g("*.md").match("README.md"))
        self.assertFalse(g("*.md").match("a/b.md"))
        self.assertTrue(g("crates/**").match("crates/x/README.md"))
        self.assertTrue(g("tests/**").match("tests/packages/rv.lock"))


class Config(unittest.TestCase):
    def test_rule_modes_are_ordered(self):
        self.assertEqual(sel.MODES, ("light", "full"))
        self.assertEqual(pick("docs/a.md", "README.md")[0], "light")

    def test_every_rule_pattern_matches_a_tracked_file(self):
        files = subprocess.run(["git", "-c", "safe.directory=*", "ls-files"], cwd=ROOT,
                               capture_output=True, text=True, check=True).stdout.split("\n")
        with open(sel.CONFIG, "rb") as f:
            raw = sel.tomllib.load(f)
        for r in raw["rules"]:
            for pat in r["paths"]:
                rx = sel.glob_re(pat)
                self.assertTrue(any(rx.match(f) for f in files), f"rule {r['name']}: {pat} matches no file")
        for pat in raw["perf"]["paths"]:
            rx = sel.glob_re(pat)
            self.assertTrue(any(rx.match(f) for f in files), f"[perf]: {pat} matches no file")

    def test_lint_only_tests_are_run_by_lint_job_sh(self):
        with open(sel.CONFIG, "rb") as f:
            raw = sel.tomllib.load(f)
        lint_rule = next(r for r in raw["rules"] if r["name"] == "lint-only-tests")
        script = (HERE / "lint-job.sh").read_text()
        checks = re.search(r"CHECKS=\((.*?)\n\)", script, re.S).group(1)
        listed = set(re.findall(r'"python3 (scripts/test[-_][\w-]+\.py)"', checks))
        self.assertEqual(set(lint_rule["paths"]), listed)

    def test_bad_mode_rejected(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "s.toml"
            p.write_text('[[rules]]\nname="r"\npaths=["a"]\nmode="skip"\n[perf]\npaths=["a"]\n')
            with self.assertRaises(ValueError):
                sel.load(str(p))

    def test_no_rules_rejected(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "s.toml"
            p.write_text("x=1\n")
            with self.assertRaises((ValueError, KeyError)):
                sel.load(str(p))

    def test_missing_perf_section_rejected(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "s.toml"
            p.write_text('[[rules]]\nname="r"\npaths=["a"]\nmode="full"\n')
            with self.assertRaises(ValueError):
                sel.load(str(p))


class Cli(unittest.TestCase):
    def run_cli(self, *args, env=None):
        e = {**os.environ, **(env or {})}
        e.pop("GITHUB_EVENT_NAME", None)
        e.pop("GITHUB_BASE_REF", None)      # (CI runs these tests on stacked pull requests too)
        e.pop("PR_LABELS", None)            # (CI runs these tests on perf-labeled PRs too)
        e.update(env or {})
        return subprocess.run([sys.executable, str(HERE / "ci-select.py"), *args],
                              capture_output=True, text=True, env=e, cwd=ROOT)

    def outputs(self, *args, env=None):
        with tempfile.TemporaryDirectory() as t:
            out = Path(t) / "o"
            p = self.run_cli(*args, "--github-output", env={"GITHUB_OUTPUT": str(out), **(env or {})})
            self.assertEqual(p.returncode, 0, p.stderr)
            return dict(l.split("=", 1) for l in out.read_text().splitlines() if "=" in l), p.stdout

    def test_outputs_for_light_tests_and_full_inputs(self):
        o, _ = self.outputs("--changed", "docs/verification.md")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("light", "false", "false", "false"))
        self.assertNotIn("runtime", o)
        o, _ = self.outputs("--changed", ".github/workflows/publish.yml")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("light", "false", "false", "false"))
        o, _ = self.outputs("--changed", ".github/workflows/nightly.yml")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "scripts/test-scratch.py")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("light", "false", "false", "false"))
        o, _ = self.outputs("--changed", "tests/r/strings/escape.R")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "tests/packages/rv.lock")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "tests/cran/expected.json")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "crates/robigo-rtapi/src/graphics/engine.rs")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "crates/robigo-rt/src/vm.rs")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        o, _ = self.outputs("--changed", "crates/robigo-heap/src/gc.rs")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        o, _ = self.outputs("--changed", "benchmarks/suite/fib.R")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        o, _ = self.outputs("--changed", "scripts/build.sh")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "scripts/package-suite.py")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "scripts/pkglib.py")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "crates/x/README.md")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "docs/foo.md")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("light", "false", "false", "false"))
        o, _ = self.outputs("--changed", "scripts/corpus.py")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        o, _ = self.outputs("--changed", "unknown/x")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))

    def test_perf_label_via_env_and_cli(self):
        # Compliance PR with `perf` label enables perf
        o, _ = self.outputs("--changed", "crates/robigo-rtapi/src/graphics/engine.rs",
                            env={"PR_LABELS": '["compliance", "perf"]'})
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        # Other labels do not enable perf
        o, _ = self.outputs("--changed", "crates/robigo-rtapi/src/graphics/engine.rs",
                            env={"PR_LABELS": '["compliance"]'})
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "false"))
        # Docs-only PR with `perf` label stays light with perf=false
        o, _ = self.outputs("--changed", "docs/verification.md", env={"PR_LABELS": '["perf"]'})
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("light", "false", "false", "false"))
        # Push event with `PR_LABELS=null` (as GitHub Actions renders when pull_request is unset)
        o, _ = self.outputs("--event", "push", env={"PR_LABELS": "null"})
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        # Malformed PR_LABELS fails safe (runs everything including perf)
        o, out = self.outputs("--changed", "docs/verification.md", env={"PR_LABELS": "not-json"})
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        self.assertIn("Selection failed", out)

    def test_stacked_pull_request(self):
        o, out = self.outputs("--changed", "crates/robigo-rt/src/vm.rs", "--base-ref", "g3/other")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"], o["stacked"]),
                         ("full", "false", "true", "false", "true"))
        self.assertIn("Stacked on `g3/other`", out)
        run = next(l for l in out.splitlines() if l.startswith("- **run:**"))
        self.assertEqual(run, "- **run:** lint and rt (with oracle-data)")
        self.assertIn("build, test", next(l for l in out.splitlines() if l.startswith("- **skip:**")))
        # a stacked docs-only diff runs lint alone (rt is false)
        o, out = self.outputs("--changed", "docs/g3.md", "--base-ref", "g3/other")
        self.assertEqual((o["rt"], o["perf"], o["stacked"]), ("false", "false", "true"))
        self.assertIn("- **run:** lint\n", out)
        o, _ = self.outputs("--changed", "crates/robigo-rt/src/vm.rs", "--base-ref", "main")
        self.assertEqual((o["heavy"], o["perf"], o["stacked"]), ("true", "true", "false"))
        # only a pull request is stacked (main's push has no base)
        o, _ = self.outputs("--event", "push", "--base-ref", "g3/other")
        self.assertEqual((o["heavy"], o["perf"], o["stacked"]), ("true", "true", "false"))

    def test_rt_output(self):
        o, _ = self.outputs("--changed", "crates/robigo-rt/src/lib.rs", "docs/g3.md")
        self.assertEqual((o["mode"], o["heavy"], o["rt"]), ("full", "true", "true"))
        o, _ = self.outputs("--changed", "docs/g3.md")
        self.assertEqual(o["rt"], "false")
        for crate in ("robigo-rt", "robigo-rtcore", "robigo-rtbuiltins", "robigo-rtapi", "robigo-heap",
                      "robigo-heap-derive"):
            o, _ = self.outputs("--changed", f"crates/{crate}/src/lib.rs")
            self.assertEqual((o["mode"], o["heavy"], o["rt"]), ("full", "true", "true"), crate)
        o, _ = self.outputs("--event", "push")
        self.assertEqual((o["rt"], o["perf"]), ("true", "true"))

    def test_paths_from_file_and_stdin(self):
        with tempfile.TemporaryDirectory() as t:
            f = Path(t) / "paths"
            f.write_text("docs/a.md\n\nREADME.md\n")
            o, _ = self.outputs("--paths-from", str(f))
            self.assertEqual((o["mode"], o["perf"]), ("light", "false"))
        p = subprocess.run([sys.executable, str(HERE / "ci-select.py"), "--paths-from", "-"],
                           input="docs/a.md\ncrates/robigo-rt/src/vm.rs\n",
                           capture_output=True, text=True, cwd=ROOT)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("crates/robigo-rt/src/vm.rs", p.stdout)

    def test_summary_lists_run_and_skip(self):
        _, out = self.outputs("--event", "pull_request", "--changed", "tests/r/strings/escape.R")
        self.assertIn("- **run:** build, test, corpora, cran, rt and lint\n", out)
        self.assertIn("- **skip:** perf, perf-rt, perf-base (add label `perf` and push, or re-run via workflow_dispatch, to run perf on this PR)", out)
        self.assertIn("(main only: miri, package-gate,", out)
        _, out = self.outputs("--event", "pull_request", "--changed", "crates/robigo-rt/src/vm.rs")
        self.assertIn("- **run:** build, test, corpora, cran, perf, perf-rt, rt and lint\n", out)
        self.assertIn("- **skip:** nothing (main only: miri, package-gate,", out)
        _, out = self.outputs("--event", "pull_request", "--changed", "docs/a.md")
        self.assertIn("- **run:** lint\n", out)
        self.assertIn("- **skip:** build, test, corpora, cran, perf, perf-rt and rt (main only: miri, package-gate,", out)
        _, out = self.outputs("--event", "push")
        self.assertIn("rt and lint, and main's own: miri, package-gate,", out)
        self.assertIn("- **skip:** nothing\n", out)

    def test_the_summary_names_every_main_only_job(self):
        spec = importlib.util.spec_from_file_location("ci_check", HERE / "ci-check.py")
        chk = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(chk)
        named = {x.strip() for x in sel.MAIN_ONLY.split(",")}
        self.assertEqual(named, chk.MAIN_ONLY | {"the corpora's vm tier"})

    def test_other_events_run_everything(self):
        for ev in ("push", "workflow_dispatch", "schedule"):
            o, _ = self.outputs("--event", ev)
            self.assertEqual((o["mode"], o["heavy"], o["perf"]), ("full", "true", "true"), ev)

    def test_explicit_changed_is_a_dry_run(self):
        o, _ = self.outputs("--event", "push", "--changed", "docs/a.md")
        self.assertEqual((o["mode"], o["perf"]), ("light", "false"))

    def test_unreadable_diff_runs_everything(self):
        o, out = self.outputs("--event", "pull_request", "--base", "no-such-ref-xyz")
        self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))
        self.assertIn("Selection failed", out)

    def test_broken_mapping_runs_everything(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "s.toml"
            p.write_text("not toml [")
            o, _ = self.outputs("--config", str(p), "--changed", "docs/a.md")
            self.assertEqual((o["mode"], o["heavy"], o["rt"], o["perf"]), ("full", "true", "true", "true"))


if __name__ == "__main__":
    unittest.main()
