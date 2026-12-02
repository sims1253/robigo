#!/usr/bin/env python3
"""Peak resident set size of R programs: robigo against GNU R.

    scripts/rss.py [--runs K] [--robigo BIN] [--robigo-env K=V ...] [--no-r | --no-robigo] [--json OUT] FILE.R ...

Runs each FILE as `BIN --vanilla FILE` and as GNU R's `exec/R --vanilla
--no-echo -f FILE`, K times each (default 5), with R_DEFAULT_PACKAGES=NULL
and the oracle locale, and reports the median peak RSS in KiB with the
range. Both programs must exit 0 and print the same output; a difference
is reported as `wrong`.

The peak is the program's `VmHWM`, read at its exit stop under ptrace, as
scripts/rt-startup.py reads a start's (its memory(), without the system-call
stops), with address randomization off for the program (setarch -R). It is
not `ru_maxrss`: on Linux a child's `ru_maxrss` starts at its parent's RSS at
the fork and keeps it across the exec, so every program that peaked below
this script's own RSS (Python, corpus and perf imported: 16-26 MiB) read as
that floor (2026-12-02, docs/ledger/g3/2026-12-02-h6-premise2-amendment.md).
`VmHWM` is the exec'd program's own memory's high-water mark.

Its file pages depend on the page cache: a fault can map more than the
faulting page when the cache holds its neighbours (fault-around, large
folios), and what the cache holds follows how the file was read in. The
same binary read 23,936 KiB evicted, 24,000 after `cat` and 24,400
after a sha256 in 64 KiB reads (binarytrees, 2026-12-02). So each run
first evicts the measured executable's cached pages (evict()); the
binary's pages then come from the exec's own faults. Shared libraries stay
as the system caches them.

To show that the reading is the program's,
`/bin/true` is measured the same way first, and a program whose peak is not
well above it (FLOOR_RATIO) is refused: the reading would be the floor's.

The G3 memory benchmarks (docs/ledger/g3.md, E2 and E4) are
benchmarks/suite/binarytrees.R and benchmarks/rt/mem/*.R.

Environment as scripts/idiom-vs-r.py: ROBIGO (or --robigo), RSCRIPT_BIN
(GNU R's exec/R), R_HOME_DIR.
"""
import argparse
import json
import os
import shutil
import statistics
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from corpus import robigo_path  # noqa: E402
from perf import RSS_METHOD, BASE_ENV, binary_identity, crate_of, env_pair, report_identity, rt_startup  # noqa: E402


# A program's peak must be at least this many times /bin/true's, measured
# the same way, or the measurement is refused (floor_check()).
FLOOR_RATIO = 4
# the program measured for the floor: it allocates nothing of its own
FLOOR_PROGRAM = ["/bin/true"]
# a run longer than this is killed and the measurement refused
TIMEOUT = 600


def resolve(name, env):
    """The executable `name` runs as in a process with environment `env`: a
    name with a slash as it is, a bare name looked up on `env`'s PATH (the
    measured process's, as Popen and execvpe look it up), never this
    process's. A name not found there is refused."""
    if os.sep in name:
        return name
    found = shutil.which(name, path=env.get("PATH", os.defpath))
    if not found:
        raise SystemExit(f"rss.py: {name} is not on the measured process's PATH ({env.get('PATH', os.defpath)})")
    return os.path.abspath(found)


def evict(path):
    """Drop `path`'s clean cached pages (POSIX_FADV_DONTNEED; pages another
    process maps stay), so that a run's file pages do not depend on how an
    earlier reader brought the file in."""
    fd = os.open(path, os.O_RDONLY)
    try:
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    finally:
        os.close(fd)


def peak(cmd, env):
    """(peak RSS in KiB, exit status, stdout) of one run: the program's
    VmHWM at its exit stop (perf.rt_startup().memory(), no system-call
    stops), the executable's cached pages evicted first (evict())."""
    if not sys.platform.startswith("linux"):
        raise SystemExit("rss.py: peak RSS is read from /proc under ptrace, on Linux only")
    exe = resolve(cmd[0], env)
    evict(exe)
    _, kib, status, out, _ = rt_startup().memory([exe, *cmd[1:]], env, syscalls=False, timeout=TIMEOUT)
    return kib, status, out.decode("utf-8", "replace")


def measure(cmd, env, runs):
    kib, outs = [], set()
    for _ in range(runs):
        k, status, out = peak(cmd, env)
        if status:
            raise SystemExit(f"{' '.join(cmd)} exited {status}")
        kib.append(k)
        outs.add(out)
    return {"median_kib": round(statistics.median(kib)), "min_kib": min(kib), "max_kib": max(kib),
            "runs_kib": kib, "out": outs.pop() if len(outs) == 1 else None}


def floor_kib(env):
    """/bin/true's peak RSS in KiB, measured as every program is."""
    k, status, _ = peak(FLOOR_PROGRAM, env)
    if status:
        raise SystemExit(f"rss.py: {FLOOR_PROGRAM[0]} exited {status}")
    return k


def floor_check(floor, label, m):
    """Refuse a measurement `m` (measure()'s) whose smallest run is not at
    least FLOOR_RATIO times the floor: it could be the floor's reading."""
    if m["min_kib"] < FLOOR_RATIO * floor:
        raise SystemExit(f"rss.py: {label} peaked at {m['min_kib']:,} KiB, not {FLOOR_RATIO}x above "
                         f"{FLOOR_PROGRAM[0]}'s {floor:,} KiB measured the same way: the reading may be "
                         f"the measurement's floor, not the program's")


def positive_int(s):
    n = int(s)
    if n < 1:
        raise argparse.ArgumentTypeError(f"must be at least 1, got {n}")
    return n


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("files", nargs="+")
    ap.add_argument("--runs", type=positive_int, default=5)
    ap.add_argument("--robigo", help="the robigo binary (default as scripts/corpus.py chooses it)")
    ap.add_argument("--robigo-env", action="append", default=[], metavar="K=V", type=env_pair,
                    help="environment for robigo's runs only, e.g. ROBIGO_JIT=0")
    ap.add_argument("--no-r", action="store_true", help="measure robigo only")
    ap.add_argument("--no-robigo", action="store_true", help="measure GNU R only")
    ap.add_argument("--json", help="write the results here")
    a = ap.parse_args()
    if a.no_r and a.no_robigo:
        ap.error("--no-r and --no-robigo leave nothing to measure")

    r_bin = os.environ.get("RSCRIPT_BIN", "/usr/lib/R/bin/exec/R")
    r_home = os.environ.get("R_HOME_DIR", "/usr/lib/R")
    base = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES="NULL")
    renv = dict(base, **dict(kv.split("=", 1) for kv in a.robigo_env))
    genv = dict(base, R_HOME=r_home, LD_LIBRARY_PATH=os.pathsep.join(
        [os.path.join(r_home, "lib"), os.environ.get("LD_LIBRARY_PATH", "")]).rstrip(os.pathsep))
    # each binary resolved once, against the PATH of the runs that start it
    # (a bare --robigo, ROBIGO or RSCRIPT_BIN is a command name, not a file
    # under the current directory), and named by that path in the report
    robigo = None
    if not a.no_robigo:
        robigo = resolve(a.robigo if a.robigo and os.sep not in a.robigo else robigo_path(a.robigo), renv)
    if not a.no_r:
        r_bin = resolve(r_bin, genv)

    floor = floor_kib(base)
    print(f"floor: {FLOOR_PROGRAM[0]} peaks at {floor:,} KiB measured this way", file=sys.stderr)
    results = {}
    print("| program | robigo KiB (range) | GNU R KiB (range) | robigo÷GNU R |")
    print("|---|---:|---:|---:|")
    for f in a.files:
        r = None if a.no_robigo else measure([robigo, "--vanilla", f], renv, a.runs)
        g = None if a.no_r else measure([r_bin, "--vanilla", "--no-echo", "-f", f], genv, a.runs)
        for label, m in (("robigo", r), ("GNU R", g)):
            if m is not None:
                floor_check(floor, f"{label} on {f}", m)
        wrong = r is not None and g is not None and (r["out"] is None or r["out"] != g["out"])
        results[f] = {"robigo": r, "gnur": g, "wrong": wrong}

        def cell(m):
            return "-" if m is None else f"{m['median_kib']:,} ({m['min_kib']:,}-{m['max_kib']:,})"
        ratio = "-" if g is None or r is None else f"{r['median_kib'] / g['median_kib']:.2f}"
        print(f"| {os.path.relpath(f)} | {cell(r)} | {cell(g)} | {ratio}{' **wrong**' if wrong else ''} |",
              flush=True)
    # which binary this measured
    ident = None
    if robigo and os.path.exists(robigo):
        ident = binary_identity(robigo, crate_of(robigo))
        report_identity("robigo", ident)
    if a.json:
        meta = {"robigo": robigo, "robigo_identity": ident, "robigo_env": a.robigo_env,
                "gnur": None if a.no_r else r_bin, "runs": a.runs,
                "rss_method": RSS_METHOD, "floor_kib": floor}
        with open(a.json, "w") as fh:
            json.dump({"meta": meta, "results": results}, fh, indent=1, sort_keys=True)
    return 1 if any(v["wrong"] for v in results.values()) else 0


if __name__ == "__main__":
    sys.exit(main())
