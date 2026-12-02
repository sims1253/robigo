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

Its file pages depend on the page cache: the same binary read 23,936 KiB
with its pages evicted, 24,000 after `cat` and 24,400 after a sha256 in
64 KiB reads, and the same trees 644 KiB apart freshly copied or dropped
(binarytrees, 2026-12-02; docs/ledger/g3/2026-12-02-h6-premise2-closed.md).
So each program's runs start from one state, whatever left the cache
(prepare()): a first run lists the files the program maps; its own ones
(the executable, and files under its own root: robigo's `.robigo`, GNU
R's R_HOME) are dropped from the cache and checked with mincore(2) to hold
no page, else the measurement is refused (another process maps them); a
second run, discarded, faults them back in. Every measured run then
starts after one run of itself from a dropped cache. Shared system
libraries stay as the system caches them. A cold measurement is #1105.

To show that the reading is the program's,
`/bin/true` is measured the same way first, and a program whose peak is not
well above it (FLOOR_RATIO) is refused: the reading would be the floor's.

The G3 memory benchmarks (docs/ledger/g3.md, E2 and E4) are
benchmarks/suite/binarytrees.R and benchmarks/rt/mem/*.R.

Environment as scripts/idiom-vs-r.py: ROBIGO (or --robigo), RSCRIPT_BIN
(GNU R's exec/R), R_HOME_DIR.
"""
import argparse
import ctypes
import json
import mmap
import os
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
    measured process's), never this process's. The lookup is Popen's
    (os.get_exec_path(env)): no PATH means os.defpath, and an empty entry,
    or an empty PATH, means the current directory. A name not found there
    is refused."""
    if os.sep in name:
        return name
    for d in os.get_exec_path(env):
        p = os.path.join(d, name)
        if os.path.isfile(p) and os.access(p, os.X_OK):
            return os.path.abspath(p)
    raise SystemExit(f"rss.py: {name} is not on the measured process's PATH ({env.get('PATH', os.defpath)!r})")


def peak(cmd, env, at_exit=None):
    """(peak RSS in KiB, exit status, stdout) of one run: the program's
    VmHWM at its exit stop (perf.rt_startup().memory(), no system-call
    stops). `at_exit(pid)`: memory()'s."""
    if not sys.platform.startswith("linux"):
        raise SystemExit("rss.py: peak RSS is read from /proc under ptrace, on Linux only")
    exe = resolve(cmd[0], env)
    _, kib, status, out, _ = rt_startup().memory([exe, *cmd[1:]], env, syscalls=False, timeout=TIMEOUT,
                                                 at_exit=at_exit)
    return kib, status, out.decode("utf-8", "replace")


def mapped_files(pid):
    """The regular files process `pid` maps (/proc/PID/maps), by real path."""
    out = set()
    with open(f"/proc/{pid}/maps") as f:
        for ln in f:
            parts = ln.split(maxsplit=5)
            if len(parts) == 6 and parts[5].startswith("/") and not parts[5].rstrip().endswith("(deleted)"):
                path = os.path.realpath(parts[5].rstrip("\n"))
                if os.path.isfile(path):
                    out.add(path)
    return out


def own_files(exe, mapped, roots):
    """Of the files a run mapped, the program's own: its executable and the
    files under one of `roots` (its trees, its R_HOME)."""
    roots = [os.path.realpath(r) + os.sep for r in roots]
    return {os.path.realpath(exe)} | {p for p in mapped if any(p.startswith(r) for r in roots)}


def drop(paths):
    """Drop each file's pages from the page cache: written back first
    (fsync: unsynced pages stay on some file systems, overlayfs among
    them), then POSIX_FADV_DONTNEED. A page another process maps stays:
    cached_pages() is the check."""
    for p in paths:
        fd = os.open(p, os.O_RDONLY)
        try:
            try:
                os.fsync(fd)
            except OSError:
                pass  # a read-only file system: nothing to write back
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)


def cached_pages(path):
    """How many of `path`'s pages the page cache holds (mincore(2))."""
    size = os.path.getsize(path)
    if not size:
        return 0
    libc = ctypes.CDLL(None, use_errno=True)
    libc.mmap.restype = ctypes.c_void_p
    libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
    libc.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    libc.mincore.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p]
    page = mmap.PAGESIZE
    fd = os.open(path, os.O_RDONLY)
    try:
        addr = libc.mmap(None, size, mmap.PROT_READ, mmap.MAP_SHARED, fd, 0)
        if addr in (None, ctypes.c_void_p(-1).value):
            raise OSError(ctypes.get_errno(), f"mmap {path}")
        try:
            vec = ctypes.create_string_buffer((size + page - 1) // page)
            if libc.mincore(addr, size, vec):
                raise OSError(ctypes.get_errno(), f"mincore {path}")
            return sum(b & 1 for b in vec.raw)
        finally:
            libc.munmap(addr, size)
    finally:
        os.close(fd)


def prepare(cmd, env, roots):
    """Bring the program's own files to one cache state before its measured
    runs (the module's docstring): a run that lists what it maps, its own
    files dropped and checked empty, and a discarded warm-up run. Returns
    the files dropped."""
    mapped = set()
    _, status, _ = peak(cmd, env, at_exit=lambda pid: mapped.update(mapped_files(pid)))
    if status:
        raise SystemExit(f"{' '.join(cmd)} exited {status}")
    own = sorted(own_files(resolve(cmd[0], env), mapped, roots))
    drop(own)
    left = {p: n for p in own if (n := cached_pages(p))}
    if left:
        raise SystemExit("rss.py: these files keep pages in the page cache after the drop (another process "
                         "maps them?), so the runs cannot start from one state: "
                         + ", ".join(f"{p} ({n} pages)" for p, n in sorted(left.items())))
    _, status, _ = peak(cmd, env)  # the warm-up, discarded
    if status:
        raise SystemExit(f"{' '.join(cmd)} exited {status}")
    return own


def measure(cmd, env, runs, roots=()):
    """`runs` measured runs of `cmd`, after prepare() (`roots`: the
    program's own root directories)."""
    prepared = prepare(cmd, env, roots)
    kib, outs = [], set()
    for _ in range(runs):
        k, status, out = peak(cmd, env)
        if status:
            raise SystemExit(f"{' '.join(cmd)} exited {status}")
        kib.append(k)
        outs.add(out)
    return {"median_kib": round(statistics.median(kib)), "min_kib": min(kib), "max_kib": max(kib),
            "runs_kib": kib, "out": outs.pop() if len(outs) == 1 else None, "prepared": prepared}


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

    # each runtime's own files (prepare()): robigo's trees, GNU R's R_HOME
    robigo_roots = [os.path.join(renv.get("ROBIGO_RT_CHECKOUT", os.path.dirname(HERE)), ".robigo")]

    floor = floor_kib(base)
    print(f"floor: {FLOOR_PROGRAM[0]} peaks at {floor:,} KiB measured this way", file=sys.stderr)
    results = {}
    print("| program | robigo KiB (range) | GNU R KiB (range) | robigo÷GNU R |")
    print("|---|---:|---:|---:|")
    for f in a.files:
        r = None if a.no_robigo else measure([robigo, "--vanilla", f], renv, a.runs, robigo_roots)
        g = None if a.no_r else measure([r_bin, "--vanilla", "--no-echo", "-f", f], genv, a.runs, [r_home])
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
