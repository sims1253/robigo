#!/usr/bin/env python3
"""scripts/package-suite.py's scoring and its history record, without R.

The rules that decide what counts as compatible live here: a block nobody
ran must not pass, a skip must not improve the score, and a partial run must
not look like a smaller denominator.
"""
import argparse
import importlib.util
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


suite = load("package_suite", "package-suite.py")
history = load("history", "history.py")


def block(test="t", n=1, passed=1, fail=0, error=0, skip=0, warn=0, reasons=(), msg=None, open_=False):
    return {"test": test, "n": n, "pass": passed, "fail": fail, "error": error, "skip": skip, "warn": warn,
            "reasons": list(reasons), "msg": msg, "open": open_}


def recorded(file="test-a", unstable=False, **kw):
    b = block(**kw)
    return {suite.block_id(file, b): {"id": suite.block_id(file, b), "file": file, "test": b["test"], "n": b["n"],
                                      "outcome": suite.outcome(b), "unstable": unstable}}


def state(exp, got):
    rows, _ = suite.compare(exp, {}, got)
    return next(iter(rows.values()))


class Compare(unittest.TestCase):
    def test_same_outcome_matches(self):
        r = state(recorded(), {"test-a": ("done", 1, [block()], None)})
        self.assertEqual(r["state"], "match")
        self.assertTrue(r["scored"])

    def test_extra_warning_differs(self):
        self.assertEqual(state(recorded(), {"test-a": ("done", 1, [block(warn=1)], None)})["state"], "differ")

    def test_fewer_expectations_differ(self):
        self.assertEqual(state(recorded(passed=3), {"test-a": ("done", 1, [block(passed=2)], None)})["state"], "differ")

    def test_robigo_skip_of_a_block_gnu_ran_differs(self):
        r = state(recorded(), {"test-a": ("done", 1, [block(passed=0, skip=1, reasons=["x"])], None)})
        self.assertEqual(r["state"], "differ")
        self.assertTrue(r["scored"])

    def test_gnu_failure_is_not_scored(self):
        self.assertFalse(state(recorded(fail=1), {"test-a": ("done", 1, [block(fail=1)], None)})["scored"])

    def test_skipped_by_both_is_not_scored(self):
        b = {"passed": 0, "skip": 1, "reasons": ["x"]}
        self.assertFalse(state(recorded(**b), {"test-a": ("done", 1, [block(**b)], None)})["scored"])

    def test_unstable_is_not_scored(self):
        self.assertFalse(state(recorded(unstable=True), {"test-a": ("done", 1, [block()], None)})["scored"])

    def test_missing_block_is_not_run(self):
        r = state(recorded(), {"test-a": ("timeout", 60, [], None)})
        self.assertEqual(r["state"], "notrun")
        self.assertTrue(r["scored"])

    def test_interrupted_block_does_not_match(self):
        r = state(recorded(), {"test-a": ("crash", 1, [block(open_=True)], None)})
        self.assertEqual(r["state"], "interrupted")

    def test_file_never_started(self):
        self.assertEqual(state(recorded(), {})["state"], "notrun")


class Green(unittest.TestCase):
    ROW = {"version": "1.0"}

    def summary(self, exp, got):
        files = {"test-a": {"file": "test-a", "seconds": 1, "status": "done", "stable": True}}
        return suite.summarize("p", self.ROW, exp, files, got)[0]

    def test_all_matching_is_green(self):
        self.assertTrue(self.summary(recorded(), {"test-a": ("done", 1, [block()], None)})["green"])

    def test_a_crashed_file_is_not_green(self):
        self.assertFalse(self.summary(recorded(), {"test-a": ("crash", 1, [block()], None)})["green"])

    def test_nothing_scored_is_not_green(self):
        exp = recorded(passed=0, skip=1, reasons=["x"])
        self.assertFalse(self.summary(exp, {"test-a": ("done", 1, [block(passed=0, skip=1, reasons=["x"])], None)})["green"])

    def test_diverging_from_a_skip_is_not_green(self):
        exp = {**recorded(), **recorded(test="s", passed=0, skip=1, reasons=["x"])}
        got = {"test-a": ("done", 1, [block(), block(test="s", passed=0, error=1, msg="boom")], None)}
        s = self.summary(exp, got)
        self.assertEqual(s["skip_diverged"], 1)
        self.assertFalse(s["green"])

    def test_an_extra_block_is_not_green(self):
        got = {"test-a": ("done", 1, [block(), block(test="(outside any test)", passed=0, error=1, msg="x")], None)}
        self.assertFalse(self.summary(recorded(), got)["green"])

    def test_mostly_skipped_is_not_green(self):
        exp = recorded()
        for i in range(9):
            exp.update(recorded(test=f"s{i}", passed=0, skip=1, reasons=["x"]))
        got = {"test-a": ("done", 1, [block()] + [block(test=f"s{i}", passed=0, skip=1, reasons=["x"]) for i in range(9)],
                          None)}
        self.assertFalse(self.summary(exp, got)["green"])


class OwnSkips(unittest.TestCase):
    """Skips the package's own code always takes leave the floor's denominator."""
    ROW = {"version": "1.0"}

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.path, suite.OWN_SKIPS = suite.OWN_SKIPS, os.path.join(self.dir.name, "own-skips.tsv")
        with open(suite.OWN_SKIPS, "w") as f:
            f.write("# a comment\npackage\tversion\treason\n# why\np\t1.0\tReason: never\nq\t1.0\tReason: other\n"
                    "p\t0.9\tReason: old\n")

    def tearDown(self):
        suite.OWN_SKIPS = self.path
        self.dir.cleanup()

    def mostly_skipped(self, reasons, got_skip=True, unstable=False):
        exp, got = recorded(), [block()]
        for i in range(9):
            exp.update(recorded(test=f"s{i}", passed=0, skip=1, reasons=reasons, unstable=unstable))
            got.append(block(test=f"s{i}", passed=0, skip=1, reasons=reasons) if got_skip else
                       block(test=f"s{i}", passed=0, error=1, msg="boom"))
        files = {"test-a": {"file": "test-a", "seconds": 1, "status": "done", "stable": True}}
        return suite.summarize("p", self.ROW, exp, files, {"test-a": ("done", 1, got, None)})[0]

    def test_reasons_of_this_package_and_version(self):
        self.assertEqual(suite.own_skips("p", "1.0"), {"Reason: never"})
        self.assertEqual(suite.own_skips("p", "0.9"), {"Reason: old"})
        self.assertEqual(suite.own_skips("r", "1.0"), set())

    def test_an_own_skip_leaves_the_floor(self):
        s = self.mostly_skipped(["Reason: never"])
        self.assertEqual((s["own_skips"], s["blocks"], s["n"]), (9, 10, 1))
        self.assertTrue(s["green"])

    def test_another_packages_or_versions_reason_does_not(self):
        self.assertFalse(self.mostly_skipped(["Reason: other"])["green"])
        self.assertFalse(self.mostly_skipped(["Reason: old"])["green"])
        self.assertEqual(self.mostly_skipped(["Reason: other"])["own_skips"], 0)

    def test_an_unlisted_reason_beside_a_listed_one_does_not(self):
        self.assertFalse(self.mostly_skipped(["Reason: never", "Reason: offline"])["green"])

    def test_an_unstable_skip_does_not(self):
        self.assertFalse(self.mostly_skipped(["Reason: never"], unstable=True)["green"])

    def test_robigo_must_still_skip_it(self):
        s = self.mostly_skipped(["Reason: never"], got_skip=False)
        self.assertEqual(s["skip_diverged"], 9)
        self.assertFalse(s["green"])

    def test_a_block_that_ran_before_skipping_is_not_an_own_skip(self):
        self.assertFalse(suite.own_skip({"outcome": [1, 0, 0, 1, 0, ["Reason: never"]], "unstable": False},
                                        {"Reason: never"}))


class OwnSkipsFile(unittest.TestCase):
    """tests/packages/own-skips.tsv itself."""

    def entries(self):
        out, comment = [], False
        with open(suite.OWN_SKIPS) as f:
            for line in f:
                if line.startswith("#"):
                    comment = True
                elif line.strip() and not line.startswith("package\t"):
                    out.append((line.rstrip("\n").split("\t"), comment))
                    comment = False
        return out

    def test_every_entry_cites_its_source(self):
        for fields, comment in self.entries():
            self.assertEqual(len(fields), 3, fields)
            self.assertTrue(comment, f"{fields} has no comment citing the package's source")

    def test_every_entry_is_of_the_selection(self):
        sel = suite.selection()
        for (pkg, version, reason), _ in self.entries():
            self.assertIn(pkg, sel)
            self.assertEqual(version, sel[pkg]["version"], f"{pkg}: an entry of another version")
            self.assertTrue(reason.startswith("Reason: "), reason)

    def test_every_entry_is_recorded(self):
        for (pkg, version, reason), _ in self.entries():
            exp, _ = suite.read_expected(pkg)
            self.assertTrue(any(reason in e["outcome"][5] for e in exp.values()), f"{pkg}: no block skips for {reason!r}")


class Events(unittest.TestCase):
    def parse(self, lines):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "events")
            with open(p, "w") as f:
                f.write("\n".join(lines))
            return suite.parse_events(p)

    def test_stream_cut_mid_line(self):
        blocks, done, _ = self.parse(['{"e":"begin"}', '{"e":"start","test":"a"}', '{"e":"result","kind":"success"}',
                                      '{"e":"end"}', '{"e":"start","test":"b"}', '{"e":"res'])
        self.assertEqual([(b["test"], b["open"]) for b in blocks], [("a", False), ("b", True)])
        self.assertFalse(done)

    def test_tinytest_streams_and_ignore_withdraws_the_last_result(self):
        # runner.R's tinytest stream (#311), as GNU R 4.6.2 wrote it for
        # expect_true(TRUE); ignore(expect_true)(TRUE); expect_true(ignore(expect_false)(FALSE)); stop()
        one = ['{"e":"start","test":"line 1: x"}', '{"e":"result","kind":"success"}', '{"e":"end"}']
        three = ['{"e":"start","test":"line 3: y"}', '{"e":"result","kind":"success"}', '{"e":"end"}']
        blocks, done, abort = self.parse(['{"e":"begin"}'] + one + three + ['{"e":"drop"}'] + three +
                                         ['{"e":"drop"}'] + three + ['{"e":"abort","msg":"later"}'])
        self.assertEqual([(b["test"], b["n"], b["pass"]) for b in blocks],
                         [("line 1: x", 1, 1), ("line 3: y", 1, 1)])
        self.assertEqual((done, abort), (False, "later"))

    def test_a_repeated_name_gets_its_own_block(self):
        ev = ['{"e":"start","test":"a"}', '{"e":"end"}'] * 2 + ['{"e":"done"}']
        blocks, done, _ = self.parse(ev)
        self.assertEqual([b["n"] for b in blocks], [1, 2])
        self.assertNotEqual(suite.block_id("f", blocks[0]), suite.block_id("f", blocks[1]))
        self.assertTrue(done)

    def test_nested_blocks(self):
        blocks, _, _ = self.parse(['{"e":"start","test":"outer"}', '{"e":"start","test":"inner"}',
                                   '{"e":"result","kind":"success"}', '{"e":"end"}',
                                   '{"e":"result","kind":"failure","msg":"x"}', '{"e":"end"}', '{"e":"done"}'])
        self.assertEqual([(b["test"], b["pass"], b["fail"], b["open"]) for b in blocks],
                         [("outer", 0, 1, False), ("inner", 1, 0, False)])

    def test_a_result_outside_any_test(self):
        blocks, _, _ = self.parse(['{"e":"result","kind":"error","msg":"top"}'])
        self.assertEqual((blocks[0]["test"], blocks[0]["error"], blocks[0]["open"]), ("(outside any test)", 1, False))


class Canary(unittest.TestCase):
    def good(self):
        return [block(test=t, passed=o[0], fail=o[1], error=o[2], skip=o[3], warn=o[4]) for t, o in suite.CANARY.items()]

    def test_all_expected(self):
        n = len(suite.CANARY)
        self.assertEqual(suite.canary_score("done", self.good()), [n, n])

    def test_a_crashed_file_fails(self):
        self.assertEqual(suite.canary_score("crash", self.good())[0], 0)

    def test_an_open_block_fails(self):
        blocks = self.good()
        blocks[0]["open"] = True
        self.assertLess(suite.canary_score("done", blocks)[0], len(suite.CANARY))

    def test_an_unexpected_block_fails(self):
        self.assertEqual(suite.canary_score("done", self.good() + [block(test="other")])[0], 0)


class CanarySourceId(unittest.TestCase):
    """The installed canary's library must change with its complete source."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.canary = os.path.join(self.dir.name, "canary")
        for sub in ("R", "tests/testthat/_snaps"):
            os.makedirs(os.path.join(self.canary, sub))
        self.files = {
            "DESCRIPTION": "Package: pkgsuitecanary\nVersion: 1.0.0\n",
            "NAMESPACE": "export(visible)\n",
            "R/canary.R": "visible <- function() 1\n",
            "tests/testthat/test-canary.R": "test_that(\"pass\", expect_true(TRUE))\n",
            "tests/testthat/_snaps/canary.md": "# snap\n",
        }
        for rel, text in self.files.items():
            with open(os.path.join(self.canary, rel), "w") as f:
                f.write(text)
        self.fake_r = os.path.join(self.dir.name, "fake-r")
        with open(self.fake_r, "w") as f:
            f.write("#!/bin/sh\necho fake-versions\n")
        os.chmod(self.fake_r, 0o755)
        self.old_src, suite.CANARY_SRC = suite.CANARY_SRC, self.canary
        self.old_cache, suite.CACHE = suite.CACHE, os.path.join(self.dir.name, "cache")

    def tearDown(self):
        suite.CANARY_SRC = self.old_src
        suite.CACHE = self.old_cache
        self.dir.cleanup()

    def mutate(self, rel, text):
        with open(os.path.join(self.canary, rel), "w") as f:
            f.write(text)

    def lib(self):
        engine = suite.pkglib.Engine("fake", self.fake_r, [])
        return suite.pkglib.Library(engine, {"c": suite.pkglib.Pin.local(self.canary)}, suite.CACHE).path

    def test_depends_on_every_source_file(self):
        base = self.lib()
        self.assertTrue(base.startswith(suite.CACHE))
        # editing the R source, NAMESPACE, DESCRIPTION, test or snapshot must
        # invalidate the install path (a stale cached build must not be reused)
        for rel, text in (
            ("R/canary.R", "visible <- function() 2\n"),
            ("NAMESPACE", "export(visible)\nexport(hidden)\n"),
            ("DESCRIPTION", "Package: pkgsuitecanary\nVersion: 1.0.1\n"),
            ("tests/testthat/test-canary.R", "test_that(\"pass\", expect_false(TRUE))\n"),
            ("tests/testthat/_snaps/canary.md", "# changed\n"),
        ):
            self.mutate(rel, text)
            self.assertNotEqual(self.lib(), base, rel)
            self.mutate(rel, self.files[rel])  # restore

    def test_stable_for_the_same_tree(self):
        self.assertEqual(self.lib(), self.lib())


class Supervise(unittest.TestCase):
    def test_spawn_failure_closes_logs(self):
        def fd_count():
            return len(os.listdir("/proc/self/fd"))

        before = fd_count()
        with tempfile.TemporaryDirectory() as d:
            try:
                suite.supervise(["/definitely/missing-command"], dict(os.environ), d,
                                os.path.join(d, "log"), 1, errlog=os.path.join(d, "err"))
                self.fail("expected FileNotFoundError")
            except FileNotFoundError:
                # While the exception is live, its traceback retains the
                # supervise frame in which the pre-fix code leaked handles.
                self.assertEqual(fd_count(), before)

    def test_timeout_kills_the_group(self):
        with tempfile.TemporaryDirectory() as d:
            start = time.time()
            status, _, _ = suite.supervise(["sh", "-c", "sleep 30 & sleep 30"], dict(os.environ), d,
                                           os.path.join(d, "log"), 1)
        self.assertEqual(status, "timeout")
        self.assertLess(time.time() - start, 10)

    def test_memory_cap(self):
        cap, suite.MEMORY_CAP = suite.MEMORY_CAP, 1 << 20
        try:
            with tempfile.TemporaryDirectory() as d:
                code = "b = bytearray(64 << 20)\nimport time\ntime.sleep(30)"
                status, _, _ = suite.supervise([sys.executable, "-c", code], dict(os.environ), d,
                                               os.path.join(d, "log"), 20)
            self.assertEqual(status, "oom")
        finally:
            suite.MEMORY_CAP = cap


def read(path):
    with open(path, errors="replace") as f:
        return f.read()


def free_port():
    import socket
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def userns():
    """Can this user make a network namespace (as the oracle's root can)?"""
    import subprocess
    try:
        return subprocess.run(["unshare", "-rn", "true"], capture_output=True).returncode == 0
    except OSError:  # no unshare here
        return False


def alive(pid):
    """Is `pid` a process that has not exited (a zombie has)?"""
    try:
        with open(f"/proc/{pid}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


class Server(unittest.TestCase):
    """A package's test server runs in the worker's own network namespace."""

    def run_worker(self, worker, server_cmd, port, d):
        server = {"port": port, "cmd": server_cmd, "log": os.path.join(d, "server.log"), "limit": 20}
        if userns():
            cmd = suite.offline(worker, server)
            self.assertIn(cmd[:2], (["unshare", "-n"], ["unshare", "-rn"]))
            cmd[1] = "-rn"  # the oracle's `unshare -n`, without root
        else:
            cmd = suite.in_namespace(worker, server)
        return suite.supervise(cmd, dict(os.environ), d, os.path.join(d, "log"), 60)

    def http_server(self, port):
        return [sys.executable, "-m", "http.server", "-b", "127.0.0.1", str(port)]

    def fetch(self, url):
        return [sys.executable, "-c", f"import urllib.request; print(urllib.request.urlopen({url!r}).status)"]

    def test_the_worker_reaches_its_server(self):
        port = free_port()
        with tempfile.TemporaryDirectory() as d:
            status, rc, _ = self.run_worker(self.fetch(f"http://127.0.0.1:{port}/"),
                                            self.http_server(port), port, d)
            log = read(os.path.join(d, "log"))
            self.assertEqual((status, rc), (None, 0), log)
            self.assertEqual(log.strip(), "200")
            self.assertIn("GET / ", read(os.path.join(d, "server.log")))

    def test_the_server_goes_with_the_file(self):
        # the witness is the server's pid: in a namespace of its own, its port
        # is not visible from here whether it still runs or not
        port = free_port()
        with tempfile.TemporaryDirectory() as d:
            pidfile = os.path.join(d, "pid")
            server = [sys.executable, "-c", "import http.server, os, sys\n"
                      "open(sys.argv[1], 'w').write(str(os.getpid()))\n"
                      "http.server.HTTPServer(('127.0.0.1', int(sys.argv[2])), "
                      "http.server.SimpleHTTPRequestHandler).serve_forever()", pidfile, str(port)]
            _, rc, _ = self.run_worker(["true"], server, port, d)
            self.assertEqual(rc, 0, read(os.path.join(d, "log")))  # the server did start
            pid = int(read(pidfile))
        deadline = time.time() + 10
        while alive(pid) and time.time() < deadline:
            time.sleep(0.1)
        self.assertFalse(alive(pid), f"the server {pid} outlived its file")

    def test_a_server_that_does_not_start_stops_the_file(self):
        with tempfile.TemporaryDirectory() as d:
            _, rc, _ = self.run_worker(["true"], [sys.executable, "-c", "print('no such port'); exit(3)"],
                                       free_port(), d)
            log = read(os.path.join(d, "log"))
        self.assertNotEqual(rc, 0)
        self.assertIn("did not start", log)
        self.assertIn("no such port", log)

    @unittest.skipUnless(userns(), "needs a network namespace")
    def test_still_no_network(self):
        port = free_port()
        with tempfile.TemporaryDirectory() as d:
            _, rc, _ = self.run_worker(self.fetch("http://192.0.2.1/"), self.http_server(port), port, d)
            log = read(os.path.join(d, "log"))
        self.assertNotEqual(rc, 0)
        self.assertIn("unreachable", log)

    def test_the_servers_names_must_lead_to_the_loopback(self):
        servers = dict(suite.SERVERS)
        try:
            suite.SERVERS["loop"] = dict(suite.SERVERS["httpbin"], hosts=["localhost"])
            suite.SERVERS["nowhere"] = dict(suite.SERVERS["httpbin"], hosts=["no-such-host.invalid"])
            suite.check_hosts({"a": {"server": "loop"}, "b": {"server": ""}, "c": {}})
            with self.assertRaises(SystemExit) as e:
                suite.check_hosts({"a": {"server": "loop"}, "b": {"server": "nowhere"}})
            self.assertIn("--add-host no-such-host.invalid:127.0.0.1", str(e.exception))
            with self.assertRaises(SystemExit) as e:
                suite.check_hosts({"a": {"server": "httbin"}})  # a typo in selection.tsv
            self.assertIn("unknown test server 'httbin'", str(e.exception))
        finally:
            suite.SERVERS.clear()
            suite.SERVERS.update(servers)

    def test_httpbin_is_what_curls_helper_probes(self):
        # curl's helper probes http://httpbin.org/get whatever HTTPBIN_TEST_SERVER says
        server, env = suite.server_of({"server": "httpbin"}, "/x/server.log")
        self.assertEqual((server["port"], server["log"]), (80, "/x/server.log"))
        self.assertIn("httpbin.core", server["cmd"])
        self.assertEqual(suite.SERVERS["httpbin"]["hosts"], ["httpbin.org"])
        self.assertEqual(env, {"HTTPBIN_TEST_SERVER": "http://httpbin.org"})

    def test_no_server_by_default(self):
        self.assertEqual(suite.server_of({"server": ""}, "log"), (None, {}))
        self.assertEqual(suite.server_of({}, "log"), (None, {}))  # the canary's row
        with self.assertRaises(SystemExit):
            suite.server_of({"server": "ftp"}, "log")

    def test_the_selection_names_known_servers(self):
        rows = suite.selection()
        self.assertEqual(rows["curl"]["server"], "httpbin")
        for name, row in rows.items():
            self.assertIn(row["server"], {""} | set(suite.SERVERS), name)


class Ratchet(unittest.TestCase):
    def test_ratchet_files_collects_marked_file_keys(self):
        with tempfile.TemporaryDirectory() as d:
            old = suite.PASSING
            suite.PASSING = d
            try:
                for bid in ("test-a/abc", "test-a/def", "test-b/ghi"):
                    p = os.path.join(d, "pkg", bid + ".pass")
                    os.makedirs(os.path.dirname(p), exist_ok=True)
                    open(p, "w").close()
                self.assertEqual(suite.ratchet_files("pkg"), {"test-a", "test-b"})
                self.assertEqual(suite.ratchet_files("other"), set())
            finally:
                suite.PASSING = old

    def test_markers_are_per_package(self):
        with tempfile.TemporaryDirectory() as d:
            old = suite.PASSING
            suite.PASSING = d
            try:
                for pkg, bid in (("a", "f/1"), ("b", "g/2")):
                    p = os.path.join(d, pkg, bid + ".pass")
                    os.makedirs(os.path.dirname(p), exist_ok=True)
                    open(p, "w").close()
                self.assertEqual(suite.markers("a"), {"f/1"})
                self.assertEqual(suite.markers("b"), {"g/2"})
            finally:
                suite.PASSING = old


class PackageRatchets(unittest.TestCase):
    """scripts/ratchet.py validates each group's markers against that group's recordings."""

    def test_each_group_s_active_markers_name_its_own_recordings(self):
        import gzip
        ratchet = load("ratchet", "ratchet.py")
        with tempfile.TemporaryDirectory() as d:
            for sub, bid in (("expected", "f/1"), ("own-expected", "g/2")):
                os.makedirs(os.path.join(d, sub))
                with gzip.open(os.path.join(d, sub, "p.jsonl.gz"), "wt") as f:
                    f.write(json.dumps({"id": bid}) + "\n")
            ratchet.PACKAGES, ratchet._blocks = d, {}
            active = {name: (os.path.relpath(path, d), exists)
                      for name, path, _, exists in ratchet.package_ratchets() if exists}
            self.assertTrue(active["packages"][1]("p/f/1"))
            self.assertFalse(active["packages"][1]("p/g/2"))
            self.assertTrue(active["own packages"][1]("p/g/2"))
            self.assertFalse(active["own packages"][1]("p/f/1"))
        # (the directory package-suite.py's absorb writes the own group's markers to)
        self.assertEqual(active["own packages"][0], os.path.relpath(suite.OWN_PASSING, suite.DIR))
        self.assertEqual(active["packages"][0], os.path.relpath(suite.PASSING, suite.DIR))


class History(unittest.TestCase):
    def doc(self, shard, m=1, n=2, valid=True, pkg="p"):
        return {"kind": "packages", "snapshot": "2026-11-01", "lock": "l", "selection": 2, "valid": valid,
                "canary": [9, 9], "shard": shard, "regressions": [], "causes": [["why", n - m, [pkg]]],
                "pkgs": {pkg: {"m": m, "n": n, "green": m == n, "v": "1", "s": 1, "gnu_s": 1, "files": {"done": 1}}}}

    def test_shards_add_up(self):
        p = history.packages_from([self.doc([1, 2]), self.doc([2, 2], 3, 4, pkg="q")], None)
        self.assertTrue(p["complete"])
        self.assertEqual(p["score"], [4, 6])
        self.assertEqual(p["causes"][0][:2], ["why", 2])

    def test_a_missing_shard_is_incomplete(self):
        self.assertFalse(history.packages_from([self.doc([1, 2])], None)["complete"])

    def entry(self, docs):
        with tempfile.TemporaryDirectory() as d:
            for i, doc in enumerate(docs):
                with open(os.path.join(d, f"packages.shard{i + 1}.json"), "w") as f:
                    json.dump(doc, f)
            return history.entry_from(d, "a" * 40, "2026-11-03", "t")

    def test_only_a_complete_valid_run_sets_a_score(self):
        self.assertEqual(self.entry([self.doc([1, 1])])["corpora"]["packages"], [1, 2])
        self.assertNotIn("corpora", self.entry([self.doc([1, 1], valid=False)]))
        self.assertNotIn("corpora", self.entry([self.doc([1, 2])]))

    def test_a_package_matching_nothing_renders(self):
        e = self.entry([self.doc([1, 1], m=0, n=5)])
        self.assertIn("Top CRAN packages", history.packages_section([e, e], "https://x"))

    def test_a_broken_nightly_keeps_the_good_one(self):
        good = {"sha": "x", "packages": {"valid": True, "complete": True, "score": [5, 9]}, "corpora": {"packages": [5, 9]}}
        bad = {"sha": "x", "packages": {"valid": False, "complete": True, "score": [0, 9]}}
        merged = history.merge_entry(good, bad)
        self.assertEqual(merged["packages"]["score"], [5, 9])
        self.assertEqual(merged["corpora"]["packages"], [5, 9])

    def test_the_canary_adds_up_over_shards(self):
        docs = [self.doc([1, 2]), self.doc([2, 2], pkg="q")]
        docs[1]["canary"] = [8, 9]
        docs[1]["valid"] = False
        self.assertEqual(history.packages_from(docs, None)["canary"], [17, 18])

    def test_merge_keeps_what_the_other_run_measured(self):
        night = {"sha": "x", "packages": {}, "corpora": {"packages": [1, 2]}}
        day = {"sha": "x", "perf": {}, "corpora": {"fastr": [3, 4]}}
        merged = history.merge_entry(night, day)
        self.assertEqual(merged["corpora"], {"packages": [1, 2], "fastr": [3, 4]})
        self.assertIn("perf", merged)
        self.assertIn("packages", merged)


class Smoke(unittest.TestCase):
    EXP = ("out\n", "err\n", 0)

    def test_identical_transcript_passes(self):
        self.assertEqual(suite.smoke_state(self.EXP, ("out\n", "err\n"), None, 0), "pass")

    def test_refusal_passes_only_by_refusing_identically(self):
        # A script whose point is that it errors: GNU R's exit 1 and both
        # streams are the expected transcript, so the same refusal is a
        # pass and anything else (a clean exit, a different message) is not.
        exp = ("", "Error: boom\n", 1)
        self.assertEqual(suite.smoke_state(exp, ("", "Error: boom\n"), None, 1), "pass")
        self.assertEqual(suite.smoke_state(exp, ("", "Error: boom\n"), None, 0), "diff")
        self.assertEqual(suite.smoke_state(exp, ("done\n", ""), None, 0), "diff")

    def test_hang_where_gnu_exits_is_a_timeout_not_a_pass(self):
        exp = ("", "Error: boom\n", 1)
        self.assertEqual(suite.smoke_state(exp, ("", ""), "timeout", -9), "timeout")

    def test_stdout_stderr_and_status_all_must_match(self):
        self.assertEqual(suite.smoke_state(self.EXP, ("out\n", "other\n"), None, 0), "diff")
        self.assertEqual(suite.smoke_state(self.EXP, ("out\n", "err\n"), None, 2), "diff")

    def test_signal_death_is_a_crash(self):
        self.assertEqual(suite.smoke_state(self.EXP, ("out\n", "err\n"), None, -11), "crash")

    def test_mask_covers_addresses_and_temp_paths_only(self):
        got = suite.smoke_mask(b"<env 0x55ab12> /tmp/pkgsmoke-x/f\n0x keep\n", "/tmp/pkgsmoke-x")
        self.assertEqual(got, "<env 0x> <tmp>/f\n0x keep\n")

    def test_cases_parse_needs_and_timeout(self):
        with tempfile.TemporaryDirectory() as d:
            cases = os.path.join(d, "cases")
            os.mkdir(cases)
            open(os.path.join(cases, "x.R"), "w").write("# needs: dplyr pillar\n# timeout: 7\n1\n")
            old = suite.SMOKE_CASES
            suite.SMOKE_CASES = cases
            try:
                parsed = suite.smoke_cases()
            finally:
                suite.SMOKE_CASES = old
        self.assertEqual(parsed["x"][1:], (["dplyr", "pillar"], 7))

    def test_history_records_smoke_and_renders_it(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "smoke.json"), "w") as f:
                json.dump({"kind": "smoke", "pass": 1, "scored": 2,
                           "cases": {"a": {"state": "pass"}, "b": {"state": "timeout"}},
                           "pending": ["b"]}, f)
            e = history.entry_from(d, "x" * 40, "2026-11-07", "t")
        self.assertEqual(e["smoke"]["cases"], {"a": "pass", "b": "timeout"})
        page = history.packages_section([e], "https://x")
        self.assertIn("Package scripts as users run them", page)
        self.assertIn("timeout", page)

    def test_every_case_needs_only_installed_shape_names(self):
        for name, (_path, needs, _limit) in suite.smoke_cases().items():
            for pkg in needs:
                self.assertRegex(pkg, r"^[A-Za-z][A-Za-z0-9.]*$", f"{name}: {pkg}")




class OwnSelection(unittest.TestCase):
    def test_own_selection_parses_and_excludes(self):
        sel = suite.own_selection()
        all_sel = suite.own_selection(all_rows=True)
        # at least the 5 required packages are present (runnable or listed)
        for p in ("dagriculture", "bayesfam", "bayesim", "huerd", "bayesgrove"):
            self.assertIn(p, all_sel, p)
        # runnable packages have commit and repo
        for name, row in sel.items():
            self.assertTrue(row.get("commit"), name)
            self.assertFalse(row.get("reason_excluded"), name)
        # excluded packages have a reason
        for name, row in all_sel.items():
            if name not in sel:
                self.assertTrue(row.get("reason_excluded"), name)

    def test_own_pins_give_versions(self):
        # every runnable package has a pin with a version, and nothing else
        # (not the header row) is a pin
        pins = suite.own_pins()
        self.assertEqual(set(pins), set(suite.own_selection()))
        for name, pin in pins.items():
            self.assertEqual(pin["commit"], suite.own_selection()[name]["commit"], name)
            self.assertTrue(pin["version"], name)


class OwnHistory(unittest.TestCase):
    def doc(self, shard, m=1, n=2, valid=True, pkg="dagriculture"):
        return {"kind": "own-packages", "snapshot": "own:abc", "lock": "l", "selection": 1, "valid": valid,
                "canary": [9, 9], "shard": shard, "regressions": [], "causes": [["why", n - m, [pkg]]],
                "excluded": {"bayeshear": "needs Stan"},
                "pkgs": {pkg: {"m": m, "n": n, "green": m == n, "v": "0.3.0", "s": 1, "gnu_s": 1,
                               "files": {"done": 1}}}}

    def entry(self, docs):
        with tempfile.TemporaryDirectory() as d:
            for i, doc in enumerate(docs):
                with open(os.path.join(d, f"own-packages.shard{i + 1}.json"), "w") as f:
                    json.dump(doc, f)
            return history.entry_from(d, "a" * 40, "2026-11-08", "t")

    def test_own_packages_recorded_separately(self):
        e = self.entry([self.doc([1, 1])])
        self.assertIn("own_packages", e)
        self.assertNotIn("packages", e)
        self.assertNotIn("packages", e.get("corpora", {}))
        self.assertEqual(e["own_packages"]["score"], [1, 2])
        self.assertEqual(e["own_packages"]["excluded"], {"bayeshear": "needs Stan"})

    def test_own_section_renders(self):
        e = self.entry([self.doc([1, 1])])
        page = history.own_packages_section([e], "https://x")
        self.assertIn("Own R packages", page)
        self.assertIn("dagriculture", page)
        self.assertIn("bayeshear", page)

    def test_own_section_from_a_real_result(self):
        # scripts/testdata/own-packages.json: `run --own` of 2026-11-09 on
        # main's binary (37f9b847), less its per-block `matching` list
        with tempfile.TemporaryDirectory() as d:
            shutil.copy(os.path.join(HERE, "testdata", "own-packages.json"), d)
            e = history.entry_from(d, "37f9b847" + "0" * 32, "2026-11-09", "t")
        own = e["own_packages"]
        self.assertTrue(history.trusted(own))
        self.assertEqual(own["score"], [2563, 2566])
        self.assertEqual((own["green"], own["selection"]), (4, 6))
        page = history.own_packages_section([e], "https://x")
        self.assertIn("<strong>99.9%</strong> of 2,566 test blocks", page)
        self.assertIn("<strong>4 of 6</strong> packages are fully green", page)
        self.assertIn("only 3 of 13 blocks scorable", page)
        self.assertIn("bayesim", page)
        self.assertIn("<code>bayeshear</code>", page)
        self.assertNotIn("no score", page)
        # not green with every block scorable (extra output): no scorable note
        own["pkgs"]["bayesim"].update(m=663, n=663, blocks=663, green=False)
        page = history.own_packages_section([e], "https://x")
        self.assertNotIn("of 663 blocks scorable", page)

    def test_lock_own_needs_the_cran_project(self):
        with tempfile.TemporaryDirectory() as d, \
                mock.patch.object(suite, "PROJECT", os.path.join(d, "rproject.toml")), \
                mock.patch.object(suite, "own_selection", return_value={"x": {"commit": "c" * 40}}), \
                mock.patch.object(suite, "own_description", return_value={"Version": "1"}), \
                mock.patch.object(suite, "write_own_pins"):
            with self.assertRaises(SystemExit):
                suite.cmd_lock_own(None)

    def test_merge_keeps_good_own_packages(self):
        good = {"sha": "x", "own_packages": {"valid": True, "complete": True, "score": [5, 9]}}
        bad = {"sha": "x", "own_packages": {"valid": False, "complete": True, "score": [0, 9]}}
        self.assertEqual(history.merge_entry(good, bad)["own_packages"]["score"], [5, 9])


class OwnHistoryPanel(unittest.TestCase):
    """The own panel's headline counts against the declared selection and
    only trusted runs (canary held, every shard reported) set a score or a
    trend point."""

    def doc(self, m, valid=True, shard=(1, 1)):
        return {"kind": "own-packages", "snapshot": "own:abc", "lock": "l", "selection": 6, "valid": valid,
                "canary": [9, 9] if valid else [8, 9], "shard": list(shard), "regressions": [], "causes": [],
                "excluded": {}, "pkgs": {"dagriculture": {"m": m, "n": 4, "green": m == 4, "v": "0.3.0", "s": 1,
                                                           "gnu_s": 1, "files": {"done": 1}}}}

    def entry(self, doc):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "own-packages.json"), "w") as f:
                json.dump(doc, f)
            return history.entry_from(d, "a" * 40, "2026-11-09", "t")

    def test_green_is_out_of_the_selection(self):
        page = history.own_packages_section([self.entry(self.doc(4))], "https://x")
        self.assertIn("<strong>1 of 6</strong> packages", page)
        self.assertIn("100.0%", page)

    def test_an_invalid_run_sets_no_score(self):
        page = history.own_packages_section([self.entry(self.doc(4, valid=False))], "https://x")
        self.assertIn("<strong>no score</strong>", page)
        self.assertIn("canary failed", page)

    def test_an_incomplete_run_sets_no_score(self):
        page = history.own_packages_section([self.entry(self.doc(4, shard=(1, 2)))], "https://x")
        self.assertIn("<strong>no score</strong>", page)
        self.assertIn("incomplete", page)

    def test_trends_skip_untrusted_runs(self):
        entries = [self.entry(self.doc(1)), self.entry(self.doc(0, valid=False)), self.entry(self.doc(3))]
        seen = []
        real = history.sparkline
        history.sparkline = lambda pts, n, log=True: seen.append(pts) or ""
        try:
            history.own_packages_section(entries, "https://x")
        finally:
            history.sparkline = real
        self.assertEqual(seen, [[(0, 0.25, ""), (2, 0.75, "")]])


class OwnClosure(unittest.TestCase):
    def test_framework_and_suggests_minus_what_cannot_install(self):
        sel = {"a": {"framework": "testthat"}, "b": {"framework": "tinytest"}}
        descs = {"a": {"Suggests": "testthat (>= 3.0.0), logitnorm, cmdstanr, b, roxygen2"},
                 "b": {"Suggests": "stats, posterior (>= 1.3.1),\n  withr"}}
        deps = suite.own_test_deps(sel, desc=lambda name, row: descs[name])
        self.assertEqual(deps, ["logitnorm", "posterior", "testthat", "tinytest", "withr"])

    def test_the_lock_has_every_framework_and_suggest(self):
        # what lock --own wrote: the committed closure carries each one
        names = {p["name"] for p in suite.locked("own")["packages"]}
        with open(suite.OWN_PROJECT, "rb") as f:
            wanted = {d["name"] for d in suite.tomllib.load(f)["project"]["dependencies"]}
        self.assertIn("testthat", wanted)
        self.assertLessEqual(wanted, names)
        self.assertLessEqual(set(suite.own_selection()), names)


class OwnRun(unittest.TestCase):
    def test_groups_write_their_own_results(self):
        self.assertNotEqual(suite.result_path("own"), suite.result_path("cran"))
        self.assertTrue(suite.result_path("own").endswith("own-packages.json"))

    def run_stubs(self, s=None, broken=None, exp=None):
        s = s or {"m": 1, "n": 1, "green": True, "files": {"done": 1}, "s": 1, "gnu_s": 1}

        class Lib:
            path, key, pins = "/lib", "k", {}

            def outcomes(self):
                return {}

        # (test_needs reads DESCRIPTIONs: the build list, which the sync stub ignores)
        return {"in_oracle": lambda: None, "sync": lambda *a, **kw: Lib(), "check_hosts": lambda names: None,
                "install_state": lambda lib, pkg: broken, "test_needs": lambda names, group="cran": names,
                "check_canary": lambda lib: [9, 9],
                "read_expected": lambda pkg, group="cran": exp or ({}, {}),
                "run_package": (lambda *a, **kw: self.fail("a package that did not install must not run"))
                if broken else (lambda *a, **kw: {}),
                "summarize": suite.summarize if exp else (lambda *a: (dict(s), set(), {}, [])),
                "markers": lambda pkg, group="cran": set(), "hand_back": lambda *a: None,
                "own_skips": lambda pkg, version: set()}

    def test_a_cran_run_then_an_own_run_keep_both_results(self):
        with tempfile.TemporaryDirectory() as d, mock.patch.multiple(suite, CACHE=d, **self.run_stubs()):
            cran = next(iter(suite.selection()))
            for own, pkg in ((False, cran), (True, "ciecam16")):
                a = argparse.Namespace(own=own, packages=[pkg], shard=None, out=None, update=False,
                                       ratchet_only=False)
                with self.assertRaises(SystemExit) as done:
                    suite.cmd_run(a)
                self.assertEqual(done.exception.code, 0)
            with open(os.path.join(d, "results", "packages.json")) as f:
                r = json.load(f)
            self.assertEqual((r["kind"], list(r["pkgs"]), r["library"]), ("packages", [cran], "k"))
            with open(os.path.join(d, "results", "own-packages.json")) as f:
                r = json.load(f)
            self.assertEqual((r["kind"], list(r["pkgs"])), ("own-packages", ["ciecam16"]))

    def test_a_package_robigo_cannot_install_fails_every_block_with_its_cause(self):
        # (an own package as a CRAN one: a ranked cause, not an abort)
        exp = ({"f/1": {"file": "f", "test": "t", "n": 1, "outcome": [1, 0, 0, 0, 0, []], "unstable": False}},
               {"f": {"seconds": 1}})
        for own, pkg in ((False, None), (True, "huerd")):
            stubs = self.run_stubs(broken="install-failed: undefined symbol: R_x", exp=exp)
            with tempfile.TemporaryDirectory() as d, mock.patch.multiple(suite, CACHE=d, **stubs):
                pkg = pkg or next(iter(suite.selection()))
                a = argparse.Namespace(own=own, packages=[pkg], shard=None, out=os.path.join(d, "r.json"),
                                       update=False, ratchet_only=False)
                with self.assertRaises(SystemExit):
                    suite.cmd_run(a)
                with open(a.out) as f:
                    r = json.load(f)
            self.assertEqual((r["pkgs"][pkg]["m"], r["pkgs"][pkg]["n"]), (0, 1))
            self.assertEqual(r["causes"][0][0], "install: install-failed: undefined symbol: R_x")

    def test_the_canary_runs_against_the_groups_library(self):
        calls = []
        real = (suite.run_file, suite.canary_library)
        suite.run_file = lambda engine, pkg, row, path, lib, limit: calls.append(lib) or ("done", 1, [], None)
        suite.canary_library = lambda engine="robigo": f"/c-{engine}"
        try:
            suite.check_canary("/lib")
        finally:
            suite.run_file, suite.canary_library = real
        self.assertEqual(calls, ["/c-robigo:/lib"])

    def test_the_canary_is_installed_by_the_engine_that_runs_it(self):
        with tempfile.TemporaryDirectory() as d:
            fake = os.path.join(d, "R")
            with open(fake, "w") as f:
                f.write("#!/bin/sh\ncase \"$*\" in *bcVersion*) echo fake-versions; exit 0;; esac\n"
                        "[ \"$1 $2\" = \"CMD INSTALL\" ] && mkdir -p \"${3#--library=}/pkgsuitecanary\" "
                        "&& echo \"$0\" > \"${3#--library=}/pkgsuitecanary/by\"\n")
            os.chmod(fake, 0o755)
            with mock.patch.multiple(suite, CACHE=d, engine=lambda name: suite.pkglib.Engine(name, fake, [])):
                lib = suite.canary_library("robigo")
            self.assertTrue(lib.startswith(d))
            with open(os.path.join(lib, "pkgsuitecanary", "by")) as f:
                self.assertEqual(f.read().strip(), fake)

    def test_a_fresh_canary_is_built_again_and_replaces_its_entry(self):
        with tempfile.TemporaryDirectory() as d:
            fake, log = os.path.join(d, "R"), os.path.join(d, "installs")
            with open(fake, "w") as f:
                f.write("#!/bin/sh\ncase \"$*\" in *bcVersion*) echo fake-versions; exit 0;; esac\n"
                        f"[ \"$1 $2\" = \"CMD INSTALL\" ] && echo x >> {log} "
                        "&& mkdir -p \"${3#--library=}/pkgsuitecanary\"\n")
            os.chmod(fake, 0o755)
            with mock.patch.multiple(suite, CACHE=d, engine=lambda name: suite.pkglib.Engine(name, fake, [])):
                suite.canary_library("robigo")
                store = suite.pkglib.Store(os.path.join(d, "store", "robigo"))
                (key, first), = store.entries().items()
                suite.canary_library("robigo")
                suite.canary_library("robigo", fresh=True)
                self.assertNotEqual(store.get(key)["gen"], first["gen"])
            with open(log) as f:
                self.assertEqual(len(f.read().split()), 2, "built once, then again only fresh")

    def test_only_an_excluded_own_package_may_be_absent(self):
        # (excluded: absent; selected and pinned but not installed: missing,
        # the run reports it as `install`; selected and not pinned: the own
        # lock is out of date)
        self.assertEqual(suite.smoke_absent(["bever"], set()), ["bever"])
        self.assertEqual(suite.smoke_absent(["dagriculture"], set(), {"dagriculture"}), ["dagriculture"])
        with self.assertRaises(SystemExit):
            suite.smoke_absent(["dagriculture"], set())
        self.assertEqual(suite.smoke_absent(["dagriculture", "stats"], {"dagriculture"}), [])

    def test_a_smoke_case_whose_own_package_did_not_install_is_install(self):
        built = []

        class Lib:
            path, key, pins = "/own-lib", "k", {"dagriculture": None, "rlang": None}

            def outcomes(self):
                return {"dagriculture": {"state": "install-failed", "cause": "Rf_x"},
                        "rlang": {"state": "installed", "cause": None}}

        def sync(engine, names=None, group="cran", fresh=False):
            built.append((group, names))
            return Lib()
        with tempfile.TemporaryDirectory() as d:
            case = os.path.join(d, "own-dag.R")
            open(case, "w").close()
            stubs = {"in_oracle": lambda: None, "smoke_cases": lambda: {"own-dag": (case, ["dagriculture"], 10)},
                     "library": lambda group="cran", engine_name="robigo": Lib(), "sync": sync,
                     "run_smoke_case": lambda *a: self.fail("a case whose package did not install must not run"),
                     "hand_back": lambda *a: None, "lock_id": lambda group="cran": f"lock-{group}",
                     "snapshot": lambda group="cran": "s", "SMOKE_PASSING": d}
            out = os.path.join(d, "smoke.json")
            with mock.patch.multiple(suite, **stubs), self.assertRaises(SystemExit):
                suite.cmd_smoke(argparse.Namespace(cases=None, record=False, update=False, out=out, keep_logs=None))
            with open(out) as f:
                r = json.load(f)
        self.assertEqual(built, [("own", ["dagriculture"])])
        self.assertEqual(r["cases"]["own-dag"]["state"], "install")
        self.assertIn("dagriculture: install-failed: Rf_x", r["cases"]["own-dag"]["why"])
        self.assertEqual(r["locks"], {"own": "lock-own"})

    def test_smoke_runs_one_group_s_cases_and_says_what_it_left_out(self):
        # (#488: package-gate runs `smoke --group cran`; the own cases run in
        # the nightly, and a green gate must not read as theirs)
        built = []

        class Lib:
            path, key, pins = "/lib", "k", {"dagriculture": None, "rlang": None}

            def outcomes(self):
                return {"dagriculture": {"state": "installed", "cause": None},
                        "rlang": {"state": "installed", "cause": None}}

        def sync(engine, names=None, group="cran", fresh=False):
            built.append(group)
            return Lib()
        with tempfile.TemporaryDirectory() as d:
            case = os.path.join(d, "c.R")
            open(case, "w").close()
            cases = {"own-dag": (case, ["dagriculture"], 10), "rlang-abort": (case, ["rlang"], 10)}
            stubs = {"in_oracle": lambda: None, "smoke_cases": lambda: cases,
                     "smoke_group": lambda needs: "own" if "dagriculture" in needs else "cran",
                     "library": lambda group="cran", engine_name="robigo": Lib(), "sync": sync,
                     "run_smoke_case": lambda *a: (None, 0, 0.1, "", ""), "smoke_expected": lambda n: (b"", b"", 0),
                     "hand_back": lambda *a: None, "lock_id": lambda group="cran": f"lock-{group}",
                     "snapshot": lambda group="cran": "s", "SMOKE_PASSING": d}
            out = os.path.join(d, "smoke.json")
            printed = []
            with mock.patch.multiple(suite, **stubs), mock.patch("builtins.print", lambda *a, **k: printed.append(a[0])):
                try:
                    suite.cmd_smoke(argparse.Namespace(cases=None, record=False, update=False, out=out,
                                                       keep_logs=None, group="cran"))
                except SystemExit:
                    pass
                with open(out) as f:
                    doc = json.load(f)
                self.assertEqual((doc["kind"], sorted(doc["cases"])), ("smoke", ["rlang-abort"]))
                self.assertEqual(built, ["cran"])
                # (the nightly's own cases: a report of their own kind for history.py)
                try:
                    suite.cmd_smoke(argparse.Namespace(cases=None, record=False, update=False, out=out,
                                                       keep_logs=None, group="own"))
                except SystemExit:
                    pass
                with open(out) as f:
                    doc = json.load(f)
                self.assertEqual((doc["kind"], sorted(doc["cases"])), ("own-smoke", ["own-dag"]))
                self.assertIn("1 cran smoke case(s); 1 other case(s) not run here "
                              "(own cases run in the nightly, packages.yml)", printed)
                # (no case of the group: an error, never a green run of nothing)
                with self.assertRaises(SystemExit) as done:
                    stubs_none = dict(stubs, smoke_cases=lambda: {"own-dag": cases["own-dag"]})
                    with mock.patch.multiple(suite, **stubs_none):
                        suite.cmd_smoke(argparse.Namespace(cases=None, record=False, update=False, out=out,
                                                           keep_logs=None, group="cran"))
                self.assertIn("no cran smoke cases", str(done.exception.code))

    def union(self, own_fails=None, own_pins=None, report=None):
        """install_union with fakes: (builds as (pins, fresh), reports as
        (kind, out), printed lines); `own_fails` a message (SystemExit) or an
        exception the own pins' read raises. `self.removed`: the views it
        deleted."""
        pin = lambda n, v="1": suite.pkglib.Pin(n, v, None, "s" * 64)
        cran = {"L": pin("L"), "S": pin("S")}
        own = own_pins or {"L": pin("L"), "O": pin("O")}
        builds, reports, printed = [], [], []

        class Lib:
            def __init__(self, eng, pins, cache):
                self.pins, self.path = dict(pins), "/nowhere"

            def build(self, names=None, jobs=1, fresh=False, progress=print):
                builds.append((sorted(self.pins), fresh))

        def read_lock(group="cran"):
            if group == "own" and own_fails:
                raise own_fails if isinstance(own_fails, BaseException) else SystemExit(own_fails)
            return f"lock-{group}", f"snap-{group}", cran if group == "cran" else own
        stubs = {"engine": lambda name: None, "read_lock": read_lock, "jobs": lambda: 4,
                 "library": lambda group, eng, pins: Lib(None, pins, None),
                 "canary_library": lambda *a, **k: None,
                 "report_install": report or (lambda lib, names, out, kind, *a, **k: reports.append((kind, out)))}
        self.removed = []
        with mock.patch.multiple(suite, **stubs), mock.patch.object(suite.pkglib, "Library", Lib), \
                mock.patch.object(suite.shutil, "rmtree", lambda p, **k: self.removed.append(p)), \
                mock.patch("builtins.print", lambda *a, **k: printed.append(a[0])):
            suite.install_union(argparse.Namespace(engine="robigo", out="c.json", own_out="o.json"))
        return builds, reports, printed

    def test_the_nightly_builds_the_union_fresh_once_and_each_group_from_the_store(self):
        builds, reports, _ = self.union()
        self.assertEqual(builds, [(["L", "O", "S"], True), (["L", "S"], False), (["L", "O"], False)])
        self.assertEqual(reports, [("package-install", "c.json"), ("own-package-install", "o.json")])

    def test_an_own_group_that_cannot_be_read_costs_the_suite_nothing(self):
        builds, reports, printed = self.union(own_fails="own-pins.tsv does not pin dag")
        self.assertEqual(builds, [(["L", "S"], True), (["L", "S"], False)])
        self.assertEqual(reports, [("package-install", "c.json")])
        self.assertIn("::error::own: not built tonight: own-pins.tsv does not pin dag", printed)
        # (the union's view is then the suite's library: it stays)
        self.assertEqual(self.removed, [])

    def test_any_failure_to_read_the_own_pins_costs_the_suite_nothing(self):
        # (Fable r2: a git call, a missing file, a malformed row)
        for err in (subprocess.CalledProcessError(128, ["git", "fetch"]), FileNotFoundError("own-rv.lock"),
                    ValueError("not enough values to unpack")):
            builds, reports, printed = self.union(own_fails=err)
            self.assertEqual(builds, [(["L", "S"], True), (["L", "S"], False)], err)
            self.assertEqual(reports, [("package-install", "c.json")])
            self.assertTrue(any(p.startswith(f"::error::own: not built tonight: {type(err).__name__}: ")
                                for p in printed), printed)

    def test_the_union_view_is_removed_after_both_groups_are_reported(self):
        self.union()
        self.assertEqual(self.removed, ["/nowhere"])

    def test_union_refuses_what_it_does_not_build(self):
        base = dict(engine="robigo", out="c.json", own_out="o.json", union=True, own=False, sweep=False,
                    fresh=False, packages=[])
        for extra, named in (({"own": True}, "--own"), ({"sweep": True}, "--sweep"), ({"fresh": True}, "--fresh"),
                             ({"packages": ["rlang"]}, "package names")):
            with mock.patch.object(suite, "in_oracle", lambda: self.fail("checked after the oracle")), \
                    self.assertRaises(SystemExit) as done:
                suite.cmd_install(argparse.Namespace(**dict(base, **extra)))
            self.assertIn(f"{named} do not go with it", str(done.exception.code))

    def test_an_own_view_that_fails_after_the_union_build_still_ends_well(self):
        # (the step goes on to the save: the suite's night is kept)
        done = []

        def report(lib, names, out, kind, *a, **k):
            if kind == "own-package-install":
                raise RuntimeError("load crashed")
            done.append(kind)
        _, _, printed = self.union(report=report)
        self.assertEqual(done, ["package-install"])
        self.assertIn("::error::own: its library failed after the union build: RuntimeError: load crashed", printed)

    def test_a_package_the_groups_pin_differently_is_no_union(self):
        pin = lambda n, v="1": suite.pkglib.Pin(n, v, None, "s" * 64)
        builds, reports, printed = self.union(own_pins={"L": pin("L", "2"), "O": pin("O")})
        self.assertEqual(builds[0], (["L", "S"], True), "the suite alone")
        self.assertTrue(any(p.startswith("::error::own: not built tonight: ") and "rv.lock pins L 1 and own-rv.lock 2" in p
                            for p in printed), printed)

    def test_absorb_refuses_a_result_with_no_lock_to_check(self):
        real = suite.OWN_LOCK
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "own-packages.json")
            with open(path, "w") as f:
                json.dump({"kind": "own-packages", "valid": True, "canary": [1, 1], "lock": "x",
                           "matching": {"ciecam16": ["a"]}}, f)
            suite.OWN_LOCK = os.path.join(d, "missing.lock")
            added = []
            real_add = suite.add_markers
            suite.add_markers = lambda *a: added.append(a)
            try:
                with self.assertRaises(SystemExit):
                    suite.cmd_absorb(argparse.Namespace(results=[path]))
            finally:
                suite.OWN_LOCK, suite.add_markers = real, real_add
            self.assertEqual(added, [])



class OwnPins(unittest.TestCase):
    """The own group's pins: each own package the source tree of its pinned
    commit, checked against own-pins.tsv's tree hash; the rest of
    own-rv.lock tarballs of the CRAN snapshot (own-sources.tsv)."""

    def fixture(self, d, tree_hash=None, commit="c" * 40, sources=True):
        tree = os.path.join(d, "tree")
        os.makedirs(tree)
        with open(os.path.join(tree, "DESCRIPTION"), "w") as f:
            f.write("Package: ownpkg\nVersion: 1.0\n")
        files = {
            "own-selection.tsv": "package\tcommit\trepo\tframework\tfilter\tenv\tserver\treason_excluded\n"
                                 f"ownpkg\t{'c' * 40}\thttps://x/ownpkg.git\ttestthat\t\t\t\t\n",
            "own-pins.tsv": "# pins\npackage\tcommit\tdate\tversion\ttree\n"
                            f"ownpkg\t{commit}\t2026-11-30\t1.0\t{tree_hash or suite.pkglib.Pin.local(tree).sha256}\n",
            "own-rv.lock": '[[packages]]\nname = "ownpkg"\nversion = "1.0"\n\n'
                           '[[packages]]\nname = "cranpkg"\nversion = "2.0"\n',
            "own-rproject.toml": '[project]\nrepositories = [{ alias = "ppm", url = "https://ppm/x/2026-11-01" }]\n',
        }
        if sources:
            files["own-sources.tsv"] = "# sums\ncranpkg\t2.0\t" + "e" * 64 + "\n"
        for fn, text in files.items():
            with open(os.path.join(d, fn), "w") as f:
                f.write(text)
        return mock.patch.multiple(suite, OWN_SELECTION=os.path.join(d, "own-selection.tsv"),
                                   OWN_PINS=os.path.join(d, "own-pins.tsv"), OWN_LOCK=os.path.join(d, "own-rv.lock"),
                                   OWN_PROJECT=os.path.join(d, "own-rproject.toml"),
                                   OWN_SOURCES=os.path.join(d, "own-sources.tsv"),
                                   own_source_dir=lambda name, row: tree)

    def test_own_packages_are_their_trees_and_the_rest_tarballs(self):
        with tempfile.TemporaryDirectory() as d, self.fixture(d):
            pins = suite.pins("own")
            self.assertEqual(sorted(pins), ["cranpkg", "ownpkg"])
            self.assertEqual(pins["ownpkg"].path, os.path.join(d, "tree"))
            self.assertEqual((pins["cranpkg"].url, pins["cranpkg"].sha256),
                             (f"{suite.PPM}/2026-11-01/src/contrib/cranpkg_2.0.tar.gz", "e" * 64))
            self.assertEqual(suite.own_pins()["ownpkg"]["date"], "2026-11-30")

    def test_a_tree_that_is_not_what_was_pinned_dies(self):
        with tempfile.TemporaryDirectory() as d, self.fixture(d, tree_hash="0" * 64), \
                self.assertRaisesRegex(SystemExit, "not what was pinned"):
            suite.pins("own")

    def test_a_commit_own_pins_does_not_pin_dies(self):
        with tempfile.TemporaryDirectory() as d, self.fixture(d, commit="d" * 40), \
                self.assertRaisesRegex(SystemExit, "lock --own"):
            suite.pins("own")

    def test_a_missing_own_sources_says_how_to_make_one(self):
        with tempfile.TemporaryDirectory() as d, self.fixture(d, sources=False), \
                self.assertRaisesRegex(SystemExit, "lock --own"):
            suite.pins("own")


class OwnCheckout(unittest.TestCase):
    """own_source_dir against a real git repository (file://)."""

    def repo(self, d):
        import subprocess
        src = os.path.join(d, "src")
        os.makedirs(src)
        env = dict(os.environ, GIT_AUTHOR_DATE="2026-11-30T12:00:00Z", GIT_COMMITTER_DATE="2026-11-30T12:00:00Z",
                   GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")
        for cmd in (["git", "init", "-q", src], ["git", "-C", src, "config", "uploadpack.allowAnySHA1InWant", "true"]):
            subprocess.run(cmd, check=True, env=env)
        with open(os.path.join(src, "DESCRIPTION"), "w") as f:
            f.write("Package: p\nVersion: 1\n")
        subprocess.run(["git", "-C", src, "add", "DESCRIPTION"], check=True, env=env)
        subprocess.run(["git", "-C", src, "commit", "-qm", "c"], check=True, env=env)
        sha = subprocess.run(["git", "-C", src, "rev-parse", "HEAD"], check=True, env=env, capture_output=True,
                             text=True).stdout.strip()
        return f"file://{src}", sha

    def test_a_checkout_records_its_commit_s_date_beside_the_tree(self):
        with tempfile.TemporaryDirectory() as d:
            url, sha = self.repo(d)
            with mock.patch.object(suite, "CACHE", os.path.join(d, "cache")):
                os.makedirs(suite.CACHE)
                tree = suite.own_source_dir("p", {"commit": sha, "repo": url})
            self.assertEqual(sorted(os.listdir(tree)), ["DESCRIPTION"])
            with open(tree + ".date") as f:
                self.assertEqual(f.read().strip(), "2026-11-30")

    def test_a_commit_that_cannot_be_fetched_dies_naming_it(self):
        with tempfile.TemporaryDirectory() as d:
            url, _ = self.repo(d)
            cache = os.path.join(d, "cache")
            os.makedirs(cache)
            with mock.patch.object(suite, "CACHE", cache), self.assertRaises(SystemExit) as e:
                suite.own_source_dir("p", {"commit": "0" * 40, "repo": url})
            self.assertIn(f"{url}@{'0' * 40}", str(e.exception.code))
            # (no half-made checkout left behind)
            self.assertEqual(os.listdir(cache), ["own-src"])
            self.assertEqual(os.listdir(os.path.join(cache, "own-src")), [])


class AbsorbWholeRun(unittest.TestCase):
    """`absorb --whole-run` (the nightly's bot): markers only from a whole
    run of the measured commit, checked in full before any is written."""

    LIB = "package-lib-robigo-k-7-1"

    def shard(self, i, n=2, commit="a" * 40, library=LIB, full=True, group="cran", **over):
        d = {"kind": "own-packages" if group == "own" else "packages", "ratchet_only": False, "shard": [i, n],
             "valid": True, "canary": [3, 3], "lock": f"lock-{group}", "matching": {f"p{i}": ["f/1"]},
             "nightly": {"commit": commit, "library": library, "full": full}}
        d.update(over)
        return {k: v for k, v in d.items() if v is not None}

    def absorb(self, docs, commit="a" * 40, library=LIB, own=False, groups=None):
        with tempfile.TemporaryDirectory() as d:
            paths = []
            for k, doc in enumerate(docs):
                path = os.path.join(d, f"r{k}.json")
                with open(path, "w") as f:
                    json.dump(doc, f)
                paths.append(path)
            added = []
            read = []

            def expected(pkg, group="cran"):
                read.append(group)
                return {"f/1": {}}, {}
            with mock.patch.object(suite, "add_markers",
                                   lambda pkg, ids, group="cran": added.append((pkg, ids, group))), \
                    mock.patch.object(suite, "markers", lambda pkg, group="cran": set()), \
                    mock.patch.object(suite, "read_expected", expected), \
                    mock.patch.object(suite, "lock_id", lambda group="cran": f"lock-{group}"), \
                    mock.patch.object(suite, "OWN_LOCK", __file__), mock.patch.object(suite, "LOCK", __file__), \
                    mock.patch("builtins.print"):
                suite.cmd_absorb(argparse.Namespace(results=paths, whole_run=True, commit=commit, library=library,
                                                    own=own))
            if groups is not None:
                groups.extend(sorted({g for _, _, g in added} | set(read)))
            return sorted(p for p, ids, _ in added if ids)

    def test_a_whole_run_is_absorbed(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2)]), ["p1", "p2"])

    def test_an_own_run_is_a_whole_run_of_its_own_group(self):
        # (#488: one shard, the own lock, own-expected, own markers)
        groups = []
        self.assertEqual(self.absorb([self.shard(1, n=1, group="own")], own=True, groups=groups), ["p1"])
        self.assertEqual(groups, ["own"])

    def test_a_result_of_the_other_group_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1, n=1, group="own")]), [])
        self.assertEqual(self.absorb([self.shard(1, n=1)], own=True), [])
        # (an own result measured against the cran lock's id: another lock)
        self.assertEqual(self.absorb([self.shard(1, n=1, group="own", lock="lock-cran")], own=True), [])

    def test_own_without_whole_run_is_refused(self):
        with self.assertRaises(SystemExit) as done:
            suite.cmd_absorb(argparse.Namespace(results=["x.json"], whole_run=False, own=True))
        self.assertIn("--own goes with --whole-run", str(done.exception.code))

    def test_a_missing_shard_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1)]), [])

    def test_a_result_naming_no_shard_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1, shard=None)]), [])

    def test_a_shard_reported_twice_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(1), self.shard(2)]), [])

    def test_shards_of_different_counts_absorb_nothing(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, n=3)]), [])

    def test_a_run_of_another_lock_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, lock="0" * 12)]), [])

    def test_a_failed_canary_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, valid=False)]), [])

    def test_a_canary_short_of_its_total_absorbs_nothing_even_marked_valid(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, canary=[2, 3])]), [])

    def test_a_shard_that_is_not_two_integers_absorbs_nothing(self):
        # (JSON true is a Python bool, an int subclass: [true, true] would
        # pass for shard 1 of 1)
        for shard in ([True, True], [1.0, 1.0]):
            self.assertEqual(self.absorb([self.shard(1, shard=shard)]), [], shard)

    def test_a_canary_that_is_not_two_integers_absorbs_nothing(self):
        for canary in ([True, True], [3.0, 3.0], ["3", "3"]):
            self.assertEqual(self.absorb([self.shard(1), self.shard(2, canary=canary)]), [], canary)

    def test_a_ratchet_only_result_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, ratchet_only=True)]), [])

    def test_an_unrecorded_block_absorbs_nothing_not_even_the_shards_before_it(self):
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, matching={"p2": ["f/9"]})]), [])

    def test_an_earlier_attempt_s_shard_does_not_fill_a_gap(self):
        # (a rerun of the workflow measured another commit; download-artifact
        # keeps the earlier attempt's shard 2 when this attempt's is missing)
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, commit="b" * 40)]), [])

    def test_an_earlier_attempt_s_shards_are_left_out_of_a_whole_run(self):
        docs = [self.shard(1), self.shard(2), self.shard(1, commit="b" * 40, matching={"old": ["f/1"]})]
        self.assertEqual(self.absorb(docs), ["p1", "p2"])

    def test_a_shard_of_another_library_does_not_fill_a_gap(self):
        # (a full rerun of the same commit rebuilt the library; this
        # attempt's shard 2 timed out before it uploaded)
        self.assertEqual(self.absorb([self.shard(1), self.shard(2, library="package-lib-robigo-k-7-0")]), [])

    def test_a_spot_check_absorbs_nothing(self):
        # (a manual run of a few packages: shard 1 of 1, not ratchet-only)
        self.assertEqual(self.absorb([self.shard(1, n=1, full=False)]), [])

    def test_an_unstamped_result_absorbs_nothing(self):
        self.assertEqual(self.absorb([self.shard(1, n=1, nightly=None)]), [])

    def test_whole_run_needs_the_commit_and_the_library(self):
        with self.assertRaises(SystemExit):
            self.absorb([self.shard(1), self.shard(2)], commit=None)
        with self.assertRaises(SystemExit):
            self.absorb([self.shard(1), self.shard(2)], library=None)


class InOracle(unittest.TestCase):
    """in_oracle's container mounts where the results are written."""

    def mounts(self, argv):
        got = []
        env = {k: v for k, v in os.environ.items() if k != "ROBIGO_PKG_ORACLE"}
        with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(suite, "suite_image", lambda: "img"), \
                mock.patch.object(suite.shutil, "which", lambda n: "/usr/bin/" + n if n == "docker" else None), \
                mock.patch.object(suite.os, "makedirs", lambda *a, **k: None), \
                mock.patch.object(suite.os.path, "isdir", lambda p: True), \
                mock.patch.object(suite.sys, "argv", ["package-suite.py", *argv]), \
                mock.patch.object(suite.os, "execvp", lambda f, cmd: got.extend(cmd)):
            suite.in_oracle()
        return {got[i + 1] for i, x in enumerate(got) if x == "-v"}

    def test_both_reports_of_a_union_build_outlive_the_container(self):
        # (Fable r2: --own-out outside --out's directory lost the own report)
        got = self.mounts(["install", "--union", "--out", "/elsewhere/a/c.json", "--own-out=/elsewhere/b/o.json"])
        self.assertIn("/elsewhere/a:/elsewhere/a", got)
        self.assertIn("/elsewhere/b:/elsewhere/b", got)


class OwnPinsAgree(unittest.TestCase):
    """The checked-in locks: every package both groups pin is pinned alike,
    or the nightly's union build leaves the own group out (install_union).
    A snapshot moves both (tests/packages/README.md)."""

    def test_the_shared_packages_have_the_same_source_rows(self):
        if not os.path.exists(suite.OWN_SOURCES):
            self.skipTest("no own group at this commit")
        cran, own = suite.sources(suite.SOURCES), suite.sources(suite.OWN_SOURCES)
        shared = sorted(set(cran) & set(own))
        self.assertTrue(shared)
        self.assertEqual({n: own[n] for n in shared}, {n: cran[n] for n in shared},
                         "rv.lock and own-rv.lock pin these differently: lock both against one snapshot")

    def test_no_own_selection_package_is_one_of_the_suite_s_pins(self):
        # (an own package pinned by git commit and by the suite's tarball is
        # two pins of one name: the union build would leave the group out)
        if not os.path.exists(suite.OWN_SOURCES):
            self.skipTest("no own group at this commit")
        own = set(suite.own_selection())
        self.assertTrue(own)
        self.assertEqual(sorted(own & set(suite.sources(suite.SOURCES))), [])


class WorkflowStep:
    """Runs a packages.yml step's text as Actions does (bash -eo pipefail)
    with a fake python3 that logs its arguments, prints `OUTPUT` and exits
    with `rc`."""
    WORKFLOW = os.path.join(HERE, "..", ".github", "workflows", "packages.yml")
    STEP = None
    OUTPUT = ""

    def run_step(self, rc=0, **env):
        import subprocess
        lines = open(self.WORKFLOW).read().splitlines()
        at = lines.index(f"      - name: {self.STEP}")
        run = next(i for i in range(at, len(lines)) if lines[i] == "        run: |")
        body = []
        for line in lines[run + 1:]:
            if line.strip() and not line.startswith("          "):
                break
            body.append(line[10:])
        with tempfile.TemporaryDirectory() as d:
            bin_ = os.path.join(d, "bin")
            os.makedirs(bin_)
            log = os.path.join(d, "calls")
            with open(os.path.join(bin_, "python3"), "w") as f:
                f.write(f'#!/bin/sh\necho "$*" >> {log}\nprintf %s {shlex.quote(self.OUTPUT)}\nexit {rc}\n')
            os.chmod(os.path.join(bin_, "python3"), 0o755)
            full = dict(os.environ, PATH=f"{bin_}:{os.environ['PATH']}", GITHUB_STEP_SUMMARY=os.path.join(d, "sum"))
            full.update({"PACKAGES": "", "OWN": "true", "JOBS": "5", **env})
            p = subprocess.run(["bash", "-eo", "pipefail", "-c", "\n".join(body) + "\n"], cwd=d, env=full,
                               capture_output=True, text=True)
            calls = open(log).read().splitlines() if os.path.exists(log) else []
            self.summary = open(full["GITHUB_STEP_SUMMARY"]).read() if os.path.exists(full["GITHUB_STEP_SUMMARY"]) else ""
        return p.returncode, calls, p.stdout


class MeasureStep(WorkflowStep, unittest.TestCase):
    """packages.yml's measure step "Run": the suite's shards count the
    matrix less its own entry, and the own entry (#488) runs the own group
    and its smoke cases, or nothing where there is none to run."""
    STEP = "Run"

    def test_a_suite_shard_counts_the_matrix_less_the_own_entry(self):
        self.assertEqual(self.run_step(SHARD="2")[:2],
                         (0, ["scripts/package-suite.py run --shard 2/4 --out out/packages.shard2of4.json"]))

    def test_the_own_entry_runs_the_own_group_and_its_smoke_cases(self):
        own = ["scripts/package-suite.py run --own --out out/own-packages.shard1of1.json",
               "scripts/package-suite.py smoke --group own --out out/own-smoke.json"]
        self.assertEqual(self.run_step(SHARD="own")[:2], (0, own))
        # (a regression in the run still runs the smoke cases, and fails the step)
        self.assertEqual(self.run_step(rc=1, SHARD="own")[:2], (1, own))

    def test_the_own_entry_runs_nothing_without_an_own_group_or_in_a_spot_check(self):
        for env in ({"OWN": "false"}, {"PACKAGES": "rlang"}):
            rc, calls, out = self.run_step(SHARD="own", **env)
            self.assertEqual((rc, calls), (0, []), env)
            self.assertIn("the own group is not run here", out)


class LibraryStep(WorkflowStep, unittest.TestCase):
    """packages.yml's library step "Build, load and rank": the union build
    with an own group, the suite's fresh build without one; the step's time
    and the build lines head the summary (the timeout is set from them);
    a failed install still writes the summary and fails the step."""
    STEP = "Build, load and rank"
    OUTPUT = ("robigo library 7cc47cfb2090ea85: 300 package(s), fresh, nothing from the store, 4 job(s)\n"
              "DBI: installed (4s)\n"
              "robigo library 7cc47cfb2090ea85: built 191, linked 0 from the store, kept 0, 0 failure(s) from the store\n"
              "fresh build against the store: 276 the same, 0 differ\n")

    def test_the_own_group_builds_the_union_and_the_summary_leads_with_the_time(self):
        rc, calls, _ = self.run_step(OWN="true")
        self.assertEqual((rc, calls), (0, ["scripts/package-suite.py install --union --out out/package-install.json "
                                           "--own-out out/own-package-install.json"]))
        head = self.summary.splitlines()
        self.assertRegex(head[0], r"^library step: \d+ s, exit 0$")
        self.assertEqual(head[2:4], ["    robigo library 7cc47cfb2090ea85: built 191, linked 0 from the store, kept 0, "
                                     "0 failure(s) from the store",
                                     "    fresh build against the store: 276 the same, 0 differ"])
        self.assertIn("DBI: installed (4s)", self.summary)

    def test_without_an_own_group_the_suite_builds_fresh(self):
        rc, calls, _ = self.run_step(OWN="false")
        self.assertEqual((rc, calls), (0, ["scripts/package-suite.py install --fresh --out out/package-install.json"]))

    def test_a_failed_install_still_writes_the_summary_and_fails_the_step(self):
        rc, _, _ = self.run_step(rc=3, OWN="true")
        self.assertEqual(rc, 3)
        self.assertRegex(self.summary.splitlines()[0], r"^library step: \d+ s, exit 3$")

    def test_the_log_is_in_the_summary_once(self):
        # (streamed while the step runs, then rewritten with the time first)
        self.run_step(OWN="true")
        self.assertEqual(self.summary.count("DBI: installed (4s)"), 1)

    def test_a_log_without_build_lines_is_not_an_error(self):
        self.OUTPUT = "package-suite: no pins\n"
        rc, _, _ = self.run_step(OWN="false")
        self.assertEqual(rc, 0)
        self.assertIn("package-suite: no pins", self.summary)


class StampResults(unittest.TestCase):
    """packages.yml's measure step "Stamp the results": what absorb
    --whole-run and the history check, written into a result of any age."""
    WORKFLOW = os.path.join(HERE, "..", ".github", "workflows", "packages.yml")

    def step(self):
        lines = open(self.WORKFLOW).read().splitlines()
        at = lines.index("      - name: Stamp the results")
        run = next(i for i in range(at, len(lines)) if lines[i] == "        run: |")
        body = []
        for line in lines[run + 1:]:
            if line.strip() and not line.startswith("          "):
                break
            body.append(line[10:])
        return "\n".join(body) + "\n"

    def test_a_shard_is_stamped_and_absorbable(self):
        import subprocess
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "out"))
            path = os.path.join(d, "out", "packages.shard1of1.json")
            with open(path, "w") as f:
                json.dump({"kind": "packages", "ratchet_only": False, "shard": [1, 1], "valid": True,
                           "canary": [2, 2], "lock": suite.lock_id(), "matching": {"p": ["f/1"]}}, f)
            env = dict(os.environ, SHA="a" * 40, LIBRARY="package-lib-robigo-k-7-1", FULL="true")
            subprocess.run(["bash", "-e", "-c", self.step()], cwd=d, env=env, check=True, capture_output=True)
            with open(path) as f:
                doc = json.load(f)
            self.assertEqual(doc["nightly"], {"commit": "a" * 40, "library": "package-lib-robigo-k-7-1", "full": True})
            with mock.patch.object(suite, "read_expected", lambda pkg, group="cran": ({"f/1": {}}, {})):
                self.assertEqual(suite.whole_run([path], "a" * 40, "package-lib-robigo-k-7-1"), ([path], None))
            env["FULL"] = "false"
            subprocess.run(["bash", "-e", "-c", self.step()], cwd=d, env=env, check=True, capture_output=True)
            with mock.patch.object(suite, "read_expected", lambda pkg, group="cran": ({"f/1": {}}, {})):
                self.assertIsNotNone(suite.whole_run([path], "a" * 40, "package-lib-robigo-k-7-1")[1])

    def test_no_result_is_no_failure(self):
        import subprocess
        with tempfile.TemporaryDirectory() as d:
            env = dict(os.environ, SHA="a", LIBRARY="", FULL="true")
            subprocess.run(["bash", "-e", "-c", self.step()], cwd=d, env=env, check=True, capture_output=True)


class ServerHosts(unittest.TestCase):
    # the jobs that run test blocks: ci.yml's package-gate, packages.yml's measure
    WORKFLOWS = ["ci.yml", "packages.yml"]

    def test_every_workflow_maps_every_server_host_to_the_loopback(self):
        import re
        want = {h for s in suite.SERVERS.values() for h in s["hosts"]}
        for wf in self.WORKFLOWS:
            text = open(os.path.join(HERE, "..", ".github", "workflows", wf)).read()
            lists = [set(re.findall(r"--add-host=([^:\s]+):127\.0\.0\.1", line))
                     for line in text.splitlines() if "--add-host" in line and "options:" in line]
            self.assertTrue(lists, f"{wf}: no container with --add-host")
            for got in lists:
                self.assertLessEqual(want, got, f"{wf}: --add-host lacks {sorted(want - got)}")

    def test_a_missing_host_is_caught(self):
        real = suite.SERVERS
        suite.SERVERS = dict(real, extra={"hosts": ["example.invalid"]})
        try:
            with self.assertRaises(AssertionError):
                self.test_every_workflow_maps_every_server_host_to_the_loopback()
        finally:
            suite.SERVERS = real


class CacheSavesTheStore(unittest.TestCase):
    """.github/actions/package-cache saves the engine's store when it changed
    (or after a fresh build) and prunes it first; main's stores are named by
    the night they were built on and only the newest night's are restored;
    nothing in it deletes a cache entry (the jobs that save run package
    code). What runs offline: the steps' shell (the cache steps
    themselves need GitHub)."""
    ACTION = os.path.join(HERE, "..", ".github", "actions", "package-cache", "action.yml")

    def run_block(self, marker):
        """The `run: |` script of the action's step whose script has `marker`."""
        lines = open(self.ACTION).read().splitlines()
        at = next(i for i, ln in enumerate(lines) if marker in ln)
        run = max(i for i in range(at) if lines[i] == "      run: |")
        body = []
        for line in lines[run + 1:]:
            if line.strip() and not line.startswith("        "):
                break
            body.append(line[8:])
        return "\n".join(body) + "\n"

    def entry(self, home, key, age_days=0):
        store = suite.pkglib.Store(os.path.join(home, ".cache", "robigo-packages", "store", "robigo"))
        staged = store.staging(key)
        entry, _ = store.publish(key, staged, {"state": "installed"})
        t = time.time() - age_days * 86400
        os.utime(os.path.join(store.generation(key, entry["gen"]), "entry.json"), (t, t))
        return store

    def step(self, home, marker, **env):
        import subprocess
        out = os.path.join(home, "out")
        open(out, "w").close()
        env = dict(os.environ, HOME=home, GITHUB_OUTPUT=out, GITHUB_ENV=os.path.join(home, "env"),
                   ROBIGO_BIN="no-robigo", ENGINE="robigo", **{"GITHUB_REF": "", **env})
        env.pop("ROBIGO_PKG_CACHE", None)
        p = subprocess.run(["bash", "-e", "-c", self.run_block(marker)], env=env, capture_output=True, text=True,
                           cwd=os.path.join(HERE, ".."))
        self.assertEqual(p.returncode, 0, p.stderr)
        return dict(line.split("=", 1) for line in open(out).read().split()), p.stdout

    def test_a_save_happens_when_the_store_changed(self):
        with tempfile.TemporaryDirectory() as home:
            store = self.entry(home, "a" * 64)
            before = store.manifest()
            outs, _ = self.step(home, "changed=false", MODE="save", ROBIGO_PKG_STORE_KEY="robigo-k",
                                ROBIGO_PKG_STORE_MANIFEST=before)
            self.assertEqual(outs["changed"], "false")
            self.entry(home, "b" * 64)
            outs, _ = self.step(home, "changed=false", MODE="save", ROBIGO_PKG_STORE_KEY="robigo-k",
                                ROBIGO_PKG_STORE_MANIFEST=before)
            self.assertEqual(outs["changed"], "true")

    def test_entries_no_build_used_for_two_weeks_are_pruned_before_a_save(self):
        with tempfile.TemporaryDirectory() as home:
            store = self.entry(home, "a" * 64, age_days=15)
            self.entry(home, "b" * 64, age_days=13)
            before = store.manifest()
            outs, out = self.step(home, "changed=false", MODE="save", ROBIGO_PKG_STORE_KEY="robigo-k",
                                  ROBIGO_PKG_STORE_MANIFEST=before)
            self.assertEqual(sorted(store.entries()), ["b" * 64])
            self.assertIn("pruned 1", out)
            self.assertEqual(outs["changed"], "true")

    def test_a_restore_records_the_store_s_manifest(self):
        with tempfile.TemporaryDirectory() as home:
            store = self.entry(home, "a" * 64)
            self.step(home, 'echo "restored:', MATCHED="package-store-robigo-k-1-1", EXACT="")
            env = open(os.path.join(home, "env")).read()
            self.assertIn(f"ROBIGO_PKG_STORE_MANIFEST={store.manifest()}\n", env)

    def test_a_later_save_of_an_older_commit_s_run_is_not_restored(self):
        # (Sol r3 B1: two main runs restore night 40; run 101, the newer
        # commit's, installs a new pin, run 100's older binary fails it;
        # whichever saves last, run 101's store is the one restored)
        night = "package-store-robigo-k-n-40-1"
        older, newer = "package-store-robigo-k-m-40-1-100-1", "package-store-robigo-k-m-40-1-101-1"
        for saved in ([night, newer, older], [night, older, newer]):
            self.assertEqual(suite.pick_store(saved, "robigo-k"), ("40-1", newer, []))
        # (a rerun of a run differs by attempt: the same binary)
        self.assertEqual(suite.pick_store([night, newer, newer[:-1] + "2"], "robigo-k")[1], newer[:-1] + "2")

    def test_the_newest_night_is_the_newest_run_and_its_stores_only_are_chosen(self):
        keys = ["package-store-robigo-k-n-41-1", "package-store-robigo-k-m-41-1-120-1",
                "package-store-robigo-k-n-40-3", "package-store-robigo-k-m-40-3-130-1"]
        self.assertEqual(suite.pick_store(keys, "robigo-k"), ("41-1", "package-store-robigo-k-m-41-1-120-1", []))
        # (numbers, not strings: run 9 is older than run 10)
        self.assertEqual(suite.pick_store(["package-store-robigo-k-n-9-1", "package-store-robigo-k-n-10-1"],
                                          "robigo-k")[0], "10-1")
        # (a night with no main store yet: the night itself)
        self.assertEqual(suite.pick_store(keys[:1], "robigo-k")[1], keys[0])

    def test_a_name_that_does_not_parse_is_reported_and_never_chosen(self):
        bad = ["package-store-robigo-k-n-99-x", "package-store-robigo-k-m-40-1-999", "package-store-robigo-k-12-1"]
        keys = ["package-store-robigo-k-n-40-1", "package-store-robigo-other-n-90-1"] + bad
        self.assertEqual(suite.pick_store(keys, "robigo-k"), ("40-1", "package-store-robigo-k-n-40-1", bad))
        self.assertEqual(suite.pick_store(bad, "robigo-k"), (None, None, bad))

    def fake_api(self, keys=None, page2=None):
        """A cache API on loopback listing `keys` 100 a page (None: every
        request fails; `page2` "short" ends page 2 before its length, "null"
        answers it with JSON null, "moved" redirects page 1 elsewhere on the same
        server); returns its URL and the queries it got, each with the
        Authorization header it carried as "auth"."""
        import http.server
        import threading
        import urllib.parse
        got = []

        class Api(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                q = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(self.path).query))
                q["auth"] = self.headers.get("Authorization")
                got.append(q)
                if page2 == "moved" and "moved" not in q:
                    self.send_response(302)
                    self.send_header("Location", self.path + "&moved=1")
                    self.end_headers()
                    return
                if keys is None:
                    self.send_error(500)
                    return
                page = int(q.get("page", 1))
                if page == 2 and page2 == "short":
                    self.send_response(200)
                    self.send_header("Content-Length", "1000")
                    self.end_headers()
                    self.wfile.write(b'{"actions_caches": [')
                    return
                if page == 2 and page2 == "null":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"null")
                    return
                body = json.dumps({"actions_caches": [{"key": k} for k in keys[(page - 1) * 100:page * 100]]})
                self.send_response(200)
                self.end_headers()
                self.wfile.write(body.encode())

            def log_message(self, *a):
                pass
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Api)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_address[1]}", got

    def test_the_listing_reads_every_page_sorted_by_creation(self):
        keys = [f"package-store-robigo-k-m-40-1-{r}-1" for r in range(150)] + ["package-store-robigo-k-n-40-1"]
        url, got = self.fake_api(keys)
        self.assertEqual(suite.list_caches("o/r", "package-store-robigo-k-", "t", api=url), keys)
        self.assertEqual([q["page"] for q in got], ["1", "2"])
        self.assertEqual({(q["sort"], q["direction"], q["ref"], q["key"]) for q in got},
                         {("created_at", "desc", "refs/heads/main", "package-store-robigo-k-")})

    def test_the_restore_picks_from_main_s_listed_entries(self):
        url, _ = self.fake_api(["package-store-robigo-k-n-40-1", "package-store-robigo-k-m-40-1-101-1",
                                "package-store-robigo-k-m-40-1-100-1", "package-store-robigo-k-junk"])
        with tempfile.TemporaryDirectory() as home:
            outs, out = self.step(home, 'echo "night base:', KEY="robigo-k", REPO="o/r", GITHUB_API_URL=url)
            self.assertEqual((outs["base"], outs["key"]), ("40-1", "package-store-robigo-k-m-40-1-101-1"))

    def test_no_night_or_no_listing_is_a_cold_build_that_says_so(self):
        import subprocess
        for keys in ([], None):
            url, _ = self.fake_api(keys)
            with tempfile.TemporaryDirectory() as home:
                env = dict(os.environ, HOME=home, GITHUB_OUTPUT=os.path.join(home, "out"),
                           GITHUB_ENV=os.path.join(home, "env"), KEY="robigo-k", REPO="o/r", GITHUB_API_URL=url)
                open(env["GITHUB_OUTPUT"], "w").close()
                p = subprocess.run(["bash", "-e", "-c", self.run_block('echo "night base:')], env=env,
                                   capture_output=True, text=True, cwd=os.path.join(HERE, ".."))
                self.assertEqual(p.returncode, 0, p.stderr)
                outs = dict(line.split("=", 1) for line in open(env["GITHUB_OUTPUT"]).read().split())
                self.assertEqual((outs["base"], outs["key"]), ("0", ""))
                self.assertIn("no night store in the cache: cold build", p.stderr)
                if keys is None:
                    self.assertIn("cannot list the cache", p.stderr)

    def test_a_broken_listing_is_a_cold_build_and_never_shows_the_token(self):
        # (Sol r5: a short page 2, a page 2 of null, a token no header takes)
        import subprocess
        full = [f"package-store-robigo-k-m-40-1-{r}-1" for r in range(100)] + ["package-store-robigo-k-n-40-1"]
        token = "ghs_SECRETTOKEN0123"
        for page2, tok, why in (("short", "t", "IncompleteRead"), ("null", "t", "ValueError"),
                                (None, token + "\n", "ValueError")):
            url, _ = self.fake_api(full, page2)
            with tempfile.TemporaryDirectory() as home:
                env = dict(os.environ, HOME=home, GITHUB_OUTPUT=os.path.join(home, "out"), GH_TOKEN=tok,
                           GITHUB_ENV=os.path.join(home, "env"), KEY="robigo-k", REPO="o/r", GITHUB_API_URL=url)
                open(env["GITHUB_OUTPUT"], "w").close()
                p = subprocess.run(["bash", "-eo", "pipefail", "-c", self.run_block('echo "night base:')],
                                   env=env, capture_output=True, text=True, cwd=os.path.join(HERE, ".."))
                self.assertEqual(p.returncode, 0, p.stderr)
                outs = dict(line.split("=", 1) for line in open(env["GITHUB_OUTPUT"]).read().split())
                self.assertEqual((outs["base"], outs["key"]), ("0", ""))
                self.assertIn(f"cannot list the cache: {why}\n", p.stderr)
                self.assertNotIn("SECRET", p.stderr + p.stdout)

    def test_the_listing_stops_after_ten_pages(self):
        # (the foreman's cap: a listing whose pages never run short)
        url, got = self.fake_api([f"package-store-robigo-k-m-40-1-{r}-1" for r in range(1100)])
        with self.assertRaisesRegex(ValueError, "more than ten pages"):
            suite.list_caches("o/r", "package-store-robigo-k-", "t", api=url)
        self.assertEqual([q["page"] for q in got], [str(p) for p in range(1, 11)])

    def test_the_token_never_follows_a_redirect(self):
        url, got = self.fake_api(["package-store-robigo-k-n-40-1"], "moved")
        suite.list_caches("o/r", "package-store-robigo-k-", "t", api=url)
        self.assertEqual([(q["auth"], "moved" in q) for q in got], [("Bearer t", False), (None, True)])

    def test_a_store_not_restored_is_not_saved_under_the_night(self):
        # (Sol r4: the picked entry missed; what this job builds is cold)
        picked = "package-store-robigo-k-m-42-1-101-1"
        with tempfile.TemporaryDirectory() as home:
            self.entry(home, "a" * 64)
            _, out = self.step(home, 'echo "restored:', MATCHED="", EXACT="", PICKED=picked, BASE="42-1")
            self.assertIn("ROBIGO_PKG_STORE_BASE=0\n", open(os.path.join(home, "env")).read())
            self.assertIn(f"{picked} was not restored: cold build", out)
        with tempfile.TemporaryDirectory() as home:
            self.entry(home, "a" * 64)
            self.step(home, 'echo "restored:', MATCHED=picked, EXACT="", PICKED=picked, BASE="42-1")
            self.assertIn("ROBIGO_PKG_STORE_BASE=42-1\n", open(os.path.join(home, "env")).read())

    def test_no_step_needs_gh(self):
        # (the package image, where package-gate runs, has no gh: Sol r4)
        import re
        self.assertIsNone(re.search(r"(^|[\s$(;|&])gh\s", open(self.ACTION).read(), re.M))

    def test_a_listed_name_is_read_whole(self):
        import subprocess
        names = "package-store-robigo-k-n-42-1\npackage-store-robigo-k-m-42-1-999-1 extra\n"
        p = subprocess.run([sys.executable, os.path.join(HERE, "package-suite.py"), "store", "--pick", "robigo-k"],
                           input=names, capture_output=True, text=True)
        self.assertIn("key=package-store-robigo-k-n-42-1", p.stdout)
        self.assertIn("ignoring the cache entry package-store-robigo-k-m-42-1-999-1 extra", p.stderr)

    def test_main_saves_under_its_night_and_a_fresh_store_is_a_night(self):
        with tempfile.TemporaryDirectory() as home:
            store = self.entry(home, "a" * 64)
            common = dict(MODE="save", ROBIGO_PKG_STORE_KEY="robigo-k", ROBIGO_PKG_STORE_MANIFEST=store.manifest(),
                          RUN="7-1")
            outs, _ = self.step(home, "changed=false", FRESH="false", ROBIGO_PKG_STORE_BASE="41-2", **common)
            self.assertEqual(outs["save-key"], "package-store-robigo-k-m-41-2-7-1")
            outs, _ = self.step(home, "changed=false", FRESH="true", ROBIGO_PKG_STORE_BASE="41-2", **common)
            self.assertEqual(outs["save-key"], "package-store-robigo-k-n-7-1")
            # (nothing restored: a cold build. On main it is a base itself, as
            # a night's; elsewhere only a fresh store saves)
            outs, _ = self.step(home, "changed=false", FRESH="false", ROBIGO_PKG_STORE_BASE="0",
                                GITHUB_REF="refs/heads/main", **common)
            self.assertEqual(outs["save-key"], "package-store-robigo-k-n-7-1")
            outs, out = self.step(home, "changed=false", FRESH="false", ROBIGO_PKG_STORE_BASE="0",
                                  GITHUB_REF="refs/pull/1/merge", **common)
            self.assertEqual(outs["save-key"], "")
            self.assertIn("no night store restored: nothing saved", out)
            outs, _ = self.step(home, "changed=false", FRESH="true", ROBIGO_PKG_STORE_BASE="0", **common)
            self.assertEqual(outs["save-key"], "package-store-robigo-k-n-7-1")

    def test_a_restore_takes_exactly_the_picked_entry(self):
        text = open(self.ACTION).read()
        store = text[text.index("      id: store\n"):text.index("    - if: inputs.mode == 'restore'\n      shell: bash")]
        self.assertIn("key: ${{ inputs.exact || steps.base.outputs.key }}", store)
        self.assertNotIn("restore-keys", store)

    def test_the_save_step_needs_a_change_on_main_or_a_fresh_build(self):
        text = open(self.ACTION).read()
        save = text[:text.index("id: cache-save")].rsplit("    - if:", 1)[1]
        self.assertIn("steps.key.outputs.save-key != '' && (inputs.fresh == 'true' || "
                      "(github.ref == 'refs/heads/main' && steps.key.outputs.changed == 'true'))", save)
        restore = text[text.index("      id: base\n"):text.index("      id: store\n")]
        self.assertIn("inputs.exact != '' || steps.base.outputs.key != ''", restore)

    def test_the_save_verification_retries_lookup_with_backoff(self):
        import subprocess
        with open(self.ACTION) as f:
            text = f.read()
        after_save = text[text.index("      id: cache-save\n"):]
        for step_id in ("check", "check2", "check3"):
            self.assertIn(f"      id: {step_id}\n", after_save)
            self.assertIn(f"steps.{step_id}.outputs.cache-hit == 'true'", after_save)
        self.assertEqual(after_save.count("lookup-only: true"), 3)
        self.assertIn("sleep 5", after_save)
        self.assertIn("sleep 15", after_save)
        self.assertIn("sleep 30", after_save)
        with tempfile.TemporaryDirectory() as home:
            outs, _ = self.step(home, 'echo "saved=$SAVED"', SAVED="package-store-robigo-k-n-7-1", FRESH="true")
            self.assertEqual(outs["saved"], "package-store-robigo-k-n-7-1")
            out = os.path.join(home, "out-fail")
            open(out, "w").close()
            env = dict(os.environ, HOME=home, GITHUB_OUTPUT=out, GITHUB_ENV=os.path.join(home, "env"),
                       SAVED="", FRESH="true")
            p = subprocess.run(["bash", "-e", "-c", self.run_block('echo "saved=$SAVED"')], env=env,
                               capture_output=True, text=True, cwd=os.path.join(HERE, ".."))
            self.assertNotEqual(p.returncode, 0)
            self.assertIn("the store was not saved to the cache", p.stderr)


class InstallReport(unittest.TestCase):
    """`install` (and `install --sweep`) without names reports the whole
    library: what loads and why the rest does not."""

    def test_an_unnamed_install_reports_every_package(self):
        import stat
        from unittest import mock
        fake = load("test_pkglib", "test-pkglib.py").FAKE_R
        with tempfile.TemporaryDirectory() as d:
            r = os.path.join(d, "R")
            with open(r, "w") as f:
                f.write(fake)
            os.chmod(r, os.stat(r).st_mode | stat.S_IEXEC)
            pins = {}
            for name, fail in (("a", None), ("b", "Error: boom\n")):
                src = os.path.join(d, "src", name)
                os.makedirs(src)
                with open(os.path.join(src, "DESCRIPTION"), "w") as f:
                    f.write(f"Package: {name}\nVersion: 1.0\n")
                if fail:
                    with open(os.path.join(src, "FAIL"), "w") as f:
                        f.write(fail)
                pins[name] = suite.pkglib.Pin.local(src)
            lib = suite.pkglib.Library(suite.pkglib.Engine("fake", r, []), pins, os.path.join(d, "cache"))
            out = os.path.join(d, "report.json")
            stubs = {"in_oracle": lambda: None, "read_lock": lambda group: ("lock", "snap", pins),
                     "library": lambda group, engine, pinned: lib, "jobs": lambda: 1, "hand_back": lambda *p: None}
            a = argparse.Namespace(sweep=True, engine="robigo", packages=[], fresh=False, out=out)
            with mock.patch.multiple(suite, **stubs), mock.patch("builtins.print"):
                suite.cmd_install(a)
            report = json.load(open(out))
        self.assertEqual({n: p["state"] for n, p in report["packages"].items()}, {"a": "loaded", "b": "install-failed"})
        self.assertEqual([c["cause"] for c in report["causes"]], ["boom"])


class FailureLog(unittest.TestCase):
    class Lib:
        def __init__(self, outcomes):
            self._o = outcomes

        def outcomes(self):
            return self._o

        def log(self, name):
            return f"/logs/{name}.log"

    def test_only_states_that_write_a_log_cite_one(self):
        lib = self.Lib({
            "a": {"state": "install-failed", "cause": "undefined symbol: R_x"},
            "t": {"state": "timeout", "cause": "install timed out after 1800s"},
            "f": {"state": "install-failed", "cause": "fetch: HTTP Error 404: Not Found"},
            "b": {"state": "dependency-failed", "cause": "dependency c", "blocked_by": ["c", "a"]},
            "c": {"state": "dependency-failed", "cause": "dependency a", "blocked_by": ["a"]},
            "g": {"state": "dependency-failed", "cause": "dependency f", "blocked_by": ["f"]},
            "ok": {"state": "installed", "cause": None},
        })
        self.assertEqual(suite.failure_log(lib, "a"), "log: /logs/a.log")
        self.assertEqual(suite.failure_log(lib, "t"), "log: /logs/t.log")
        self.assertEqual(suite.failure_log(lib, "f"), "no log: the download failed")
        # (through c, which never ran, to the package that did)
        self.assertEqual(suite.failure_log(lib, "b"), "blocked by a, log: /logs/a.log")
        self.assertEqual(suite.failure_log(lib, "g"), "blocked by f, no log: the download failed")
        self.assertEqual(suite.failure_log(lib, "nope"), "not built: no log")


class Sweep(unittest.TestCase):
    INDEX = "\n\n".join([
        "Package: a\nVersion: 1\nImports: c",
        "Package: b\nVersion: 1\nDepends: R (>= 4.0), a,\n    stats",
        "Package: c\nVersion: 1",
        "Package: d\nVersion: 1\nImports: a, b\nLinkingTo: c",
        "Package: e\nVersion: 1\nSuggests: d\nImports: b",
    ])

    def test_the_sweep_keeps_its_own_snapshot(self):
        # (the suite's snapshot moved on; the sweep's pins are the old one's)
        with tempfile.TemporaryDirectory() as d:
            sweep = os.path.join(d, "sweep.tsv")
            with open(sweep, "w") as f:
                f.write("# The load sweep's list\n# snapshot: 2020-01-02\na\t1.0\t" + "0" * 64 + "\n")
            with mock.patch.object(suite, "SWEEP", sweep):
                self.assertEqual(suite.snapshot("sweep"), "2020-01-02")
                self.assertIn("/2020-01-02/src/contrib/a_1.0.tar.gz", suite.pins("sweep")["a"].url)
                self.assertNotEqual(suite.snapshot(), "2020-01-02")

    def test_an_empty_snapshot_line_is_no_snapshot(self):
        with tempfile.TemporaryDirectory() as d:
            sweep = os.path.join(d, "sweep.tsv")
            with open(sweep, "w") as f:
                f.write("# snapshot:   \n")
            with mock.patch.object(suite, "SWEEP", sweep), self.assertRaises(SystemExit):
                suite.snapshot("sweep")

    def test_the_sweep_s_lock_snapshot_and_pins_come_from_one_read(self):
        with tempfile.TemporaryDirectory() as d:
            sweep = os.path.join(d, "sweep.tsv")
            with open(sweep, "w") as f:
                f.write("# snapshot: 2020-01-02\na\t1.0\t" + "0" * 64 + "\n")
            reads = []
            real = open

            def counting(path, *a, **kw):
                if path == sweep:
                    reads.append(path)
                return real(path, *a, **kw)
            with mock.patch.object(suite, "SWEEP", sweep), mock.patch("builtins.open", counting):
                lock, snap, pins = suite.read_lock("sweep")
            self.assertEqual(len(reads), 1)
            self.assertEqual((lock, snap, list(pins)), (suite.file_sha(sweep, 12), "2020-01-02", ["a"]))

    def test_a_cran_lock_that_changes_while_read_stops(self):
        with tempfile.TemporaryDirectory() as d:
            lock = os.path.join(d, "rv.lock")
            with open(lock, "w") as f:
                f.write("one\n")

            def rewritten(group):
                with open(lock, "a") as f:
                    f.write("two\n")
                return {}
            with mock.patch.multiple(suite, LOCK=lock, snapshot=lambda group="cran": "s", pins=rewritten), \
                    self.assertRaises(SystemExit):
                suite.read_lock("cran")

    def test_what_needs_a_dropped_package_is_dropped_with_it(self):
        # (b links to a: it loads without it, but cannot install again)
        triage = {"a": {"state": "load-error", "cause": "no libfoo", "deps": []},
                  "b": {"state": "loaded", "cause": None, "deps": ["a"]},
                  "c": {"state": "loaded", "cause": None, "deps": ["b"]},
                  "d": {"state": "loaded", "cause": None, "deps": []},
                  "x": {"state": "install-failed", "cause": "fetch: gone", "deps": None}}
        dropped = suite.sweep_dropped(triage)
        self.assertEqual(sorted(dropped), ["a", "b", "c", "x"])
        self.assertEqual(dropped["b"], "needs a, left out")
        self.assertEqual(dropped["c"], "needs b, left out")
        self.assertEqual(dropped["a"], "load-error: no libfoo")

    def test_a_top_below_one_is_refused_not_an_index_error(self):
        # (-1 slices all but the last: only the --top guard stops it)
        for top in (0, -1, -3):
            with self.assertRaises(SystemExit):
                suite.sweep_list(self.INDEX, top)
            with mock.patch.object(suite, "in_oracle", lambda: self.fail("checked after the oracle")), \
                    self.assertRaises(SystemExit):
                suite.cmd_lock_sweep(argparse.Namespace(top=top))

    def test_an_index_with_no_reverse_dependency_is_refused(self):
        with self.assertRaises(SystemExit):
            suite.sweep_list("Package: a\nVersion: 1", 5)

    def test_a_failed_write_leaves_no_temporary_file(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "sweep.tsv")
            with open(path, "w") as f:
                f.write("old\n")
            with mock.patch("os.replace", side_effect=OSError("disk full")), self.assertRaises(OSError):
                suite.write_sweep(path, 1, 2, "s", {"a": ("1", "0" * 64)}, {})
            with mock.patch("os.chmod", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
                suite.write_sweep(path, 1, 2, "s", {"a": ("1", "0" * 64)}, {})
            # (a write that fails: the disk filled mid-file)
            real = os.fdopen

            def failing(fd, *a, **k):
                f = real(fd, *a, **k)
                f.write = mock.Mock(side_effect=OSError("no space"))
                return f
            with mock.patch("os.fdopen", failing), self.assertRaises(OSError):
                suite.write_sweep(path, 1, 2, "s", {"a": ("1", "0" * 64)}, {})
            self.assertEqual(os.listdir(d), ["sweep.tsv"])
            with open(path) as f:
                self.assertEqual(f.read(), "old\n")
            suite.write_sweep(path, 1, 2, "s", {"a": ("1", "0" * 64), "b": ("2", "1" * 64)}, {"b": "x"})
            self.assertEqual(os.listdir(d), ["sweep.tsv"])
            with open(path) as f:
                text = f.read()
            self.assertIn("#   b: x\n# snapshot: s\na\t1\t" + "0" * 64 + "\n", text)
            self.assertEqual(oct(os.stat(path).st_mode & 0o777), "0o644")

    def test_the_suite_s_fetch_retries_a_cut_transfer(self):
        # (one retry loop, pkglib.download's: http.client.IncompleteRead is
        # not an OSError)
        import http.client
        calls = []

        class Body:
            def __enter__(self):
                return self

            def __exit__(self, *a):
                return False

            def read(self):
                calls.append(1)
                if len(calls) == 1:
                    raise http.client.IncompleteRead(b"", 10)
                return b"data"
        with mock.patch("urllib.request.urlopen", lambda req, timeout: Body()), mock.patch("time.sleep"):
            self.assertEqual(suite.fetch("http://x/PACKAGES.gz"), b"data")
        self.assertEqual(len(calls), 2)

    def test_the_download_budget_is_three_tries_of_either_failure(self):
        import http.client
        failures = [OSError("reset"), http.client.IncompleteRead(b"", 10)]

        def opener(outcomes):
            outcomes = list(outcomes)

            def urlopen(req, timeout):
                got = outcomes.pop(0)
                if isinstance(got, Exception):
                    raise got
                body = mock.MagicMock()
                body.__enter__.return_value.read.return_value = got
                return body
            return urlopen
        with mock.patch("time.sleep"):
            # an OSError, then a cut transfer, then the bytes: the third try
            with mock.patch("urllib.request.urlopen", opener(failures + [b"data"])):
                self.assertEqual(suite.fetch("http://x/a"), b"data")
            # three failures: the third is raised
            with mock.patch("urllib.request.urlopen", opener(failures + [OSError("third")] + [b"late"])):
                with self.assertRaisesRegex(OSError, "third"):
                    suite.fetch("http://x/a")

    def test_the_most_depended_on_and_their_hard_dependencies(self):
        # a: b, d; b: d, e; c: a, d (ties by name): top 1 is a, and a needs c
        fields, cut, want = suite.sweep_list(self.INDEX, 1)
        self.assertEqual(sorted(fields), ["a", "b", "c", "d", "e"])
        self.assertEqual((cut, sorted(want)), (2, ["a", "c"]))
        # top 2 adds b, which needs a; Suggests and base packages are not deps
        self.assertEqual(sorted(suite.sweep_list(self.INDEX, 2)[2]), ["a", "b", "c"])

if __name__ == "__main__":
    unittest.main()
