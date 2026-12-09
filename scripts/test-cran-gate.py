#!/usr/bin/env python3
"""Check that a hung package times out, with its whole process tree killed,
and that every gated package is recorded by GNU R 4.6.2."""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import stat
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('gate', Path(__file__).with_name('cran-gate.py'))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

# Like R CMD INSTALL running a compiler: the process that hangs is a child,
# and the leader ignores the polite signal.
HANG = """#!/bin/sh
trap '' TERM
sh -c 'trap "" TERM; echo $$ > "$0"; while :; do sleep 1; done' "{pidfile}" &
echo partial output
wait
"""


def alive(pid):
    """A zombie is dead: a container without an init never reaps orphans."""
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0] != 'Z'
    except (FileNotFoundError, ProcessLookupError):
        # gone between open() and read(): reading a vanished task's stat is ESRCH
        return False


class Timeouts(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)
        self.pidfile = os.path.join(self.dir, 'child.pid')
        self.fake = os.path.join(self.dir, 'robigo')
        Path(self.fake).write_text(HANG.format(pidfile=self.pidfile))
        os.chmod(self.fake, os.stat(self.fake).st_mode | stat.S_IEXEC)

    def child(self):
        for _ in range(100):
            if os.path.exists(self.pidfile) and Path(self.pidfile).read_text().strip():
                return int(Path(self.pidfile).read_text())
            time.sleep(0.05)
        self.fail('the fake robigo never started its child')

    def assert_killed(self, pid):
        for _ in range(100):
            if not alive(pid):
                return
            time.sleep(0.05)
        os.kill(pid, 9)
        self.fail('the child outlived the timeout')

    def check_group_killed(self):
        with patch.object(gate, 'KILL_GRACE', 0.2):
            with self.assertRaises(gate.StepTimeout) as e:
                gate.run_step('test', [self.fake], 1)
        self.assert_killed(self.child())
        self.assertEqual((e.exception.step, e.exception.limit), ('test', 1))
        self.assertIn('partial output', e.exception.output)

    def test_kills_the_process_group(self):
        with patch.dict(os.environ, ROBIGO_NO_MEMORY_CAP='1'):
            self.check_group_killed()

    @unittest.skipUnless(shutil.which('systemd-run'), 'no systemd-run')
    def test_kills_the_process_group_under_the_memory_cap(self):
        self.check_group_killed()

    def test_finishing_steps_are_not_affected(self):
        with patch.dict(os.environ, ROBIGO_NO_MEMORY_CAP='1'):
            p = gate.run_step('test', ['sh', '-c', 'echo out; echo err >&2; exit 3'], 5)
        self.assertEqual((p.returncode, p.stdout, p.stderr), (3, 'out\n', 'err\n'))

    def test_run_reports_timeout_and_goes_on(self):
        """A hung package is its own outcome, and the next one still runs."""
        a = SimpleNamespace(pkgs=['hung@1.0', 'next@1.0'], tests='tests', diff=False)
        calls = []

        def test(pkg):
            calls.append(pkg.name)
            if pkg.name == 'hung':
                raise gate.StepTimeout('test', 600, '')
            return gate.Outcome(pkg.version, 2, 0, [], [])

        out = io.StringIO()
        with patch.object(gate, 'robigo_test', test), patch.object(gate, 'entry', lambda _: None), \
                patch('json.load', lambda _: {'next': {'version': '1.0', 'passed': 2, 'failed': 0}}), \
                contextlib.redirect_stdout(out), self.assertRaises(SystemExit) as e:
            gate.cmd_run(a)
        self.assertEqual(calls, ['hung', 'next'])
        self.assertEqual(e.exception.code, 1)
        self.assertIn('hung 1.0: TIMEOUT (test after 600s)', out.getvalue())
        self.assertIn(' - hung: timeout (test after 600s)', out.getvalue())

    def test_run_needs_a_tests_directory(self):
        """An unlisted package without --tests stops before anything runs,
        as record does, instead of testing the tarball's root."""
        def test(pkg):
            self.fail(f'ran {pkg}')

        with patch.object(gate, 'robigo_test', test), patch.object(gate, 'entry', lambda _: None), \
                patch('json.load', lambda _: {}), self.assertRaises(SystemExit) as e:
            gate.cmd_run(SimpleNamespace(pkgs=['x@1.0'], tests=None, diff=False))
        self.assertEqual(str(e.exception), 'cran-gate: x: pass --tests')


class Manifest(unittest.TestCase):
    def test_optional_fields(self):
        e = gate.parse_line('Rcpp 1.1.2 inst/tinytest runner=tinytest '
                            'needs=tinytest@1.4.3,inline@0.3.21 env=A=yes env=B=x=y')
        self.assertEqual(e, gate.Pkg('Rcpp', '1.1.2', 'inst/tinytest', 'tinytest',
                                     (('tinytest', '1.4.3'), ('inline', '0.3.21')),
                                     (('A', 'yes'), ('B', 'x=y'))))
        self.assertEqual(gate.parse_line('fastmap 1.2.0 tests/testthat'),
                         gate.Pkg('fastmap', '1.2.0', 'tests/testthat'))
        for bad in ('x 1 t runner=testthat', 'x 1 t needs=tinytest', 'x 1 t env=A', 'x 1 t foo=1'):
            with self.assertRaises(SystemExit):
                gate.parse_line(bad)


class Compare(unittest.TestCase):
    def test_a_file_that_differs_fails_with_equal_totals(self):
        """Two files trading an expectation keep the totals: still a mismatch,
        and the diff names both files."""
        want = {'p': {'version': '1', 'passed': 3, 'failed': 0, 'failures': [],
                      'files': ['a.R: 2 passed, 0 failed', 'b.R: 1 passed, 0 failed']}}
        got = gate.Outcome('1', 3, 0, [], ['a.R: 1 passed, 0 failed', 'b.R: 2 passed, 0 failed'])
        out = io.StringIO()
        with patch.object(gate, 'robigo_test', lambda pkg: got), \
                patch.object(gate, 'entry', lambda _: None), patch('json.load', lambda _: want), \
                contextlib.redirect_stdout(out), self.assertRaises(SystemExit):
            gate.cmd_run(SimpleNamespace(pkgs=['p@1'], tests='t', diff=True))
        self.assertIn('robigo only: file a.R: 1 passed, 0 failed', out.getvalue())
        self.assertIn('GNU R only:  file b.R: 1 passed, 0 failed', out.getvalue())


class Recordings(unittest.TestCase):
    def test_every_package_is_recorded_by_gnu_r_4_6_2(self):
        """The gate compares with the GNU R robigo targets, nothing older."""
        exp = json.loads(Path(gate.EXPECTED).read_text())
        names = [e.name for e in gate.manifest()]
        self.assertTrue(names)
        for name in names:
            self.assertIn(name, exp)
            self.assertTrue(exp[name].get('oracle', '').startswith('R version 4.6.2 '),
                            f'{name}: recorded by {exp[name].get("oracle")!r}')


if __name__ == '__main__':
    unittest.main()
