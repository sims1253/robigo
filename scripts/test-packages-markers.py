#!/usr/bin/env python3
"""Unit tests of scripts/packages-markers.py: the nightly's markers pull
request, against a fake git and gh."""
import importlib.util
import json
import os
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("packages_markers", os.path.join(HERE, "packages-markers.py"))
pm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pm)

M = "tests/packages/passing-rt/"
# what gh prints when the repository does not let Actions open pull requests
REFUSAL = ("pull request create failed: GraphQL: GitHub Actions is not permitted to create or approve "
           "pull requests (createPullRequest)\n")


class Fake:
    """git and gh as the script calls them. `main`: main's markers; `index`:
    the checkout's after absorb; `bot`: the bot branch's (None: no branch);
    `open_pr`: the open pull requests' numbers, `title` their title."""

    def __init__(self, main, index, bot=None, open_pr=(), create=(0, "https://github.com/o/r/pull/9\n", ""),
                 title="test(packages): 1 ratchet markers from the nightly package suite", body=None):
        self.main, self.index, self.bot, self.open_pr, self.create = set(main), set(index), bot, open_pr, create
        # (the body the script writes for 1 marker of Propose's run, unless given)
        self.title, self.body = title, body if body is not None else pm.pr_text(1, "c" * 40, "https://run", False)[1]
        self.calls, self.envs = [], []

    def __call__(self, argv, check=True, env=None, redact=str):
        self.calls.append(argv)
        self.envs.append(env)
        out = ""
        if argv[:2] == ["gh", "api"]:
            # (the lookup's projection: a JSON text per pull request, as gh prints @json)
            assert argv[-2:] == ["--jq", ".[] | {number, title, body} | @json"], argv
            out = "".join(json.dumps({"number": int(n), "title": self.title, "body": self.body}) + "\n"
                          for n in self.open_pr)
        elif argv[:2] == ["git", "ls-remote"]:
            out = f"b0b\trefs/heads/{pm.BRANCH}\n" if self.bot is not None else ""
        elif argv[:2] == ["git", "ls-tree"]:
            out = "".join(f"{x}\n" for x in sorted(self.main if argv[4] == "HEAD" else self.bot))
        elif argv[:2] == ["git", "checkout"]:
            self.index |= set(self.bot)
        elif argv[:2] == ["git", "ls-files"]:
            out = "".join(f"{x}\n" for x in sorted(self.index))
        elif argv[:3] == ["gh", "pr", "create"]:
            if self.create[0] and check:
                raise SystemExit("failed")
            return self.create
        return 0, out, ""

    def did(self, *prefix):
        return [c for c in self.calls if c[:len(prefix)] == list(prefix)]


class Propose(unittest.TestCase):
    def setUp(self):
        # (the fakes' markers name no real recording: every one counts as
        # recorded unless a test says otherwise)
        patch = mock.patch.object(pm, "recorded", lambda p: True)
        patch.start()
        self.addCleanup(patch.stop)

    def propose(self, fake, summary=None, token="ghs_job", bot=False):
        said = []
        got = pm.propose("o/r", "c" * 40, "https://run", token, bot=bot, run=fake, say=said.append, summary=summary)
        return got, said

    def test_new_markers_open_a_pull_request(self):
        fake = Fake(main={M + "a/1.pass"}, index={M + "a/1.pass", M + "a/2.pass"})
        got, said = self.propose(fake)
        self.assertEqual(got, "created")
        push, = fake.did("git", "push")
        # (no branch yet: the lease says it must not exist)
        self.assertIn(f"--force-with-lease=refs/heads/{pm.BRANCH}:", push)
        self.assertIn(f"HEAD:refs/heads/{pm.BRANCH}", push)
        self.assertFalse(any("main" == x.split(":")[-1] for x in push[3:]))
        create, = fake.did("gh", "pr", "create")
        self.assertEqual(create[create.index("--base") + 1], "main")
        self.assertLess(fake.calls.index(push), fake.calls.index(create))
        self.assertFalse(fake.did("gh", "pr", "merge"))
        # (a workflow_dispatch run's checks do not count for a pull request:
        # its own pull_request runs, held for approval, do)
        self.assertFalse(fake.did("gh", "workflow"))
        self.assertIn("Approve workflows to run", create[create.index("--body") + 1])
        self.assertTrue(any("Approve workflows to run" in s for s in said))

    def test_the_pull_request_lookup_is_this_repository_s_branch_into_main(self):
        fake = Fake(main=set(), index=set())
        self.propose(fake)
        lookup, = fake.did("gh", "api")
        self.assertIn(f"head=o:{pm.BRANCH}&base=main&state=open", lookup[2])

    def test_a_refused_pull_request_leaves_the_branch_and_warns(self):
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(1, "", REFUSAL))
        with tempfile.TemporaryDirectory() as d:
            summary = os.path.join(d, "summary.md")
            got, said = self.propose(fake, summary)
            with open(summary) as f:
                text = f.read()
        self.assertEqual(got, "refused")
        self.assertTrue(fake.did("git", "push"))
        warning, = [s for s in said if s.startswith("::warning::")]
        url = f"https://github.com/o/r/compare/main...{pm.BRANCH}?expand=1"
        for out in (warning, text):
            self.assertIn(url, out)
            self.assertIn("Allow GitHub Actions to create and approve pull requests", out)

    def test_any_other_create_failure_fails_the_job(self):
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(1, "", "HTTP 502: Bad Gateway\n"))
        with self.assertRaises(SystemExit):
            self.propose(fake)

    def test_an_open_pull_request_keeps_its_markers_and_is_updated(self):
        fake = Fake(main={M + "a/1.pass"}, index={M + "a/1.pass", M + "b/1.pass"},
                    bot={M + "a/1.pass", M + "a/2.pass"}, open_pr=("7",))
        got, said = self.propose(fake)
        self.assertEqual(got, "updated")
        self.assertTrue(fake.did("git", "checkout", "b0b", "--", pm.MARKERS[0]))
        push, = fake.did("git", "push")
        self.assertIn(f"--force-with-lease=refs/heads/{pm.BRANCH}:b0b", push)
        edit, = fake.did("gh", "pr", "edit")
        self.assertEqual(edit[3], "7")
        self.assertIn("2 ratchet markers", edit[edit.index("--title") + 1])
        self.assertFalse(fake.did("gh", "pr", "create"))
        self.assertTrue(any(s.startswith("updated #7: 2 markers, 1 new; ") for s in said))

    def test_own_markers_are_proposed_and_readme_s_counts_follow_them(self):
        # (#488's own group; #1217's floors, moved by this pull request only)
        own = "tests/packages/own-passing-rt/"
        fake = Fake(main={M + "a/1.pass"}, index={M + "a/1.pass", own + "dag/f/1.pass"},
                    bot={own + "dag/f/0.pass"}, open_pr=("7",))
        with mock.patch("os.path.isdir", lambda p: p in pm.MARKERS):
            self.assertEqual(self.propose(fake)[0], "updated")
        # (the branch has own markers only: only that directory is checked out)
        checkout, = fake.did("git", "checkout")
        self.assertEqual(checkout, ["git", "checkout", "b0b", "--", own.rstrip("/")])
        add, = fake.did("git", "add", "--", *pm.MARKERS)
        update, = [c for c in fake.calls if c[1:] == ["scripts/readme-claims.py", "--update"]]
        # (no token where none is needed)
        self.assertEqual(fake.envs[fake.calls.index(update)], {})
        readme, = fake.did("git", "add", "--", "README.md")
        commit, = fake.did("git", "commit")
        self.assertLess(fake.calls.index(add), fake.calls.index(update))
        self.assertLess(fake.calls.index(update), fake.calls.index(readme))
        self.assertLess(fake.calls.index(readme), fake.calls.index(commit))
        self.assertIn("2 ratchet markers (1 new)", commit[commit.index("-m") + 1])

    def stale_night(self, index):
        """A night whose open pull request #7 carries `gone`, a marker of a
        block main no longer records, and `kept`; the checkout holds `index`."""
        gone, kept = M + "a/f/old.pass", M + "a/f/1.pass"
        fake = Fake(main=set(), index=index, bot={gone, kept}, open_pr=("7",))
        removed = []
        real = fake.__call__

        def run(argv, check=True, env=None, redact=str):
            out = real(argv, check, env, redact)
            if argv[:2] == ["git", "ls-files"]:
                out = (0, "".join(f"{x}\n" for x in sorted(fake.index - set(removed))), "")
            return out
        with mock.patch.object(pm, "recorded", lambda p: p not in (gone, kept) or p == kept and self.kept), \
                mock.patch("os.path.exists", lambda p: p in (gone, kept)), mock.patch("os.remove", removed.append), \
                mock.patch("os.path.isdir", lambda p: p in pm.MARKERS):
            said = []
            got = pm.propose("o/r", "c" * 40, "https://run", "ghs_job", run=run, say=said.append)
        return got, said, removed, fake, gone, kept

    kept = True

    def test_a_carried_marker_whose_block_main_no_longer_records_is_dropped(self):
        # (Fable r1: it would fail ratchet.py check, which readme-claims runs)
        got, said, removed, fake, gone, _ = self.stale_night({M + "a/f/2.pass"})
        self.assertEqual(removed, [gone])
        self.assertEqual(got, "updated")
        self.assertTrue(any(s.startswith(f"dropped 1 marker(s) on {pm.BRANCH} whose block main no longer records") for s in said))
        commit, = [c for c in fake.calls if c[:2] == ["git", "commit"]]
        self.assertIn("2 ratchet markers (1 new)", commit[commit.index("-m") + 1])

    def test_a_dropped_marker_is_pushed_on_a_night_with_nothing_new(self):
        # (Fable r2: the drop alone is a change; without the push the pull
        # request keeps the marker and its failing check every night)
        got, _, removed, fake, gone, _ = self.stale_night(set())
        self.assertEqual((got, removed), ("updated", [gone]))
        commit, = [c for c in fake.calls if c[:2] == ["git", "commit"]]
        self.assertIn("1 ratchet markers (0 new)", commit[commit.index("-m") + 1])
        self.assertTrue(fake.did("git", "push"))

    def test_a_pull_request_whose_markers_are_all_stale_is_closed(self):
        self.kept = False
        got, _, removed, fake, gone, kept = self.stale_night(set())
        self.assertEqual((got, sorted(removed)), ("closed", sorted([gone, kept])))
        close, = fake.did("gh", "pr", "close")
        self.assertEqual(close[3:6], ["7", "--repo", "o/r"])
        self.assertFalse(fake.did("git", "push") or fake.did("git", "commit"))

    def test_nothing_new_for_an_open_pull_request_pushes_nothing(self):
        fake = Fake(main=set(), index={M + "a/1.pass"}, bot={M + "a/1.pass"}, open_pr=("7",))
        self.assertEqual(self.propose(fake)[0], "unchanged")
        self.assertFalse(fake.did("git", "push") or fake.did("gh", "workflow"))

    def test_a_stale_text_is_refreshed_without_a_push(self):
        # (an earlier night pushed 1 marker, then gh pr edit failed: the
        # title still says the night before's count)
        fake = Fake(main=set(), index={M + "a/1.pass"}, bot={M + "a/1.pass"}, open_pr=("7",),
                    title="test(packages): 3 ratchet markers from the nightly package suite")
        got, said = self.propose(fake)
        self.assertEqual(got, "updated")
        self.assertFalse(fake.did("git", "push"))
        edit, = fake.did("gh", "pr", "edit")
        self.assertEqual(edit[edit.index("--title") + 1],
                         "test(packages): 1 ratchet markers from the nightly package suite")

    def test_a_body_citing_an_older_run_is_refreshed_without_a_push(self):
        # (the same count as last night, nothing new: the title matches, the
        # body names last night's run)
        old = pm.pr_text(1, "b" * 40, "https://older-run", False)[1]
        fake = Fake(main=set(), index={M + "a/1.pass"}, bot={M + "a/1.pass"}, open_pr=("7",), body=old)
        got, _ = self.propose(fake)
        self.assertEqual(got, "updated")
        self.assertFalse(fake.did("git", "push"))
        edit, = fake.did("gh", "pr", "edit")
        self.assertIn("https://run", edit[edit.index("--body") + 1])

    def test_nothing_beyond_main_pushes_nothing(self):
        fake = Fake(main={M + "a/1.pass"}, index={M + "a/1.pass"}, bot={M + "x/1.pass"})
        self.assertEqual(self.propose(fake)[0], "nothing")
        self.assertFalse(fake.did("git", "push"))
        # (a closed pull request's markers are not carried over)
        self.assertFalse(fake.did("git", "checkout"))

    def test_a_stale_branch_without_a_pull_request_is_replaced_under_its_lease(self):
        fake = Fake(main=set(), index={M + "a/1.pass"}, bot={M + "x/1.pass"})
        self.assertEqual(self.propose(fake)[0], "created")
        push, = fake.did("git", "push")
        self.assertIn(f"--force-with-lease=refs/heads/{pm.BRANCH}:b0b", push)

    def test_two_open_pull_requests_stop_the_job(self):
        with self.assertRaises(SystemExit):
            self.propose(Fake(main=set(), index={M + "a/1.pass"}, bot=set(), open_pr=("7", "8")))

    def test_a_failed_lookup_fails_the_job(self):
        def run(argv, check=True, env=None, redact=str):
            if argv[:2] == ["gh", "api"]:
                raise SystemExit("gh api failed")
            return 0, "", ""
        with self.assertRaises(SystemExit):
            pm.propose("o/r", "c" * 40, "u", "t", run=run, say=lambda s: None)

    def test_sh_raises_on_failure(self):
        with self.assertRaises(SystemExit):
            pm.sh(["false"])
        self.assertEqual(pm.sh(["false"], check=False)[0], 1)


class Recorded(unittest.TestCase):
    """packages-markers.recorded, against this checkout's recordings."""

    def test_a_main_marker_is_recorded_and_an_unknown_block_is_not(self):
        root = os.path.join(HERE, "..")
        some = next(os.path.relpath(os.path.join(top, f), root) for top, _, fs in os.walk(os.path.join(root, M))
                    for f in fs if f.endswith(".pass"))
        cwd = os.getcwd()
        os.chdir(root)
        try:
            self.assertTrue(pm.recorded(some), some)
            self.assertFalse(pm.recorded(M + "nosuchpackage/f/x.pass"))
            self.assertFalse(pm.recorded("tests/packages/own-passing-rt/nosuchpackage/f/x.pass"))
        finally:
            os.chdir(cwd)


class Token(unittest.TestCase):
    """Which identity pushes and opens the pull request: PACKAGES_BOT_TOKEN
    when the secret is set, else the job's GITHUB_TOKEN. The token goes to
    git and gh through the environment, never an argument or a message."""

    def run_as(self, token, bot, refuse=False):
        fake = Fake(main=set(), index={M + "a/1.pass"},
                    create=(1, "", REFUSAL) if refuse else (0, "https://github.com/o/r/pull/9\n", ""))
        said = []
        with tempfile.TemporaryDirectory() as d:
            summary = os.path.join(d, "s.md")
            pm.propose("o/r", "c" * 40, "https://run", token, bot=bot, run=fake, say=said.append, summary=summary)
            with open(summary) as f:
                text = f.read()
        return fake, said, text

    def env_of(self, fake, *prefix):
        return fake.envs[fake.calls.index(fake.did(*prefix)[0])]

    def assert_uses(self, fake, token):
        import base64
        basic = base64.b64encode(f"x-access-token:{token}".encode()).decode()
        push = self.env_of(fake, "git", "push")
        self.assertEqual(push["GIT_CONFIG_KEY_0"], "http.https://github.com/.extraheader")
        self.assertEqual(push["GIT_CONFIG_VALUE_0"], f"AUTHORIZATION: basic {basic}")
        self.assertEqual(self.env_of(fake, "gh", "pr", "create")["GH_TOKEN"], token)
        self.assertEqual(self.env_of(fake, "gh", "api")["GH_TOKEN"], token)

    def assert_secret(self, fake, said, text, token):
        self.assertFalse(any(token in " ".join(c) for c in fake.calls))
        self.assertFalse(any(token in x for x in said))
        self.assertNotIn(token, text)

    def test_the_bot_token_pushes_and_opens_when_set(self):
        fake, said, text = self.run_as("github_pat_SECRET", bot=True)
        self.assert_uses(fake, "github_pat_SECRET")
        self.assert_secret(fake, said, text, "github_pat_SECRET")
        create, = fake.did("gh", "pr", "create")
        self.assertIn("starts by itself", create[create.index("--body") + 1])
        self.assertNotIn("Approve workflows to run", text)

    def test_without_it_the_job_s_token_and_an_approval_note(self):
        fake, said, text = self.run_as("ghs_JOBTOKEN", bot=False)
        self.assert_uses(fake, "ghs_JOBTOKEN")
        self.assert_secret(fake, said, text, "ghs_JOBTOKEN")
        self.assertIn("Approve workflows to run", text)

    def test_the_refusal_warning_does_not_carry_the_token(self):
        fake, said, text = self.run_as("ghs_JOBTOKEN", bot=False, refuse=True)
        self.assert_secret(fake, said, text, "ghs_JOBTOKEN")
        self.assertIn("compare/main...", text)

    def test_main_prefers_the_bot_token_and_needs_one(self):
        seen = []
        real = pm.propose
        pm.propose = lambda repo, commit, url, token, bot=False, **k: seen.append((token, bot))
        argv = ["packages-markers.py", "--repo", "o/r", "--commit", "c", "--run-url", "u"]
        try:
            for env, want in (({"PACKAGES_BOT_TOKEN": "pat", "GH_TOKEN": "ghs"}, ("pat", True)),
                              ({"PACKAGES_BOT_TOKEN": "", "GH_TOKEN": "ghs"}, ("ghs", False))):
                with mock.patch.dict(os.environ, env), mock.patch("sys.argv", argv):
                    pm.main()
                self.assertEqual(seen.pop(), want)
            with mock.patch.dict(os.environ, {"PACKAGES_BOT_TOKEN": "", "GH_TOKEN": ""}), \
                    mock.patch("sys.argv", argv), self.assertRaises(SystemExit):
                pm.main()
        finally:
            pm.propose = real

    def test_sh_passes_the_environment_not_arguments(self):
        _, out, _ = pm.sh(["sh", "-c", 'printf %s "$GH_TOKEN"'], env={"GH_TOKEN": "x1"})
        self.assertEqual(out, "x1")


class Redaction(unittest.TestCase):
    """The token and its base64 forms never reach what the script prints,
    writes or raises; git's tracing cannot be switched on in its children."""
    TOKEN = "ghs_SECRET0123456789"

    def forms(self):
        import base64
        out = []
        for raw in (self.TOKEN, f"x-access-token:{self.TOKEN}"):
            b = base64.b64encode(raw.encode()).decode()
            out += [raw, b, b.rstrip("=")]
        return out

    def assert_clean(self, text):
        for f in self.forms():
            self.assertNotIn(f, text)
        self.assertNotIn("Z2hzX1NFQ1JFVD", text)  # (any prefix of a base64 form)

    def tagged(self):
        """Each form on a line of its own, tagged: redaction must leave
        exactly F:***| for every one (not ***= or a tail)."""
        return "".join(f"F:{f}|\n" for f in self.forms())

    def assert_each_replaced(self, text):
        import re
        got = re.findall(r"F:[^|\n]*\|", text)
        self.assertEqual(got, ["F:***|"] * len(self.forms()), text)

    def test_the_forms_include_padding_variants(self):
        self.assertTrue(any(f.endswith("=") for f in self.forms()), "pick a token whose base64 pads")

    def test_each_form_is_replaced_whole(self):
        self.assert_each_replaced(pm.redactor(self.TOKEN)(self.tagged()))

    def test_a_failing_child_printing_the_forms_is_redacted_where_it_is_raised(self):
        # (sh() itself, given the redactor: not only propose's wrapper)
        with self.assertRaises(SystemExit) as e:
            pm.sh(["sh", "-c", 'printf "%s" "$X" >&2; exit 128'], env={"X": self.tagged()},
                  redact=pm.redactor(self.TOKEN))
        self.assertIn("(128)", e.exception.code)
        self.assert_each_replaced(e.exception.code)

    def test_a_failing_child_through_propose_is_redacted(self):
        # (propose hands sh() its redactor: sh's own exception, caught
        # before propose's wrapper, is already clean)
        raised = []

        def run(argv, check=True, env=None, redact=str):
            if argv[:2] == ["git", "push"]:
                try:
                    return pm.sh(["sh", "-c", 'printf "%s" "$X" >&2; exit 128'], check, dict(env, X=self.tagged()),
                                 redact=redact)
                except SystemExit as e:
                    raised.append(e.code)
                    raise
            return Fake(main=set(), index={M + "a/1.pass"})(argv, check, env)
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=run, say=lambda s: None)
        self.assert_each_replaced(raised[0])
        self.assert_each_replaced(str(e.exception.code))

    def test_an_exception_message_carrying_the_forms_is_redacted(self):
        def run(argv, check=True, env=None, redact=str):
            if argv[:2] == ["git", "ls-remote"]:
                raise OSError(f"cannot reach origin:\n{self.tagged()}")
            return Fake(main=set(), index=set())(argv, check, env)
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=run, say=lambda s: None)
        self.assert_each_replaced(str(e.exception.code))

    def test_a_failed_create_and_what_is_said_are_redacted(self):
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(1, "", f"HTTP 401\n{self.tagged()}"))
        said = []
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=fake, say=said.append)
        self.assert_each_replaced(str(e.exception.code))
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(0, f"https://x/pull/9 {' '.join(self.forms())}\n", ""))
        with tempfile.TemporaryDirectory() as d:
            summary = os.path.join(d, "s.md")
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=fake, say=said.append, summary=summary)
            with open(summary) as f:
                self.assert_clean(f.read())
        self.assert_clean("\n".join(said))

    def test_an_argument_echoed_by_the_parser_is_redacted(self):
        # (the selected token: the bot's when set, else the job's)
        import contextlib
        import io
        for env in ({"GH_TOKEN": self.TOKEN, "PACKAGES_BOT_TOKEN": ""},
                    {"GH_TOKEN": "ghs_other_job_token", "PACKAGES_BOT_TOKEN": self.TOKEN}):
            err = io.StringIO()
            argv = ["anything", "--commit", "c", "--run-url", "u", f"--{self.TOKEN}"]
            with mock.patch.dict(os.environ, env), mock.patch("sys.argv", argv), contextlib.redirect_stderr(err), \
                    self.assertRaises(SystemExit):
                pm.main()
            self.assertIn("unrecognized arguments", err.getvalue())
            self.assert_clean(err.getvalue())

    def test_the_program_name_is_fixed(self):
        # (argparse would print argv[0], whatever a caller named it)
        import contextlib
        import io
        err = io.StringIO()
        with mock.patch.dict(os.environ, {"GH_TOKEN": self.TOKEN}), \
                mock.patch("sys.argv", [f"/tmp/{self.TOKEN}", "--bogus"]), contextlib.redirect_stderr(err), \
                self.assertRaises(SystemExit):
            pm.main()
        self.assertTrue(err.getvalue().startswith("usage: packages-markers.py"), err.getvalue())

    def test_only_the_allow_list_reaches_the_children(self):
        # (a parent environment of known content; the expectation is
        # written out here, not derived from the code under test)
        import json
        import sys
        parent = {"PATH": os.environ["PATH"], "HOME": "/h", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
                  "GITHUB_REPOSITORY": "o/r", "GH_REPO": "o/r", "GIT_CURL_VERBOSE": "1", "GIT_TRACE": "1",
                  "GH_DEBUG": "api", "GIT_CONFIG_GLOBAL": "/x", "HTTPS_PROXY": "http://p", "SOMETHING_NEW": "1"}
        with mock.patch.dict(os.environ, parent, clear=True):
            _, out, _ = pm.sh([sys.executable, "-I", "-c", "import json, os; print(json.dumps(dict(os.environ)))"],
                              env=pm.credentials(self.TOKEN))
        got = json.loads(out)
        import base64
        basic = base64.b64encode(f"x-access-token:{self.TOKEN}".encode()).decode()
        want = {"PATH": os.environ["PATH"], "HOME": "/h", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
                "GITHUB_REPOSITORY": "o/r", "GH_REPO": "o/r", "GH_TOKEN": self.TOKEN, "GIT_CONFIG_COUNT": "1",
                "GIT_CONFIG_KEY_0": "http.https://github.com/.extraheader",
                "GIT_CONFIG_VALUE_0": f"AUTHORIZATION: basic {basic}",
                **{k: "0" for k in ("GIT_TRACE", "GIT_TRACE2", "GIT_TRACE2_EVENT", "GIT_TRACE2_PERF", "GIT_TRACE_CURL",
                                    "GIT_TRACE_PACKET", "GIT_TRACE_PACKFILE", "GIT_TRACE_PERFORMANCE",
                                    "GIT_TRACE_SETUP", "GIT_TRACE_SHALLOW")}}
        self.assertEqual(got, want)


class RealGit(unittest.TestCase):
    """Git itself, against a local HTTP server, with every way of tracing
    switched on around it: in this process's environment, and in the git
    config of its HOME. Nothing the child prints or any file it could write
    holds the token; a control run without the script's environment shows
    the tracing is real."""
    TOKEN = "ghs_SECRET0123456789"

    def setUp(self):
        import http.server
        import shutil
        import threading
        if not shutil.which("git"):
            self.skipTest("no git")
        self.seen = seen = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append(self.headers.get("Authorization"))
                self.send_response(404)
                self.end_headers()

            def log_message(self, *a):
                pass
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/"
        self.tmp = tempfile.TemporaryDirectory()
        self.home = self.tmp.name
        self.traces = os.path.join(self.home, "traces")
        os.makedirs(self.traces)
        with open(os.path.join(self.home, ".gitconfig"), "w") as f:
            f.write("[trace2]\n"
                    f"\tnormalTarget = {self.traces}/cfg-normal\n"
                    f"\teventTarget = {self.traces}/cfg-event\n"
                    f"\tperfTarget = {self.traces}/cfg-perf\n")
        self.loud = {"HOME": self.home, "GIT_CURL_VERBOSE": "1", "GIT_TRACE_REDACT": "0",
                     **{k: os.path.join(self.traces, k) for k in ("GIT_TRACE", "GIT_TRACE_CURL", "GIT_TRACE_PACKET",
                                                                  "GIT_TRACE_SETUP", "GIT_TRACE_PERFORMANCE")}}

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def written(self):
        out = ""
        for top, _, files in os.walk(self.home):
            for fn in files:
                with open(os.path.join(top, fn), errors="replace") as f:
                    out += f.read()
        return out

    def forms(self):
        return Redaction.forms(self)

    def test_no_trace_holds_the_token(self):
        env = pm.credentials(self.TOKEN, url=self.url)
        with mock.patch.dict(os.environ, self.loud):
            status, out, err = pm.sh(["git", "ls-remote", self.url + "r.git"], check=False, env=env)
        self.assertNotEqual(status, 0)
        # (the header did go out: the server saw exactly it)
        import base64
        basic = base64.b64encode(f"x-access-token:{self.TOKEN}".encode()).decode()
        self.assertIn(f"basic {basic}", self.seen)
        text = out + err + self.written()
        for f in self.forms():
            self.assertNotIn(f, text)
        self.assertEqual(sorted(os.listdir(self.traces)), [])

    def test_the_control_run_traces(self):
        # (the same git with this process's environment and the header
        # given by config: the trace files appear and hold the header)
        # (a minimal environment: no proxy or git config of the caller's)
        env = {"PATH": os.environ["PATH"], **self.loud,
               **{k: v for k, v in pm.credentials(self.TOKEN, url=self.url).items() if k.startswith("GIT_CONFIG")}}
        import subprocess
        p = subprocess.run(["git", "ls-remote", self.url + "r.git"], env=env, capture_output=True, text=True,
                           cwd=self.home, timeout=60)
        made = set(os.listdir(self.traces))
        # (the three trace2 targets of HOME's git config; curl's trace goes
        # to stderr, GIT_CURL_VERBOSE winning over GIT_TRACE_CURL)
        self.assertLessEqual({"cfg-normal", "cfg-event", "cfg-perf"}, made, made)
        text = p.stdout + p.stderr + self.written()
        self.assertTrue(any(f in text for f in self.forms()), "the control run did not trace the header")


if __name__ == "__main__":
    unittest.main()
