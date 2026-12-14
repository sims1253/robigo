#!/usr/bin/env python3
"""A platform lane's report (.github/workflows/platforms.yml, `suite: full`):
what passed and what failed in each step of its logs, and every failing
case's diff in a file of its own.

    scripts/platform-report.py --out DIR LOG...

Each LOG is a full run's output with the conformance diffs on
(`ROBIGO_CONF_DIFF=1`): `scripts/rt-ci.py --keep-going`'s, whose steps are
its `::group::TITLE` ... `::endgroup::` blocks, or any other command's,
which is one step named after the file. In each step it counts

  - the conformance runner's cases (its summary line `... N/M pass; ...`
    and one line per case, `ok  `, `ok* `, `FAIL` or `none`, with the
    case's diff after a failing one), and which failing ones are ratcheted
    (its `N ratcheted script(s) regressed:` list, or `N ratcheted or
    required (ROBIGO_CONF_REQUIRE) script(s) regressed:`): the others are known
    gaps, which fail on x86_64 too and fail no step;
  - cargo's tests (`test result: ...` lines, `test NAME ... FAILED`);
  - scripts/corpus.py's corpora (`NAME: N/M pass; ... K regressions`).

A part of the lane that failed ends its log with `::error::part NAME
failed`: its step is marked failed even when it printed no counts (a
build that did not compile).

DIR gets `report.md` (a table per step, then the regressed ratcheted
cases and the failing known gaps, each ranked by the number of steps they
fail in: one cause usually fails a case in every mode), `report.json` (the same, for scripts), and `diffs/<step>/<case>.diff`.
The exit status is 0 whatever the logs say: the lane's own steps fail the
job.
"""
import argparse
import json
import os
import re
import sys

GROUP = re.compile(r"^::group::(.*)$")
ENDGROUP = "::endgroup::"
CASE = re.compile(r"^(ok  |ok\* |FAIL|none) (\S+)$")
# (a mode's run lists its required cases too: ROBIGO_CONF_REQUIRE)
REGRESSED = re.compile(r"^\d+ ratcheted(?: or required \(ROBIGO_CONF_REQUIRE\))? script\(s\) regressed:$")
REGRESSED_CASE = re.compile(r"^  (\S+)$")
CONF_SUMMARY = re.compile(r"^\S+ conformance.*: (\d+)/(\d+) pass;")
CARGO_RESULT = re.compile(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed")
CARGO_FAILED = re.compile(r"^test (\S+) \.\.\. FAILED")
CORPUS = re.compile(r"^(\S+(?: on robigo-rt)?(?: \[\w+\])?): (\d+)/(\d+) pass; .* (\d+) regressions$")
STEP_FAILED = re.compile(r"^::error::rt: (.*) failed$")
# the lane's own line at the end of a part that failed (platforms.yml)
PART_FAILED = re.compile(r"^::error::part \S+ failed$")
# rt-ci.py's step times at the end of its log, a failed step's marked
TIMED_FAILED = re.compile(r"^\s+[\d.]+ min  FAILED  (.*)$")


def new_step(title):
    return {"title": title, "failed": False, "conformance": None, "cases_failed": [], "regressed": [], "tests_passed": 0,
            "tests_failed": 0, "failed_tests": [], "corpora": [], "diffs": {}}


def parse(lines, default_title):
    """The steps of one log: a list of dicts (new_step's keys)."""
    steps = []
    cur = None
    loose = new_step(default_title)
    diff_of = None
    in_regressed = False
    for raw in lines:
        line = raw.rstrip("\n")
        m = GROUP.match(line)
        if m:
            cur = new_step(m.group(1))
            steps.append(cur)
            diff_of = None
            in_regressed = False
            continue
        if line == ENDGROUP:
            cur = None
            diff_of = None
            in_regressed = False
            continue
        if PART_FAILED.match(line):
            # a grouped log marks its own failed steps (::error::rt:, the
            # timings): a part that failed among them needs no step of its
            # own, only a run that died before any step did
            if steps and any(s["failed"] for s in steps):
                continue
            loose["failed"] = True
            continue
        m = STEP_FAILED.match(line) or TIMED_FAILED.match(line)
        if m:
            for s in steps:
                if s["title"] == m.group(1):
                    s["failed"] = True
            continue
        s = cur if cur is not None else loose
        if REGRESSED.match(line):
            in_regressed = True
            diff_of = None
            continue
        if in_regressed:
            # the list's names, each followed by its diff (indented deeper)
            m = REGRESSED_CASE.match(line)
            if m:
                s["regressed"].append(m.group(1))
            if line.startswith(" ") or not line:
                continue
            in_regressed = False
        m = CASE.match(line)
        if m:
            mark, case = m.groups()
            diff_of = None
            if mark != "ok  ":
                s["cases_failed"].append(case)
                diff_of = case
            continue
        m = CONF_SUMMARY.match(line)
        if m:
            diff_of = None
            p, n = int(m.group(1)), int(m.group(2))
            c = s["conformance"] or [0, 0]
            s["conformance"] = [c[0] + p, c[1] + n]
            continue
        if diff_of is not None:
            if not line:
                diff_of = None
            else:
                s["diffs"].setdefault(diff_of, []).append(line)
            continue
        m = CARGO_RESULT.search(line)
        if m:
            s["tests_passed"] += int(m.group(1))
            s["tests_failed"] += int(m.group(2))
            continue
        m = CARGO_FAILED.match(line)
        if m:
            s["failed_tests"].append(m.group(1))
            continue
        m = CORPUS.match(line)
        if m:
            s["corpora"].append({"corpus": m.group(1), "pass": int(m.group(2)), "cases": int(m.group(3)),
                                 "regressions": int(m.group(4))})
    if any(loose[k] for k in ("failed", "conformance", "cases_failed", "regressed",
                              "tests_passed", "tests_failed", "failed_tests", "corpora", "diffs")):
        steps.insert(0, loose)
    return steps


def slug(text, n=60):
    return re.sub(r"[^A-Za-z0-9]+", "-", text).strip("-")[:n] or "step"


def report(steps):
    """report.md's text."""
    out = ["| # | step | conformance pass | ratcheted cases failing | known gaps failing | crate tests failed/run "
           "| corpora pass (regressions) |",
           "|---|---|---|---|---|---|---|"]
    for i, s in enumerate(steps, 1):
        conf = f"{s['conformance'][0]}/{s['conformance'][1]}" if s["conformance"] else ""
        tests = f"{s['tests_failed']}/{s['tests_passed'] + s['tests_failed']}" if s["tests_passed"] + s["tests_failed"] else ""
        corp = ", ".join(f"{c['corpus']} {c['pass']}/{c['cases']} ({c['regressions']})" for c in s["corpora"])
        title = ("**FAILED** " if s["failed"] else "") + s["title"].replace("|", "\\|")
        reg = set(s["regressed"])
        gaps = set(s["cases_failed"]) - reg
        out.append(f"| {i} | {title} | {conf} | {len(reg) or ''} | {len(gaps) or ''} | {tests} | {corp} |")
    for heading, cases_of in (
        ("Regressed ratcheted conformance cases", lambda s: set(s["regressed"])),
        ("Failing known gaps (unratcheted conformance cases)", lambda s: set(s["cases_failed"]) - set(s["regressed"])),
    ):
        ranked = {}
        for s in steps:
            for c in cases_of(s):
                ranked.setdefault(c, []).append(s["title"])
        if ranked:
            out += ["", f"## {heading} ({len(ranked)}), by the number of steps they fail in", ""]
            for c, where in sorted(ranked.items(), key=lambda kv: (-len(kv[1]), kv[0])):
                out.append(f"- {len(where):3}  `{c}`")
    tests = {}
    for s in steps:
        for t in s["failed_tests"]:
            tests.setdefault(t, set()).add(s["title"])
    if tests:
        out += ["", f"## Failing crate tests ({len(tests)})", ""]
        for t, where in sorted(tests.items(), key=lambda kv: (-len(kv[1]), kv[0])):
            out.append(f"- {len(where):3}  `{t}`")
    return "\n".join(out) + "\n"


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", required=True, help="the report's directory")
    ap.add_argument("logs", nargs="+")
    a = ap.parse_args(argv)
    steps = []
    for path in a.logs:
        if not os.path.exists(path):
            print(f"platform-report: {path}: no such log (its step did not run)", file=sys.stderr)
            continue
        with open(path, errors="replace") as f:
            steps += parse(f, os.path.splitext(os.path.basename(path))[0])
    os.makedirs(a.out, exist_ok=True)
    for i, s in enumerate(steps, 1):
        for case, lines in s["diffs"].items():
            p = os.path.join(a.out, "diffs", f"{i:02}-{slug(s['title'])}", case.replace("/", "__") + ".diff")
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w") as f:
                f.write("\n".join(lines) + "\n")
    text = report(steps)
    with open(os.path.join(a.out, "report.md"), "w") as f:
        f.write(text)
    with open(os.path.join(a.out, "report.json"), "w") as f:
        json.dump([{k: v for k, v in s.items() if k != "diffs"} for s in steps], f, indent=1)
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
