#!/usr/bin/env python3
"""Tests of scripts/rss.py's peak RSS: a program's own high-water mark, not
the measuring process's RSS at the fork (the floor that clamped binarytrees'
readings until 2026-12-02), and the refusal of a reading that is not well
above /bin/true's. Run by the perf-rt job before the bars."""
import contextlib
import ctypes
import importlib.util
import io
import json
import mmap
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
        self.assertIn("echo is not on the measured process's PATH (/nonexistent)", str(e.exception))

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

    def test_each_run_evicts_the_executable_it_runs_first(self):
        # (its file pages then come from the exec's faults, not from how an
        # earlier reader filled the page cache)
        order = []
        real = rss.rt_startup()

        def memory(cmd, *args, **kw):
            order.append(("run", cmd[0]))
            return real.memory(cmd, *args, **kw)
        saved = rss.rt_startup, rss.evict
        rss.rt_startup = lambda: types.SimpleNamespace(memory=memory)
        rss.evict = lambda path: (order.append(("evict", path)), saved[1](path))
        try:
            rss.peak(["true"], dict(os.environ, PATH="/bin"))
        finally:
            rss.rt_startup, rss.evict = saved
        self.assertEqual(order, [("evict", "/bin/true"), ("run", "/bin/true")])

    def test_evict_drops_a_files_cached_pages(self):
        with tempfile.NamedTemporaryFile(dir=os.path.dirname(HERE)) as f:  # a disk, not a tmpfs
            f.write(b"x" * (1 << 20))
            f.flush()
            os.fsync(f.fileno())  # clean pages: only those can be dropped
            self.assertEqual(cached_pages(f.name), 256)
            rss.evict(f.name)
            self.assertEqual(cached_pages(f.name), 0)



def cached_pages(path):
    """How many of `path`'s 4 KiB pages the page cache holds (mincore(2))."""
    libc = ctypes.CDLL(None, use_errno=True)
    libc.mmap.restype = ctypes.c_void_p
    libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
    libc.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    libc.mincore.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p]
    size = os.path.getsize(path)
    fd = os.open(path, os.O_RDONLY)
    try:
        addr = libc.mmap(None, size, mmap.PROT_READ, mmap.MAP_SHARED, fd, 0)
        if addr in (None, ctypes.c_void_p(-1).value):
            raise OSError(ctypes.get_errno(), "mmap")
        try:
            vec = ctypes.create_string_buffer((size + 4095) // 4096)
            if libc.mincore(addr, size, vec):
                raise OSError(ctypes.get_errno(), "mincore")
            return sum(b & 1 for b in vec.raw)
        finally:
            libc.munmap(addr, size)
    finally:
        os.close(fd)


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
