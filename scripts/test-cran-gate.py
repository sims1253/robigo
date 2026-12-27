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

    def test_run_failure_headline(self):
        """A failed step is summed up by its die() headline, without the
        colon that introduced its diagnostic tail."""
        def test(pkg):
            gate.die('the test run exited with status 1:\nError in f() : boom')

        out = io.StringIO()
        with patch.object(gate, 'robigo_test', test), patch.object(gate, 'entry', lambda _: None), \
                patch('json.load', lambda _: {}), contextlib.redirect_stdout(out), self.assertRaises(SystemExit) as e:
            gate.cmd_run(SimpleNamespace(pkgs=['x@1.0'], tests='tests', diff=False))
        self.assertEqual(e.exception.code, 1)
        self.assertIn('x 1.0: FAIL (the test run exited with status 1)\n', out.getvalue())
        self.assertIn(' - x: the test run exited with status 1\n', out.getvalue())

    def test_run_needs_a_tests_directory(self):
        """An unlisted package without --tests stops before anything runs,
        as record does, instead of testing the tarball's root."""
        def test(pkg):
            self.fail(f'ran {pkg}')

        with patch.object(gate, 'robigo_test', test), patch.object(gate, 'entry', lambda _: None), \
                patch('json.load', lambda _: {}), self.assertRaises(SystemExit) as e:
            gate.cmd_run(SimpleNamespace(pkgs=['x@1.0'], tests=None, diff=False))
        self.assertEqual(str(e.exception), 'cran-gate: x: pass --tests')

    def test_run_parallel_preserves_order_and_collects_failures(self):
        """--jobs > 1 runs packages concurrently while reporting results in manifest order."""
        import threading
        a = SimpleNamespace(pkgs=['slow@1.0', 'fast@1.0', 'fail@1.0', 'neterr@1.0'], tests='tests', diff=False, jobs=4)
        started = threading.Barrier(4, timeout=5)

        def test(pkg):
            started.wait()
            if pkg.name == 'fail':
                gate.die('boom')
            if pkg.name == 'neterr':
                raise OSError('connection reset')
            return gate.Outcome(pkg.version, 2, 0, [], [])

        exp = {n: {'version': '1.0', 'passed': 2, 'failed': 0} for n in ('slow', 'fast', 'fail', 'neterr')}
        out = io.StringIO()
        with patch.object(gate, 'robigo_test', test), patch.object(gate, 'entry', lambda _: None), \
                patch('json.load', lambda _: exp), contextlib.redirect_stdout(out), \
                self.assertRaises(SystemExit) as e:
            gate.cmd_run(a)
        self.assertEqual(e.exception.code, 1)
        lines = [ln for ln in out.getvalue().splitlines() if ln.startswith(('slow ', 'fast ', 'fail ', 'neterr '))]
        self.assertEqual([ln.split()[0] for ln in lines], ['slow', 'fast', 'fail', 'neterr'])
        self.assertIn('2/4 package(s) match GNU R; failing: fail, neterr', out.getvalue())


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


    def test_known_differences_pass_and_must_stay_current(self):
        """A package passes with exactly its known differences: a new one
        fails, and so does a known one that went away."""
        want = {'version': '1', 'passed': 3, 'failed': 0, 'failures': [],
                'files': ['a.R: 2 passed, 0 failed', 'b.R: 1 passed, 0 failed']}
        got = gate.Outcome('1', 2, 1, ['a.R test 7'], ['a.R: 1 passed, 1 failed', 'b.R: 1 passed, 0 failed'])
        diff = gate.differences(got, want)
        self.assertEqual(diff, ['robigo only: total 2 passed, 1 failed', 'GNU R only:  total 3 passed, 0 failed',
                                'robigo only: file a.R: 1 passed, 1 failed', 'GNU R only:  file a.R: 2 passed, 0 failed',
                                'robigo only: expectation a.R test 7'])
        self.assertEqual(gate.judge(got, want, diff), (True, []))
        same, why = gate.judge(got, want, diff[:-1])
        self.assertFalse(same)
        self.assertEqual(why, ['  robigo only: expectation a.R test 7'])
        same, why = gate.judge(got, want, diff + ['robigo only: expectation a.R test 8'])
        self.assertFalse(same)
        self.assertIn('no longer differs', why[0])
        self.assertEqual(gate.judge(want_outcome(want), want, []), (True, []))

    def test_a_repeated_line_is_a_difference(self):
        """Lines compare as multisets: a failure or script line robigo
        reports twice where GNU R has it once is a difference, known or not."""
        want = {'version': '1', 'passed': 2, 'failed': 1, 'failures': ['a.R test 7'],
                'files': ['a.R: 2 passed, 1 failed']}
        got = gate.Outcome('1', 2, 1, ['a.R test 7', 'a.R test 7'], ['a.R: 2 passed, 1 failed'] * 2)
        diff = gate.differences(got, want)
        self.assertEqual(diff, ['robigo only: file a.R: 2 passed, 1 failed', 'robigo only: expectation a.R test 7'])
        self.assertFalse(gate.judge(got, want, [])[0])
        known = ['robigo only: expectation a.R test 7']
        self.assertEqual(gate.judge(got, want, known),
                         (False, ['  robigo only: file a.R: 2 passed, 1 failed']))

    def test_a_line_robigo_repeats_can_be_known(self):
        """GNU R fails a test once, robigo three times: the two extra lines
        are known by listing the line twice in known.tsv."""
        want = {'version': '1', 'passed': 0, 'failed': 1, 'failures': ['a.R test 7'], 'files': []}
        got = gate.Outcome('1', 0, 3, ['a.R test 7'] * 3, [])
        line = 'robigo only: expectation a.R test 7'
        with tempfile.TemporaryDirectory() as d:
            f = Path(d, 'known.tsv')
            f.write_text(f'p\trobigo only: total 0 passed, 3 failed\np\tGNU R only:  total 0 passed, 1 failed\n'
                         f'p\t{line}\np\t{line}\n')
            known = gate.known_differences(str(f))['p']
        self.assertEqual(gate.judge(got, want, known), (True, []))
        self.assertFalse(gate.judge(got, want, known[:-1])[0])

    def test_datatable_runner_takes_no_other_tests(self):
        with patch.object(gate, 'entry', lambda _: gate.Pkg('data.table', '1', 'inst/tests', 'datatable')):
            self.assertEqual(gate.resolve('data.table').tests, 'inst/tests')
            with self.assertRaises(SystemExit):
                gate.resolve('data.table', tests='inst/nonexistent')

    def test_notes_are_shown_not_compared(self):
        out = 'p 1: 1 expectations passed, 0 failed\n= a.R: stopped outside test()\n# a.R: took 3s in /x\n'
        got = gate.report(out)
        self.assertEqual(got.files, ['a.R: stopped outside test()'])
        self.assertEqual(got.notes, ('a.R: took 3s in /x', 'output: a.R: (none)'))
        want = {'version': '1', 'passed': 1, 'failed': 0, 'failures': [], 'files': ['a.R: stopped outside test()']}
        self.assertEqual(gate.judge(got, want, []), (True, []))

    def test_record_refuses_runs_that_did_not_test(self):
        ok = gate.Outcome('1', 3, 0, [], ['a.R: 3 passed, 0 failed'])
        self.assertEqual(gate.unrecordable(ok), '')
        self.assertEqual(gate.unrecordable(gate.Outcome('1', 0, 0, [], [])), 'no tests ran')
        self.assertIn('b.R', gate.unrecordable(ok._replace(files=ok.files + ['b.R: stopped outside test()'])))
        self.assertIn('b.R', gate.unrecordable(ok._replace(files=ok.files + ['b.R: error boom'])))
        aborted = gate.report('p 1: 2 expectations passed, 1 failed\n - test my feature.R ABORTED: boom\n'
                              '# aborted test my feature.R\n')
        self.assertIn('aborted test my feature.R', gate.unrecordable(aborted))
        self.assertEqual(gate.unrecordable(gate.Outcome('1', 2, 1, ['test-status.R ABORTED: includes the id true'], [])), '')
        self.assertIn('error', gate.unrecordable(ok._replace(files=ok.files + ['test my feature.R: error x'])))
        self.assertEqual(gate.unrecordable(gate.Outcome('1', 2, 1, ['test-a.R: prints ABORTED: for failed jobs'], [])), '')
        dt = ok._replace(files=['getDTthreads(): 2'] + ok.files)
        self.assertEqual(gate.unrecordable(dt), '')
        self.assertIn('not 2', gate.unrecordable(dt._replace(files=['getDTthreads(): 1'] + ok.files)))

    def test_a_stop_shows_its_own_scripts_output(self):
        out = ('@@ start a.R\nwarning table\n@@ start b.R\n' + 'b output\n' * 30 +
               'p 1: 1 expectations passed, 0 failed\n= a.R: stopped outside test()\n= b.R: 1 passed, 0 failed\n'
               '@@ start a.R\nError: boom\n@@ start b.R\nb stderr\n')
        self.assertEqual(gate.report(out).notes, ('output: a.R: warning table', 'output: a.R: Error: boom'))

    def test_a_silent_stop_borrows_no_other_scripts_output(self):
        out = ('@@ start a.R\n@@ start b.R\nb output\np 1: 1 expectations passed, 0 failed\n'
               '= a.R: stopped outside test()\n= b.R: 1 passed, 0 failed\n')
        self.assertEqual(gate.report(out).notes, ('output: a.R: (none)',))

    def test_a_silent_stop_shows_none_not_the_preamble(self):
        out = ('@@ start\n@@ start a.R\np 1: 1 expectations passed, 0 failed\n= a.R: stopped outside test()\n'
               '@@ start\nWarning: startup\n@@ start a.R\n')
        self.assertEqual(gate.report(out).notes, ('output: a.R: (none)',))

    def test_echoed_code_is_not_a_scripts_output(self):
        out = ('@@ start\n@@ start z.R\n> writeLines(per)\n+ x\np 1: 1 expectations passed, 0 failed\n'
               '= z.R: stopped outside test()\n')
        self.assertEqual(gate.report(out).notes, ('output: z.R: (none)',))

    def test_inherited_package_settings_are_dropped(self):
        self.assertFalse([k for k in gate.ENV if k.startswith(('R_DATATABLE_', 'TEST_DATA_TABLE_', 'OMP_'))])

    def test_a_stop_keeps_the_output_before_it(self):
        out = ('boom: permission denied\np 1: 1 expectations passed, 0 failed\n'
               '= a.R: stopped outside test()\n# a.R: wrapper\n')
        self.assertEqual(gate.report(out).notes, ('a.R: wrapper', 'output: a.R: boom: permission denied'))

    def test_oracle_library_is_per_package(self):
        a = gate.oracle_lib('R 4.6.2', gate.Pkg('a', '1', 't'))
        b = gate.oracle_lib('R 4.6.2', gate.Pkg('b', '1', 't'))
        c = gate.oracle_lib('R 4.6.2', gate.Pkg('a', '1', 't', needs=(('x', '1'),)))
        self.assertEqual(len({a, b, c}), 3)
        self.assertEqual(os.path.dirname(a), os.path.dirname(b))

    def test_known_file_format(self):
        with tempfile.TemporaryDirectory() as d:
            f = Path(d, 'known.tsv')
            f.write_text('# cause, owner\n\np\trobigo only: expectation x\np\tGNU R only:  total 1\n')
            self.assertEqual(gate.known_differences(str(f)),
                             {'p': ['robigo only: expectation x', 'GNU R only:  total 1']})
            f.write_text('p\t  robigo only: y ERROR: \n')
            self.assertEqual(gate.known_differences(str(f)), {'p': ['robigo only: y ERROR: ']})
            f.write_text('p\tx\np\tx\n')
            self.assertEqual(gate.known_differences(str(f)), {'p': ['x', 'x']})
            for bad in ('p robigo only: x\n', 'p\t\n'):
                f.write_text(bad)
                with self.assertRaises(SystemExit):
                    gate.known_differences(str(f))

    def test_known_packages_are_gated(self):
        names = {e.name for e in gate.manifest()}
        for name in gate.known_differences():
            self.assertIn(name, names, f'{gate.KNOWN} lists {name}, which the manifest does not gate')


def want_outcome(want):
    return gate.Outcome(want['version'], want['passed'], want['failed'], want['failures'], want['files'])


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
