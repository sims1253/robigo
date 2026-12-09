#!/usr/bin/env python3
"""Tests of scripts/rss.py's peak RSS: a program's own high-water mark, not
the measuring process's RSS at the fork (the floor that clamped binarytrees'
readings until 2026-12-02), and the refusal of a reading that is not well
above /bin/true's. Run by the perf-rt job before the bars."""
import contextlib
import ctypes
import errno
import importlib.util
import io
import json
import mmap
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("rss", os.path.join(HERE, "rss.py"))
rss = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rss)
# the real check, which tests that stub it put back
ON_OVERLAYFS = rss.on_overlayfs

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
        base = rss.peak(touch(0), dict(os.environ))[0]
        big = rss.peak(touch(64), dict(os.environ))[0]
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
        # (beside the checkout: in a container, the temporary directory may
        # be on overlayfs, which prepare() refuses)
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp, tempfile.TemporaryDirectory() as cwd:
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


class Prepare(unittest.TestCase):
    """Every measured run starts from one cache state of the program's own
    files: a run that lists what it maps, those files dropped and checked
    empty, a discarded warm-up run (Sol's identical-build control, H6 PR 2
    round 3: a fresh copy and a dropped copy of the same trees read 644 KiB
    apart)."""

    def test_the_warm_up_comes_after_the_drop_and_before_the_measured_runs(self):
        calls = []
        saved = rss.peak, rss.drop, rss.cached_pages

        def peak(cmd, env, at_exit=None):
            calls.append("list" if at_exit else "run")
            if at_exit:
                at_exit(os.getpid())
            return 1000, 0, ""
        rss.peak = peak
        rss.drop = lambda paths: calls.append(("drop", sorted(paths)))
        rss.cached_pages = lambda p: calls.append(("check", p)) or 0
        rss.on_overlayfs = lambda p: False  # (/bin/true is on the layer in a container)
        try:
            m = rss.measure(["/bin/true"], dict(os.environ), 3)
        finally:
            rss.peak, rss.drop, rss.cached_pages = saved
            rss.on_overlayfs = ON_OVERLAYFS
        exe = os.path.realpath("/bin/true")
        self.assertEqual(calls, ["list", ("drop", [exe]), ("check", exe), "run", "run", "run", "run"])
        self.assertEqual(m["runs_kib"], [1000, 1000, 1000])  # the warm-up is not one of them
        self.assertEqual(m["prepared"], [exe])

    def test_the_warm_up_waits_for_a_drop_that_empties_the_cache(self):
        calls, counts = [], iter([25, 0])
        saved = rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE

        def peak(cmd, env, at_exit=None):
            calls.append("list" if at_exit else "run")
            return 1000, 0, ""
        rss.peak, rss.DROP_PAUSE = peak, 0
        rss.drop = lambda paths: calls.append("drop")
        rss.cached_pages = lambda p: calls.append(("check", next(counts))) or calls[-1][1]
        rss.on_overlayfs = lambda p: False
        err = io.StringIO()
        try:
            with contextlib.redirect_stderr(err):
                rss.prepare(["/bin/true"], dict(os.environ), [])
        finally:
            rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE = saved
            rss.on_overlayfs = ON_OVERLAYFS
        self.assertEqual(calls, ["list", "drop", ("check", 25), "drop", ("check", 0), "run"])
        self.assertEqual(err.getvalue(), "")  # (a quick drop is no note)

    def test_own_files_are_the_executable_and_those_under_its_roots(self):
        with tempfile.TemporaryDirectory() as root:
            inside = os.path.join(root, "rt-home-db-cache", "base.rtc")
            mapped = {inside, "/usr/lib/libc.so.6", root + "-sibling/x"}
            self.assertEqual(rss.own_files("/bin/true", mapped, [root]),
                             {os.path.realpath("/bin/true"), inside})
            self.assertEqual(rss.own_files("/bin/true", mapped, []), {os.path.realpath("/bin/true")})

    def test_a_run_lists_the_files_it_maps(self):
        self.assertIn(os.path.realpath(sys.executable), rss.mapped_files(os.getpid()))

    def test_the_listing_run_reads_the_maps_at_its_exit_stop(self):
        seen = []
        rss.peak(["/bin/true"], dict(os.environ), at_exit=lambda pid: seen.append(rss.mapped_files(pid)))
        self.assertEqual(len(seen), 1)
        self.assertIn(os.path.realpath("/bin/true"), seen[0])

    def test_main_gives_each_runtime_its_own_root(self):
        roots = []
        saved = rss.measure, rss.floor_kib
        rss.measure = lambda cmd, env, runs, r=(), cold=False, direct=False: roots.append(list(r)) or {
            "median_kib": 9, "min_kib": 9, "max_kib": 9, "runs_kib": [9], "out": "", "prepared": []}
        rss.floor_kib = lambda env: 1
        saved_env = {k: os.environ.get(k) for k in ("RSCRIPT_BIN", "R_HOME_DIR")}
        try:
            with tempfile.TemporaryDirectory() as home, tempfile.TemporaryDirectory() as r_home:
                exec_dir = os.path.join(r_home, "bin", "exec")
                os.makedirs(exec_dir)
                exec_r = os.path.join(exec_dir, "R")
                shutil.copy("/bin/true", exec_r)
                os.environ.update(RSCRIPT_BIN=exec_r, R_HOME_DIR=r_home)
                status, err = run_main(["--runs", "1", "--robigo", "/bin/true", "--robigo-env",
                                        f"ROBIGO_RT_CHECKOUT={home}", __file__])
                self.assertIsNone(err)
                self.assertEqual(roots, [[os.path.join(home, ".robigo")], [r_home]])
        finally:
            rss.measure, rss.floor_kib = saved
            for k, v in saved_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    def test_drop_empties_a_files_cache_even_unsynced(self):
        with tempfile.NamedTemporaryFile(dir=os.path.dirname(HERE)) as f:  # a disk, not a tmpfs
            f.write(b"x" * (1 << 20))
            f.flush()  # written, not fsynced: drop() writes it back first
            self.assertEqual(rss.cached_pages(f.name), (1 << 20) // mmap.PAGESIZE)
            rss.drop([f.name])
            self.assertEqual(rss.cached_pages(f.name), 0)

    def test_a_file_another_process_maps_is_refused_naming_it(self):
        saved = rss.DROP_PAUSE, rss.DROP_WAIT
        rss.DROP_PAUSE, rss.DROP_WAIT = 0.01, 0.2
        try:
            with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp:
                prog = tool(tmp, "rss-test-mapped", "exit 0")
                with open(prog, "rb") as f, mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
                    m[0]  # resident and mapped here: the drop cannot take it
                    with self.assertRaises(SystemExit) as e:
                        rss.prepare([prog], dict(os.environ), [])
        finally:
            rss.DROP_PAUSE, rss.DROP_WAIT = saved
        with open("/proc/self/comm") as f:
            me = f"pid {os.getpid()} ({f.read().strip()})"
        msg = str(e.exception)
        self.assertIn(f"{os.path.realpath(prog)} (1 pages; mapped by {me}; dirty 0, writeback 0; pages in the "
                      f"256 KiB ranges at 0 KiB, of ", msg)
        # how long it waited, and the pages after each drop (the schedule
        # itself: the tests of settle() on a fake clock)
        self.assertRegex(msg, r"after \d+ drops over [0-9.]+ s \(10 0.01 s apart, then what was left of the row's "
                              r"0\.2 s: earlier drops of the row had used 0\.0 s\)")
        self.assertRegex(msg, r"pages left after each drop: \d+\.\d\d s: rss-test-mapped 1;")

    def spy_settle(self, counts):
        """settle() with drop() counted and cached_pages() reading `counts`
        one per check (the last repeated): the number of drops, and the result."""
        drops, seen = [], iter(counts)
        saved = rss.drop, rss.cached_pages
        rss.drop = lambda paths: drops.append(list(paths))
        rss.cached_pages = lambda p: next(seen, counts[-1])
        try:
            left = rss.settle(["/x"], tries=4, pause=0, wait=0)
        finally:
            rss.drop, rss.cached_pages = saved
        return len(drops), left

    def test_a_page_left_by_one_drop_is_dropped_again(self):
        # CI's perf-rt, #1111: 25 pages of a binary no process mapped stayed
        # after one drop
        self.assertEqual(self.spy_settle([25, 0]), (2, {}))

    def test_a_settled_file_is_not_dropped_again(self):
        self.assertEqual(self.spy_settle([0]), (1, {}))

    def test_the_drops_are_bounded(self):
        self.assertEqual(self.spy_settle([25]), (4, {"/x": 25}))

    def test_pages_that_stay_past_the_first_tries_get_the_longer_wait(self):
        # #1111, #1203, #1206: pages that stayed through ten drops 0.1 s
        # apart. The pauses after the first `tries` double, up to
        # DROP_PAUSE_MAX, until `wait` has passed; each check that found
        # pages is in the trail
        drops, sleeps, counts, now = [], [], iter([25, 10, 10, 4, 4, 0]), [0.0]
        saved = rss.drop, rss.cached_pages, rss.time
        rss.drop = lambda paths: drops.append(1)
        rss.cached_pages = lambda p: next(counts)

        class Clock:
            def monotonic(self):
                return now[0]

            def sleep(self, s):
                sleeps.append(s)
                now[0] += s
        rss.time = Clock()
        trail = []
        try:
            left = rss.settle(["/x"], tries=2, pause=0.5, wait=10, trail=trail)
        finally:
            rss.drop, rss.cached_pages, rss.time = saved
        self.assertEqual((left, len(drops)), ({}, 6))
        self.assertEqual(sleeps, [0.5, 1.0, 2.0, 2.0, 2.0])
        self.assertEqual(trail, [(0.0, {"/x": 25}), (0.5, {"/x": 10}), (1.5, {"/x": 10}), (3.5, {"/x": 4}),
                                 (5.5, {"/x": 4}), (7.5, {})])

    def test_the_longer_wait_counts_from_the_last_quick_try_and_never_sleeps_past_it(self):
        # `wait` is what the longer wait may spend after the `tries`-th
        # check (at 0.5 s here), and its last sleep is cut to end at the
        # bound: checks at 0, 0.5 | 1.5, then 1.5 s (not 2) to 3.0
        saved = rss.drop, rss.cached_pages, rss.time
        now = [0.0]
        rss.drop = lambda paths: None
        rss.cached_pages = lambda p: 3

        class Clock:
            def monotonic(self):
                return now[0]

            def sleep(self, s):
                now[0] += s
        rss.time = Clock()
        trail = []
        try:
            rss.settle(["/x"], tries=2, pause=0.5, wait=2.5, trail=trail)
        finally:
            rss.drop, rss.cached_pages, rss.time = saved
        self.assertEqual([at for at, _ in trail], [0.0, 0.5, 1.5, 3.0])
        # a quick phase longer than `wait` still gets the whole longer wait
        # after it: 0, 2 | 3 (not a stop at 2 s, `wait` from the first drop)
        now[0], trail = 0.0, []
        rss.drop, rss.cached_pages, rss.time = (lambda paths: None), (lambda p: 3), Clock()
        try:
            rss.settle(["/x"], tries=2, pause=2.0, wait=1.0, trail=trail)
        finally:
            rss.drop, rss.cached_pages, rss.time = saved
        self.assertEqual([at for at, _ in trail], [0.0, 2.0, 3.0])

    def test_the_longer_wait_ends_at_its_bound(self):
        saved = rss.drop, rss.cached_pages, rss.time
        now = [0.0]
        rss.drop = lambda paths: None
        rss.cached_pages = lambda p: 3

        class Clock:
            def monotonic(self):
                return now[0]

            def sleep(self, s):
                now[0] += s
        rss.time = Clock()
        trail = []
        try:
            left = rss.settle(["/x"], tries=2, pause=0.5, wait=7, trail=trail)
        finally:
            rss.drop, rss.cached_pages, rss.time = saved
        self.assertEqual(left, {"/x": 3})
        # 0, 0.5, 1.5, 3.5, 5.5, 7.5: the first check at or past 7 s is the last
        self.assertEqual([at for at, _ in trail], [0.0, 0.5, 1.5, 3.5, 5.5, 7.5])

    def test_a_drop_that_needed_the_longer_wait_is_reported_with_its_trail(self):
        saved = rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE, rss.DROP_TRIES
        counts = iter([5, 5, 2, 0])
        rss.peak = lambda cmd, env, at_exit=None: (1000, 0, "")
        rss.drop = lambda paths: None
        rss.cached_pages = lambda p: next(counts)
        rss.DROP_PAUSE, rss.DROP_TRIES = 0, 2
        rss.on_overlayfs = lambda p: False
        err = io.StringIO()
        try:
            with contextlib.redirect_stderr(err):
                rss.prepare(["/bin/true", "--x"], dict(os.environ), [])
        finally:
            rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE, rss.DROP_TRIES = saved
            rss.on_overlayfs = ON_OVERLAYFS
        # (labelled by the whole command: a program's runs differ by arguments)
        self.assertRegex(err.getvalue(), r"^rss\.py: note: /bin/true --x: 1 drop\(s\) of its own files needed the "
                                         r"longer wait, [0-9.]+ s in it \(the row's drops spent [0-9.]+ s of its 30 "
                                         r"s\); the slowest took 4 drops over [0-9.]+ s, "
                                         r"pages left after each: [0-9.]+ s: true 5; [0-9.]+ s: true 5; "
                                         r"[0-9.]+ s: true 2; [0-9.]+ s: none\n$")

    def test_a_process_mapping_a_file_is_named(self):
        with tempfile.NamedTemporaryFile() as f:
            f.write(b"x")
            f.flush()
            self.assertEqual([m for m in rss.mappers(f.name) if m.startswith(f"pid {os.getpid()} ")], [])
            with mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ):
                self.assertIn(f"pid {os.getpid()} ", " ".join(rss.mappers(f.name)) + " ")


def overlay_dir():
    """A writable directory on an overlayfs (a container's layer: perf-rt's
    image has one), or None."""
    for d in (tempfile.gettempdir(), "/tmp", "/var/tmp", "/root"):
        try:
            if os.access(d, os.W_OK) and rss.on_overlayfs(d):
                return d
        except OSError:
            continue
    return None


class Overlay(unittest.TestCase):
    """cachestat(2) counts no page of a file on overlayfs (it reads the
    overlay's inode, the pages are the backing file's): Sol, H6-4 round 1,
    held a page of base.rtc mapped under /tmp/rt-startup-trees-* in
    perf-rt's image, and prepare() went on to the warm-up. CI's perf-rt sets
    ROBIGO_TEST_OVERLAY=1, so these run there rather than skip."""

    def setUp(self):
        self.dir = overlay_dir()
        if self.dir is None:
            msg = "no writable overlayfs here (perf-rt's image has one: run there)"
            if os.environ.get("ROBIGO_TEST_OVERLAY") == "1":
                self.fail(msg + ", but ROBIGO_TEST_OVERLAY=1 requires it")
            self.skipTest(msg)

    def test_a_held_mapping_on_overlayfs_is_refused(self):
        with tempfile.TemporaryDirectory(dir=self.dir) as tmp:
            prog = tool(tmp, "rss-test-overlay", "exit 0")
            with open(prog, "rb") as f, mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
                m[0]
                with self.assertRaises(SystemExit) as e:
                    rss.prepare([prog], dict(os.environ), [])
        self.assertIn("overlayfs", str(e.exception))
        self.assertIn(os.path.realpath(prog), str(e.exception))

    def test_a_file_on_overlayfs_is_refused_unheld_too(self):
        with tempfile.TemporaryDirectory(dir=self.dir) as tmp:
            prog = tool(tmp, "rss-test-overlay", "exit 0")
            with self.assertRaises(SystemExit) as e:
                rss.prepare([prog], dict(os.environ), [])
        self.assertIn("overlayfs", str(e.exception))

    def test_a_held_page_on_overlayfs_is_counted(self):
        # mincore sees it through the mapping where cachestat counts 0
        with tempfile.TemporaryDirectory(dir=self.dir) as tmp:
            path = os.path.join(tmp, "f")
            with open(path, "wb") as f:
                f.write(b"x" * mmap.PAGESIZE)
            with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
                m[0]
                rss.drop([path])
                self.assertEqual(rss.cached_pages(path), 1)


class Syscalls(unittest.TestCase):
    def test_a_failed_cachestat_aborts(self):
        for err in (errno.ENOSYS, errno.EPERM):
            real = rss._libc

            class Failing:
                def syscall(self, *a):
                    ctypes.set_errno(err)
                    return -1

                def __getattr__(self, name):
                    return getattr(real, name)
            rss._libc = Failing()
            try:
                with tempfile.NamedTemporaryFile(dir=os.path.dirname(HERE)) as f:
                    with self.assertRaises(OSError) as e:
                        rss.settle([f.name], tries=3, pause=0, wait=0)
            finally:
                rss._libc = real
            self.assertEqual(e.exception.errno, err)

    def test_pages_only_cachestat_counts_are_resident(self):
        # a read in flight: cachestat counts its pages, mincore none; the
        # larger count decides, so settle() reports the file
        real, real_mincore = rss._libc, rss._mincore_pages

        class InFlight:
            def syscall(self, num, fd, rng, got, flags):
                got._obj.nr_cache = 512
                return 0

            def __getattr__(self, name):
                return getattr(real, name)
        rss._libc, rss._mincore_pages = InFlight(), lambda fd, path: 0
        saved_drop = rss.drop
        rss.drop = lambda paths: None
        try:
            with tempfile.NamedTemporaryFile(dir=os.path.dirname(HERE)) as f:
                self.assertEqual(rss.cached_pages(f.name), 512)
                self.assertEqual(rss.settle([f.name], tries=2, pause=0, wait=0), {f.name: 512})
        finally:
            rss._libc, rss._mincore_pages, rss.drop = real, real_mincore, saved_drop

    def test_the_drops_are_pause_apart(self):
        sleeps, counts = [], iter([25, 25, 0])
        saved = rss.drop, rss.cached_pages, time.sleep
        rss.drop = lambda paths: None
        rss.cached_pages = lambda p: next(counts)
        time.sleep = sleeps.append
        try:
            left = rss.settle(["/x"], tries=5, pause=0.3)
        finally:
            rss.drop, rss.cached_pages, time.sleep = saved
        self.assertEqual((left, sleeps), ({}, [0.3, 0.3]))


class Mappers(unittest.TestCase):
    def test_a_mapping_through_a_hard_link_is_named(self):
        me = f"pid {os.getpid()} "
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp:
            path, link = os.path.join(tmp, "f"), os.path.join(tmp, "link")
            with open(path, "wb") as f:
                f.write(b"x")
            os.link(path, link)
            self.assertFalse([m for m in rss.mappers(path) if m.startswith(me)])
            with open(link, "rb") as f, mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ):
                self.assertTrue([m for m in rss.mappers(path) if m.startswith(me)])

    def test_a_path_that_is_not_utf8_is_read(self):
        me = f"pid {os.getpid()} "
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp:
            odd = os.path.join(os.fsencode(tmp), b"\xff-not-utf8")
            with open(odd, "wb") as f:
                f.write(b"x")
            with open(odd, "rb") as f, mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ):
                self.assertTrue([m for m in rss.mappers(odd) if m.startswith(me)])
                self.assertIn(os.path.realpath(os.fsdecode(odd)), rss.mapped_files(os.getpid()))

    def test_nothing_found_is_said_so(self):
        saved = rss.settle, rss.mappers, rss.on_overlayfs, rss.peak
        rss.settle = lambda own, trail, wait=None, tries=None: trail.append((0.0, {own[0]: 3})) or {own[0]: 3}
        rss.mappers = lambda p: []
        rss.on_overlayfs = lambda p: False
        rss.peak = lambda cmd, env, at_exit=None: (1000, 0, "")
        try:
            with self.assertRaises(SystemExit) as e:
                rss.prepare(["/bin/true"], dict(os.environ), [])
        finally:
            rss.settle, rss.mappers, rss.on_overlayfs, rss.peak = saved
        self.assertIn("(3 pages; no visible mapping found; ", str(e.exception))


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
        # /bin/true as the "robigo" binary: it peaks at the floor itself (a
        # private copy, which no other process maps: prepare() drops it)
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp:
            true = os.path.join(tmp, "true")
            shutil.copy("/bin/true", true)
            _, err = run_main(["--no-r", "--runs", "1", "--robigo", true, __file__])
        self.assertIsNotNone(err)
        self.assertIn("floor", str(err))


class ColdAndLaunchers(unittest.TestCase):
    """#1105: cold samples (drop and verify before every measured run, no
    warm-up), direct GNU R entry point check (refuse Rscript / bin/R shell
    wrappers), and shared R libraries under R_HOME vs ambient system libs."""

    def test_cold_measure_drops_before_every_run_with_no_warmup(self):
        calls = []
        saved = rss.peak, rss.drop, rss.cached_pages

        def peak(cmd, env, at_exit=None):
            calls.append("list" if at_exit else "run")
            if at_exit:
                at_exit(os.getpid())
            return 1000, 0, ""

        rss.peak = peak
        rss.drop = lambda paths: calls.append(("drop", sorted(paths)))
        rss.cached_pages = lambda p: calls.append(("check", p)) or 0
        rss.on_overlayfs = lambda p: False
        try:
            m = rss.measure(["/bin/true"], dict(os.environ), 3, cold=True)
        finally:
            rss.peak, rss.drop, rss.cached_pages = saved
            rss.on_overlayfs = ON_OVERLAYFS
        exe = os.path.realpath("/bin/true")
        self.assertEqual(calls, [
            "list", ("drop", [exe]), ("check", exe), "run",
            ("drop", [exe]), ("check", exe), "run",
            ("drop", [exe]), ("check", exe), "run",
        ])
        self.assertEqual(m["runs_kib"], [1000, 1000, 1000])
        self.assertEqual(m["method"], rss.RSS_METHOD_COLD)

    # #1225's verify path (drop_and_verify(), cold runs, the direct check)
    # with settle()'s longer wait, trail, and the row's DropBudget (#1111)
    def _counting(self, counts, tries=2, pause=0, wait=None, clock=False):
        """drop() a no-op and cached_pages() reading `counts`; with `clock`,
        time on a fake clock that sleeps move (returns its `now`)."""
        saved = (rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE, rss.DROP_TRIES, rss.DROP_WAIT,
                 rss.DROP_PAUSE_MAX, rss.time)
        it = iter(counts)
        rss.drop = lambda paths: None
        rss.cached_pages = lambda p: next(it)
        rss.DROP_PAUSE, rss.DROP_TRIES, rss.DROP_PAUSE_MAX = pause, tries, 2.0
        if wait is not None:
            rss.DROP_WAIT = wait
        rss.on_overlayfs = lambda p: False
        rss.peak = lambda cmd, env, at_exit=None: (at_exit and at_exit(os.getpid()), (1000, 0, ""))[1]
        now = [0.0]
        if clock:
            class Clock:
                def monotonic(self):
                    return now[0]

                def sleep(self, s):
                    now[0] += s
            rss.time = Clock()

        def restore():
            (rss.peak, rss.drop, rss.cached_pages, rss.DROP_PAUSE, rss.DROP_TRIES, rss.DROP_WAIT,
             rss.DROP_PAUSE_MAX, rss.time) = saved
            rss.on_overlayfs = ON_OVERLAYFS
        self.addCleanup(restore)
        return now

    def test_a_cold_runs_slow_drop_is_noted_with_its_trail(self):
        # prepare's drop empties at once; the drop before the second run
        # needs the longer wait: the row's note names the program
        self._counting([0, 5, 5, 0])
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            m = rss.measure(["/bin/true"], dict(os.environ), 2, cold=True)
        self.assertEqual(m["runs_kib"], [1000, 1000])
        self.assertRegex(err.getvalue(), r"^rss\.py: note: /bin/true: 1 drop\(s\) of its own files needed the longer "
                                         r"wait, [0-9.]+ s in it \(the row's drops spent [0-9.]+ s of its 30 s\); "
                                         r"the slowest took 3 drops over [0-9.]+ s, "
                                         r"pages left after each: [0-9.]+ s: true 5; [0-9.]+ s: true 5; "
                                         r"[0-9.]+ s: none\n$")

    def test_one_note_for_two_slow_drops_of_a_row(self):
        # a slow prepare and a slow re-drop: one note, the count, the total,
        # and the slowest drop's trail (a log of identical notes hides the one
        # that matters)
        self._counting([4, 4, 4, 4, 0, 6, 6, 0], pause=0.5, wait=30, clock=True)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rss.measure(["/bin/true", "--x"], dict(os.environ), 2, cold=True)
        notes = err.getvalue().splitlines()
        self.assertEqual(len(notes), 1)
        # prepare: checks at 0, 0.5 | 1.5, 3.5, 5.5 (5.0 s past the first two);
        # the re-drop: 0, 0.5 | 1.5 (1.0 s): 6.0 s in the longer wait, both
        # drops' (no refusal: the row's total is the same 6.0 of its 30), the
        # slowest the first
        self.assertEqual(notes[0], "rss.py: note: /bin/true --x: 2 drop(s) of its own files needed the longer "
                                   "wait, 6.0 s in it (the row's drops spent 6.0 s of its 30 s); the slowest took "
                                   "5 drops over 5.5 s, pages left after each: 0.00 s: true 4; 0.50 s: true 4; "
                                   "1.50 s: true 4; 3.50 s: true 4; 5.50 s: none")

    def test_a_rows_second_slow_drop_is_refused_by_what_is_left(self):
        # the row's 10 s: prepare's drop spends 7.0 of them (0, 0.5 | 1.5,
        # 3.5, 5.5, 7.5); the re-drop has 3.0 left (0, 0.5 | 1.5, 3.5) and
        # is refused, saying what the earlier drops used
        self._counting([5, 5, 5, 5, 5, 0] + [5] * 4, pause=0.5, wait=10, clock=True)
        rss_cache_detail, rss.cache_detail = rss.cache_detail, lambda p: "detail"
        self.addCleanup(setattr, rss, "cache_detail", rss_cache_detail)
        err = io.StringIO()
        with self.assertRaises(SystemExit) as e, contextlib.redirect_stderr(err):
            rss.measure(["/bin/true"], dict(os.environ), 2, cold=True)
        # the row's note still comes out: the drop that emptied in the longer
        # wait is the data the refusal alone would lose. Its 7.0 s are its
        # own; the 10.0 s spent include the refused drop's 3.0
        self.assertEqual(err.getvalue(), "rss.py: note: /bin/true: 1 drop(s) of its own files needed the longer "
                                         "wait, 7.0 s in it (the row's drops spent 10.0 s of its 10 s); the slowest "
                                         "took 6 drops over 7.5 s, pages "
                                         "left after each: 0.00 s: true 5; 0.50 s: true 5; 1.50 s: true 5; 3.50 s: "
                                         "true 5; 5.50 s: true 5; 7.50 s: none\n")
        self.assertRegex(str(e.exception), r"^rss\.py: /bin/true: these files keep pages in the page cache after 4 "
                                           r"drops over "
                                           r"3\.5 s \(2 0\.5 s apart, then what was left of the row's 10 s: earlier "
                                           r"drops of the row had used 7\.0 s\), .*; detail\); pages left after each "
                                           r"drop: 0\.00 s: true 5; 0\.50 s: true 5; 1\.50 s: true 5; 3\.50 s: true 5$")

    def test_a_new_row_gets_a_whole_budget(self):
        # two rows of 10 s each, measured one after the other in a process
        # (as rt-startup.py's starts are): the first spends 7.0 s, and the
        # second's 9.0 s drop still fits its own 10 s
        self._counting([5, 5, 5, 5, 5, 0] + [5, 5, 5, 5, 5, 5, 0], pause=0.5, wait=10, clock=True)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rss.measure(["/bin/true"], dict(os.environ), 1, cold=True)
            rss.measure(["/bin/true"], dict(os.environ), 1, cold=True)
        notes = err.getvalue().splitlines()
        self.assertEqual([n.split(";")[0] for n in notes], [
            "rss.py: note: /bin/true: 1 drop(s) of its own files needed the longer wait, 7.0 s in it (the row's "
            "drops spent 7.0 s of its 10 s)",
            "rss.py: note: /bin/true: 1 drop(s) of its own files needed the longer wait, 9.0 s in it (the row's "
            "drops spent 9.0 s of its 10 s)"])

    def test_a_cold_run_whose_pages_stay_is_refused_with_the_trail(self):
        self._counting([0, 3, 3, 3, 3], wait=0)
        rss_cache_detail, rss.cache_detail = rss.cache_detail, lambda p: "detail"
        self.addCleanup(setattr, rss, "cache_detail", rss_cache_detail)
        with self.assertRaises(SystemExit) as e:
            rss.measure(["/bin/true"], dict(os.environ), 2, cold=True)
        self.assertRegex(str(e.exception), r"^rss\.py: /bin/true: these files keep pages in the page cache after 2 "
                                           r"drops over "
                                           r"[0-9.]+ s \(2 0 s apart, then what was left of the row's 0 s: earlier "
                                           r"drops of the row had used 0\.0 s\), .*; detail\); pages left after each "
                                           r"drop: [0-9.]+ s: true 3; [0-9.]+ s: true 3$")

    def test_a_direct_prepare_keeps_its_exit_check_through_the_longer_wait(self):
        # main's at_exit=inspect_exit reads the listing run's executable; the
        # longer wait then empties the cache, noted, and the run is measured
        sleeper = subprocess.Popen(["/bin/sleep", "30"])
        self.addCleanup(sleeper.wait)
        self.addCleanup(sleeper.kill)
        self._counting([4, 4, 0])
        calls = []

        def peak(cmd, env, at_exit=None):
            calls.append("list" if at_exit else "run")
            if at_exit:
                at_exit(sleeper.pid)
            return 1000, 0, ""
        rss.peak = peak
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            own = rss.prepare(["/bin/sleep"], dict(os.environ), [], direct=True)
        self.assertIn(os.path.realpath("/bin/sleep"), own)
        self.assertEqual(calls, ["list", "run"])
        self.assertRegex(err.getvalue(), r"^rss\.py: note: /bin/sleep: 1 drop\(s\) of its own files needed the longer")

    def test_a_drop_without_a_budget_notes_the_program(self):
        # (a caller that passes no budget gets one of its own, and its note)
        self._counting([2, 2, 0])
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rss.drop_and_verify([os.path.realpath("/bin/true")])
        self.assertRegex(err.getvalue(), r"^rss\.py: note: the program: 1 drop\(s\) of its own files needed the longer")

    def test_main_cold_records_cold_method_in_json(self):
        seen_cold = []
        saved = rss.measure, rss.floor_kib
        rss.measure = lambda cmd, env, runs, r=(), cold=False, direct=False: seen_cold.append(cold) or {
            "median_kib": 50_000, "min_kib": 50_000, "max_kib": 50_000,
            "runs_kib": [50_000], "out": "", "prepared": [], "method": rss.RSS_METHOD_COLD if cold else rss.RSS_METHOD}
        rss.floor_kib = lambda env: 1_000
        try:
            with tempfile.TemporaryDirectory() as tmp:
                out = os.path.join(tmp, "cold.json")
                status, err = run_main(["--no-r", "--cold", "--runs", "1", "--robigo", "/bin/true",
                                        "--json", out, __file__])
                self.assertIsNone(err)
                self.assertEqual(status, 0)
                with open(out) as f:
                    meta = json.load(f)["meta"]
        finally:
            rss.measure, rss.floor_kib = saved
        self.assertEqual(seen_cold, [True])
        self.assertEqual(meta["rss_method"], rss.RSS_METHOD_COLD)

    def test_direct_gnur_refuses_rscript_and_shell_wrapper(self):
        with tempfile.TemporaryDirectory() as tmp:
            rscript = os.path.join(tmp, "Rscript")
            shutil.copy("/bin/true", rscript)
            with self.assertRaises(SystemExit) as e:
                rss.check_direct_gnur(rscript)
            self.assertIn("exec/R", str(e.exception))

            # symlink alias pointing to Rscript must also be refused
            alias = os.path.join(tmp, "r-bench")
            os.symlink(rscript, alias)
            with self.assertRaises(SystemExit) as e_alias:
                rss.check_direct_gnur(alias)
            self.assertIn("exec/R", str(e_alias.exception))

            # Rscript in the middle of a symlink chain must also be refused
            real_launcher = os.path.join(tmp, "r-script.real")
            shutil.copy("/bin/true", real_launcher)
            mid_dir = os.path.join(tmp, "chain")
            os.mkdir(mid_dir)
            mid_rscript = os.path.join(mid_dir, "Rscript")
            os.symlink(real_launcher, mid_rscript)
            chain_alias = os.path.join(mid_dir, "r-bench")
            os.symlink(mid_rscript, chain_alias)
            with self.assertRaises(SystemExit) as e_chain:
                rss.check_direct_gnur(chain_alias)
            self.assertIn("exec/R", str(e_chain.exception))

            wrapper = tool(tmp, "R", "exec /usr/lib/R/bin/exec/R \"$@\"")
            with self.assertRaises(SystemExit) as e2:
                rss.check_direct_gnur(wrapper)
            self.assertIn("exec/R", str(e2.exception))

            # direct ELF binary passes
            direct = os.path.join(tmp, "R_elf")
            shutil.copy("/bin/true", direct)
            rss.check_direct_gnur(direct)

            # renamed copy of a launcher refused when R_HOME/bin/exec/R exists
            r_home = os.path.join(tmp, "rhome")
            exec_dir = os.path.join(r_home, "bin", "exec")
            os.makedirs(exec_dir)
            exec_r = os.path.join(exec_dir, "R")
            shutil.copy("/bin/true", exec_r)
            renamed = os.path.join(tmp, "r-bench")
            shutil.copy("/bin/true", renamed)
            with self.assertRaises(SystemExit) as e_ren:
                rss.check_direct_gnur(renamed, r_home)
            self.assertIn("exec/R", str(e_ren.exception))
            rss.check_direct_gnur(exec_r, r_home)

            # split R_HOME without bin/exec/R must also be refused
            empty_r_home = os.path.join(tmp, "empty-rhome")
            os.mkdir(empty_r_home)
            with self.assertRaises(SystemExit) as e_empty:
                rss.check_direct_gnur(renamed, empty_r_home)
            self.assertIn("exec/R", str(e_empty.exception))

    def test_prepare_direct_refuses_binary_that_execs_another(self):
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as tmp:
            launcher = tool(tmp, "r-bench-wrapper", "exec /bin/true")
            with self.assertRaises(SystemExit) as e:
                rss.prepare([launcher], dict(os.environ), [tmp], direct=True)
            self.assertIn("exec'd", str(e.exception))

    def test_cold_evicts_transient_root_file_unmapped_before_exit(self):
        # A file under `roots` loaded and unloaded before exit (not in
        # /proc/PID/maps at exit) still holds cached pages and must be evicted
        # and verified empty before a cold run.
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as root:
            lib_dir = os.path.join(root, "library", "stats", "libs")
            os.makedirs(lib_dir)
            transient = os.path.join(lib_dir, "stats.so")
            with open(transient, "wb") as f:
                f.write(b"x" * (64 << 10))
            # Fault pages into the page cache, then close (not mapped at exit)
            with open(transient, "rb") as f:
                _ = f.read()
            self.assertGreater(rss.cached_pages(transient), 0)
            exe = os.path.join(root, "fake-bin")
            shutil.copy("/bin/true", exe)
            m = rss.measure([exe], dict(os.environ), 2, roots=[root], cold=True)
            self.assertIn(os.path.realpath(transient), m["prepared"])
            self.assertEqual(rss.cached_pages(transient), 0)

    def test_cold_refuses_unlistable_directory_under_root(self):
        if os.geteuid() == 0:
            self.skipTest("root can list chmod 0o111 directories")
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as root:
            hidden = os.path.join(root, "hidden")
            os.mkdir(hidden)
            os.chmod(hidden, 0o111)
            try:
                with self.assertRaises(SystemExit) as e:
                    rss.cached_under_roots([root])
                self.assertIn("cannot scan", str(e.exception))
            finally:
                os.chmod(hidden, 0o700)

        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as ext_lib, \
                tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as r_home:
            os.symlink(ext_lib, os.path.join(r_home, "lib"))
            os.chmod(ext_lib, 0o111)
            try:
                with self.assertRaises(SystemExit) as e:
                    rss.cached_under_roots([r_home])
                self.assertIn("cannot scan", str(e.exception))
            finally:
                os.chmod(ext_lib, 0o700)

    def test_warm_prepare_does_not_fail_on_unrelated_mapped_file_under_root(self):
        # Warm preparation only drops files the measured run itself mapped, so
        # an unrelated file mapped by another process under the root does not
        # break warm measurements.
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as root:
            unrelated = os.path.join(root, "unrelated.bin")
            with open(unrelated, "wb") as f:
                f.write(b"z" * (64 << 10))
            with open(unrelated, "rb") as f:
                mm = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
                try:
                    _ = mm[0]
                    exe = os.path.join(root, "fake-bin")
                    shutil.copy("/bin/true", exe)
                    prepared = rss.prepare([exe], dict(os.environ), [root], warmup=True)
                    self.assertNotIn(os.path.realpath(unrelated), prepared)
                finally:
                    mm.close()

    def test_own_files_includes_r_home_shared_libs_and_leaves_system_libs_ambient(self):
        with tempfile.TemporaryDirectory() as r_home:
            exe = os.path.join(r_home, "bin", "exec", "R")
            lib_r = os.path.join(r_home, "lib", "libR.so")
            lib_blas = os.path.join(r_home, "lib", "libRblas.so")
            mapped = {exe, lib_r, lib_blas, "/usr/lib/x86_64-linux-gnu/libc.so.6", "/lib/x86_64-linux-gnu/libm.so.6"}
            got = rss.own_files(exe, mapped, [r_home])
            self.assertEqual(got, {os.path.realpath(exe), os.path.realpath(lib_r), os.path.realpath(lib_blas)})

    def test_symlinked_lib_r_outside_r_home_is_evicted_and_verified(self):
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as ext, \
                tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as r_home:
            ext_lib = os.path.join(ext, "libR.so")
            with open(ext_lib, "wb") as f:
                f.write(b"r" * (64 << 10))
            lib_dir = os.path.join(r_home, "lib")
            os.makedirs(lib_dir)
            os.symlink(ext_lib, os.path.join(lib_dir, "libR.so"))
            # own_files includes the resolved target when mapped
            exe = os.path.join(r_home, "bin", "exec", "R")
            got = rss.own_files(exe, {os.path.realpath(ext_lib), "/usr/lib/libc.so.6"}, [r_home])
            self.assertEqual(got, {os.path.realpath(exe), os.path.realpath(ext_lib)})
            # cold measure evicts and verifies the symlinked libR.so target
            with open(ext_lib, "rb") as f:
                _ = f.read()
            self.assertGreater(rss.cached_pages(ext_lib), 0)
            fake = os.path.join(r_home, "fake-bin")
            shutil.copy("/bin/true", fake)
            m = rss.measure([fake], dict(os.environ), 2, roots=[r_home], cold=True)
            self.assertIn(os.path.realpath(ext_lib), m["prepared"])
            self.assertEqual(rss.cached_pages(ext_lib), 0)

    def test_symlinked_lib_dir_includes_lib_r_and_keeps_system_libc_ambient(self):
        with tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as ext_lib_dir, \
                tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as sys_lib_dir, \
                tempfile.TemporaryDirectory(dir=os.path.dirname(HERE)) as r_home:
            ext_lib_r = os.path.join(ext_lib_dir, "libR.so")
            with open(ext_lib_r, "wb") as f:
                f.write(b"r" * (64 << 10))
            sys_libc = os.path.join(sys_lib_dir, "libc.so.6")
            with open(sys_libc, "wb") as f:
                f.write(b"c" * (64 << 10))
            os.symlink(sys_libc, os.path.join(ext_lib_dir, "libc.so.6"))
            # R_HOME/lib itself is a symlink to ext_lib_dir
            os.symlink(ext_lib_dir, os.path.join(r_home, "lib"))
            exe = os.path.join(r_home, "bin", "exec", "R")
            mapped = {os.path.realpath(ext_lib_r), os.path.realpath(sys_libc)}
            got = rss.own_files(exe, mapped, [r_home])
            self.assertIn(os.path.realpath(ext_lib_r), got)
            self.assertNotIn(os.path.realpath(sys_libc), got)
            # Cold scan evicts libR.so but never touches external libc.so.6
            with open(ext_lib_r, "rb") as f:
                _ = f.read()
            with open(sys_libc, "rb") as f:
                _ = f.read()
            self.assertGreater(rss.cached_pages(ext_lib_r), 0)
            self.assertGreater(rss.cached_pages(sys_libc), 0)
            fake = os.path.join(r_home, "fake-bin")
            shutil.copy("/bin/true", fake)
            m = rss.measure([fake], dict(os.environ), 2, roots=[r_home], cold=True)
            self.assertIn(os.path.realpath(ext_lib_r), m["prepared"])
            self.assertNotIn(os.path.realpath(sys_libc), m["prepared"])
            self.assertEqual(rss.cached_pages(ext_lib_r), 0)
            self.assertGreater(rss.cached_pages(sys_libc), 0)


if __name__ == "__main__":
    unittest.main()
