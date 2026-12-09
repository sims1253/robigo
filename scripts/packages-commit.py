#!/usr/bin/env python3
"""The main commit the nightly package suite measures (packages.yml's
`binary` job): the newest whose ci.yml push run finished with its `build`
and `package-gate` jobs green and its robigo artifact still there. The suite
needs only those two: the binary and a library the gate built and ran. A red
job elsewhere (rt-release-crate-tests hung on every main run for 1.5 days in
December 2026) does not stop the nightly. The run's overall conclusion goes
into the history with the score. When main's newest fully green run is more
than a day old, it says so (a ::warning and a line in the job summary):
then the suite measures commits main's CI has not passed.

  packages-commit.py [--repo OWNER/REPO]

It reads main's newest runs, at most PAGES pages of 100 (a binary artifact
expires 7 days after its upload; a rerun uploads a new one, so the run's
age does not decide), newest first by creation time, and probes at most
PROBES of the completed ones (each probe is an API call or two: a main red
for days must not spend the token's hourly budget). Each needed job counts
as of the latest attempt that ran it: a rerun of another job leaves it as
it was, and a rerun of it that failed makes the run ineligible.

writes run=, sha= and conclusion= to $GITHUB_OUTPUT (or prints them).
"""
import argparse
import datetime
import json
import os
import subprocess
import sys

NEEDS = ("build", "package-gate")
STALE = datetime.timedelta(days=1)
PAGES = 3
PER_PAGE = 100
# completed runs probed per night: main's busiest days had about 20 pushes
# (2026-12-05..07), so two such days. The day-old warning reads the listing,
# not the probes, so it holds whatever the bound.
PROBES = 40
TIME = "%Y-%m-%dT%H:%M:%SZ"


def needed(jobs):
    """{needed job: its conclusion in the latest attempt that ran it}, from
    every attempt's jobs ({name, conclusion, run_attempt}). A job no attempt
    ran is absent: not green. A row of it without an attempt number (the
    API's schema allows that) leaves its latest attempt unknown: None, not
    green."""
    out = {}
    for name in NEEDS:
        ran = [j for j in jobs if j["name"] == name]
        if any(type(j.get("run_attempt")) is not int for j in ran):
            out[name] = None
        elif ran:
            out[name] = max(ran, key=lambda j: j["run_attempt"])["conclusion"]
    return out


def pick(runs, now, jobs, live, bounded=False):
    """(the run to measure or None, a warning or None). `runs`: ci.yml's main
    push runs, in any order ({id, head_sha, status, conclusion, created_at});
    `jobs(id)`: every attempt's jobs ({name, conclusion, run_attempt});
    `live(id)`: its robigo artifact is there; `bounded`: the listing stopped
    at its bound, so older runs were not read. A run still going has no
    conclusion to record: the next night takes it."""
    runs = sorted(runs, key=lambda r: r["created_at"], reverse=True)
    chosen, probed = None, 0
    for r in runs:
        if r["status"] != "completed":
            continue
        if probed == PROBES:
            break
        probed += 1
        got = needed(jobs(r["id"]))
        if all(got.get(n) == "success" for n in NEEDS) and live(r["id"]):
            chosen = r
            break
    among = f"among main's newest {len(runs)} ci.yml runs" + (" (the listing's bound)" if bounded else "")
    green = next((r for r in runs if r["status"] == "completed" and r["conclusion"] == "success"), None)
    warnings = []
    if chosen is None:
        warnings.append(f"no run {among} has {' and '.join(NEEDS)} green and its robigo artifact "
                        f"(probed {probed}" + (f", the bound of {PROBES}" if probed == PROBES else "") + ")")
    if green is None:
        warnings.append(f"no fully green ci.yml run {among}")
    else:
        age = now - datetime.datetime.strptime(green["created_at"], TIME).replace(
            tzinfo=datetime.timezone.utc)
        if age > STALE:
            warnings.append(f"main's newest fully green ci.yml run ({green['id']}, {green['head_sha'][:12]}) "
                            f"is more than a day old ({age.days} d {age.seconds // 3600} h)")
    return chosen, "; ".join(warnings) or None


def gh(path, jq, paginate=True):
    """A GitHub API list, one JSON value per `jq` output: every page, or
    only `path`'s own."""
    cmd = ["gh", "api", *(["--paginate"] if paginate else []), path, "--jq", jq]
    out = subprocess.run(cmd, capture_output=True, text=True)
    if out.returncode:
        # (gh's own message, a rate limit say, not a bare CalledProcessError)
        sys.exit(f"packages-commit: gh api {path} failed ({out.returncode}): {out.stderr.strip()}")
    return [json.loads(x) for x in out.stdout.splitlines() if x.strip()]


def choose(repo, now, api=gh):
    """pick() over the live API: `api(path, jq, paginate)` is gh()."""
    runs, bounded = [], False
    for page in range(1, PAGES + 1):
        got = api(f"repos/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push"
                  f"&per_page={PER_PAGE}&page={page}",
                  ".workflow_runs[] | {id, head_sha, status, conclusion, created_at}", paginate=False)
        runs += got
        if len(got) < PER_PAGE:
            break
    else:
        bounded = True

    def jobs(i):
        return api(f"repos/{repo}/actions/runs/{i}/jobs?filter=all&per_page=100",
                   ".jobs[] | {name, conclusion, run_attempt}")

    def live(i):
        return any(x["name"] == "robigo" and not x["expired"] for x in
                   api(f"repos/{repo}/actions/runs/{i}/artifacts?per_page=100", ".artifacts[] | {name, expired}"))

    return pick(runs, now, jobs, live, bounded)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "sims1253/robigo"))
    a = ap.parse_args()
    chosen, warning = choose(a.repo, datetime.datetime.now(datetime.timezone.utc))
    if warning:
        print(f"::warning::{warning}")
        if os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
                f.write(f"**{warning}**\n\n")
    if chosen is None:
        sys.exit(f"packages-commit: {warning}")
    lines = [f"run={chosen['id']}", f"sha={chosen['head_sha']}", f"conclusion={chosen['conclusion']}"]
    print("\n".join(lines))
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
