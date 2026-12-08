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

  packages-commit.py [--repo OWNER/REPO] [--limit N]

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


def pick(runs, now, jobs, live):
    """(the run to measure or None, a warning or None). `runs`: ci.yml's main
    push runs, newest first ({id, head_sha, status, conclusion, created_at});
    `jobs(id)`: {job name: conclusion}; `live(id)`: its robigo artifact is
    there. A run still going has no conclusion to record: the next night
    takes it."""
    chosen = None
    for r in runs:
        if r["status"] != "completed":
            continue
        got = jobs(r["id"])
        if all(got.get(n) == "success" for n in NEEDS) and live(r["id"]):
            chosen = r
            break
    green = next((r for r in runs if r["status"] == "completed" and r["conclusion"] == "success"), None)
    warning = None
    if green is None:
        warning = f"no fully green ci.yml run on main among the newest {len(runs)}"
    else:
        age = now - datetime.datetime.strptime(green["created_at"], "%Y-%m-%dT%H:%M:%SZ").replace(
            tzinfo=datetime.timezone.utc)
        if age > STALE:
            warning = (f"main's newest fully green ci.yml run ({green['id']}, {green['head_sha'][:12]}) is "
                       f"more than a day old ({age.days} d {age.seconds // 3600} h)")
    return chosen, warning


def gh(path, jq):
    out = subprocess.run(["gh", "api", "--paginate", path, "--jq", jq], check=True, capture_output=True, text=True)
    return [json.loads(x) for x in out.stdout.splitlines() if x.strip()]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "sims1253/robigo"))
    ap.add_argument("--limit", type=int, default=30, help="look at the newest N main push runs")
    a = ap.parse_args()
    runs = json.loads(subprocess.run(
        ["gh", "api", f"repos/{a.repo}/actions/workflows/ci.yml/runs?branch=main&event=push&per_page={a.limit}",
         "--jq", "[.workflow_runs[] | {id, head_sha, status, conclusion, created_at}]"],
        check=True, capture_output=True, text=True).stdout)

    def jobs(i):
        return {j["name"]: j["conclusion"] for j in
                gh(f"repos/{a.repo}/actions/runs/{i}/jobs?per_page=100", ".jobs[] | {name, conclusion}")}

    def live(i):
        return any(x["name"] == "robigo" and not x["expired"] for x in
                   gh(f"repos/{a.repo}/actions/runs/{i}/artifacts?per_page=100", ".artifacts[] | {name, expired}"))

    chosen, warning = pick(runs, datetime.datetime.now(datetime.timezone.utc), jobs, live)
    if warning:
        print(f"::warning::{warning}")
        if os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
                f.write(f"**{warning}**\n\n")
    if chosen is None:
        sys.exit(f"packages-commit: no main run among the newest {len(runs)} has {' and '.join(NEEDS)} green "
                 "and its robigo artifact")
    lines = [f"run={chosen['id']}", f"sha={chosen['head_sha']}", f"conclusion={chosen['conclusion']}"]
    print("\n".join(lines))
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
