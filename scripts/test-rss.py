#!/usr/bin/env python3
"""Tests of scripts/rss.py's peak RSS: a program's own high-water mark, not
the measuring process's RSS at the fork (the floor that clamped binarytrees'
readings until 2026-12-02), and the refusal of a reading that is not well
above /bin/true's. Run by the perf-rt job before the bars."""
import contextlib
import importlib.util
import io
import os
import sys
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
        argv = sys.argv
        sys.argv = ["rss.py", "--no-r", "--runs", "1", "--robigo", "/bin/true", __file__]
        try:
            with self.assertRaises(SystemExit) as e, contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                rss.main()
        finally:
            sys.argv = argv
        self.assertIn("floor", str(e.exception))


if __name__ == "__main__":
    unittest.main()
