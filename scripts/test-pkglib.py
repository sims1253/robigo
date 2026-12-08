#!/usr/bin/env python3
"""Unit tests of scripts/pkglib.py, with a fake engine: a script that stands
in for `R CMD INSTALL` and `R -e 'loadNamespace(...)'` and does what marker
files in each package's source tell it to (FAIL, HANG, LOADFAIL, CRASH)."""
import http.client
import http.server
import io
import json
import os
import stat
import tarfile
import threading
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pkglib  # noqa: E402

FAKE_R = textwrap.dedent('''\
    #!/usr/bin/env python3
    import os, re, shutil, signal, sys, time
    a = sys.argv[1:]
    if a[:2] == ["CMD", "INSTALL"]:
        lib, src = a[2].split("=", 1)[1], a[3]
        if os.path.isfile(src):  # a fetched tarball
            import tarfile, tempfile
            t = tempfile.mkdtemp(dir=os.environ.get("TMPDIR"))
            tarfile.open(src).extractall(t, filter="data")
            src = os.path.join(t, os.listdir(t)[0])
        name = re.search(r"Package: (\\S+)", open(os.path.join(src, "DESCRIPTION")).read())[1]
        log = os.environ.get("FAKE_R_LOG")
        if log:
            with open(log, "a") as f:
                f.write(name + "\\n")
        if os.path.exists(os.path.join(src, "HANG")):
            time.sleep(60)
        if name in os.environ.get("FAKE_R_FAIL", "").split():  # (the engine's behaviour, not the pin)
            print("Error: the engine changed")
            sys.exit(1)
        exports = os.environ.get("FAKE_R_EXPORTS")
        if exports and os.path.exists(os.path.join(src, "NEEDS")):
            have = set(open(exports).read().split())
            for sym in open(os.path.join(src, "NEEDS")).read().split():
                if sym not in have:
                    print("Error: package or namespace load failed: undefined symbol: " + sym)
                    sys.exit(1)
        if os.path.exists(os.path.join(src, "FAIL")):
            print("* installing *source* package '%s' ..." % name)
            print(open(os.path.join(src, "FAIL")).read().replace("PKG", name), end="")
            sys.exit(1)
        shutil.copytree(src, os.path.join(lib, name))
        sys.exit(0)
    name = re.search(r'loadNamespace\\("([^"]+)"\\)', a[-1])[1]
    d = os.path.join(os.environ["R_LIBS"].split(":")[0], name)
    if os.path.exists(os.path.join(d, "CRASH")):
        os.kill(os.getpid(), signal.SIGSEGV)
    if os.path.exists(os.path.join(d, "LOADFAIL")):
        print(open(os.path.join(d, "LOADFAIL")).read(), end="")
        sys.exit(1)
''')


class Fixture(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.root = self.dir.name
        self.fake = os.path.join(self.root, "R")
        with open(self.fake, "w") as f:
            f.write(FAKE_R)
        os.chmod(self.fake, os.stat(self.fake).st_mode | stat.S_IEXEC)
        self.input = os.path.join(self.root, "input.h")
        with open(self.input, "w") as f:
            f.write("v1\n")
        self.cache = os.path.join(self.root, "cache")
        self.log = os.path.join(self.root, "installs.log")
        os.environ["FAKE_R_LOG"] = self.log

    def tearDown(self):
        os.environ.pop("FAKE_R_LOG", None)
        self.dir.cleanup()

    def pkg(self, name, deps=(), **markers):
        d = os.path.join(self.root, "src", name)
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "DESCRIPTION"), "w") as f:
            f.write(f"Package: {name}\nVersion: 1.0\n")
            if deps:
                f.write("Imports: " + ",\n    ".join(f"{x} (>= 0.1)" for x in deps) + "\n")
        for k, v in markers.items():
            with open(os.path.join(d, k), "w") as f:
                f.write(v)
        return pkglib.Pin.local(d)

    def library(self, pins):
        return pkglib.Library(pkglib.Engine("fake", self.fake, [self.input]), {p.name: p for p in pins}, self.cache)

    def installs(self):
        return open(self.log).read().split() if os.path.exists(self.log) else []


class Build(Fixture):
    def test_dependencies_install_first_and_failures_propagate(self):
        pins = [self.pkg("a"), self.pkg("b", ["a"]), self.pkg("c", ["b", "stats"], FAIL="Error: boom in PKG\n"),
                self.pkg("d", ["c"]), self.pkg("e", ["d", "a"])]
        out = self.library(pins).build(jobs=3, progress=lambda m: None)
        self.assertEqual([n for n in out], ["a", "b", "c", "d", "e"])
        self.assertEqual({n: o["state"] for n, o in out.items()},
                         {"a": "installed", "b": "installed", "c": "install-failed",
                          "d": "dependency-failed", "e": "dependency-failed"})
        self.assertEqual(out["c"]["cause"], "boom in <pkg>")
        self.assertEqual(out["d"]["cause"], "dependency c")
        self.assertLess(self.installs().index("a"), self.installs().index("b"))
        self.assertNotIn("d", self.installs())

    def test_a_dependent_names_every_failed_dependency(self):
        # (not the first to finish: the ranking must not follow timing)
        pins = [self.pkg("a", FAIL="Error: x\n"), self.pkg("b", FAIL="Error: y\n"), self.pkg("c", ["b", "a"])]
        out = self.library(pins).build(jobs=2, progress=lambda m: None)
        self.assertEqual(out["c"]["blocked_by"], ["a", "b"])

    def test_a_killed_install_leaves_no_lock_behind(self):
        lib = self.library([self.pkg("a")])
        os.makedirs(os.path.join(lib.path, "00LOCK-a"))
        lib.build(progress=lambda m: None)
        self.assertFalse(os.path.exists(os.path.join(lib.path, "00LOCK-a")))

    def test_a_dependent_of_a_failed_download_is_built_once_it_arrives(self):
        pins = [self.pkg("a"), self.pkg("b", ["a"])]
        lib = self.library(pins)
        real = lib.tarball

        def down(name):
            if name == "a":
                raise OSError("mirror down")
            return real(name)
        lib.deps("b")  # (read before the mirror goes down)
        lib.tarball = down
        out = lib.build(progress=lambda m: None)
        self.assertEqual((out["a"]["state"], out["b"]["state"]), ("install-failed", "dependency-failed"))
        self.assertTrue(out["a"]["cause"].startswith("fetch:"))
        out = self.library(pins).build(progress=lambda m: None)
        self.assertEqual((out["a"]["state"], out["b"]["state"]), ("installed", "installed"))

    def test_a_dependent_of_a_final_failure_is_recorded_again_not_installed(self):
        pins = [self.pkg("a", FAIL="Error: no\n"), self.pkg("b", ["a"])]
        self.library(pins).build(progress=lambda m: None)
        out = self.library(pins).build(progress=lambda m: None)
        self.assertEqual(out["b"]["state"], "dependency-failed")
        self.assertEqual(self.installs(), ["a"], "neither a (final) nor b (blocked) ran again")

    def test_outcomes_persist_and_a_failure_is_final_for_its_key(self):
        pins = [self.pkg("a"), self.pkg("b", FAIL="Error: no\n")]
        lib = self.library(pins)
        lib.build(progress=lambda m: None)
        self.assertEqual(sorted(self.installs()), ["a", "b"])
        again = self.library(pins)
        self.assertEqual(again.path, lib.path)
        again.build(progress=lambda m: None)
        self.assertEqual(sorted(self.installs()), ["a", "b"], "nothing rebuilt or retried")
        again.build(fresh=True, progress=lambda m: None)
        self.assertEqual(len(self.installs()), 4, "fresh rebuilds everything")

    def test_the_key_follows_the_engine_inputs_and_the_pins(self):
        a = self.pkg("a")
        k1 = self.library([a]).key
        with open(self.input, "w") as f:
            f.write("v2\n")
        k2 = self.library([a]).key
        self.assertNotEqual(k1, k2)
        with open(os.path.join(self.root, "src", "a", "R.R"), "w") as f:
            f.write("f <- 1\n")
        self.assertNotEqual(self.library([pkglib.Pin.local(os.path.join(self.root, "src", "a"))]).key, k2)

    def test_a_missing_engine_input_is_an_error_not_an_empty_hash(self):
        engine = pkglib.Engine("fake", self.fake, [os.path.join(self.root, "nope")])
        with self.assertRaises(FileNotFoundError):
            engine.key()

    def test_a_cycle_is_reported(self):
        lib = self.library([self.pkg("a", ["b"]), self.pkg("b", ["a"])])
        with self.assertRaises(ValueError):
            lib.closure()

    def test_a_hang_is_a_timeout(self):
        pins = [self.pkg("a", HANG="")]
        real = pkglib.INSTALL_LIMIT
        pkglib.INSTALL_LIMIT = 1
        try:
            out = self.library(pins).build(progress=lambda m: None)
        finally:
            pkglib.INSTALL_LIMIT = real
        self.assertEqual(out["a"]["state"], "timeout")

    def test_only_the_closure_of_the_names_is_built(self):
        pins = [self.pkg("a"), self.pkg("b", ["a"]), self.pkg("z")]
        out = self.library(pins).build(["b"], progress=lambda m: None)
        self.assertEqual(list(out), ["a", "b"])
        self.assertNotIn("z", self.installs())


class StoreBuild(Fixture):
    """The store: each package built once per entry key, libraries linking it."""

    def build(self, pins, **kw):
        lines = []
        lib = self.library(pins)
        out = lib.build(progress=lines.append, **kw)
        return lib, out, lines

    def bump(self, name, deps=()):
        """`name`'s pin with new content (a new version of its source)."""
        with open(os.path.join(self.root, "src", name, "NEWS"), "a") as f:
            f.write("x\n")
        return pkglib.Pin.local(os.path.join(self.root, "src", name))

    def test_a_second_library_links_what_the_first_built(self):
        a, b = self.pkg("a"), self.pkg("b", ["a"])
        first, _, _ = self.build([a, b])
        second, out, lines = self.build([a, b, self.pkg("c")])
        self.assertNotEqual(first.path, second.path)
        self.assertEqual(self.installs(), ["a", "b", "c"], "a and b built once")
        self.assertEqual(second.counts, {"built": 1, "linked": 2, "kept": 0, "failed": 0})
        self.assertIn("built 1, linked 2 from the store", lines[-1])
        f1, f2 = (os.path.join(lib.path, "b", "DESCRIPTION") for lib in (first, second))
        self.assertEqual(os.stat(f1).st_ino, os.stat(f2).st_ino, "hard links, not copies")
        self.assertEqual({o["state"] for o in out.values()}, {"installed"})

    def test_a_pin_bump_rebuilds_that_package_and_its_dependents_only(self):
        a, b, c, d = self.pkg("a"), self.pkg("b", ["a"]), self.pkg("c", ["b"]), self.pkg("d")
        self.build([a, b, c, d])
        _, _, lines = self.build([a, self.bump("b"), c, d])
        self.assertEqual(self.installs()[4:], ["b", "c"])
        self.assertIn("built 2, linked 2 from the store", lines[-1])

    def test_a_failure_is_final_for_its_entry_and_its_log_comes_with_it(self):
        pins = [self.pkg("a", FAIL="Error: no\n"), self.pkg("b", ["a"])]
        self.build(pins)
        lib, out, lines = self.build(pins + [self.pkg("c")])
        self.assertEqual(self.installs(), ["a", "c"])
        self.assertEqual((out["a"]["state"], out["b"]["state"]), ("install-failed", "dependency-failed"))
        self.assertIn("Error: no", pkglib._read(lib.log("a")))
        self.assertIn("1 failure(s) from the store", lines[-1])

    def test_the_view_keeps_what_it_holds_without_the_store(self):
        import shutil
        pins = [self.pkg("a")]
        lib, _, _ = self.build(pins)
        shutil.rmtree(lib.store.root)
        again, _, lines = self.build(pins)
        self.assertEqual(self.installs(), ["a"])
        self.assertEqual(again.counts["kept"], 1)

    def test_a_fresh_build_uses_nothing_from_the_store_and_reports_what_changed(self):
        pins = [self.pkg("a"), self.pkg("b"), self.pkg("c", ["a"])]
        self.build(pins)
        os.environ["FAKE_R_FAIL"] = "a"
        try:
            lib, out, lines = self.build(pins, fresh=True)
        finally:
            os.environ.pop("FAKE_R_FAIL")
        self.assertEqual(self.installs(), ["a", "b", "c", "a", "b"])
        self.assertEqual((lib.cold, lib.cold_same), ({"a": ["installed", "install-failed"]}, 1))
        self.assertTrue(any("1 the same, 1 differ" in m and "a: store installed, fresh install-failed" in m
                            for m in lines))
        with open(os.path.join(lib.path, ".pkglib", "cold.json")) as f:
            self.assertEqual(json.load(f)["differ"], {"a": ["installed", "install-failed"]})
        # (the fresh outcome replaced the entry: the next library gets it)
        _, out, _ = self.build(pins + [self.pkg("d")])
        self.assertEqual((out["a"]["state"], out["c"]["state"]), ("install-failed", "dependency-failed"))
        self.assertEqual(self.installs()[5:], ["d"])

    def test_staging_leaves_nothing_behind(self):
        lib, _, _ = self.build([self.pkg("a"), self.pkg("b", FAIL="Error: no\n")])
        self.assertEqual(os.listdir(os.path.join(lib.store.root, ".tmp")), [])
        entry = lib.store.path(lib.outcomes()["b"]["key"])
        self.assertEqual(sorted(os.listdir(entry)), ["entry.json", "log", "pkg"])
        self.assertEqual(os.listdir(os.path.join(entry, "pkg")), [])

    def test_the_first_build_to_publish_an_entry_wins(self):
        store = pkglib.Store(os.path.join(self.root, "store"))
        for state in ("installed", "install-failed"):
            staged = store.staging("k" * 64)
            store.publish("k" * 64, staged, {"state": state})
        self.assertEqual(store.get("k" * 64)["state"], "installed")
        self.assertEqual(os.listdir(os.path.join(store.root, ".tmp")), [])


class ExportKeys(Fixture):
    """robigo's exports are checked per entry: a successful entry holds while
    every runtime symbol it imports is exported; a failed one is retried on
    any change of the export list."""

    def setUp(self):
        super().setUp()
        from unittest import mock
        self.exports = os.path.join(self.root, "exports")
        self.export("Rf_x", "Rf_y")
        # (the fake engine's "shared objects": a NEEDS file the install copies)
        read = lambda p: set(open(p, "rb").read().split())  # noqa: E731
        for patch in (mock.patch.object(pkglib, "exported", lambda p: b"\n".join(sorted(read(p)))),
                      mock.patch.object(pkglib, "imported", lambda path: read(os.path.join(path, "NEEDS"))
                                        if os.path.exists(os.path.join(path, "NEEDS")) else set())):
            patch.start()
            self.addCleanup(patch.stop)

    def export(self, *syms):
        with open(self.exports, "w") as f:
            f.write("\n".join(syms) + "\n")

    def library(self, pins):
        engine = pkglib.Engine("fake", self.fake, [self.input], env={"FAKE_R_EXPORTS": self.exports},
                               exports=self.exports)
        return pkglib.Library(engine, {p.name: p for p in pins}, self.cache)

    def build(self, pins):
        lib = self.library(pins)
        return lib, lib.build(progress=lambda m: None)

    def pins(self):
        return [self.pkg("a", NEEDS="Rf_x"), self.pkg("b", NEEDS="Rf_new"), self.pkg("c"),
                self.pkg("d", ["a"]), self.pkg("e", NEEDS="Rf_y")]

    def test_a_new_export_retries_the_failures_only(self):
        pins = self.pins()
        first, out = self.build(pins)
        self.assertEqual(out["b"]["cause"], "undefined symbol: Rf_new")
        self.assertEqual(first.store.get(out["a"]["key"])["imports"], ["Rf_x"])
        self.export("Rf_x", "Rf_y", "Rf_new")
        second, out = self.build(pins)
        self.assertNotEqual(second.path, first.path, "a new export list is a new view")
        self.assertEqual(second.engine.store_key(), first.engine.store_key(), "and the same store")
        self.assertEqual(self.installs()[5:], ["b"])
        self.assertEqual(out["b"]["state"], "installed")
        self.assertEqual(second.counts, {"built": 1, "linked": 4, "kept": 0, "failed": 0})

    def test_a_removed_export_rebuilds_exactly_its_importers(self):
        pins = self.pins()
        self.build(pins)
        self.export("Rf_y")
        lib, out = self.build(pins)
        # (a imported Rf_x; b failed with the old list; c, d and e hold)
        self.assertEqual(sorted(self.installs()[5:]), ["a", "b"])
        self.assertEqual((out["a"]["state"], out["d"]["state"]), ("install-failed", "dependency-failed"))
        self.assertEqual({n: out[n]["state"] for n in "ce"}, {"c": "installed", "e": "installed"})
        # (the replaced entry is the one a later library finds)
        _, again = self.build(pins + [self.pkg("f")])
        self.assertEqual(again["a"]["state"], "install-failed")
        self.assertEqual(self.installs()[7:], ["f"])


class Complete(Fixture):
    """`complete` (the stamp the package cache saves on): a full build that
    returned with every package settled for good."""

    def stamp(self, lib):
        return os.path.exists(os.path.join(lib.path, pkglib.COMPLETE))

    def test_a_full_build_stamps_the_library_failures_and_all(self):
        lib = self.library([self.pkg("a"), self.pkg("b", ["a"], FAIL="Error: no\n")])
        lib.build(progress=lambda m: None)
        self.assertTrue(self.stamp(lib))

    def test_a_build_that_dies_leaves_no_stamp_even_over_an_earlier_one(self):
        pins = [self.pkg("a"), self.pkg("b")]
        lib = self.library(pins)
        lib.build(progress=lambda m: None)
        again = self.library(pins)

        def dies(*a):
            raise KeyboardInterrupt  # (a cancelled job, an OOM kill: build never returns)
        again._install = dies
        # (b's outcome lost, and the store without it: the stamped library
        # has work again, not fresh)
        import shutil
        shutil.rmtree(again.store.root)
        with open(os.path.join(again.path, ".pkglib", "outcomes.json")) as f:
            o = json.load(f)
        del o["b"]
        with open(os.path.join(again.path, ".pkglib", "outcomes.json"), "w") as f:
            json.dump(o, f)
        with self.assertRaises(KeyboardInterrupt):
            again.build(progress=lambda m: None)
        self.assertFalse(self.stamp(again))

    def test_a_named_build_is_not_the_whole_library(self):
        lib = self.library([self.pkg("a"), self.pkg("b")])
        lib.build(["a"], progress=lambda m: None)
        self.assertFalse(self.stamp(lib))
        lib.build(progress=lambda m: None)
        lib.build(["a"], progress=lambda m: None)
        self.assertTrue(self.stamp(lib), "a named build keeps a full build's stamp")


class Mirror(http.server.BaseHTTPRequestHandler):
    """Serves `files` ({path: bytes}); a path in `cut` sends a tenth of its
    body and closes (a mirror that drops the connection mid-transfer), `cut`
    times (default every time)."""
    files, cut = {}, {}

    def do_GET(self):
        body = self.files.get(self.path)
        if body is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        left = self.cut.get(self.path, 0)
        if left:
            self.cut[self.path] = left - 1
        self.wfile.write(body[:len(body) // 10] if left else body)

    def log_message(self, *args):
        pass


class Download(Fixture):
    def setUp(self):
        super().setUp()
        Mirror.files, Mirror.cut = {}, {}
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mirror)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.sleep, pkglib.time.sleep = pkglib.time.sleep, lambda s: None  # (fetch's back-off)

    def tearDown(self):
        pkglib.time.sleep = self.sleep
        self.server.shutdown()
        self.server.server_close()
        super().tearDown()

    def served(self, name):
        """A URL pin of a package `pkg` made, its tarball on the mirror."""
        local = self.pkg(name)
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as t:
            t.add(local.path, arcname=name)
        Mirror.files[f"/{name}.tar.gz"] = body = buf.getvalue()
        import hashlib
        url = f"http://127.0.0.1:{self.server.server_address[1]}/{name}.tar.gz"
        return pkglib.Pin(name, "1.0", url, hashlib.sha256(body).hexdigest())

    def test_a_transfer_cut_mid_body_is_a_fetch_outcome_not_a_traceback(self):
        pin = self.served("a")
        Mirror.cut["/a.tar.gz"] = 99
        out = self.library([pin]).build(progress=lambda m: None)
        self.assertEqual(out["a"]["state"], "install-failed")
        self.assertTrue(out["a"]["cause"].startswith("fetch:"), out["a"]["cause"])

    def test_a_dead_pin_fails_alone_and_the_next_build_retries_it(self):
        x = self.served("x")
        dead = pkglib.Pin("x", "1.0", x.url.replace("/x.tar.gz", "/gone.tar.gz"), x.sha256)
        pins = [dead, self.pkg("a"), self.pkg("b", ["x"])]
        out = self.library(pins).build(progress=lambda m: None)
        self.assertEqual({n: o["state"] for n, o in out.items()},
                         {"a": "installed", "b": "dependency-failed", "x": "install-failed"})
        self.assertTrue(out["x"]["cause"].startswith("fetch:"), out["x"]["cause"])
        # (the mirror is back: same pins, same key, x and b are tried again)
        Mirror.files["/gone.tar.gz"] = Mirror.files["/x.tar.gz"]
        out = self.library(pins).build(progress=lambda m: None)
        self.assertEqual({n: o["state"] for n, o in out.items()},
                         {"a": "installed", "b": "installed", "x": "installed"})
        self.assertEqual(sorted(self.installs()), ["a", "b", "x"])

    def test_a_cut_transfer_is_retried(self):
        pin = self.served("a")
        Mirror.cut["/a.tar.gz"] = 1
        out = self.library([pin]).build(progress=lambda m: None)
        self.assertEqual(out["a"]["state"], "installed")

    def test_a_cut_transfer_at_install_is_a_fetch_outcome(self):
        # (after the scheduler read the DESCRIPTIONs: _install's own fetch)
        lib = self.library([self.served("a")])
        lib.deps("a")

        def cut(name):
            raise http.client.IncompleteRead(b"", 10)
        lib.tarball = cut
        out = lib.build(progress=lambda m: None)
        self.assertTrue(out["a"]["cause"].startswith("fetch:"), out["a"]["cause"])

    def dead(self):
        x = self.served("x")
        return pkglib.Pin("x", "1.0", x.url.replace("/x.tar.gz", "/gone.tar.gz"), x.sha256)

    def test_the_report_after_a_failed_download_does_not_fetch_again(self):
        pins = [self.dead(), self.pkg("a"), self.pkg("b", ["x"])]
        lib = self.library(pins)
        lib.build(progress=lambda m: None)
        gets = []
        real = pkglib.fetch
        pkglib.fetch = lambda *a: gets.append(a) or real(*a)
        try:
            rows = lib.triage(lib.load(["a"]))
        finally:
            pkglib.fetch = real
        self.assertEqual(gets, [], "the build's failure stands for this run")
        self.assertIsNone(rows["x"]["deps"], "unknown: no DESCRIPTION")
        self.assertEqual(rows["b"]["deps"], ["x"])
        ranked = pkglib.rank(rows)
        self.assertEqual([(n, own, blocked) for _, n, own, blocked in ranked], [(2, ["x"], ["b", "x"])])

    def test_a_later_run_reports_without_the_dead_pin_s_tarball(self):
        pins = [self.dead(), self.pkg("a"), self.pkg("b", ["x"])]
        self.library(pins).build(progress=lambda m: None)
        lib = self.library(pins)  # (another process: the mirror is still down)
        lib.build(["a"], progress=lambda m: None)
        self.assertEqual(set(lib.triage(names=["a"])), {"a"})
        rows = lib.triage()
        self.assertIsNone(rows["x"]["deps"])
        self.assertEqual(rows["b"]["state"], "dependency-failed")

    def test_the_same_library_retries_in_its_next_build(self):
        pins = [self.dead(), self.pkg("b", ["x"])]
        lib = self.library(pins)
        lib.build(progress=lambda m: None)
        Mirror.files["/gone.tar.gz"] = Mirror.files["/x.tar.gz"]
        out = lib.build(progress=lambda m: None)
        self.assertEqual({n: o["state"] for n, o in out.items()}, {"b": "installed", "x": "installed"})
        self.assertEqual(lib.triage()["x"]["deps"], [])

    def test_a_failed_download_leaves_the_library_unstamped(self):
        x = self.served("x")
        pins = [pkglib.Pin("x", "1.0", x.url.replace("/x.tar.gz", "/gone.tar.gz"), x.sha256), self.pkg("a")]
        lib = self.library(pins)
        lib.build(progress=lambda m: None)
        self.assertFalse(os.path.exists(os.path.join(lib.path, pkglib.COMPLETE)), "x is retried, not final")


class Load(Fixture):
    def test_load_states_and_ranking(self):
        pins = [self.pkg("a", LOADFAIL="Error: robigo: 'foo' is not implemented yet\n"),
                self.pkg("b", ["a"]), self.pkg("c", CRASH=""),
                self.pkg("d", FAIL="x.so: undefined symbol: Rf_bar\n"), self.pkg("e", ["d"]),
                self.pkg("f", ["d"]), self.pkg("g")]
        lib = self.library(pins)
        lib.build(jobs=2, progress=lambda m: None)
        loads = lib.load(["a", "b", "c", "g"], jobs=2)
        self.assertEqual({n: o["state"] for n, o in loads.items()},
                         {"a": "load-error", "b": "loaded", "c": "crash", "g": "loaded"})
        ranked = pkglib.rank(lib.triage(loads))
        self.assertEqual(ranked[0][:3], ("undefined symbol: Rf_bar", 3, ["d"]))
        self.assertEqual(ranked[0][3], ["d", "e", "f"])
        causes = [c for c, *_ in ranked]
        self.assertIn("robigo: 'foo' is not implemented yet", causes)


class FirstError(unittest.TestCase):
    def test_patterns(self):
        cases = [
            ("** libs\nfoo.c:3:1: error: unknown type name 'SEXP'\nERROR: compilation failed for package 'x'\n",
             "compile error: unknown type name 'SEXP'"),
            ("Error in dyn.load(file, DLLpath = DLLpath, ...) :\n  unable to load shared object "
             "'/tmp/RtmpAb/00LOCK-x/00new/x/libs/x.so':\n  /tmp/x.so: undefined symbol: R_foo\n",
             "undefined symbol: R_foo"),
            ("Error in loadNamespace(j <- i[[1L]], c(lib.loc, .libPaths()), versionCheck = vI[[j]]) :\n"
             "  there is no package called ‘zz’\nCalls: <Anonymous> ...\n",
             "there is no package called 'zz'"),
            ("thread 'main' panicked at crates/a.rs:1:2:\nindex out of bounds\n", "panic: index out of bounds"),
            ("ERROR: lazy loading failed for package 'x'\n", "ERROR: lazy loading failed for package '<pkg>'"),
            ("installing to /x/libs\nSegmentation fault (core dumped)\nERROR: loading failed\n",
             "crash: Segmentation fault (ERROR: loading failed)"),
            ("", "no output"),
            # rJava's configure: the error is one word, the next line says why
            ("checking Java support in R... configure: error: absent\n"
             "R was configured without Java support. Please run\nR CMD javareconf\n"
             "ERROR: configuration failed for package 'x'\n",
             "configure error: absent: R was configured without Java support."),
            ("checking for gsl-config... no\nconfigure: error: gsl-config not found, is GSL installed?\n"
             "ERROR: configuration failed for package 'x'\n",
             "configure error: gsl-config not found, is GSL installed?"),
            # a source file no rule of Makeconf compiles (deldir's .f90)
            ("** libs\nmake: *** No rule to make target 'acchk.o', needed by 'x.so'.  Stop.\n"
             "ERROR: compilation failed for package 'x'\n",
             "make: No rule to make target '<file>.o', needed by '<pkg>.so'"),
            # (a recursive make names its level)
            ("make[1]: *** No rule to make target 'b.o', needed by 'x.so'.  Stop.\n",
             "make: No rule to make target '<file>.o', needed by '<pkg>.so'"),
        ]
        for log, want in cases:
            self.assertEqual(pkglib.first_error(log, "x"), want, log)


if __name__ == "__main__":
    unittest.main()
