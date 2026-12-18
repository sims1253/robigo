#!/usr/bin/env python3
"""Tests for scripts/publish-crates.py (and the live workspace's set).

    python3 scripts/test-publish-crates.py
"""

import contextlib
import importlib.util
import io
import os
from pathlib import Path
import unittest
import unittest.mock

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("publish_crates", HERE / "publish-crates.py")
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)


def meta(*pkgs, outside=()):
    """Metadata of a workspace: each pkg is (name, publish, deps), deps a
    list of names or (name, kind); `outside`: packages that are not members."""
    packages = []
    for name, publish, deps in [*pkgs, *outside]:
        ds = [{"name": d, "kind": None} if isinstance(d, str) else {"name": d[0], "kind": d[1]} for d in deps]
        packages.append({"id": f"{name}-id", "name": name, "publish": None if publish else [], "dependencies": ds})
    return {"packages": packages, "workspace_members": [f"{p[0]}-id" for p in pkgs]}


class Plan(unittest.TestCase):
    def test_dependency_order(self):
        m = meta(("text", True, ["numerics", "data", "icu"]), ("numerics", True, []), ("data", True, ["icu"]),
                 ("syntax", True, ["bumpalo"]))
        self.assertEqual(pc.plan(m), (["data", "numerics", "syntax", "text"], []))

    def test_unpublishable_members_are_left_out(self):
        m = meta(("syntax", True, []), ("rt", False, ["syntax"]))
        self.assertEqual(pc.plan(m), (["syntax"], []))

    def test_path_only_dependency_is_refused(self):
        # #1252's case: a publishable crate on a `publish = false` member
        m = meta(("syntax", True, ["inputs"]), ("numerics", True, [("inputs", "build")]), ("inputs", False, []))
        order, errors = pc.plan(m)
        self.assertEqual(len(errors), 2, errors)
        self.assertTrue(errors[0].startswith("numerics depends on inputs, which is `publish = false`"), errors)
        self.assertTrue(errors[1].startswith("syntax depends on inputs"), errors)

    def test_dev_dependency_does_not_travel(self):
        m = meta(("syntax", True, [("conformance", "dev")]), ("conformance", False, []))
        self.assertEqual(pc.plan(m), (["syntax"], []))

    def test_non_member_with_a_member_name_is_ignored(self):
        # a crates.io dependency is not a workspace member, whatever it is called
        m = meta(("syntax", True, ["bumpalo"]), outside=[("bumpalo", True, [])])
        self.assertEqual(pc.plan(m), (["syntax"], []))

    def test_cycle(self):
        m = meta(("a", True, ["b"]), ("b", True, ["a"]), ("c", True, []))
        order, errors = pc.plan(m)
        self.assertEqual(order, ["c"])
        self.assertEqual(errors, ["no publish order for a, b (a dependency cycle among them, or behind one)"])

    def test_behind_a_cycle(self):
        # d is not in the cycle, but waits on it: the message must not say it is
        m = meta(("a", True, ["b"]), ("b", True, ["a"]), ("d", True, ["a"]))
        order, errors = pc.plan(m)
        self.assertEqual(order, [])
        self.assertEqual(errors, ["no publish order for a, b, d (a dependency cycle among them, or behind one)"])

    def test_metadata_failure_shows_cargo_stderr(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            open(os.path.join(d, "Cargo.toml"), "w").write("not toml [")
            with self.assertRaises(SystemExit) as cm:
                pc.metadata(d)
            self.assertIn("cargo metadata failed", str(cm.exception.code))


class Main(unittest.TestCase):
    M = meta(("text", True, ["numerics"]), ("numerics", True, []), ("rt", False, ["text"]))

    def main(self, *argv, m=None, rc=0):
        calls = []

        def run(cmd):
            calls.append(cmd)
            return rc

        out, err = io.StringIO(), io.StringIO()
        with unittest.mock.patch.object(pc, "metadata", lambda: m or self.M), \
                unittest.mock.patch.object(pc, "run", run), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pc.main(list(argv))
        return code, calls, out.getvalue(), err.getvalue()

    def test_list(self):
        self.assertEqual(self.main("list")[:3], (0, [], "numerics\ntext\n"))

    def test_check_packages_the_whole_set_at_once(self):
        code, calls, _, _ = self.main("check")
        self.assertEqual(code, 0)
        self.assertEqual(calls, [["cargo", "package", "--allow-dirty", "-p", "numerics", "-p", "text"]])

    def test_check_fails_with_cargo(self):
        self.assertEqual(self.main("check", rc=101)[0], 1)

    def test_check_refuses_before_building(self):
        m = meta(("syntax", True, ["inputs"]), ("inputs", False, []))
        code, calls, _, err = self.main("check", m=m)
        self.assertEqual((code, calls), (1, []))
        self.assertIn("syntax depends on inputs", err)

    def test_publish(self):
        self.assertEqual(self.main("publish")[1], [["cargo", "publish", "-p", "numerics", "-p", "text"]])
        self.assertEqual(self.main("publish", "--dry-run")[1],
                         [["cargo", "publish", "--dry-run", "-p", "numerics", "-p", "text"]])


class Live(unittest.TestCase):
    def test_workspace_set_is_consistent(self):
        order, errors = pc.plan(pc.metadata())
        self.assertEqual(errors, [])
        # what docs/distribution.md says is on crates.io
        for name in ("robigo-syntax", "robigo-numerics", "robigo-collate-data", "robigo-text"):
            self.assertIn(name, order)
        self.assertLess(order.index("robigo-collate-data"), order.index("robigo-text"))
        self.assertLess(order.index("robigo-numerics"), order.index("robigo-text"))
        # the runtime is not published (docs/distribution.md, crates.io status)
        for name in ("robigo-heap", "robigo-rtcore", "robigo-rt", "robigo-rtapi", "robigo-cli"):
            self.assertNotIn(name, order)


if __name__ == "__main__":
    unittest.main()
