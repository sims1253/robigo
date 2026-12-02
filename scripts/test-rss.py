#!/usr/bin/env python3
"""Tests of scripts/rss.py's peak RSS: a program's own high-water mark, not
the measuring process's RSS at the fork (the floor that clamped binarytrees'
readings until 2026-12-02), and the refusal of a reading that is not well
above /bin/true's. Run by the perf-rt job before the bars."""
import contextlib
import importlib.util
import io
import json
import os
import stat
import sys
import tempfile
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("rss", os.path.join(HERE, "rss.py"))
rss = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rss)

MIB = 1024
# what this process holds while it measures: far above any program below
BALLAST_MIB = 128


def touch(n_mib):
    """A Python program that writes n_mib MiB, so its pages are resident."""
    return [sys.executable, "-c", f"b = bytearray({n_mib} << 20)\nfor i in range(0, len(b), 4096): b[i] = 1"]


class Peak(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # resident, so a child that started from this process's RSS would
        # read at least this much
        cls.ballast = bytearray(BALLAST_MIB << 20)
        for i in range(0, len(cls.ballast), 4096):
            cls.ballast[i] = 1

    def test_bin_true_reads_its_own_peak_not_the_parents(self):
        floor = rss.floor_kib(dict(os.environ))
        self.assertGreater(floor, 0)
        self.assertLess(floor, 16 * MIB, f"/bin/true read {floor} KiB beside a {BALLAST_MIB} MiB parent")

    def test_a_program_reads_what_it_touched(self):
        base = rss.measure(touch(0), dict(os.environ), 1)["median_kib"]
        big = rss.measure(touch(64), dict(os.environ), 1)["median_kib"]
        self.assertLess(base, BALLAST_MIB * MIB)
        # 64 MiB more, within a few MiB of interpreter noise
        self.assertGreater(big - base, 60 * MIB)
        self.assertLess(big - base, 72 * MIB)

    def test_exit_status_and_output(self):
        k, status, out = rss.peak([sys.executable, "-c", "print('hi'); raise SystemExit(3)"], dict(os.environ))
        self.assertEqual(status, 3)
        self.assertEqual(out, "hi\n")
        self.assertGreater(k, 0)

    def test_a_bare_name_is_found_on_path(self):
        _, status, out = rss.peak(["echo", "x"], dict(os.environ))
        self.assertEqual((status, out), (0, "x\n"))

    def test_a_bare_name_is_looked_up_on_the_measured_processs_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            tool(tmp, "rss-test-only-here", "echo child-path")
            env = dict(os.environ, PATH=os.pathsep.join([tmp, os.environ.get("PATH", os.defpath)]))
            self.assertNotIn(tmp, os.environ.get("PATH", ""))
            _, status, out = rss.peak(["rss-test-only-here"], env)
            self.assertEqual((status, out), (0, "child-path\n"))
        # on this process's PATH, but not on the measured process's
        with self.assertRaises(SystemExit) as e:
            rss.peak(["echo", "x"], dict(os.environ, PATH="/nonexistent"))
        self.assertIn("echo is not on the measured process's PATH ('/nonexistent')", str(e.exception))

    def test_an_empty_path_means_the_current_directory_as_popen_reads_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake = tool(tmp, "rss-test-in-cwd", "echo cwd")
            here = os.getcwd()
            os.chdir(tmp)
            try:
                self.assertEqual(rss.resolve("rss-test-in-cwd", {"PATH": ""}), fake)
                self.assertEqual(rss.resolve("rss-test-in-cwd", {"PATH": "/nonexistent:"}), fake)
                _, status, out = rss.peak(["rss-test-in-cwd"], dict(os.environ, PATH=""))
            finally:
                os.chdir(here)
            self.assertEqual((status, out), (0, "cwd\n"))
        # a file that is not executable, or a directory, is passed over, as
        # Popen passes over it
        with tempfile.TemporaryDirectory() as d1, tempfile.TemporaryDirectory() as d2, \
                tempfile.TemporaryDirectory() as d3:
            with open(os.path.join(d1, "rss-test-shadow"), "w") as f:
                f.write("#!/bin/sh\necho wrong\n")
            os.mkdir(os.path.join(d2, "rss-test-shadow"))
            right = tool(d3, "rss-test-shadow", "echo right")
            self.assertEqual(rss.resolve("rss-test-shadow", {"PATH": os.pathsep.join([d1, d2, d3])}), right)
        # no PATH at all: os.defpath, as Popen
        self.assertEqual(rss.resolve("true", {}), os.path.abspath(
            next(os.path.join(d, "true") for d in os.defpath.split(os.pathsep) if d
                 and os.access(os.path.join(d, "true"), os.X_OK))))

    def test_the_peak_is_read_without_system_call_stops(self):
        # (each stop reads /proc: a slower run, and the attribution of the
        # stops' own pages; rt-startup.py's memory() with syscalls=False)
        real = rss.rt_startup()
        calls = []

        def memory(*args, **kw):
            calls.append(kw)
            return real.memory(*args, **kw)
        orig = rss.rt_startup
        rss.rt_startup = lambda: types.SimpleNamespace(memory=memory)
        try:
            rss.peak(["/bin/true"], dict(os.environ))
        finally:
            rss.rt_startup = orig
        self.assertEqual([c.get("syscalls") for c in calls], [False])


def tool(directory, name, body):
    """An executable shell script `name` in `directory`."""
    path = os.path.join(directory, name)
    with open(path, "w") as f:
        f.write(f"#!/bin/sh\n{body}\n")
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
    return path


def run_main(argv):
    """rss.main() with `argv`, its output discarded: (exit, SystemExit or None)."""
    saved = sys.argv
    sys.argv = ["rss.py", *argv]
    try:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return rss.main(), None
    except SystemExit as e:
        return None, e
    finally:
        sys.argv = saved


class Main(unittest.TestCase):
    def test_a_bare_robigo_runs_from_its_own_path_and_is_reported_by_that_path(self):
        with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryDirectory() as cwd:
            # a stand-in that peaks well above the floor (32 MiB touched)
            fake = tool(tmp, "rss-test-robigo", f"exec {sys.executable} -c "
                        "'b = bytearray(32 << 20)\nfor i in range(0, len(b), 4096): b[i] = 1'")
            out = os.path.join(tmp, "out.json")
            path = os.pathsep.join([tmp, os.environ.get("PATH", os.defpath)])
            here = os.getcwd()
            os.chdir(cwd)  # not under the current directory either
            try:
                status, err = run_main(["--no-r", "--runs", "1", "--robigo", "rss-test-robigo",
                                        "--robigo-env", f"PATH={path}", "--json", out, __file__])
            finally:
                os.chdir(here)
            self.assertIsNone(err)
            self.assertEqual(status, 0)
            with open(out) as f:
                meta = json.load(f)["meta"]
            self.assertEqual(meta["robigo"], fake)
            self.assertEqual(meta["robigo_identity"]["path"], fake)
            self.assertEqual(meta["rss_method"], rss.RSS_METHOD)
            self.assertGreater(meta["floor_kib"], 0)

    def test_a_bare_robigo_not_on_its_path_is_refused_before_anything_runs(self):
        status, err = run_main(["--no-r", "--runs", "1", "--robigo", "rss-test-nowhere",
                                "--robigo-env", "PATH=/nonexistent", __file__])
        self.assertIsNotNone(err)
        self.assertIn("rss-test-nowhere is not on the measured process's PATH", str(err))


class FloorCheck(unittest.TestCase):
    def m(self, lo):
        return {"min_kib": lo, "median_kib": lo, "max_kib": lo}

    def test_well_above_the_floor_passes(self):
        rss.floor_check(1_500, "p", self.m(rss.FLOOR_RATIO * 1_500))

    def test_near_the_floor_is_refused(self):
        with self.assertRaises(SystemExit) as e:
            rss.floor_check(1_500, "robigo on p.R", self.m(rss.FLOOR_RATIO * 1_500 - 1))
        self.assertIn("robigo on p.R", str(e.exception))
        self.assertIn("floor", str(e.exception))

    def test_the_old_clamp_is_refused(self):
        # binarytrees under the old ru_maxrss: 26,456 KiB with /bin/true at
        # the parent's ~26,000
        with self.assertRaises(SystemExit):
            rss.floor_check(26_036, "robigo on binarytrees.R", self.m(26_456))

    def test_the_smallest_run_decides(self):
        with self.assertRaises(SystemExit):
            rss.floor_check(1_000, "p", {"min_kib": 3_999, "median_kib": 50_000, "max_kib": 60_000})

    def test_main_refuses_a_program_at_the_floor(self):
        # /bin/true as the "robigo" binary: it peaks at the floor itself
        _, err = run_main(["--no-r", "--runs", "1", "--robigo", "/bin/true", __file__])
        self.assertIsNotNone(err)
        self.assertIn("floor", str(err))


if __name__ == "__main__":
    unittest.main()
