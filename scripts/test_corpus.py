"""Regression checks for content-based Rdiff ignore blocks."""
import argparse
import contextlib
import io
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("corpus", Path(__file__).with_name("corpus.py"))
corpus = importlib.util.module_from_spec(spec)
spec.loader.exec_module(corpus)


class RecordingTests(unittest.TestCase):
    def test_record_omits_masks_inside_ignore_block(self):
        before = b"stable\n> ## IGNORE_RDIFF_BEGIN\nold host\n> ## IGNORE_RDIFF_END\nold outside\n"
        after = before.replace(b"old", b"new")
        previous = {"id": "case", "out": corpus.enc(before), "err": corpus.enc(b""), "status": 0}
        args = argparse.Namespace(name="fixture", profile=None, filter=None, all=True, repeat=2,
                                  mask_against_previous=True, jobs=1)
        with patch.object(corpus, "corpus_conf", return_value={}), \
             patch.object(corpus, "build_corpus"), \
             patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
             patch.object(corpus, "load_expected", return_value={"case": previous}), \
             patch.object(corpus.subprocess, "run") as version, \
             patch.object(corpus, "run_case", return_value=(after, b"", 0)), \
             patch.object(corpus, "write_expected") as write:
            version.return_value.stdout = "R version 4.6.2\n"
            corpus.cmd_record(args)
        record = write.call_args.args[1]["case"]
        self.assertEqual(record["mask_out"], [4])
        self.assertEqual(corpus.dec(record["out"]), after)

    def test_ignore_block_compares_across_environment_sizes(self):
        for n in (0, 1, 40, 160):
            output = b"prefix\n" + corpus.IGNORE_BEGIN + b"\n" + b"env\n" * n + corpus.IGNORE_END + b"\nsuffix\n"
            self.assertEqual(corpus.masked(output, []), b"prefix\n" + corpus.IGNORE_END + b"\nsuffix\n")


class ProfileTests(unittest.TestCase):
    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rt_trees
        p = patch.object(rt_trees, "ensure", lambda *a, **k: None)
        p.start()
        self.addCleanup(p.stop)

    def test_profile_uses_separate_oracle_and_results_with_same_ratchet(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture").mkdir()
            (root / "corpora.toml").write_text(
                '[fixture]\ndefault_packages = "NULL"\n'
                '[fixture.profiles.methods]\ndefault_packages = "methods"\n'
                'expected_file = "expected-methods.jsonl.gz"\n')
            (root / "fixture/passing-rt").mkdir()
            (root / "fixture/passing-rt/case.pass").write_text("")
            base = {"case": {"id": "case", "sha": corpus.sha(b"1"),
                              "out": corpus.enc(b"base"), "err": corpus.enc(b""), "status": 0}}
            candidate = {"case": dict(base["case"], out=corpus.enc(b"methods"))}
            pin = corpus.pins()["rt"]
            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 patch.object(corpus, "run_case", return_value=(b"methods", b"", 0)), \
                 contextlib.redirect_stdout(io.StringIO()):
                corpus.write_expected("fixture", base, corpus.expected_file({}, pin))
                corpus.write_expected("fixture", candidate, corpus.expected_file({"expected_file": "expected-methods.jsonl.gz"}, pin))
                args = argparse.Namespace(name="fixture", profile=None, update=False,
                    robigo=__file__, filter=None, shard=None, tier=None, jobs=1, keep_output=False, quiet=True)
                self.assertEqual(corpus.cmd_run(args), 1)
                args.profile = "methods"
                self.assertEqual(corpus.cmd_run(args), 0)
                default_result = root / "state/results/fixture.json"
                profile_result = root / "state/results/fixture.methods.json"
                self.assertEqual(json.loads(default_result.read_text())["summary"]["regressions"], ["case"])
                self.assertEqual(json.loads(profile_result.read_text())["summary"]["regressions"], [])
                self.assertEqual(corpus.load_expected("fixture", corpus.expected_file({}, pin)), base)
                with self.assertRaises(SystemExit):
                    corpus.cmd_absorb(argparse.Namespace(files=[str(profile_result)]))
                args.update = True
                with self.assertRaises(SystemExit):
                    corpus.cmd_run(args)
                self.assertTrue((root / "fixture/passing-rt/case.pass").is_file())
                self.assertFalse((root / "fixture/passing.txt").exists())


def fixture_corpus(root):
    """A corpus directory and manifest, as corpus.py reads them."""
    (root / "fixture").mkdir()
    (root / "corpora.toml").write_text('[fixture]\ndefault_packages = "NULL"\n')
    (root / "fixture/passing-rt").mkdir()
    return {"case": {"id": "case", "sha": corpus.sha(b"1"),
                     "out": corpus.enc(b"out"), "err": corpus.enc(b""), "status": 0}}


class VersionTests(unittest.TestCase):
    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rt_trees
        p = patch.object(rt_trees, "ensure", lambda *a, **k: None)
        p.start()
        self.addCleanup(p.stop)

    def test_versions_keep_case_ids_in_their_own_files(self):
        self.assertEqual(corpus.expected_file({}, "4.6.2"), "R-4.6.2/expected.jsonl.gz")
        self.assertEqual(corpus.expected_file({"expected_file": "expected"}, "4.6.2"), "R-4.6.2/expected")
        self.assertIn("4.6.2", corpus.oracle_versions())
        with patch.dict(corpus.os.environ, {"ROBIGO_R_VERSION": ""}):
            self.assertEqual(corpus.r_version(), "4.6.2")
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            corpus.r_version("4.6.1")  # the host's R, never an oracle

    def test_other_version_run_reports_without_the_ratchet(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing-rt").mkdir(parents=True)
            (root / "corpora.toml").write_text('[fixture]\ndefault_packages = "NULL"\n')
            (root / "fixture/passing-rt/case.pass").write_text("")
            rec = {"id": "case", "sha": corpus.sha(b"1"), "out": corpus.enc(b"4.6.2"), "err": corpus.enc(b""),
                   "status": 0}
            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "oracle_versions", return_value=["4.6.2", "4.7.0"]), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1"), ("new", b"2")]), \
                 patch.object(corpus, "run_case", return_value=(b"4.7.0", b"", 0)), \
                 contextlib.redirect_stdout(io.StringIO()):
                corpus.write_expected("fixture", {"case": dict(rec, out=corpus.enc(b"4.7.0")),
                                                  "new": dict(rec, id="new", sha=corpus.sha(b"2"), out=corpus.enc(b"4.7.0"))},
                                      corpus.expected_file({}, "4.7.0"))
                corpus.write_expected("fixture", {"case": rec}, corpus.expected_file({}, "4.6.2"))
                args = argparse.Namespace(name="fixture", profile=None, update=False, r_version="4.7.0",
                    robigo=__file__, filter=None, shard=None, tier=None, jobs=1, keep_output=False, quiet=True)
                self.assertEqual(corpus.cmd_run(args), 0)
                result = root / "state/results/fixture.R-4.7.0.json"
                summary = json.loads(result.read_text())["summary"]
                self.assertEqual((summary["r_version"], summary["pass"], summary["new"]), ("4.7.0", 2, []))
                with self.assertRaises(SystemExit):
                    corpus.cmd_absorb(argparse.Namespace(files=[str(result)]))
                args.update = True
                with self.assertRaises(SystemExit):
                    corpus.cmd_run(args)
                self.assertEqual(sorted(p.name for p in (root / "fixture/passing-rt").iterdir()), ["case.pass"])
                # the default 4.6.2 run still holds the ratcheted case to 4.6.2's output
                args.update, args.r_version = False, None
                self.assertEqual(corpus.cmd_run(args), 1)



class RtRuntimeTests(unittest.TestCase):
    """robigo-rt's column (`run --runtime rt`): its own pin's recordings and
    its own ratchet, never the old runtime's."""

    def setUp(self):
        # (the fake binary has no tree to make: robigo_rt_path's
        # rt_trees.ensure, scripts/test-rt-ci.py's test of its own, stays out)
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rt_trees
        p = patch.object(rt_trees, "ensure", lambda *a, **k: None)
        p.start()
        self.addCleanup(p.stop)

    def run_rt(self, **kw):
        args = dict(name="fixture", profile=None, update=False, r_version=None, robigo=__file__, filter=None,
                    shard=None, tier=None, jobs=1, keep_output=False, quiet=True, runtime="rt")
        return corpus.cmd_run(argparse.Namespace(**{**args, **kw}))

    def test_rt_runs_against_its_pin_into_passing_rt(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing").mkdir(parents=True)
            (root / "corpora.toml").write_text('[fixture]\ndefault_packages = "NULL"\n')
            rec = {"id": "case", "sha": corpus.sha(b"1"), "out": corpus.enc(b"ok"), "err": corpus.enc(b""),
                   "status": 0}
            missing = {"id": "miss", "sha": corpus.sha(b"2"), "out": corpus.enc(b"x"), "err": corpus.enc(b""),
                       "status": 0}

            def fake_run(name, conf, cid, src, runtime, robigo=None, tier=None):
                if cid == "case":
                    return b"ok", b"", 0
                return b"", b'Error in f() : could not find function "g"\n', 1

            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1"), ("miss", b"2")]), \
                 patch.object(corpus, "run_case", side_effect=fake_run), \
                 contextlib.redirect_stdout(io.StringIO()):
                pin = corpus.pins()["rt"]
                corpus.write_expected("fixture", {"case": dict(rec, out=corpus.enc(b"old"))})
                corpus.write_expected("fixture", {"case": rec, "miss": missing}, corpus.expected_file({}, pin))
                self.assertEqual(self.run_rt(update=True), 0)
                self.assertEqual(sorted(p.name for p in (root / "fixture/passing-rt").iterdir()), ["case.pass"])
                self.assertEqual(list((root / "fixture/passing").iterdir()), [])
                result = root / "state/results/fixture.rt.json"
                doc = json.loads(result.read_text())
                self.assertEqual((doc["summary"]["runtime"], doc["summary"]["pass"]), ("rt", 1))
                self.assertEqual(doc["summary"]["blocked"], {"unbound g": 1})
                # absorbing rt results fills passing-rt/, never the old runtime's passing/
                (root / "fixture/passing-rt/case.pass").unlink()
                corpus.cmd_absorb(argparse.Namespace(files=[str(result)]))
                self.assertTrue((root / "fixture/passing-rt/case.pass").is_file())
                self.assertEqual(list((root / "fixture/passing").iterdir()), [])
                # rt's ratchet holds rt's pin only
                with patch.object(corpus, "oracle_versions", return_value=["4.6.2", "4.7.0"]), \
                        self.assertRaises(SystemExit):
                    self.run_rt(update=True, r_version="4.7.0")

    def test_a_host_dependent_case_is_neither_run_nor_held(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing-rt").mkdir(parents=True)
            (root / "corpora.toml").write_text('[fixture]\ndefault_packages = "NULL"\nhost_dependent = ["big"]\n')
            (root / "fixture/passing-rt/big.pass").write_text("")
            (root / "fixture/passing-rt/case.pass").write_text("")
            rec = {"id": "case", "sha": corpus.sha(b"1"), "out": corpus.enc(b"ok"), "err": corpus.enc(b""),
                   "status": 0}
            big = dict(rec, id="big", sha=corpus.sha(b"2"))
            ran = []

            def fake_run(name, conf, cid, src, runtime, robigo=None, tier=None):
                ran.append(cid)
                return (b"ok", b"", 0) if cid == "case" else (b"", b"Error: cannot allocate\n", 1)

            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1"), ("big", b"2")]), \
                 patch.object(corpus, "run_case", side_effect=fake_run), \
                 contextlib.redirect_stdout(io.StringIO()):
                corpus.write_expected("fixture", {"case": rec, "big": big}, corpus.expected_file({}, corpus.pins()["rt"]))
                self.assertEqual(self.run_rt(), 0, "a listed case's marker is no regression")
                self.assertEqual(ran, ["case"])
                self.assertTrue((root / "fixture/passing-rt/big.pass").is_file())

    def test_record_skips_host_dependent_unless_filtered(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture").mkdir()
            (root / "corpora.toml").write_text('[fixture]\ndefault_packages = "NULL"\nhost_dependent = ["big"]\n')
            ran = []

            def fake_run(name, conf, cid, src, runtime, robigo=None, tier=None):
                ran.append(cid)
                return (b"ok\n", b"", 0)

            ver = argparse.Namespace(stdout="R version 4.6.2 (2026-10-29)\n")
            with patch.object(corpus, "CORPORA", tmp), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1"), ("big", b"2")]), \
                 patch.object(corpus, "run_case", side_effect=fake_run), \
                 patch.object(corpus.subprocess, "run", return_value=ver), \
                 contextlib.redirect_stdout(io.StringIO()):
                args = argparse.Namespace(name="fixture", profile=None, r_version="4.6.2", all=False,
                                          filter=None, repeat=1, jobs=1, mask_against_previous=False)
                corpus.cmd_record(args)
                self.assertEqual(ran, ["case"])
                ran.clear()
                args.filter = "^big$"
                corpus.cmd_record(args)
                self.assertEqual(ran, ["big"])

    def test_rt_refuses_what_it_cannot_run_yet(self):
        self.assertIn("build step", corpus.rt_unsupported("x", {"build": "build.sh"}))
        self.assertIsNone(corpus.rt_unsupported("x", {"build": "build.sh", "rt_build": True}))
        self.assertIsNone(corpus.rt_unsupported("x", {"mode": "script"}))
        self.assertIsNone(corpus.rt_unsupported("x", {"mode": "echo"}))

    def test_blocked_names_the_first_missing_thing(self):
        self.assertEqual(corpus.blocked(b"Error: robigo: the primitive 'sprintf' is not implemented yet\n"),
                         "primitive sprintf")
        self.assertEqual(corpus.blocked(b"Error: robigo: .Internal(strtoi()) is not implemented yet\n"),
                         ".Internal strtoi")
        self.assertEqual(corpus.blocked(b"robigo: match() of a Date is not implemented yet"),
                         "not implemented: match() of a Date")
        self.assertEqual(corpus.blocked(b'could not find function "with"\nrobigo: the primitive \'x\' is '
                                        b'not implemented yet'), "unbound with")
        self.assertIsNone(corpus.blocked(b"Error in f(): argument is missing"))

class PinTests(unittest.TestCase):
    """scripts/oracle-versions is the one list of pinned versions: each has
    a tarball pin, and CI's references to the oracles name them."""

    def test_every_pin_is_an_oracle_version(self):
        pins = corpus.pins()
        self.assertEqual(set(pins), {"rt"})
        self.assertEqual(corpus.RT_R_VERSION, pins["rt"])
        for v in pins.values():
            self.assertIn(v, corpus.oracle_versions())

    def test_pins_refuse_what_the_format_does_not_allow(self):
        # corpus.pins() and scripts/oracle-pins.sh (the shell scripts' reader)
        good = "# rt=9.9.9 in a comment\n\nrt=4.6.2\n"
        bad = ["rt=4.6.2\r\n", "rt = 4.6.2\n", " rt=4.6.2\n", "rt=4.6\n", "rt=4.6.2.1\n",
               "rt=4.6.o\n", "rt=v4.6.2\n", "rt=\n", "RT=4.6.2\n", "rt\n", "rt=4.6.2\nrt=4.6.3\n"]
        checker = os.path.join(corpus.ROOT, "scripts", "oracle-pins.sh")
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp, "scripts", "oracle-versions")
            f.parent.mkdir()
            shell = lambda: subprocess.run(["sh", "-c", '. "$1" && printf "%s" "$rt"', "-", checker],
                                           cwd=tmp, capture_output=True, text=True)
            with patch.object(corpus, "PINS", str(f)):
                f.write_bytes(good.encode())
                self.assertEqual(corpus.pins(), {"rt": "4.6.2"})
                self.assertEqual(shell().stdout, "4.6.2")
                for text in bad:
                    f.write_bytes(text.encode())
                    with self.assertRaises(SystemExit, msg=repr(text)):
                        corpus.pins()
                    self.assertNotEqual(shell().returncode, 0, repr(text))
                # the shell's reader also needs the rt pin
                f.write_bytes(b"# empty\n")
                r = shell()
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("= line", r.stderr)

    def test_the_shell_reads_the_same_pins(self):
        # regen-expected.sh, ci-image.sh and the rt builtins'
        # record.sh read them through scripts/oracle-pins.sh
        out = subprocess.run(["sh", "-c", '. scripts/oracle-pins.sh && printf "%s" "$rt"'],
                             cwd=corpus.ROOT, capture_output=True, text=True, check=True).stdout
        pins = corpus.pins()
        self.assertEqual(out, pins["rt"])

    def test_ci_names_the_pinned_oracles(self):
        import re
        ci = Path(corpus.ROOT, ".github", "workflows", "ci.yml").read_text()
        r_src = Path(corpus.ROOT, ".github", "actions", "r-src", "action.yml").read_text()
        pins = corpus.pins()
        rt = pins["rt"]
        # the rt oracle image (scripts/ci-image.sh's output) and its sources
        self.assertEqual(set(re.findall(r"image_oracle_(\w+)", ci)), {rt.replace(".", "_")})
        self.assertEqual(set(re.findall(r"r-(\d+\.\d+\.\d+)-tarball", r_src)), {rt})
        self.assertEqual(set(re.findall(r"R-(\d+\.\d+\.\d+)\.tar\.gz", r_src)), {rt})
        self.assertIn("./.github/actions/r-src", ci)


class RefLapackActionTests(unittest.TestCase):
    """The reference LAPACK 3.12.1 cache/build block lives once in
    .github/actions/ref-lapack/action.yml and is shared by ci, platforms,
    and nightly."""

    def test_ref_lapack_action_is_shared(self):
        action = Path(corpus.ROOT, ".github", "actions", "ref-lapack", "action.yml").read_text()
        self.assertIn("key=lapack-1-$(uname -m)-$stamp", action)
        self.assertIn("path: .robigo/lapack", action)
        self.assertIn("scripts/lapack-build.sh", action)
        self.assertIn("when-non-x86", action)
        self.assertIn("save:", action)
        for wf in ("ci.yml", "platforms.yml", "nightly.yml"):
            text = Path(corpus.ROOT, ".github", "workflows", wf).read_text()
            self.assertIn("./.github/actions/ref-lapack", text, wf)
            self.assertNotIn("lapack-1-$(uname -m)-", text, wf)
            self.assertNotIn("scripts/lapack-build.sh", text, wf)
        platforms = Path(corpus.ROOT, ".github", "workflows", "platforms.yml").read_text()
        self.assertIn('when-non-x86: "true"', platforms)
        self.assertIn('save: "true"', platforms)
        ci = Path(corpus.ROOT, ".github", "workflows", "ci.yml").read_text()
        self.assertIn("./.github/actions/ref-lapack\n        with:\n          save: \"true\"", ci)
        nightly = Path(corpus.ROOT, ".github", "workflows", "nightly.yml").read_text()
        self.assertNotIn("./.github/actions/ref-lapack\n        with:", nightly)


class RatchetTests(unittest.TestCase):
    """The ratchet is one marker file per case: additions never touch a
    shared file, and a marker that names no case fails loudly."""

    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rt_trees
        p = patch.object(rt_trees, "ensure", lambda *a, **k: None)
        p.start()
        self.addCleanup(p.stop)

    def test_one_marker_per_case(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing-rt").mkdir(parents=True)
            with patch.object(corpus, "CORPORA", tmp), \
                 patch.object(corpus, "load_cases", return_value=[("a", b"1"), ("S4/x/y", b"2")]):
                self.assertEqual(corpus.add_passing("fixture", {"a", "S4/x/y"}), ["S4/x/y", "a"])
                self.assertTrue((root / "fixture/passing-rt/a.pass").is_file())
                self.assertTrue((root / "fixture/passing-rt/S4/x/y.pass").is_file())
                self.assertEqual(corpus.add_passing("fixture", {"a"}), [])
                self.assertEqual(corpus.load_passing("fixture"), {"a", "S4/x/y"})

    def test_dangling_marker_fails_loudly(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing-rt").mkdir(parents=True)
            (root / "fixture/passing-rt/ghost.pass").write_text("")
            with patch.object(corpus, "CORPORA", tmp), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 self.assertRaises(SystemExit) as e:
                corpus.load_passing("fixture")
            self.assertIn("ghost", str(e.exception))

    def test_stray_file_fails_loudly(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture/passing-rt").mkdir(parents=True)
            (root / "fixture/passing-rt/notes.txt").write_text("x")
            with patch.object(corpus, "CORPORA", tmp), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 self.assertRaises(SystemExit) as e:
                corpus.load_passing("fixture")
            self.assertIn("not a ratchet marker", str(e.exception))

    def test_legacy_list_is_still_read(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "fixture").mkdir()
            (root / "fixture/passing.txt").write_text("# comment\ncase\n")
            with patch.object(corpus, "CORPORA", tmp), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(corpus.load_passing("fixture"), {"case"})

    def test_run_update_creates_a_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exp = fixture_corpus(root)
            pin = corpus.pins()["rt"]
            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 patch.object(corpus, "run_case", return_value=(b"out", b"", 0)), \
                 contextlib.redirect_stdout(io.StringIO()):
                corpus.write_expected("fixture", exp, corpus.expected_file({}, pin))
                args = argparse.Namespace(name="fixture", profile=None, update=True,
                    robigo=__file__, filter=None, shard=None, tier=None, jobs=1, keep_output=False, quiet=True)
                self.assertEqual(corpus.cmd_run(args), 0)
            self.assertTrue((root / "fixture/passing-rt/case.pass").is_file())

    def test_absorb_creates_a_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exp = fixture_corpus(root)
            pin = corpus.pins()["rt"]
            result = root / "result.json"
            result.write_text(json.dumps({"summary": {"corpus": "fixture", "profile": None},
                                          "results": [{"id": "case", "pass": True}]}))
            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 contextlib.redirect_stdout(io.StringIO()) as out:
                corpus.write_expected("fixture", exp, corpus.expected_file({}, pin))
                corpus.cmd_absorb(argparse.Namespace(files=[str(result)]))
            self.assertTrue((root / "fixture/passing-rt/case.pass").is_file())
            self.assertIn("1 new pass", out.getvalue())


class TierTests(unittest.TestCase):
    """`run --tier` sets the tier's environment, writes its own result file
    against the shared ratchet, and never feeds the ratchet."""

    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rt_trees
        p = patch.object(rt_trees, "ensure", lambda *a, **k: None)
        p.start()
        self.addCleanup(p.stop)

    def test_tier_run_is_gated_and_kept_apart(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exp = fixture_corpus(root)
            pin = corpus.pins()["rt"]
            (root / "fixture/passing-rt/case.pass").write_text("")
            seen = []

            def fake_run_case(name, conf, cid, src, runtime, robigo=None, tier=None):
                seen.append(tier)
                return (b"out" if tier is None else b"tier differs", b"", 0)

            with patch.object(corpus, "CORPORA", tmp), patch.object(corpus, "STATE", str(root / "state")), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 patch.object(corpus, "run_case", side_effect=fake_run_case), \
                 contextlib.redirect_stdout(io.StringIO()):
                corpus.write_expected("fixture", exp, corpus.expected_file({}, pin))
                args = argparse.Namespace(name="fixture", profile=None, update=False, robigo=__file__,
                    filter=None, shard=None, tier=None, jobs=1, keep_output=False, quiet=True)
                self.assertEqual(corpus.cmd_run(args), 0)
                args.tier = "vm"
                self.assertEqual(corpus.cmd_run(args), 1)
                result = root / "state/results/fixture.vm.json"
                doc = json.loads(result.read_text())
                self.assertEqual(doc["summary"]["tier"], "vm")
                self.assertEqual(doc["summary"]["regressions"], ["case"])
                self.assertTrue((root / "state/results/fixture.json").is_file())
                with self.assertRaises(SystemExit):
                    corpus.cmd_absorb(argparse.Namespace(files=[str(result)]))
                args.update = True
                with self.assertRaises(SystemExit):
                    corpus.cmd_run(args)
            self.assertEqual(seen, [None, "vm"])

    def test_tier_environment(self):
        captured = {}

        def fake(cmd, cwd, env, capture_output, timeout, stdin=None):
            captured.update(env)
            return argparse.Namespace(stdout=b"", stderr=b"", returncode=0)

        with patch.object(corpus.subprocess, "run", side_effect=fake):
            corpus.run_case("fixture", {}, "case", b"1", "robigo", "robigo", "vm")
        self.assertEqual(captured["ROBIGO_JIT"], "0")
        with patch.object(corpus.subprocess, "run", side_effect=fake):
            corpus.run_case("fixture", {}, "case", b"1", "robigo", "robigo", "jit")
        self.assertEqual(captured["ROBIGO_JIT"], "1")

    def test_rt_gets_the_corpus_default_packages(self):
        # All 6 default packages are now in robigo-rt's tree, so rt runs get
        # the corpus's R_DEFAULT_PACKAGES just like GNU R and robigo (e.g.
        # "NULL" for capi, or the 6 default packages for gnur-*).
        captured = {}

        def fake(cmd, cwd, env, capture_output, timeout, stdin=None):
            captured.clear()
            captured.update(env, cmd=cmd)
            return argparse.Namespace(stdout=b"", stderr=b"", returncode=0)

        conf = {"default_packages": "datasets,utils,grDevices,graphics,stats,methods"}
        with patch.object(corpus.subprocess, "run", side_effect=fake), \
             patch.dict(os.environ, {"R_DEFAULT_PACKAGES": "utils"}):
            corpus.run_case("fixture", conf, "case", b"1", "rt", "/bin/robigo-rt")
            self.assertEqual(captured["R_DEFAULT_PACKAGES"], conf["default_packages"])
            self.assertEqual(captured["cmd"][:2], ["/bin/robigo-rt", "--vanilla"])
            for runtime in ("robigo", "gnur"):
                corpus.run_case("fixture", conf, "case", b"1", runtime, "/bin/robigo")
                self.assertEqual(captured["R_DEFAULT_PACKAGES"], conf["default_packages"], runtime)
        # the run and show pass "rt" for --runtime rt
        src = Path(corpus.__file__).read_text()
        self.assertEqual(src.count('"rt" if rt else "robigo"'), 2)


    def test_no_user_or_site_library_for_any_engine(self):
        # the host's site library would decide what findPkgAll("MASS") finds
        # (an empty R_LIBS_SITE is replaced by Renviron's defaults)
        captured = {}

        def fake(cmd, cwd, env, capture_output, timeout, stdin=None):
            captured.update(env)
            return argparse.Namespace(stdout=b"", stderr=b"", returncode=0)

        with patch.object(corpus.subprocess, "run", side_effect=fake), \
                patch.dict(os.environ, {"R_LIBS_SITE": "/usr/local/lib/R/site-library", "R_LIBS_USER": "/home/u/R"}):
            for runtime in ("rt", "robigo", "gnur"):
                captured.clear()
                corpus.run_case("fixture", {}, "case", b"1", runtime, "/bin/robigo")
                self.assertEqual(captured["R_LIBS_SITE"], captured["R_LIBS_USER"], runtime)
                self.assertTrue(os.path.isdir(captured["R_LIBS_SITE"]), runtime)
                self.assertEqual(os.listdir(captured["R_LIBS_SITE"]), [], runtime)


class GcNormalization(unittest.TestCase):
    def test_allocator_counts_and_na_compare_equal(self):
        oracle = (b'[1] "finalizer: 456"\n'
                  b'         used (Mb) gc trigger (Mb) max used (Mb)\n'
                  b'Ncells 340001 18.2 707788 37.8 615097 32.9\n'
                  b'Vcells 610351 4.7 8388608 64.0 1973852 15.1\n')
        runtime = (b'[1] "finalizer: 456"\n'
                   b'       used (Mb) gc trigger (Mb) max used (Mb)\n'
                   b'Ncells NA NA NA NA NA NA\nVcells NA NA NA NA NA NA\n')
        self.assertEqual(corpus.normalize(oracle), corpus.normalize(runtime))
        self.assertNotEqual(corpus.normalize(oracle), corpus.normalize(runtime.replace(b'456', b'123')))
        self.assertNotEqual(corpus.normalize(oracle), corpus.normalize(runtime.replace(b'[1] "finalizer: 456"\n', b'')))
        self.assertEqual(corpus.normalize(oracle).count(b'\n'), oracle.count(b'\n'))
        self.assertEqual(corpus.normalize(corpus.normalize(oracle)), corpus.normalize(oracle))

    def test_limit_columns(self):
        self.assertEqual(corpus.normalize(b'Vcells 1 2.0 3 4.0 NA 6.0 7 8.0\n'),
                         b'Vcells <gc masked>\n')

    def test_other_output_is_preserved(self):
        for output in (b'Ncells are missing\n', b'Vcells 1 2 3\n',
                       b'Ncells 1 2 3 4 5 6 7\n', b'foo Ncells 1 2 3 4 5 6\n',
                       b'[1] 340001 18.2 707788 37.8 615097 32.9\n'):
            self.assertEqual(corpus.normalize(output), output)


def D(*vs):
    """Declarations as corpus.volatile() validates and compiles them."""
    return corpus.volatile({"volatile": {"case": list(vs)}}, "case")


class VolatileTests(unittest.TestCase):
    """Declared volatile lines (`volatile` in corpora.toml): masked only
    where both sides have the declared shape after the declared line."""
    CPU = {"after": "user\\.self ", "expect": " *[0-9]+(\\.[0-9]+)? ", "reason": "CPU seconds"}
    WANT = b"> x\nuser.self \n        0 \n> y\n"

    def rec(self, out, **kw):
        return dict({"id": "case", "out": corpus.enc(out), "err": corpus.enc(b""), "status": 0}, **kw)

    def test_a_declared_line_compares_equal_when_both_sides_have_its_shape(self):
        got = self.WANT.replace(b"        0 ", b"    0.001 ")
        self.assertEqual(corpus.classify(self.rec(self.WANT), got, b"", 0, D(self.CPU)), [])
        self.assertEqual(corpus.classify(self.rec(self.WANT), got, b"", 0), ["stdout"])

    def test_a_declared_line_of_another_shape_still_differs(self):
        for got in (self.WANT.replace(b"        0 ", b"       NA "),            # robigo's side
                    self.WANT.replace(b"        0 ", b"Error: no CPU time"),
                    self.WANT.replace(b"        0 ", b"<masked>"),
                    self.WANT.replace(b"user.self ", b"sys.self "),             # the anchor
                    self.WANT.replace(b"> y\n", b"> z\n")):                     # another line
            self.assertEqual(corpus.classify(self.rec(self.WANT), got, b"", 0, D(self.CPU)), ["stdout"], got)
        odd = self.WANT.replace(b"        0 ", b"  <none> ")                     # GNU R's side
        self.assertEqual(corpus.classify(self.rec(odd), self.WANT, b"", 0, D(self.CPU)), ["stdout"])

    def test_a_recorded_mask_does_not_lift_the_shape_check_of_a_declared_line(self):
        na = self.WANT.replace(b"        0 ", b"       NA ")
        self.assertEqual(corpus.classify(self.rec(self.WANT, mask_out=[2]), na, b"", 0), [])
        self.assertEqual(corpus.classify(self.rec(self.WANT, mask_out=[2]), na, b"", 0, D(self.CPU)), ["stdout"])
        got = self.WANT.replace(b"        0 ", b"    0.001 ")
        self.assertEqual(corpus.classify(self.rec(self.WANT, mask_out=[2]), got, b"", 0, D(self.CPU)), [])

    def test_a_recorded_mask_yields_to_a_declared_line_on_either_side(self):
        a, b = b"user.self \n 1 \nuser.self \n  NA \n", b"user.self \n 2 \nuser.self \n 3 \n"
        for want, got in ((a, b), (b, a)):
            self.assertEqual(corpus.classify(self.rec(want, mask_out=[3]), got, b"", 0, D(dict(self.CPU, count=2))),
                             ["stdout"], (want, got))

    def test_raw_output_cannot_pass_for_a_masked_line(self):
        for raw in (b"<masked>", b"\0masked", b"\0masked volatile 0", b"('volatile', 0)"):
            got = self.WANT.replace(b"        0 ", raw)
            self.assertEqual(corpus.classify(self.rec(self.WANT), got, b"", 0, D(self.CPU)), ["stdout"], raw)
            self.assertEqual(corpus.classify(self.rec(self.WANT, mask_out=[2]), got, b"", 0, D(self.CPU)),
                             ["stdout"], raw)

    def test_a_mask_on_an_ignore_marker_does_not_move_the_block(self):
        want = b"> ## IGNORE_RDIFF_BEGIN\nhost\n> ## IGNORE_RDIFF_END\nuser.self \n 1 \n"
        got = want.replace(b" 1 ", b"  NA ")
        self.assertEqual(corpus.classify(self.rec(want, mask_out=[2]), got, b"", 0, D(self.CPU)), ["stdout"])
        self.assertEqual(corpus.classify(self.rec(want, mask_out=[2]), want.replace(b"host", b"other"), b"", 0,
                                         D(self.CPU)), [])

    def test_comparison_drops_what_rdiff_ignore_drops(self):
        import random
        rng = random.Random(1)
        for _ in range(2000):
            b = b"\n".join(rng.choice([corpus.IGNORE_BEGIN, corpus.IGNORE_END, b"x", b"y"])
                           for _ in range(rng.randint(0, 8)))
            self.assertEqual(corpus.masked(b, []), corpus.rdiff_ignore(corpus.normalize(b)), b)

    def test_the_end_of_the_output_is_not_a_line(self):
        anything = {"after": "> y", "expect": "(unexpected)?", "reason": "nothing"}
        self.assertEqual(corpus.classify(self.rec(self.WANT), self.WANT + b"unexpected\n", b"", 0, D(anything)),
                         ["stdout"])
        self.assertEqual(corpus.volatile_hits(b"> y\n\n".split(b"\n"), D(anything)[0]), [1])  # a printed blank line
        self.assertEqual(corpus.volatile_hits(b"> y\n".split(b"\n"), D(anything)[0]), [])
        self.assertEqual(corpus.volatile_hits(b"> y\nz".split(b"\n"), D(anything)[0]), [])
        conf = {"volatile": {"case": [anything]}}
        with self.assertRaises(SystemExit) as cm:
            corpus.control("fixture", {"case": self.rec(self.WANT)}, [("case", b"src")], set(), conf)
        self.assertIn("has 0 line(s)", str(cm.exception))
        with patch.object(corpus, "corpus_conf", return_value=conf), self.assertRaises(SystemExit) as cm:
            args = argparse.Namespace(name="fixture", profile=None, filter=None, all=True, repeat=1,
                                      mask_against_previous=False, jobs=1)
            with patch.object(corpus, "build_corpus"), \
                 patch.object(corpus, "load_cases", return_value=[("case", b"1")]), \
                 patch.object(corpus, "load_expected", return_value={}), \
                 patch.object(corpus.subprocess, "run") as version, \
                 patch.object(corpus, "run_case", return_value=(self.WANT, b"", 0)), \
                 patch.object(corpus, "write_expected") as write:
                version.return_value.stdout = "R version 4.6.2\n"
                corpus.cmd_record(args)
        self.assertIn("refusing to record", str(cm.exception))
        write.assert_not_called()

    def test_the_first_line_is_anchored_on_the_start_of_the_stream(self):
        # (`after = ''`: tracemem's first line, a stream's first message)
        first = {"after": "", "expect": "<0x[0-9a-f]+>", "reason": "an address"}
        want = b"<0x1f>\nx\n"
        self.assertEqual(corpus.volatile_hits(want.split(b"\n"), D(first)[0]), [0])
        self.assertEqual(corpus.classify(self.rec(want), b"<0xa0>\nx\n", b"", 0, D(first)), [])
        self.assertEqual(corpus.classify(self.rec(want), b"<0xa0>\ny\n", b"", 0, D(first)), ["stdout"])
        self.assertEqual(corpus.classify(self.rec(want), b"<none>\nx\n", b"", 0, D(first)), ["stdout"])
        # the start, not the last line: output without a final newline
        self.assertEqual(corpus.volatile_hits(b"<0x1f>\nx".split(b"\n"), D(first)[0]), [0])
        # anchored on the start and nothing else: a line before it is not
        self.assertEqual(corpus.volatile_hits(b"x\n<0x1f>\n".split(b"\n"), D(first)[0]), [])
        # ... but an empty printed line is the same anchor, and `count` pins how many
        self.assertEqual(corpus.volatile_hits(b"<0x1f>\n\n<0x2e>\n".split(b"\n"), D(first)[0]), [0, 2])
        err = dict(first, stream="err")
        self.assertEqual(corpus.classify(self.rec(b"", err=corpus.enc(want)), b"", b"<0xa0>\nx\n", 0, D(err)), [])

    def test_a_line_two_declarations_match_only_in_other_output_differs(self):
        digits = {"after": "value", "expect": "[0-9]+", "reason": "a"}
        one_or_a = {"after": "value", "expect": "[1A]", "reason": "b"}
        want = b"value\n2\nvalue\nA\n"
        self.assertEqual(corpus.volatile_missing("case", D(digits, one_or_a), want, b""), [])
        self.assertEqual(corpus.classify(self.rec(want), b"value\n3\nvalue\nA\n", b"", 0, D(digits, one_or_a)), [])
        self.assertEqual(corpus.classify(self.rec(want), b"value\n1\nvalue\nA\n", b"", 0, D(digits, one_or_a)),
                         ["stdout"])

    def test_an_ignored_block_to_the_end_compares_equal_to_no_output(self):
        block = corpus.IGNORE_BEGIN + b"\nhost\n"
        self.assertEqual(corpus.rdiff_ignore(block), corpus.rdiff_ignore(b""))
        for want, got in ((b"", block), (block, b"")):
            self.assertEqual(corpus.classify(self.rec(want), got, b"", 0), [], (want, got))
            self.assertEqual(corpus.classify(self.rec(want), got, b"", 0, D(self.CPU)), [], (want, got))
        self.assertEqual(corpus.classify(self.rec(b""), b"\n", b"", 0), ["stdout"])

    def test_two_entries_on_one_line_are_rejected(self):
        twin = dict(self.CPU, reason="twin")
        self.assertEqual(corpus.volatile_missing("case", D(self.CPU, twin), self.WANT, b""),
                         ["case: stdout line 3 matches entries 1 and 2; make them exclusive"])
        with self.assertRaises(SystemExit):
            corpus.control("fixture", {"case": self.rec(self.WANT)}, [("case", b"src")], set(),
                           {"volatile": {"case": [self.CPU, twin]}})

    def test_two_declarations_must_match_the_same_line_on_both_sides(self):
        other = {"after": "user\\.self ", "expect": " *NA ", "reason": "another"}
        na = self.WANT.replace(b"        0 ", b"       NA ")
        self.assertEqual(corpus.classify(self.rec(self.WANT), na, b"", 0, D(self.CPU, other)), ["stdout"])

    def test_the_regexes_match_whole_lines_and_every_occurrence(self):
        two = b"user.self \n 1 \nuser.self \n 2 \n"
        m = b"<masked>"
        self.assertEqual(corpus.masked(two, [], D(self.CPU)), b"user.self \n" + m + b"\nuser.self \n" + m + b"\n")
        self.assertEqual(corpus.masked(b"xuser.self \n 1 \n", [], D(self.CPU)), b"xuser.self \n 1 \n")
        self.assertEqual(corpus.masked(b"user.self \n 1 x\n", [], D(self.CPU)), b"user.self \n 1 x\n")

    def test_lines_in_ignore_blocks_are_not_declared_lines(self):
        block = (b"> ## IGNORE_RDIFF_BEGIN\nuser.self \n 1 \n> ## IGNORE_RDIFF_END\nuser.self \n 2 \n")
        self.assertEqual(corpus.volatile_hits(block.split(b"\n"), D(self.CPU)[0]), [5])
        end = {"after": "user\\.self ", "expect": ".*", "reason": "anything"}
        marker = b"> ## IGNORE_RDIFF_BEGIN\nuser.self \n> ## IGNORE_RDIFF_END\nkept\n"
        self.assertEqual(corpus.masked(marker, [], D(end)), b"> ## IGNORE_RDIFF_END\nkept\n")
        self.assertEqual(corpus.stale_volatile({"volatile": {"case": [self.CPU]}},
                                               {"case": self.rec(block.split(b"user.self \n 2")[0])}),
                         ["case: stdout has 0 line(s) after /user\\.self / matching / *[0-9]+(\\.[0-9]+)? /, "
                          "declared 1 (CPU seconds)"])

    def test_a_chain_matches_the_output_not_the_masked_lines(self):
        chain = {"after": "[a-z]+ [0-9]+", "expect": "[a-z]+ [0-9]+", "reason": "clock"}
        m = b"<masked>"
        self.assertEqual(corpus.masked(b"sec 1\nmin 2\nhour 3\n", [], D(chain)), b"sec 1\n" + m + b"\n" + m + b"\n")

    def test_a_clock_chain_keeps_each_field_in_its_place(self):
        f = [("sec", "num", r"([0-5]?[0-9](\.[0-9]+)?|60|[1-9](\.[0-9]+)?e-[0-9]{2})"), ("min", "int", "([0-5]?[0-9])"),
             ("hour", "int", "(1?[0-9]|2[0-3])")]
        line = lambda n, t, r: r" \$ " + n.ljust(6) + ": " + t + " " + r
        chain = [{"after": "List of 11", "expect": line(*f[0]), "reason": "sec"}] + \
            [{"after": line(*f[k - 1]), "expect": line(*f[k]), "reason": f[k][0]} for k in (1, 2)]
        want = b"List of 11\n $ sec   : num 11.9\n $ min   : int 57\n $ hour  : int 8\n"
        for fine in (b"1e-05", b"60", b"59.9", b"0"):
            self.assertEqual(corpus.classify(self.rec(want), want.replace(b"11.9", fine), b"", 0, D(*chain)), [], fine)
        for wrong in (want.replace(b"11.9", b"60.5"), want.replace(b" $ min   : int 57", b" $ hour  : int 57"),
                      want.replace(b"57", b"99"), want.replace(b"int 8", b"int 24")):
            self.assertEqual(corpus.classify(self.rec(want), wrong, b"", 0, D(*chain)), ["stdout"], wrong)

    def test_stream_selects_stdout_or_stderr(self):
        err = dict(self.CPU, stream="err")
        got = self.WANT.replace(b"        0 ", b"    0.001 ")
        self.assertEqual(corpus.classify(self.rec(self.WANT), got, b"", 0, D(err)), ["stdout"])
        rec = self.rec(b"", err=corpus.enc(self.WANT))
        self.assertEqual(corpus.classify(rec, b"", got, 0, D(err)), [])

    def test_an_entry_needs_after_expect_reason_and_a_count(self):
        for v in ({"after": "a", "expect": "b"}, dict(self.CPU, stream="both"), dict(self.CPU, line=43),
                  dict(self.CPU, count=0), dict(self.CPU, count="2"), dict(self.CPU, count=True),
                  dict(self.CPU, until=1), dict(self.CPU, until="[0-9+"),
                  dict(self.CPU, r_version="9.9.9"), dict(self.CPU, r_version=4)):
            with self.assertRaises(SystemExit):
                corpus.volatile({"volatile": {"case": [v]}}, "case")
        self.assertEqual(corpus.volatile({}, "case"), [])

    def test_r_version_scopes_volatile_entries(self):
        v462 = dict(self.CPU, r_version="4.6.2")
        conf = {"volatile": {"case": [v462]}}
        self.assertEqual(len(corpus.volatile(conf, "case")), 1)
        self.assertEqual(len(corpus.volatile(conf, "case", "4.6.2")), 1)
        self.assertEqual(corpus.volatile(conf, "case", "4.5.0"), [])
        self.assertEqual(corpus.stale_volatile(conf, {"case": self.rec(b"unrelated\n")}, "4.5.0"), [])
        self.assertEqual(len(corpus.stale_volatile(conf, {"case": self.rec(b"unrelated\n")}, "4.6.2")), 1)
        self.assertEqual(corpus.stale_volatile(conf, {"case": self.rec(self.WANT)}, "4.6.2"), [])

    def test_until_block_collapses_variable_height_blocks_and_checks_shape(self):
        block = {
            "after": "> info",
            "until": "> next",
            "expect": r'(?: *a \n *"[^"]*" \n *b \n *"[^"]*" )|(?: *a +b \n *"[^"]*" +"[^"]*" )',
            "reason": "wrapped named vector",
        }
        want = b"> info\n  a \n \"1\" \n  b \n \"2\" \n> next\nuser.self \n        0 \n> done\n"
        wrapped = b"> info\n  a   b \n \"1\" \"2\" \n> next\nuser.self \n    0.001 \n> done\n"
        decl = D(block, self.CPU)
        # Even with a redundant recorded mask_out on the later declared timing line (index 7 in want),
        # shifting lines up by 2 in `wrapped` must still compare equal.
        self.assertEqual(corpus.classify(self.rec(want, mask_out=[7]), wrapped, b"", 0, decl), [])
        # Empty, partial, reordered, or malformed blocks must fail.
        for bad in (b"> info\n> next\nuser.self \n        0 \n> done\n",
                    b"> info\n  a \n> next\nuser.self \n        0 \n> done\n",
                    b"> info\n \"1\" \n> next\nuser.self \n        0 \n> done\n",
                    b"> info\n  b \n \"2\" \n  a \n \"1\" \n> next\nuser.self \n        0 \n> done\n",
                    b"> info\nError: boom\n> next\nuser.self \n        0 \n> done\n",
                    b"> info\n  a \n unquoted \n  b \n \"2\" \n> next\nuser.self \n        0 \n> done\n"):
            self.assertEqual(corpus.classify(self.rec(want, mask_out=[7]), bad, b"", 0, decl), ["stdout"], bad)
        # Overlap with a single-line declaration inside the block is rejected.
        overlap = {"after": "> info", "expect": "  a ", "reason": "dup"}
        self.assertTrue(corpus.volatile_missing("case", D(block, overlap), want, b""))

    def bad(self, entries, why):
        """corpus.volatile() exits on `entries` with the curated message."""
        with self.assertRaises(SystemExit) as cm:
            corpus.volatile({"volatile": {"case": entries}}, "case")
        msg = str(cm.exception)
        self.assertTrue(msg.startswith("corpora.toml: volatile entry of case "), msg)
        self.assertIn(why, msg)

    def test_a_table_where_an_array_of_tables_belongs_is_refused(self):
        # `[volatile.case]` or `case = { ... }`
        self.bad(dict(self.CPU), "must be a non-empty array of tables")

    def test_a_scalar_where_an_array_of_tables_belongs_is_refused(self):
        self.bad("user.self", "must be a non-empty array of tables")

    def test_an_empty_array_is_refused(self):
        # (declares nothing, so it protects nothing)
        self.bad([], "must be a non-empty array of tables")

    def test_a_blank_reason_is_refused(self):
        self.bad([dict(self.CPU, reason=" ")], "and a reason as strings")

    def test_a_regex_too_large_to_compile_is_refused(self):
        self.bad([dict(self.CPU, expect="b{99999999999999999999}")], "invalid expect regex")

    def test_volatile_that_is_not_a_table_of_cases_is_refused(self):
        for table in ([], "x"):
            with self.assertRaises(SystemExit) as cm:
                corpus.volatile({"volatile": table}, "case")
            self.assertIn("volatile must be a table of cases", str(cm.exception))
            with patch.object(corpus, "manifest", return_value={"c": {"volatile": table}}), \
                    self.assertRaises(SystemExit) as cm:
                corpus.corpus_conf("c")
            self.assertIn("must be a table of cases", str(cm.exception))

    def test_every_entry_is_checked_before_any_run(self):
        # corpus_conf, which every command reads first: a bad entry of any
        # case, not only of the cases a run reaches
        m = {"c": {"volatile": {"ok": [self.CPU], "other": [dict(self.CPU, after="[0-9+")]}}}
        with patch.object(corpus, "manifest", return_value=m), self.assertRaises(SystemExit) as cm:
            corpus.corpus_conf("c")
        self.assertIn("volatile entry of other has an invalid after regex", str(cm.exception))

    def test_the_rnorm_lines_hold_five_or_six_numbers_a_line(self):
        # reg-S4-examples: how many numbers a line holds follows their width
        conf = corpus.manifest()["gnur-tests"]
        d = corpus.volatile(conf, "reg-S4-examples")
        six = (b'An object of class "trackData"\n'
               b' [1] -2.57529106  0.61297041 -0.08880479  2.24359859  0.13830549 -0.79456435\n'
               b' [7]  0.13842041 -0.36386873  0.05231253  1.06148086  0.95824630 -0.53272306\n'
               b'[13]  1.25133538 -0.38317444  0.82963344 -0.87964954  1.22191986 -0.81215822\n'
               b'[19] -0.13393187  0.48490143\nSlot "x":\n')
        five = (b'An object of class "trackData"\n'
                b' [1] -0.003291231  1.024718200 -0.519837204  0.430214009  1.410337613\n'
                b' [6]  0.198271264 -1.204417781  0.715119430 -0.067813325  0.329911204\n'
                b'[11]  0.802247123 -0.150930451  1.110293384 -0.871140229  0.551209347\n'
                b'[16] -0.304821933  0.040193412  0.912384721 -1.300125991  0.226601847\nSlot "x":\n')
        sci = (b'An object of class "trackData"\n'
               b' [1] -1.079642e+00  2.041470e-01 -6.112393e-01  1.402350e+00  4.302091e-05\n'
               b' [6]  1.982713e-01 -1.204418e+00  7.151194e-01 -6.781333e-02  3.299112e-01\n'
               b'[11]  8.022471e-01 -1.509305e-01  1.110293e+00 -8.711402e-01  5.512093e-01\n'
               b'[16] -3.048219e-01  4.019341e-02  9.123847e-01 -1.300126e+00  2.266018e-01\nSlot "x":\n')
        for out in (six, five, sci):
            self.assertEqual(corpus.volatile_missing("reg-S4-examples", d, out, b""), [], out)
            for other in (six, five, sci):
                self.assertEqual(corpus.classify(self.rec(out), other, b"", 0, d), [], (out, other))
        # what every row of both layouts pins: its label, its count, and the
        # bounds of its decimals (six: at most 8; five: 9 or 10)
        def rows(out):
            return out.split(b"\n")[1:5]

        def first(row):
            return row.split()[1]

        for out, decimals in ((six, (first(r) + b"1" for r in rows(six))),
                              (five, (first(r)[:-1] for r in rows(five))),
                              (five, (first(r) + b"12" for r in rows(five)))):
            for row, wider in zip(rows(out), decimals):
                label = re.match(rb" *\[([0-9]+)\]", row)
                n = int(label[1])
                for wrong_row in (row.replace(b"[%d]" % n, b"[%d]" % (n + 1), 1),  # the label
                                  row.rsplit(b" ", 1)[0].rstrip(),                 # one number fewer
                                  row + b" " + row.split()[-1],                    # one more
                                  row.replace(first(row), wider, 1)):              # the decimals
                    wrong = out.replace(row, wrong_row)
                    self.assertNotEqual(wrong, out)
                    self.assertEqual(corpus.classify(self.rec(out), wrong, b"", 0, d), ["stdout"], wrong_row)
        # a missing line, or one that is not numbers, still differs
        self.assertEqual(corpus.classify(self.rec(six), six.replace(b"[19] -0.13393187  0.48490143\n", b""),
                                         b"", 0, d), ["stdout"])
        self.assertEqual(corpus.classify(self.rec(six), six.replace(b"0.48490143", b"NA"), b"", 0, d), ["stdout"])

    def test_an_entry_that_is_not_a_table_is_refused(self):
        self.bad(["user.self"], "must be a table")

    def test_a_regex_that_is_not_a_string_is_refused(self):
        self.bad([dict(self.CPU, after=5)], "as strings")
        self.bad([dict(self.CPU, expect=["a"])], "as strings")

    def test_an_after_that_does_not_compile_is_refused(self):
        self.bad([dict(self.CPU, after="[0-9+")], "invalid after regex /[0-9+/")

    def test_an_expect_that_does_not_compile_is_refused(self):
        self.bad([dict(self.CPU, expect="(a")], "invalid expect regex /(a/")

    def test_matching_uses_the_patterns_compiled_once(self):
        v = D(self.CPU)[0]
        with patch.object(corpus.re, "compile", side_effect=AssertionError("compiled again")):
            self.assertEqual(corpus.volatile_hits(self.WANT.split(b"\n"), v), [2])
            self.assertEqual(corpus.classify(self.rec(self.WANT), self.WANT, b"", 0, [v]), [])

    def test_control_needs_the_corpus_conf(self):
        # without it no declaration would be checked, and a broken
        # comparison would look like a clean run
        with self.assertRaises(TypeError):
            corpus.control("fixture", {"case": self.rec(self.WANT)}, [("case", b"src")], set())

    def test_a_profile_cannot_set_volatile(self):
        m = {"c": {"volatile": {}, "profiles": {"p": {"volatile": {"case": [self.CPU]}}, "q": {"timeout": 1}}}}
        with patch.object(corpus, "manifest", return_value=m):
            self.assertEqual(corpus.corpus_conf("c", "q")["timeout"], 1)
            with self.assertRaises(SystemExit):
                corpus.corpus_conf("c", "p")

    def test_an_entry_the_recording_does_not_bear_out_fails_the_run(self):
        conf = {"volatile": {"case": [self.CPU]}}
        corpus.control("fixture", {"case": self.rec(self.WANT)}, [("case", b"src")], set(), conf)
        twice = self.WANT + b"user.self \n 1 \n"
        for exp, why in (({"case": self.rec(b"> x\nuser.self \n  NA \n")}, "has 0 line(s)"),
                         ({"case": self.rec(twice)}, "has 2 line(s)"),
                         ({"case": self.rec(self.WANT, unstable=True)}, "unstable"),
                         ({"other": self.rec(self.WANT)}, "not recorded")):
            with self.assertRaises(SystemExit) as cm:
                corpus.control("fixture", exp, [(c, b"src") for c in exp], set(), conf)
            self.assertIn("mask nothing", str(cm.exception))
            self.assertIn(why, str(cm.exception))
        corpus.control("fixture", {"case": self.rec(twice)}, [("case", b"src")], set(),
                       {"volatile": {"case": [dict(self.CPU, count=2)]}})

    def record(self, *outs, cases=(("case", b"1"),), old=None):
        """cmd_record over `cases` whose GNU R runs print `outs` in turn;
        the write_expected mock, or SystemExit."""
        args = argparse.Namespace(name="fixture", profile=None, filter=None, all=True, repeat=len(outs) or 2,
                                  mask_against_previous=False, jobs=1)
        self.write = None
        with patch.object(corpus, "corpus_conf", return_value={"volatile": {"case": [self.CPU]}}), \
             patch.object(corpus, "build_corpus"), \
             patch.object(corpus, "load_cases", return_value=list(cases)), \
             patch.object(corpus, "load_expected", return_value=old or {}), \
             patch.object(corpus.subprocess, "run") as version, \
             patch.object(corpus, "run_case", side_effect=[(o, b"", 0) for o in outs]), \
             patch.object(corpus, "write_expected") as write:
            self.write = write
            version.return_value.stdout = "R version 4.6.2\n"
            corpus.cmd_record(args)
        return write

    def test_record_keeps_output_with_the_declared_line(self):
        got = self.WANT.replace(b"        0 ", b"    0.001 ")
        write = self.record(self.WANT, got)
        record = write.call_args.args[1]["case"]
        self.assertEqual(corpus.dec(record["out"]), self.WANT)
        self.assertEqual(record["mask_out"], [2])
        self.assertNotIn("volatile_missing", record)

    def test_record_refuses_output_without_the_declared_line(self):
        for outs in ((b"> x\nuser.self \n   NA \n",) * 2,       # every sample
                     (self.WANT, b"> x\nuser.self \n   NA \n> y\n")):   # a later one
            with self.assertRaises(SystemExit) as cm:
                self.record(*outs)
            self.assertIn("refusing to record", str(cm.exception))
            self.assertIn("case: stdout has 0 line(s) after /user\\.self /", str(cm.exception))
            self.write.assert_not_called()

    def test_record_refuses_declared_lines_that_move_between_samples(self):
        with self.assertRaises(SystemExit) as cm:
            self.record(b"user.self \n 1 \nuser.self \n NA \n", b"user.self \n NA \nuser.self \n 2 \n")
        self.assertIn("at different lines in the samples", str(cm.exception))
        self.write.assert_not_called()

    def test_record_refuses_to_drop_a_declared_case(self):
        with self.assertRaises(SystemExit) as cm:
            self.record(b"1\n", b"1\n", cases=[("other", b"1")], old={"case": self.rec(self.WANT)})
        self.assertIn("case: not recorded", str(cm.exception))
        self.write.assert_not_called()

    def test_the_declarations_hold_in_every_recording(self):
        for name, conf in corpus.manifest().items():
            for version in corpus.oracle_versions():
                exp = corpus.load_expected(name, corpus.expected_file(conf, version))
                if exp:
                    self.assertEqual(corpus.stale_volatile(conf, exp, version), [], (name, version))


class PerCaseExpectedTests(unittest.TestCase):
    def test_per_case_directory_round_trips_and_drops_removed_cases(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "fixture").mkdir()
            rec = lambda i, out: {"id": i, "sha": "x", "out": corpus.enc(out), "err": corpus.enc(b""), "status": 0}
            exp = {"a": rec("a", b"1"), "b": rec("b", b"\xff")}
            with patch.object(corpus, "CORPORA", tmp):
                corpus.write_expected("fixture", exp, "expected")
                files = sorted(p.name for p in (Path(tmp) / "fixture/expected").iterdir())
                self.assertEqual(files, ["a.json", "b.json"])
                self.assertEqual(corpus.load_expected("fixture", "expected"), exp)
                a = Path(tmp) / "fixture/expected/a.json"
                before = a.stat().st_mtime_ns
                corpus.write_expected("fixture", {"a": exp["a"]}, "expected")
                self.assertEqual(a.stat().st_mtime_ns, before)  # unchanged record: not rewritten
                self.assertEqual(corpus.load_expected("fixture", "expected"), {"a": exp["a"]})



class NetFixtureTests(unittest.TestCase):
    """gnur-tests' net_fixture: what sockets.R fetches, served on loopback."""
    WWW = os.path.join(corpus.cdir("gnur-tests"), "www")

    @staticmethod
    def request(method):
        # sockets.R's requests, byte for byte
        return (f"{method} /inet-tests/ch11b.dat HTTP/1.0\r\nHost: developer.R-project.org\r\n"
                "Connection: Keep-Alive\r\nAccept: text/plain\r\n\r\n").encode()

    def test_head_then_get_on_one_connection(self):
        body = Path(self.WWW, "inet-tests", "ch11b.dat").read_bytes()
        srv = corpus.start_fixture_server(self.WWW, port=0)
        try:
            with socket.create_connection(srv.server_address, timeout=10) as s:
                buf = b""

                def until(n=None):
                    # the headers (n None) or n bytes of body
                    nonlocal buf
                    while (b"\r\n\r\n" not in buf) if n is None else (len(buf) < n):
                        chunk = s.recv(65536)
                        self.assertTrue(chunk, "the server closed the connection")
                        buf += chunk
                    k = buf.index(b"\r\n\r\n") + 4 if n is None else n
                    out, buf = buf[:k], buf[k:]
                    return out

                s.sendall(self.request("HEAD"))
                head = until()
                s.sendall(self.request("GET"))
                get, data = until(), until(len(body))
        finally:
            srv.shutdown()
            srv.server_close()
        self.assertIn(b"200 OK", head.split(b"\n")[0])
        self.assertIn(f"Content-Length: {len(body)}\r\n".encode(), head)
        # the case's first read of the GET response is as long as HEAD's
        self.assertEqual(len(get), len(head))
        self.assertEqual(data, body)

    def fixture_run(self, body):
        """`body()` inside net_fixture over a scratch hosts file (the server
        on a free port); the file's text after the block, and what the block
        raised (or None)."""
        fx = corpus.corpus_conf("gnur-tests")["net_fixture"]
        real = corpus.start_fixture_server
        with tempfile.TemporaryDirectory() as tmp:
            hosts = Path(tmp, "hosts")
            hosts.write_text("127.0.0.1 localhost\n")
            raised = None
            with patch.object(corpus, "start_fixture_server", lambda root: real(root, port=0)):
                try:
                    with corpus.net_fixture("gnur-tests", fx, hosts_file=str(hosts)):
                        self.assertIn("127.0.0.1 developer.R-project.org cran.r-project.org\n", hosts.read_text())
                        body()
                except BaseException as e:  # (SystemExit and KeyboardInterrupt too)
                    raised = e
            return hosts.read_text(), raised

    def test_hosts_are_mapped_for_the_run_and_restored(self):
        self.assertEqual(self.fixture_run(lambda: None), ("127.0.0.1 localhost\n", None))

    def test_hosts_map_without_http_server(self):
        fx = corpus.corpus_conf("gnur-examples")["net_fixture"]
        with patch.object(corpus.os, "geteuid", return_value=0), patch.dict(corpus.os.environ, {"CI": "true"}):
            self.assertEqual(corpus.fixture_preflight("gnur-examples", corpus.corpus_conf("gnur-examples")), fx)
        with tempfile.TemporaryDirectory() as tmp:
            hosts = Path(tmp, "hosts")
            hosts.write_text("127.0.0.1 localhost\n")
            with patch.object(corpus, "start_fixture_server") as start_srv:
                with corpus.net_fixture("gnur-examples", fx, hosts_file=str(hosts)):
                    self.assertIn("137.208.57.37 www.r-project.org\n", hosts.read_text())
                start_srv.assert_not_called()
            self.assertEqual(hosts.read_text(), "127.0.0.1 localhost\n")

    def test_hosts_are_restored_after_an_exception_mid_run(self):
        def fail():
            raise RuntimeError("a case runner failed")
        text, raised = self.fixture_run(fail)
        self.assertEqual(text, "127.0.0.1 localhost\n")
        self.assertIsInstance(raised, RuntimeError)

    def test_hosts_are_restored_on_sigterm(self):
        text, raised = self.fixture_run(lambda: os.kill(os.getpid(), corpus.signal.SIGTERM))
        self.assertEqual(text, "127.0.0.1 localhost\n")
        self.assertIsInstance(raised, SystemExit)
        self.assertEqual(raised.code, 128 + corpus.signal.SIGTERM)

    def test_preflight_runs_only_as_root_in_a_container(self):
        conf = corpus.corpus_conf("gnur-tests")
        exists = os.path.exists
        outside = lambda p: False if p == "/.dockerenv" else exists(p)
        env = {k: v for k, v in os.environ.items() if k != "CI"}
        for uid, where, ci in ((1000, exists, "true"), (0, outside, None)):
            with patch.object(corpus.os, "geteuid", return_value=uid), \
                 patch.object(corpus.os.path, "exists", where), \
                 patch.dict(corpus.os.environ, env if ci is None else {**env, "CI": ci}, clear=True):
                with self.assertRaises(SystemExit) as e:
                    corpus.fixture_preflight("gnur-tests", conf)
                self.assertIn("needs root inside a container", str(e.exception.code))
        with patch.object(corpus.os, "geteuid", return_value=0), patch.dict(corpus.os.environ, {"CI": "true"}):
            self.assertEqual(corpus.fixture_preflight("gnur-tests", conf), conf["net_fixture"])

    def test_preflight_names_a_missing_file(self):
        conf = {"net_fixture": {**corpus.corpus_conf("gnur-tests")["net_fixture"], "files": ["inet-tests/gone.dat"]}}
        with patch.object(corpus.os, "geteuid", return_value=0), patch.dict(corpus.os.environ, {"CI": "true"}):
            with self.assertRaises(SystemExit) as e:
                corpus.fixture_preflight("gnur-tests", conf)
        self.assertIn("inet-tests/gone.dat", str(e.exception.code))

    def test_the_file_is_the_one_gnu_r_fetched(self):
        lines = Path(self.WWW, "inet-tests", "ch11b.dat").read_text().split("\n")
        self.assertEqual(lines[-1], "")
        shown = f'chr [1:{len(lines) - 1}] "{lines[0]}" "{lines[1]}" ...'
        for version in corpus.oracle_versions():
            exp = corpus.load_expected("gnur-tests", corpus.expected_file({}, version))["sockets"]
            self.assertIn(shown, corpus.dec(exp["out"]).decode(), version)


class FromRun(unittest.TestCase):
    """`absorb --from-run`: a push run on main's corpus artifacts, fetched
    with gh (stubbed here)."""

    def fake_gh(self, runs, artifacts, view=None, files=None):
        calls = []

        def gh(*args):
            calls.append(args)
            if args[:2] == ("run", "list"):
                return json.dumps(runs)
            if args[0] == "api":
                run = args[2].split("/runs/")[1].split("/")[0]
                return "\n".join(artifacts.get(int(run), []))
            if args[:2] == ("run", "view"):
                return json.dumps(view)
            if args[:2] == ("run", "download"):
                d = args[args.index("-D") + 1]
                os.makedirs(d, exist_ok=True)
                for name, doc in (files or {}).get(args[args.index("-n") + 1], {}).items():
                    Path(d, name).write_text(json.dumps(doc))
                return ""
            raise AssertionError(args)
        return gh, calls

    def test_the_newest_run_with_corpus_artifacts(self):
        gh, _ = self.fake_gh([{"databaseId": 3, "headSha": "c" * 40}, {"databaseId": 2, "headSha": "b" * 40}],
                             {3: ["perf-rt-bins"], 2: ["corpus-rt-fastr-1of1", "rdb-oracle-lib"]})
        with patch.object(corpus, "gh", side_effect=gh):
            self.assertEqual(corpus.main_run(None), ("2", "b" * 40))
            self.assertEqual(corpus.corpus_artifacts(2), ["corpus-rt-fastr-1of1"])

    def test_an_older_run_is_found_past_the_first_page(self):
        runs = [{"databaseId": i, "headSha": f"{i:040d}"} for i in range(100, 60, -1)]
        gh, calls = self.fake_gh(runs, {61: ["corpus-small-1of1"]})
        with patch.object(corpus, "gh", side_effect=gh):
            self.assertEqual(corpus.main_run(None)[0], "61")
        listing = [c for c in calls if c[:2] == ("run", "list")][0]
        self.assertEqual(listing[listing.index("--limit") + 1], str(corpus.RUNS_SEARCHED))

    def test_a_pull_request_run_is_refused(self):
        gh, _ = self.fake_gh([], {}, view={"headBranch": "g3/x", "event": "pull_request", "status": "completed",
                                           "headSha": "a" * 40})
        with patch.object(corpus, "gh", side_effect=gh), self.assertRaises(SystemExit) as e:
            corpus.main_run(7)
        self.assertIn("not a push to main", str(e.exception))

    def test_only_default_runs_results_are_absorbed(self):
        ok = {"summary": {"corpus": "fastr", "runtime": "rt"}, "results": []}
        files = {"corpus-rt-fastr-1of1": {"fastr.rt.json": ok, "notes.json": {"x": 1},
                                          "fastr.tier.json": {"summary": {"corpus": "fastr", "tier": "jit"},
                                                              "results": []},
                                          "conformance.json": {"summary": {"corpus": "conformance"}, "results": []}}}
        gh, _ = self.fake_gh([], {5: list(files)}, files=files)
        with tempfile.TemporaryDirectory() as tmp, patch.object(corpus, "gh", side_effect=gh), \
             contextlib.redirect_stdout(io.StringIO()) as out:
            got = corpus.run_results("5", tmp)
        self.assertEqual([os.path.basename(f) for f in got], ["fastr.rt.json"])
        self.assertIn("tier run's results, skipped", out.getvalue())
        self.assertIn("'conformance', which is no corpus, skipped", out.getvalue())

    def test_a_dry_run_lists_and_writes_nothing(self):
        doc = {"summary": {"corpus": "fastr", "runtime": "rt"},
               "results": [{"id": "a/new", "pass": True}, {"id": "a/old", "pass": True}, {"id": "a/no", "pass": False}]}
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp, "r.json")
            f.write_text(json.dumps(doc))
            with patch.object(corpus, "load_expected", return_value={"a/new": 1, "a/old": 1, "a/no": 1}), \
                 patch.object(corpus, "load_passing", return_value={"a/old"}), \
                 patch.object(corpus, "add_passing", side_effect=AssertionError("wrote")), \
                 contextlib.redirect_stdout(io.StringIO()) as out:
                corpus.cmd_absorb(argparse.Namespace(files=[str(f)], from_run=None, dry_run=True))
        self.assertEqual(out.getvalue(), "fastr: 1 new pass(es) would be added\n  a/new\n")

    def test_files_and_from_run_do_not_mix(self):
        with self.assertRaises(SystemExit):
            corpus.cmd_absorb(argparse.Namespace(files=["x.json"], from_run="latest"))


if __name__ == "__main__":
    unittest.main()
