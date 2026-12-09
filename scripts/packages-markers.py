#!/usr/bin/env python3
"""Propose the nightly's new ratchet markers (packages.yml's `markers` job,
#489), after `package-suite.py absorb --whole-run` wrote them into a
checkout of main.

The proposal lives on one branch, BRANCH, with at most one open pull request
into main, updated in place. Each night the branch is rebuilt from main with
the open pull request's markers kept (a block matched once and not tonight
is the package gate's to report, not the bot's to drop) plus tonight's. A
person who closes the pull request without merging drops what it proposed.
A carried marker of a block main no longer records is dropped (it would
fail `ratchet.py check`), and a pull request left with none is closed.
Nothing is pushed when tonight adds nothing to an open pull request and
drops nothing from it. Never a push to main, never a merge.

Only the pull request's own `pull_request` runs can satisfy main's required
checks (a `workflow_dispatch` run's checks are not evaluated for a pull
request, and `Agent context budget` runs on pull_request only). Which
identity pushes and opens it decides whether they start by themselves:

- $PACKAGES_BOT_TOKEN, when the repository has that secret (a fine-grained
  token for this repository with contents and pull requests read and
  write): the runs start by themselves.
- Otherwise the job's GITHUB_TOKEN ($GH_TOKEN): GitHub holds the runs until
  a maintainer selects "Approve workflows to run" in the pull request; the
  job summary and the pull request say so. When GitHub refuses to let
  Actions open the pull request (a repository setting), the branch is still
  pushed: a ::warning and a summary line give the compare URL to open it by
  hand, and a pull request a person opens runs CI as usual.

The token reaches git and gh through the environment only, never an
argument. Their environment is built from an allow-list (KEEP), so no
inherited variable can switch tracing on, and git's trace targets are
pinned off over any git config (TRACE: "0"; an empty GIT_TRACE2 target
falls back to trace2.* config, and GIT_CURL_VERBOSE traces when merely
set). Every message the script prints, writes or raises has the token and
its base64 forms redacted.

  packages-markers.py --commit SHA --run-url URL [--repo OWNER/REPO]
"""
import argparse
import base64
import functools
import json
import os
import subprocess
import sys

BRANCH = "bot/package-markers"
# the suite's markers and the own group's (#488)
MARKERS = ("tests/packages/passing-rt", "tests/packages/own-passing-rt")
REFUSED = "not permitted to create or approve pull requests"
# what git and gh get of this process's environment; nothing else
KEEP = ("PATH", "HOME", "LANG", "LC_ALL", "GITHUB_REPOSITORY", "GH_REPO")
# git's trace targets, each pinned off ("0") over what git config sets
TRACE = ("GIT_TRACE", "GIT_TRACE2", "GIT_TRACE2_EVENT", "GIT_TRACE2_PERF", "GIT_TRACE_CURL", "GIT_TRACE_PACKET",
         "GIT_TRACE_PACKFILE", "GIT_TRACE_PERFORMANCE", "GIT_TRACE_SETUP", "GIT_TRACE_SHALLOW")
SETTING = ("Settings > Actions > General > Workflow permissions > "
           "\"Allow GitHub Actions to create and approve pull requests\"")


def sh(argv, check=True, env=None, redact=str):
    """Run `argv` in KEEP's part of this environment plus `env`: (exit
    status, stdout, stderr). A failure raises unless `check` is false, its
    message passed through `redact`."""
    child = {k: os.environ[k] for k in KEEP if k in os.environ}
    child.update(env or {})
    p = subprocess.run(argv, capture_output=True, text=True, env=child)
    if check and p.returncode:
        raise SystemExit(redact(f"packages-markers: {' '.join(argv)} failed ({p.returncode}): {p.stderr.strip()}"))
    return p.returncode, p.stdout, p.stderr


@functools.cache
def _ratchet():
    """ratchet.py, loaded once: its block cache then serves every marker."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("ratchet", os.path.join(os.path.dirname(__file__), "ratchet.py"))
    ratchet = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ratchet)
    return ratchet


def recorded(path):
    """Whether the marker at `path` (under one of MARKERS) names a block of
    this checkout's recordings: ratchet.py's own check, which the README
    update runs over every marker."""
    ratchet = _ratchet()
    top = next(m for m in MARKERS if path.startswith(m + "/"))
    cid = path[len(top) + 1:].removesuffix(".pass")
    return (ratchet.own_block_exists if top == MARKERS[1] else ratchet.package_block_exists)(cid)


def lines(text):
    return {x for x in text.splitlines() if x.strip()}


def credentials(token, url="https://github.com/"):
    """The environment that makes gh and git's remotes under `url` use
    `token` (what actions/checkout persists, set here instead: the checkout
    keeps no credentials), with git's tracing pinned off."""
    basic = base64.b64encode(f"x-access-token:{token}".encode()).decode()
    return {"GH_TOKEN": token, "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": f"http.{url}.extraheader",
            "GIT_CONFIG_VALUE_0": f"AUTHORIZATION: basic {basic}", **{k: "0" for k in TRACE}}


def redactor(token):
    """A function that blanks `token` out of a text, with its base64 forms
    (alone and with the `x-access-token:` prefix, padded and unpadded)."""
    forms = set()
    for raw in (token, f"x-access-token:{token}"):
        b = base64.b64encode(raw.encode()).decode()
        forms |= {raw, b, b.rstrip("=")}
    forms = sorted((f for f in forms if f), key=len, reverse=True)

    def redact(text):
        text = str(text)
        for f in forms:
            text = text.replace(f, "***")
        return text
    return redact


def propose(repo, commit, run_url, token, bot=False, run=sh, say=print, summary=None):
    """What the script does, as `token` (`bot`: PACKAGES_BOT_TOKEN's, else
    GITHUB_TOKEN's); `run` is sh() (tests pass a fake). Returns what
    happened: "nothing", "unchanged", "created", "updated", "closed" or
    "refused".
    Nothing it prints, writes or raises carries the token."""
    env = credentials(token)
    redact = redactor(token)

    def quiet(argv, check=True):
        return run(argv, check=check, env=env, redact=redact)

    # (what needs no token gets none: KEEP's environment only)
    def plain(argv, check=True):
        return run(argv, check=check, env={}, redact=redact)

    # (the sinks: what is said, the summary, and below what is raised)
    def note(msg, warn=False, summarize=True):
        msg = redact(msg)
        say(f"::warning::{msg}" if warn else msg)
        if summary and summarize:
            with open(summary, "a") as f:
                f.write(f"**{msg}**\n\n" if warn else f"{msg}\n\n")

    def tell(msg):
        note(msg, summarize=False)
    try:
        return _propose(repo, commit, run_url, bot, quiet, tell, note, plain)
    except SystemExit as e:
        raise SystemExit(redact(e.code)) from None
    except Exception as e:
        raise SystemExit(redact(f"packages-markers: {type(e).__name__}: {e}")) from None


def pr_text(count, commit, run_url, bot):
    """The bot pull request's (title, body) for `count` markers, last
    updated by the run at `run_url` of `commit`."""
    title = f"test(packages): {count} ratchet markers from the nightly package suite"
    body = (f"Blocks the nightly package suite matches beyond main's markers: {count} markers, last "
            f"updated by the run of {commit[:12]} ({run_url}). Rebuilt from main by each nightly, keeping what "
            f"this pull request already proposed (packages.yml, job `markers`; scripts/packages-markers.py; "
            f"#489). " +
            ("Pushed as PACKAGES_BOT_TOKEN's identity: its CI starts by itself." if bot else
             "The bot pushes with the workflow's token, so this pull request's CI waits for a maintainer: "
             "\"Approve workflows to run\" below. A PACKAGES_BOT_TOKEN secret would start it by itself."))
    return title, body


def _propose(repo, commit, run_url, bot, run, say, note, plain=None):
    owner = repo.split("/")[0]
    # (one JSON text per open pull request: a body has tabs and newlines)
    _, out, _ = run(["gh", "api", f"repos/{repo}/pulls?head={owner}:{BRANCH}&base=main&state=open",
                     "--jq", ".[] | {number, title, body} | @json"])
    prs = {str(p["number"]): p for p in map(json.loads, sorted(lines(out)))}
    if len(prs) > 1:
        raise SystemExit(f"packages-markers: more than one open pull request from {BRANCH}: {', '.join(prs)}")
    open_pr = next(iter(prs), None)
    _, out, _ = run(["git", "ls-remote", "origin", f"refs/heads/{BRANCH}"])
    remote = out.split()[0] if out.strip() else ""
    _, out, _ = run(["git", "ls-tree", "-r", "--name-only", "HEAD", "--", *MARKERS])
    main = lines(out)
    proposed, stale = set(), []
    if open_pr and remote:
        run(["git", "fetch", "-q", "origin", f"refs/heads/{BRANCH}"])
        _, out, _ = run(["git", "ls-tree", "-r", "--name-only", remote, "--", *MARKERS])
        proposed = lines(out)
        # (main's own markers stay; checkout of a path adds, never deletes;
        # only the directories the branch has: a pathspec matching nothing
        # is an error)
        held = [m for m in MARKERS if any(p.startswith(m + "/") for p in proposed)]
        if held:
            run(["git", "checkout", remote, "--", *held])
        # (main re-recorded since: a carried marker of a block it no longer
        # records would fail ratchet.py check, and the pull request with it)
        stale = sorted(p for p in proposed - main if not recorded(p))
        for p in stale:
            if os.path.exists(p):
                os.remove(p)
        if stale:
            # (after a snapshot move these include the old main's markers the
            # branch still holds, not only what the pull request proposed)
            say(f"dropped {len(stale)} marker(s) on {BRANCH} whose block main no longer records, e.g. {stale[0]}")
        proposed -= set(stale)
    present = [m for m in MARKERS if os.path.isdir(m)]
    if present:
        run(["git", "add", "--", *present])
    _, out, _ = run(["git", "ls-files", "--", *MARKERS])
    total = lines(out) - main
    fresh = total - proposed
    if not total:
        if open_pr and stale:
            # (every marker it proposed names a block main no longer records)
            run(["gh", "pr", "close", open_pr, "--repo", repo, "--comment",
                 f"Main no longer records the block of any marker this pull request proposed, "
                 f"and the nightly at {commit[:12]} ({run_url}) matched none beyond main's. Closed by "
                 f"scripts/packages-markers.py; the next night that matches a block opens a new one."])
            note(f"closed #{open_pr}: main no longer records any block it proposed")
            return "closed"
        say("no markers beyond main's")
        return "nothing"
    title, body = pr_text(len(total), commit, run_url, bot)
    approve = ("its CI starts by itself (PACKAGES_BOT_TOKEN)" if bot else
               "its CI waits for a maintainer to select \"Approve workflows to run\" in it")
    # (a dropped marker is a change to push, even on a night with nothing new)
    if open_pr and not fresh and not stale:
        # (the body names the run: an equal title alone is not current text)
        if (prs[open_pr]["title"], prs[open_pr]["body"]) == (title, body):
            say(f"nothing new for #{open_pr} ({len(total)} markers proposed)")
            return "unchanged"
        # (an earlier night pushed and then failed to edit, or a later night
        # matched nothing new: its text is stale)
        run(["gh", "pr", "edit", open_pr, "--repo", repo, "--title", title, "--body", body])
        note(f"updated #{open_pr}'s text: {len(total)} markers, none new; {approve}")
        return "updated"
    # README's marker counts are floors that only this pull request moves
    # (scripts/readme-claims.py, #1217): measured on main plus what it
    # proposes, so the hunk is written afresh each night and never conflicts
    (plain or run)([sys.executable, "scripts/readme-claims.py", "--update"])
    run(["git", "add", "--", "README.md"])
    run(["git", "switch", "-q", "-c", BRANCH])
    run(["git", "commit", "-q", "-m", f"test(packages): {len(total)} ratchet markers ({len(fresh)} new) "
         f"from the nightly at {commit[:12]}", "-m", f"Absorbed from {run_url}."])
    # (the lease: the branch is what this run saw, or absent)
    run(["git", "push", "-q", f"--force-with-lease=refs/heads/{BRANCH}:{remote}", "origin",
         f"HEAD:refs/heads/{BRANCH}"])
    if open_pr:
        run(["gh", "pr", "edit", open_pr, "--repo", repo, "--title", title, "--body", body])
        note(f"updated #{open_pr}: {len(total)} markers, {len(fresh)} new; {approve}")
        return "updated"
    status, out, err = run(["gh", "pr", "create", "--repo", repo, "--base", "main", "--head", BRANCH,
                            "--title", title, "--body", body], check=False)
    if status == 0:
        note(f"opened {out.strip()}: {len(total)} markers; {approve}")
        return "created"
    if REFUSED not in err:
        raise SystemExit(f"packages-markers: gh pr create failed ({status}): {err.strip()}")
    url = f"https://github.com/{repo}/compare/main...{BRANCH}?expand=1"
    note(f"GitHub Actions may not open pull requests here: {len(total)} markers are on {BRANCH}; "
         f"open the pull request at {url}. {SETTING} makes it automatic.", warn=True)
    return "refused"


class Parser(argparse.ArgumentParser):
    """argparse, its error messages (which echo arguments) redacted."""
    redact = str

    def error(self, message):
        super().error(self.redact(message))


def main():
    bot = os.environ.get("PACKAGES_BOT_TOKEN", "")
    token = bot or os.environ.get("GH_TOKEN", "")
    ap = Parser(prog="packages-markers.py", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    if token:
        ap.redact = redactor(token)
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY"))
    ap.add_argument("--commit", required=True, help="the commit the nightly measured")
    ap.add_argument("--run-url", required=True, help="the nightly's run")
    a = ap.parse_args()
    if not a.repo:
        sys.exit("packages-markers: --repo or $GITHUB_REPOSITORY")
    if not token:
        sys.exit("packages-markers: neither $PACKAGES_BOT_TOKEN nor $GH_TOKEN is set")
    propose(a.repo, a.commit, a.run_url, token, bot=bool(bot), summary=os.environ.get("GITHUB_STEP_SUMMARY"))


if __name__ == "__main__":
    main()
