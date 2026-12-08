#!/usr/bin/env python3
"""Unit tests of scripts/packages-markers.py: the nightly's markers pull
request, against a fake git and gh."""
import importlib.util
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
                 title="test(packages): 1 ratchet markers from the nightly package suite"):
        self.main, self.index, self.bot, self.open_pr, self.create = set(main), set(index), bot, open_pr, create
        self.title = title
        self.calls, self.envs = [], []

    def __call__(self, argv, check=True, env=None):
        self.calls.append(argv)
        self.envs.append(env)
        out = ""
        if argv[:2] == ["gh", "api"]:
            out = "".join(f"{n}\t{self.title}\n" for n in self.open_pr)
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
        self.assertTrue(fake.did("git", "checkout", "b0b", "--", pm.MARKERS))
        push, = fake.did("git", "push")
        self.assertIn(f"--force-with-lease=refs/heads/{pm.BRANCH}:b0b", push)
        edit, = fake.did("gh", "pr", "edit")
        self.assertEqual(edit[3], "7")
        self.assertIn("2 ratchet markers", edit[edit.index("--title") + 1])
        self.assertFalse(fake.did("gh", "pr", "create"))
        self.assertTrue(any(s.startswith("updated #7: 2 markers, 1 new; ") for s in said))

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
        def run(argv, check=True, env=None):
            if argv[:2] == ["gh", "api"]:
                raise SystemExit("gh api failed")
            return 0, "", ""
        with self.assertRaises(SystemExit):
            pm.propose("o/r", "c" * 40, "u", "t", run=run, say=lambda s: None)

    def test_sh_raises_on_failure(self):
        with self.assertRaises(SystemExit):
            pm.sh(["false"])
        self.assertEqual(pm.sh(["false"], check=False)[0], 1)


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
    writes or raises; git's and gh's tracing is off in their environment."""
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
        # (the unpadded forms are prefixes of the padded: check the base)
        self.assertNotIn("Z2hzX1NFQ1JFVD", text)

    def test_the_forms_include_padding_variants(self):
        self.assertTrue(any(f.endswith("=") for f in self.forms()), "pick a token whose base64 pads")

    def test_a_failing_child_printing_the_header_is_redacted(self):
        # (a real child through sh(): git with tracing would print this)
        forms = " ".join(self.forms())

        def run(argv, check=True, env=None):
            if argv[:2] == ["git", "push"]:
                return pm.sh(["sh", "-c", 'printf "Authorization: basic %s\\n" "$X" >&2; exit 128'], check,
                             env=dict(env, X=forms))
            return Fake(main=set(), index={M + "a/1.pass"})(argv, check, env)
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=run, say=lambda s: None)
        self.assertIn("(128)", str(e.exception.code))
        self.assert_clean(str(e.exception.code))
        self.assertIn("***", str(e.exception.code))

    def test_an_exception_message_carrying_the_forms_is_redacted(self):
        forms = " ".join(self.forms())

        def run(argv, check=True, env=None):
            if argv[:2] == ["git", "ls-remote"]:
                raise OSError(f"cannot reach origin with {forms}")
            return Fake(main=set(), index=set())(argv, check, env)
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=run, say=lambda s: None)
        self.assert_clean(str(e.exception.code))

    def test_a_failed_create_and_what_is_said_are_redacted(self):
        forms = " ".join(self.forms())
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(1, "", f"HTTP 401 {forms}\n"))
        said = []
        with self.assertRaises(SystemExit) as e:
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=fake, say=said.append)
        self.assert_clean(str(e.exception.code))
        fake = Fake(main=set(), index={M + "a/1.pass"}, create=(0, f"https://x/pull/9 {forms}\n", ""))
        with tempfile.TemporaryDirectory() as d:
            summary = os.path.join(d, "s.md")
            pm.propose("o/r", "c" * 40, "u", self.TOKEN, run=fake, say=said.append, summary=summary)
            with open(summary) as f:
                self.assert_clean(f.read())
        self.assert_clean("\n".join(said))

    def test_tracing_is_off_in_the_children(self):
        env = pm.credentials(self.TOKEN)
        for k in ("GIT_TRACE", "GIT_TRACE2", "GIT_TRACE2_EVENT", "GIT_TRACE_CURL", "GIT_CURL_VERBOSE"):
            self.assertEqual(env[k], "", k)
        with mock.patch.dict(os.environ, {"GIT_TRACE": "1", "GIT_CURL_VERBOSE": "1"}):
            _, out, _ = pm.sh(["sh", "-c", 'printf "%s|%s" "$GIT_TRACE" "$GIT_CURL_VERBOSE"'], env=env)
        self.assertEqual(out, "|")


if __name__ == "__main__":
    unittest.main()
