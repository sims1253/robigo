#!/usr/bin/env python3
"""Wall time against GNU R for the programs of benchmarks/wall.toml.

    scripts/wall-check.py [--robigo BIN] [--rounds 3] [--filter RE] [--markdown]

The perf gate (scripts/perf.py) counts instructions, which repeat exactly but
say nothing of a stalled one, nor of time spent in the kernel: cor() took 50
times GNU R's time while its count looked ordinary. This check times each
program in both, in one process a round, the rounds of the two interleaved,
and compares the best times. It fails when robigo's is more than the case's
`ceiling` of GNU R's; a case over it is timed again, with twice the rounds,
before it fails.

GNU R is found as scripts/perf.py finds it (RSCRIPT_BIN, R_HOME_DIR, or
Rscript on PATH), and robigo in .robigo/bin unless --robigo names one.
"""
import argparse
import os
import re
import subprocess
import sys
import tempfile
import tomllib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from perf_suite import ROOT, command, run_env  # noqa: E402

CASES = os.path.join(ROOT, "benchmarks", "wall.toml")
# best of three in a process, each after a collection-free warm-up run
DRIVER = """
.time <- function(name, e) {{
  f <- eval(call("function", NULL, e), globalenv()); f()
  cat("wall", name, min(vapply(1:3, function(i) system.time(f(), gcFirst = FALSE)[[3L]], 0)), "\\n")
}}
{setup}
{cases}
"""


def load(path=CASES):
    with open(path, "rb") as f:
        t = tomllib.load(f)
    return t["setup"], t["case"]


def program(setup, cases):
    calls = "\n".join(f'.time("{n}", quote({{ {c["expr"]} }}))' for n, c in cases.items())
    return DRIVER.format(setup=setup, cases=calls)


def times(output):
    """name -> seconds, from a driver's stdout."""
    return {m[1]: float(m[2]) for m in re.finditer(r"^wall (\S+) (\S+)", output, re.M)}


def measure(setup, cases, robigo, rounds):
    best = {"gnur": {}, "robigo": {}}
    with tempfile.NamedTemporaryFile("w", suffix=".R") as f:
        f.write(program(setup, cases))
        f.flush()
        for k in range(rounds):
            for rt in ("gnur", "robigo") if k % 2 == 0 else ("robigo", "gnur"):
                p = subprocess.run(command(rt, robigo, f.name, False), env=run_env(rt, robigo, "stats,utils"),
                                   capture_output=True, text=True)
                got = times(p.stdout)
                if p.returncode or set(got) != set(cases):
                    sys.exit(f"wall-check: {rt} failed ({p.returncode}):\n{p.stderr[-2000:]}")
                for n, t in got.items():
                    best[rt][n] = min(t, best[rt].get(n, t))
    return best


def over(cases, best):
    # (system.time's resolution is 1 ms)
    return [n for n, c in cases.items() if best["robigo"][n] > c["ceiling"] * max(best["gnur"][n], 0.001)]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--robigo", default=os.path.join(ROOT, ".robigo", "bin", "robigo"))
    ap.add_argument("--rounds", type=int, default=3)
    ap.add_argument("--filter", default="")
    ap.add_argument("--markdown", action="store_true")
    a = ap.parse_args()
    setup, cases = load()
    cases = {n: c for n, c in cases.items() if re.search(a.filter, n)}
    if not cases:
        sys.exit(f"wall-check: no case matches {a.filter!r}")
    robigo = os.path.abspath(a.robigo)
    best = measure(setup, cases, robigo, a.rounds)
    slow = over(cases, best)
    if slow:
        again = measure(setup, {n: cases[n] for n in slow}, robigo, 2 * a.rounds)
        for rt, ts in again.items():
            for n, t in ts.items():
                best[rt][n] = min(t, best[rt][n])
        slow = over(cases, best)
    if a.markdown:
        print("| wall time | GNU R s | robigo s | ratio | ceiling |\n|---|---|---|---|---|")
    for n, c in cases.items():
        g, r = best["gnur"][n], best["robigo"][n]
        row = (n, f"{g:.3f}", f"{r:.3f}", f"{r / max(g, 0.001):.2f}{' **over**' if n in slow else ''}", f"{c['ceiling']:g}")
        print("| " + " | ".join(row) + " |" if a.markdown else "{:16} {:>8} {:>8} {:>6}  (at most {})".format(*row))
    if slow:
        sys.exit(f"wall-check: over the ceiling: {', '.join(slow)}")


if __name__ == "__main__":
    main()
