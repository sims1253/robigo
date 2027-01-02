#!/usr/bin/env python3
"""Benchmarks: robigo against GNU R 4.6.2.

    scripts/perf.py list
    scripts/perf.py fetch                         # external suites, pinned
    scripts/perf.py run [--metric instr|time|both|cache] [--runtime robigo|gnur|both]
                        [--suite S] [--filter RE] [--jobs N] [--out FILE]
                        [--measure-startup]
    scripts/perf.py startup [--metric instr|time|both|cache] [--runtime robigo|gnur|both]
                            [--packages utils,stats] [--robigo BIN] [--out FILE]
    scripts/perf.py compare BASE.json NEW.json [--threshold PCT]
    scripts/perf.py recheck BASE.json NEW.json [--robigo BIN]   # compare, re-measuring what is slower
    scripts/perf.py report FILE.json [--markdown] [--steady-state]
                           [--startup-json FILE | --robigo-startup N --gnur-startup N]
                           [--startup-threshold PCT]
    scripts/perf.py rt-bars --robigo-rt BIN [--main BIN] [--gnur FILE] [--boot rdb] [--cycles] [--out FILE]
        # the M1 bars' rows and peak RSS, both binaries under one boot
    scripts/perf.py rt-starts --robigo-rt BIN [--main BIN] [--trees TAR --main-trees TAR] [--gnur FILE] [--out FILE]
        # the starts ([[startup]]), each binary from its own R_HOME trees: packed ones, or built afresh in a
        # scratch directory, never this checkout's .robigo
    scripts/perf.py rt-gnur --out FILE    # GNU R's side of the bars, measured on this machine

Suites are listed in benchmarks/benchmarks.toml. Every program runs in the
oracle environment (C.UTF-8, TZ=UTC, R_DEFAULT_PACKAGES from the suite).
`instr` counts instructions with callgrind: exact and repeatable on one
machine, so it is the gate (`compare` fails if any benchmark gets more than
PCT% slower, default 0.5). `time` is the best of --runs wall times,
startup included. A program whose output differs from GNU R's is marked
`wrong`: being fast does not count if the answer is different.

Results go to --out (default .robigo/perf/latest.json). The robigo binary
is chosen as in scripts/corpus.py.

`rt-bars` is the same gate for robigo-rt (the perf-rt job): the rows of
benchmarks/rt/m1-bars.toml, measured as the M1 bars measure them
(scripts/idiom-vs-r.py --rows benchmarks/rt/calls-rows.toml, instructions
per iteration, N against 2N), and peak RSS (scripts/rss.py). It fails when
a bar marked met breaks against the committed GNU R and today's-robigo
numbers, when a regression the lead accepted passes its `ceiling`, or when a
row is more than the threshold slower than with --main, main's binary of the
merge's base, measured beside it on this machine. Its guard rows have no bar:
only main holds them (common VM paths no bar's row reaches).

GNU R's side of the bars is measured on the machine that gates, not taken
from another: `rt-gnur` measures GNU R's rows (instructions and estimated
cycles) and peak RSS, here, with the CPU's signature (`cpu_signature`), and
`rt-bars --gnur FILE` uses them, refusing a file measured on another CPU
signature or for another GNU R. The perf-rt job caches that file per
(oracle image, CPU signature), so that no bar mixes CPUs: glibc's CPU
dispatch moves GNU R's counts. Without --gnur, the bars use
benchmarks/rt/m1-bars.toml's numbers, measured on one developer machine.
--cycles adds estimated cycles under a pinned cache model (PINNED_CACHE),
reported and never failed on (docs/ledger/g3/2026-11-16-cycles-study.md).
"""
import argparse
import concurrent.futures
import functools
import glob
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib


ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
STATE = os.path.join(ROOT, ".robigo")


def rows_with_setups(doc):
    """The `[[row]]` tables of a rows file (benchmarks/rt/calls-rows.toml)
    with each one's `setup` resolved: its own, or with `setup_ref` the
    `[setups]` table's setup of that name, which rows share."""
    setups = doc.get("setups", {})
    out = []
    for r in doc["row"]:
        ref = r.get("setup_ref")
        if ref is not None and ref not in setups:
            raise KeyError(f"row `{r['name']}`: no setup named `{ref}` in the [setups] table")
        out.append(r if ref is None else {**r, "setup": setups[ref]})
    return out


def env_pair(kv):
    """argparse type for K=V: a value without '=' is an error, not a crash later."""
    k, sep, v = kv.partition("=")
    if not sep or not k:
        raise argparse.ArgumentTypeError(f"expected K=V, got {kv!r}")
    return kv


sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from corpus import pins, robigo_path  # noqa: E402
from perf_suite import (  # noqa: E402,F401  (perf.<name> stays the API)
    BASE_ENV,
    CACHE,
    CODE_FILES,
    DRIVER,
    MEASURE_ENV,
    cache_counters,
    code_digest,
    command,
    conf,
    gnur_inputs,
    is_rt_binary,
    measure_env,
    program_digests,
    programs,
    r_home,
    rt_oracle_rscript,
    run_env,
    run_one,
    run_rt_oracle,
    suite_files,
    suite_src,
    tools_fingerprint,
    valgrind_path,
)
from scratch import scratch_dir  # noqa: E402

# The gate's threshold: a benchmark with more than this many percent more
# instructions than main's fails (`compare`, `recheck`, `rt-bars`).
THRESHOLD = 0.5
# Benchmarks whose startup baseline exceeds this percentage of total
# instructions are flagged as startup-dominated in steady-state reports.
STARTUP_DOMINATED_PCT = 20.0
# Peak RSS is not exact (rss.py's VmHWM moves by a few pages from run to run):
# `rt-bars`' threshold for it, in percent.
RSS_THRESHOLD = 2.0
# How scripts/rss.py reads a peak RSS: the program's VmHWM at its exit stop,
# ASLR off, the program's own files dropped from the page cache and one
# discarded run made first (rss.py's prepare()) (since 2026-12-02; before,
# wait4's ru_maxrss, which started at
# rss.py's own RSS at the fork). A GNU R peak recorded another way (an
# rt-gnur file, the bars file's [gnur] caps) is refused by rt-bars, never
# compared with one read this way (rt_rss_method_errors()).
RSS_METHOD = "vmhwm-exit-aslr-off-dropped-warmup"
# Cold peak RSS (`rss.py --cold`): the program's own files dropped and verified
# empty before every measured run, with no warm-up run; shared system libraries
# stay ambient.
RSS_METHOD_COLD = "vmhwm-exit-aslr-off-dropped-cold"
# Why the fixed peak-RSS caps cannot judge a run without --gnur: m1-bars.toml's
# [gnur.rss] and [today.rss] were read in perf-rt's image, and a host reads the
# same binary higher (listgrow 1.2-2% above CI's container numbers on
# 2026-12-09, docs/ledger/g4/2026-12-09-perf-fixed-layout.md). Such a run
# judges peak RSS against main's binary only.
RSS_CAPS_ELSEWHERE = "not comparable on this host (caps measured in perf-rt's image)"
# a peak-RSS row this close under a cap (percent of the cap) is warned of,
# never failed: the next change that grows it would fail the bar
RSS_MARGIN_WARN = 5.0
RT_ROWS = os.path.join(ROOT, "benchmarks", "rt", "calls-rows.toml")
# The cache model estimated cycles are counted under. Callgrind otherwise
# takes the host's cache sizes, and a direct-mapped last level, so the same
# binary would count differently on every runner
# (docs/ledger/g3/2026-11-16-cycles-study.md, "Cycles depend on the host").
PINNED_CACHE = "--I1=32768,8,64 --D1=32768,8,64 --LL=33554432,16,64"

# The whole environment of a run whose instructions are counted
# (idiom-vs-r.py's callgrind runs, and so rt-bars' rows): nothing of the
# caller's. A shell's or a runner's variables would otherwise reach the
# measured process, and what reaches it moves where its allocations fall
# (docs/ledger/g4/2026-12-09-perf-fixed-layout.md). Each run adds its own:
# robigo's --robigo-env (ROBIGO_RT_BOOT, ROBIGO_RT_CHECKOUT), GNU R's R_HOME
# and LD_LIBRARY_PATH (idiom-vs-r.py's gnur_run_env), a row's heap sizing.
MEASURED_ENV = {
    # valgrind is run by its absolute path (idiom-vs-r.py finds
    # perf_suite.valgrind_path() on the caller's PATH), and GNU R looks up the
    # programs it starts (sh, uname) here: the system's directories only
    "PATH": "/usr/local/bin:/usr/bin:/bin",
    # nothing read from a user's home: valgrind reads ~/.valgrindrc, and a
    # home of the caller's would hand the run its options (it also reads
    # ./.valgrindrc: idiom-vs-r.py runs in the caller's directory)
    "HOME": "/tmp",
    # the messages' language, the locale, the time zone, and no user
    # Renviron or profile, as every measured R run has them (BASE_ENV)
    **BASE_ENV,
    # R's startup attaches no package: the row's script loads what it uses
    "R_DEFAULT_PACKAGES": "NULL",
    # the checkout's benchmarks directory, where a row's setup finds the
    # files it needs (the capi rows' C source, benchmarks/rt/capi/)
    "ROBIGO_BENCHMARKS": os.path.join(ROOT, "benchmarks"),
}
RT_BARS = os.path.join(ROOT, "benchmarks", "rt", "m1-bars.toml")


@functools.cache
def rt_startup():
    """scripts/rt-startup.py as a module (its name is not an identifier):
    the starts' measurement and gate (rt-starts), and the boots (BOOTS).
    Loaded once per process."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("rt_startup", os.path.join(ROOT, "scripts", "rt-startup.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def cmd_gnur_inputs(_):
    for p in gnur_inputs():
        print(p)


def cmd_fetch(_):
    for sname, s in conf()["suites"].items():
        if "repo" not in s:
            continue
        dst = suite_src(sname, s)
        if os.path.isdir(dst):
            print(f"{sname}: have {s['commit'][:12]}")
            continue
        os.makedirs(dst)
        url = s["repo"].replace("https://github.com/", "https://codeload.github.com/") + f"/tar.gz/{s['commit']}"
        tar = subprocess.run(["curl", "-sSfL", url], capture_output=True, check=True).stdout
        subprocess.run(["tar", "xz", "--strip-components=1", "-C", dst], input=tar, check=True)
        print(f"{sname}: fetched {s['commit'][:12]}")


def crate_dirs(crate, root=ROOT):
    """The directories of `crate` and of every local crate it is built from,
    through `path` dependencies in [dependencies] and [build-dependencies]
    (target-specific ones too; `workspace = true` resolves through the root
    manifest), never [dev-dependencies]."""
    with open(os.path.join(root, "Cargo.toml"), "rb") as f:
        ws = tomllib.load(f).get("workspace", {})
    ws_deps = ws.get("dependencies", {})
    by_name = {}
    for m in ws.get("members", []):
        for d in glob.glob(os.path.join(root, m)):
            mf = os.path.join(d, "Cargo.toml")
            if os.path.isfile(mf):
                with open(mf, "rb") as f:
                    by_name[tomllib.load(f).get("package", {}).get("name")] = os.path.normpath(d)
    out, todo = [], [by_name[crate]]
    while todo:
        d = todo.pop()
        if d in out:
            continue
        out.append(d)
        with open(os.path.join(d, "Cargo.toml"), "rb") as f:
            man = tomllib.load(f)
        tables = [man.get("dependencies", {}), man.get("build-dependencies", {})]
        for t in man.get("target", {}).values():
            tables += [t.get("dependencies", {}), t.get("build-dependencies", {})]
        for table in tables:
            for name, spec in table.items():
                if not isinstance(spec, dict):
                    continue
                if spec.get("workspace"):
                    spec = ws_deps.get(name, {})
                    if "path" in spec:
                        todo.append(os.path.normpath(os.path.join(root, spec["path"])))
                elif "path" in spec:
                    todo.append(os.path.normpath(os.path.join(d, spec["path"])))
    return sorted(out)


def git(args, root=ROOT):
    """`git ARGS` in `root`: its stdout, or None without git or a repository."""
    try:
        p = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True)
    except OSError:
        return None
    return p.stdout if p.returncode == 0 else None


def newest_source(dirs, root=ROOT):
    """(time, what) of the newest change to `dirs`: the last commit that
    touched them, or an uncommitted edit (its file's mtime), whichever is
    later. Commit times, not file mtimes, so that a fresh checkout of the
    same commit does not look newer than a binary built from it."""
    rel = [os.path.relpath(d, root) for d in dirs] + ["Cargo.lock"]
    best = (0.0, None)
    last = git(["log", "-1", "--format=%ct %h", "HEAD", "--", *rel], root)
    if last and last.strip():
        t, h = last.split()
        best = (float(t), f"commit {h}")
    # NUL-separated entries: paths unquoted, untracked files listed one by one;
    # a rename or copy is followed by its source, which is skipped
    entries = iter((git(["status", "--porcelain", "-z", "--untracked-files=all", "--", *rel], root) or "").split("\0"))
    for e in entries:
        if len(e) < 4:
            continue
        if "R" in e[:2] or "C" in e[:2]:
            next(entries, None)
        f = os.path.join(root, e[3:])
        if os.path.isfile(f):
            best = max(best, (os.path.getmtime(f), os.path.relpath(f, root) + " (uncommitted)"))
    return best


def build_id(path):
    """The GNU build ID of an ELF binary (`readelf -n`), or None."""
    try:
        p = subprocess.run(["readelf", "-n", path], capture_output=True, text=True)
    except OSError:
        return None
    m = re.search(r"Build ID: ([0-9a-f]+)", p.stdout)
    return m.group(1) if m else None


def binary_identity(path, crate=None, root=ROOT):
    """What a measurement says about the binary it measured: its sha256, GNU
    build ID and modification time, and this checkout's `git describe`. With
    `crate` (the package that builds the binary: robigo-rtapi for robigo-rt,
    robigo-cli for robigo), also the newest source of that crate's local
    dependency tree when it is newer than the binary: then the binary is not
    a build of this checkout (`cargo build -p robigo-rt` builds the library
    only; the robigo-rt binary comes from -p robigo-rtapi). A copy made with
    plain `cp` takes a new mtime and hides that: the sha256 and build ID in
    the report are what identify it."""
    # in bounded chunks: reading the whole binary at once would hold it all
    # in memory
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    sha = h.hexdigest()
    mtime = os.path.getmtime(path)
    describe = git(["describe", "--always", "--dirty", "--tags"], root)
    ident = {"path": path, "sha256": sha, "build_id": build_id(path),
             "mtime": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(mtime)),
             "checkout": describe.strip() if describe else None, "stale": None}
    if crate:
        newest, what = newest_source(crate_dirs(crate, root), root)
        if what and newest > mtime:
            ident["stale"] = {"source": what, "mtime": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(newest))}
    return ident


def crate_of(binary):
    """The package that builds a robigo binary, by its file name."""
    name = os.path.basename(binary)
    return "robigo-rtapi" if name.startswith("robigo-rt") else "robigo-cli" if name.startswith("robigo") else None


def report_identity(label, ident, out=sys.stderr):
    """One header line per binary, and a warning for a stale one."""
    print(f"{label}: {ident['path']}: sha256 {ident['sha256'][:16]}, build ID {(ident['build_id'] or 'none')[:16]}, "
          f"modified {ident['mtime']}; checkout {ident['checkout']}", file=out)
    if ident["stale"]:
        print(f"warning: {label} {ident['path']} is older than {ident['stale']['source']} "
              f"({ident['stale']['mtime']}) of the crates it is built from: it is not a build of "
              f"this checkout's sources", file=out)


def rt_robigo_path(explicit=None):
    """Locate a robigo-rt binary: explicit path, .robigo/bin/robigo-rt, or cargo release target."""
    if explicit:
        return os.path.abspath(explicit)
    cands = [os.path.join(STATE, "bin", "robigo-rt")]
    tdir = os.environ.get("CARGO_TARGET_DIR")
    if tdir:
        cands.append(os.path.join(tdir, "release", "robigo-rt"))
    try:
        md = json.loads(
            subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT,
                           capture_output=True, check=True).stdout
        )
        cands.append(os.path.join(md["target_directory"], "release", "robigo-rt"))
    except Exception:
        pass
    cands.append(os.path.join(ROOT, "target", "release", "robigo-rt"))
    for c in cands:
        if os.path.isfile(c) and os.access(c, os.X_OK):
            return os.path.abspath(c)
    raise SystemExit("perf.py: no robigo-rt binary found (pass --robigo PATH or build robigo-rtapi)")


def parse_shard(spec):
    """Parse a `K/N` shard specification (1-based K, 1 <= K <= N)."""
    parts = spec.split("/")
    if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
        raise SystemExit(f"perf.py: --shard {spec!r} must be K/N (e.g. 1/3)")
    k, n = int(parts[0]), int(parts[1])
    if n < 1 or k < 1 or k > n:
        raise SystemExit(f"perf.py: --shard {spec!r} out of range (need 1 <= K <= N)")
    return k, n


def shard_items(items, spec):
    """Round-robin partition of `items` for shard `K/N` (None or '1/1' returns all)."""
    if not spec:
        return list(items)
    k, n = parse_shard(spec)
    if n == 1:
        return list(items)
    return [item for i, item in enumerate(items) if i % n == k - 1]


def cmd_run(a):
    c = conf()
    progs = shard_items(programs(c, a.suite, a.filter), getattr(a, "shard", None))
    use_rt = bool(getattr(a, "rt", False)) or is_rt_binary(a.robigo)
    robigo = rt_robigo_path(a.robigo) if getattr(a, "rt", False) else robigo_path(a.robigo)
    runtimes = ["robigo", "gnur"] if a.runtime == "both" else [a.runtime]
    valgrind = valgrind_path()
    if not os.path.exists(valgrind):
        valgrind = "valgrind"
    jobs = a.jobs if a.metric == "instr" else 1  # wall times need an idle machine
    tasks = [(p, rt) for p in progs for rt in runtimes]
    results = {p[0]: {} for p in progs}

    def go(t):
        p, rt = t
        if use_rt:
            return p[0], rt, run_one(p, rt, robigo, a.metric, a.runs, valgrind, a.timeout, rt=True)
        return p[0], rt, run_one(p, rt, robigo, a.metric, a.runs, valgrind, a.timeout)

    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as ex:
        for name, rt, r in ex.map(go, tasks):
            results[name][rt] = r
            if not a.quiet:
                show = r.get("error") or " ".join(f"{k}={r[k]}" for k in ("instr", "secs") if k in r)
                print(f"{name:40} {rt:7} {show}", file=sys.stderr, flush=True)
    oracle_doc = None
    if getattr(a, "oracle", None):
        with open(a.oracle) as f:
            oracle_doc = json.load(f)
        oracle_results = oracle_doc.get("results", {})
        missing_out = [p for p in progs if p[0] in oracle_results and "gnur" in oracle_results[p[0]] and "out" not in oracle_results[p[0]]["gnur"]]
        if missing_out:
            print(f"Recording missing GNU R outputs for {len(missing_out)} baseline benchmark(s)...", file=sys.stderr)
            for p in missing_out:
                r = run_one(p, "gnur", robigo, "time", 1, valgrind, a.timeout)
                oracle_results[p[0]]["gnur"]["out"] = r.get("out")
                oracle_results[p[0]]["gnur"]["status"] = r.get("status")
                oracle_results[p[0]]["gnur"]["_fallback"] = True
        for name in results:
            if "gnur" not in results[name] and name in oracle_results and "gnur" in oracle_results[name]:
                results[name]["gnur"] = oracle_results[name]["gnur"]

    for name, r in results.items():
        gn = r.get("gnur", {})
        oracle_failed = "gnur" in r and ("error" in gn or gn.get("status") != 0)
        if oracle_failed:
            r["oracle_warning"] = "GNU R measurement failed; ratio unavailable"
            print(f"WARNING {name}: {r['oracle_warning']} ({gn})", file=sys.stderr)
        if "robigo" in r and "gnur" in r and not oracle_failed and "error" not in r["robigo"]:
            wrong = (r["robigo"]["out"], r["robigo"]["status"]) != (gn.get("out"), gn.get("status"))
            if wrong and gn.get("_fallback") and a.metric != "time":
                prog = next((p for p in progs if p[0] == name), None)
                if prog:
                    r_gn = run_one(prog, "gnur", robigo, a.metric, 1, valgrind, a.timeout)
                    gn["out"] = r_gn.get("out")
                    gn["status"] = r_gn.get("status")
                    wrong = (r["robigo"]["out"], r["robigo"]["status"]) != (gn.get("out"), gn.get("status"))
            if wrong and use_rt:
                prog = next((p for p in progs if p[0] == name), None)
                oracle_462 = run_rt_oracle(prog, a.timeout) if prog else None
                if oracle_462 is not None:
                    wrong = (r["robigo"]["out"], r["robigo"]["status"]) != oracle_462
            r["wrong"] = wrong
        if "gnur" in r and isinstance(r["gnur"], dict):
            r["gnur"].pop("_fallback", None)
        if "robigo" in r and isinstance(r["robigo"], dict):
            if "gnur" in r:
                r["robigo"].pop("out", None)
    out = a.out or os.path.join(STATE, "perf", "latest.json")
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    doc = {"metric": a.metric, "robigo": robigo, "results": results}
    if getattr(a, "measure_startup", False):
        pks = sorted({p[3] for p in progs}) or ["utils,stats"]
        startup = measure_startup_baselines(pks, runtimes, robigo, a.metric, a.runs, valgrind, a.timeout, rt=use_rt)
        if isinstance(oracle_doc, dict) and isinstance(oracle_doc.get("startup"), dict):
            for pk in pks:
                gn_s = extract_startup_entry(oracle_doc["startup"], "gnur", pk)
                cur_gn = extract_startup_entry(startup, "gnur", pk)
                cur_failed = cur_gn is None or "error" in cur_gn or cur_gn.get("status", 0) != 0
                gn_ok = gn_s is not None and "error" not in gn_s and gn_s.get("status", 0) == 0
                if gn_ok and cur_failed:
                    startup.setdefault(pk, {})["gnur"] = gn_s
        doc["startup"] = startup
    if a.filter or a.suite or getattr(a, "shard", None):
        # A narrowed run (pull requests, scripts/perf-select.py, --shard): the
        # gate then does not call the benchmarks left out "removed".
        doc["selection"] = {"filter": a.filter, "suite": a.suite}
        if getattr(a, "shard", None):
            doc["selection"]["shard"] = a.shard
    if os.path.exists(out) and a.merge:
        with open(out) as f:
            old = json.load(f)
        for k, v in old.get("results", {}).items():
            doc["results"].setdefault(k, {}).update({rt: x for rt, x in v.items() if rt not in doc["results"][k]})
        old_startup = old.get("startup")
        if isinstance(old_startup, dict) and old_startup:
            merged_startup = doc.setdefault("startup", {})
            for pk, v in old_startup.items():
                if isinstance(v, dict) and isinstance(merged_startup.get(pk), dict):
                    for rt, x in v.items():
                        merged_startup[pk].setdefault(rt, x)
                else:
                    merged_startup.setdefault(pk, v)
    with open(out, "w") as f:
        json.dump(doc, f, indent=1, sort_keys=True)
    report(doc, False)


def gnur_code_digest(environ=None, tools=None):
    """perf_suite.code_digest with cmd_run's source: the orchestration
    `perf.py run` measures GNU R's records with (scripts/perf-gnur.py)."""
    import inspect
    return code_digest([inspect.getsource(cmd_run)], environ, tools)


def geomean(xs):
    xs = [x for x in xs if x > 0]
    return math.exp(sum(math.log(x) for x in xs) / len(xs)) if xs else float("nan")


def startup_command(runtime, robigo):
    """Command line for the `--vanilla -e 1` startup baseline."""
    if runtime == "robigo":
        return [robigo, "--vanilla", "-e", "1"]
    r_bin = os.environ.get("RSCRIPT_BIN") or os.path.join(r_home(), "bin", "exec", "R")
    return [r_bin, "--vanilla", "--no-echo", "--no-restore", "-e", "1"]


def measure_startup_one(runtime, robigo, pk, metric, runs, valgrind, timeout, rt=False, checkout=None):
    """Measure `--vanilla -e 1` startup with matching R_DEFAULT_PACKAGES."""
    env = run_env(runtime, robigo, pk, rt=rt, checkout=checkout)
    cmd = startup_command(runtime, robigo)
    res = {"default_packages": pk}
    with tempfile.TemporaryDirectory(prefix="robigo-startup-") as tmp:
        status = None
        if metric in ("time", "both"):
            best = None
            for _ in range(runs):
                t = time.perf_counter()
                try:
                    p = subprocess.run(cmd, cwd=tmp, env=env, capture_output=True, timeout=timeout)
                except subprocess.TimeoutExpired:
                    return {"error": "timeout", "default_packages": pk}
                d = time.perf_counter() - t
                best = d if best is None else min(best, d)
                status = p.returncode
            res["secs"] = round(best, 4)
        if metric in ("instr", "both", "cache"):
            cg = os.path.join(tmp, "cg.out")
            sim = ["--cache-sim=yes", "--branch-sim=yes"] if metric == "cache" else []
            try:
                p = subprocess.run([valgrind, "--tool=callgrind", *sim, f"--callgrind-out-file={cg}"] + cmd,
                                   cwd=tmp, env=env, capture_output=True, timeout=timeout * 60)
            except subprocess.TimeoutExpired:
                return {"error": "timeout", "default_packages": pk}
            m = re.search(rb"refs:\s+([\d,]+)", p.stderr)
            if not m:
                return {"error": "valgrind: " + p.stderr[-300:].decode("utf-8", "replace"), "default_packages": pk}
            res["instr"] = int(m.group(1).replace(b",", b""))
            status = p.returncode
        res["status"] = status
    return res


def measure_startup_baselines(package_sets, runtimes, robigo, metric, runs, valgrind, timeout, rt=False, checkout=None):
    """Measure startup baselines for each package set and runtime."""
    out = {}
    for pk in sorted(set(package_sets)):
        out[pk] = {}
        for rt_name in runtimes:
            out[pk][rt_name] = measure_startup_one(rt_name, robigo, pk, metric, runs, valgrind, timeout, rt=rt, checkout=checkout)
    return out


def suite_packages(c=None):
    """{suite_name: default_packages} from benchmarks/benchmarks.toml."""
    try:
        c = conf() if c is None else c
    except (OSError, ValueError):
        return {}
    return {sname: s.get("default_packages", "utils,stats") for sname, s in c.get("suites", {}).items()}


def _unwrap_startup(startup):
    if not isinstance(startup, dict):
        return None
    if isinstance(startup.get("startup"), dict):
        return startup["startup"]
    return startup


def extract_startup_entry(startup, runtime, pk="utils,stats"):
    """Return the raw startup dict for `runtime` and `pk`, if present."""
    src = _unwrap_startup(startup)
    if not src:
        return None
    if isinstance(src.get(pk), dict) and runtime in src[pk]:
        entry = src[pk][runtime]
        return entry if isinstance(entry, dict) else {"instr": entry, "status": 0}
    if runtime in src:
        entry = src[runtime]
        return entry if isinstance(entry, dict) else {"instr": entry, "status": 0}
    return None


def extract_startup_instr(startup, runtime, pk="utils,stats"):
    """Return startup instruction count for `runtime` and `pk`, or None."""
    entry = extract_startup_entry(startup, runtime, pk)
    if not isinstance(entry, dict):
        return None
    if "error" in entry or entry.get("status", 0) != 0:
        return None
    val = entry.get("instr")
    return val if isinstance(val, (int, float)) and val >= 0 else None


def steady_state_metrics(total_ro, total_gn, start_ro, start_gn, oracle_ok=True,
                         threshold_pct=STARTUP_DOMINATED_PCT):
    """Compute startup-excluded instruction counts, shares, and flags.

    Returns a dict with ro_steady, gn_steady, steady_ratio, ro_start_pct,
    gn_start_pct, startup_dominated, non_positive, and flags.
    """
    ro_steady = (total_ro - start_ro) if total_ro is not None and start_ro is not None else None
    gn_steady = (total_gn - start_gn) if total_gn is not None and start_gn is not None else None
    ro_start_pct = (100.0 * start_ro / total_ro) if total_ro and start_ro is not None else None
    gn_start_pct = (100.0 * start_gn / total_gn) if total_gn and start_gn is not None else None
    non_positive = ((ro_steady is not None and ro_steady <= 0) or
                    (gn_steady is not None and gn_steady <= 0))
    startup_dominated = ((ro_start_pct is not None and ro_start_pct > threshold_pct) or
                         (gn_start_pct is not None and gn_start_pct > threshold_pct))
    steady_ratio = None
    if oracle_ok and ro_steady is not None and gn_steady is not None and ro_steady > 0 and gn_steady > 0:
        steady_ratio = ro_steady / gn_steady
    flags = []
    if non_positive:
        flags.append("startup>=total")
    if startup_dominated:
        flags.append(f"startup>{threshold_pct:g}%")
    return {
        "ro_steady": ro_steady,
        "gn_steady": gn_steady,
        "steady_ratio": steady_ratio,
        "ro_start_pct": ro_start_pct,
        "gn_start_pct": gn_start_pct,
        "startup_dominated": startup_dominated,
        "non_positive": non_positive,
        "flags": flags,
    }


def _report_steady_state(doc, markdown, startup=None, robigo_startup=None, gnur_startup=None,
                         startup_threshold=STARTUP_DOMINATED_PCT, suite_pkgs=None):
    src = _unwrap_startup(startup if startup is not None else doc.get("startup"))
    pkgs = suite_packages() if suite_pkgs is None else suite_pkgs
    rows = []
    for name, r in sorted(doc["results"].items()):
        ro, gn = r.get("robigo", {}), r.get("gnur", {})
        ro_i, gn_i = ro.get("instr"), gn.get("instr")
        oracle_ok = "error" not in gn and gn.get("status", 0) == 0
        e2e_ratio = (ro_i / gn_i) if ro_i and gn_i and oracle_ok else None
        pk = pkgs.get(name.split("/", 1)[0], "utils,stats")
        s_ro = robigo_startup if robigo_startup is not None else extract_startup_instr(src, "robigo", pk)
        s_gn = gnur_startup if gnur_startup is not None else extract_startup_instr(src, "gnur", pk)
        st = steady_state_metrics(ro_i, gn_i, s_ro, s_gn, oracle_ok=oracle_ok, threshold_pct=startup_threshold)
        err = ro.get("error") or ("robigo failed" if ro.get("status", 0) != 0 else "") or ("wrong output" if r.get("wrong") else "")
        if r.get("oracle_warning") or "error" in gn or gn.get("status", 0) != 0:
            err = (err + "; " if err else "") + "GNU R measurement failed; ratio unavailable"
        note = "; ".join([x for x in ([err] + st["flags"]) if x])
        rows.append((name, ro_i, gn_i, e2e_ratio, st, err, note))

    if markdown:
        print("| benchmark | robigo instr | GNU R instr | e2e ratio | robigo steady | GNU R steady | steady ratio | ro start% | gn start% | |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---|")
    f = lambda x, fmt: "" if x is None else format(x, fmt)
    for name, ro_i, gn_i, e2e_ratio, st, _err, note in rows:
        ro_sp = f(st["ro_start_pct"], ".1f") + "%" if st["ro_start_pct"] is not None else ""
        gn_sp = f(st["gn_start_pct"], ".1f") + "%" if st["gn_start_pct"] is not None else ""
        cells = [
            name,
            f(ro_i, ","),
            f(gn_i, ","),
            f(e2e_ratio, ".2f"),
            f(st["ro_steady"], ","),
            f(st["gn_steady"], ","),
            f(st["steady_ratio"], ".2f"),
            ro_sp,
            gn_sp,
            note,
        ]
        print(("| " + " | ".join(cells) + " |") if markdown else
              f"{cells[0]:40} {cells[1]:>14} {cells[2]:>14} {cells[3]:>6} "
              f"{cells[4]:>14} {cells[5]:>14} {cells[6]:>6} {cells[7]:>8} {cells[8]:>8} {cells[9]}")

    ok_e2e = [e2e for _, _, _, e2e, _, err, _ in rows if e2e is not None and not err]
    ok_steady = [st["steady_ratio"] for _, _, _, _, st, err, _ in rows
                 if st["steady_ratio"] is not None and not err]
    ok_compute = [st["steady_ratio"] for _, _, _, _, st, err, _ in rows
                  if st["steady_ratio"] is not None and not err and not st["startup_dominated"]]
    if ok_e2e:
        faster = sum(1 for x in ok_e2e if x < 1)
        print(f"\nend-to-end instructions: robigo/GNU R geometric mean {geomean(ok_e2e):.3f} "
              f"over {len(ok_e2e)} correct programs; faster on {faster}")
    if ok_steady:
        faster = sum(1 for x in ok_steady if x < 1)
        print(f"steady-state instructions (startup-excluded): robigo/GNU R geometric mean {geomean(ok_steady):.3f} "
              f"over {len(ok_steady)} correct programs; faster on {faster}")
    if ok_compute:
        faster = sum(1 for x in ok_compute if x < 1)
        print(f"compute-dominated steady-state (startup <= {startup_threshold:g}%): robigo/GNU R geometric mean "
              f"{geomean(ok_compute):.3f} over {len(ok_compute)} correct programs; faster on {faster}")
    dominated = [name for name, _, _, _, st, err, _ in rows if st["startup_dominated"] and not err]
    if dominated:
        print(f"startup-dominated (>{startup_threshold:g}% of total, {len(dominated)}): " + ", ".join(dominated))
    nonpos = [name for name, _, _, _, st, err, _ in rows if st["non_positive"] and not err]
    if nonpos:
        print(f"startup >= total ({len(nonpos)}, excluded from steady-state geomean): " + ", ".join(nonpos))
    missing_base = [name for name, ro_i, gn_i, _, st, err, _ in rows
                    if not err and (ro_i is not None and st["ro_steady"] is None or
                                    gn_i is not None and st["gn_steady"] is None)]
    if missing_base:
        print(f"missing startup baseline ({len(missing_base)}): " + ", ".join(missing_base))
    bad = [name for name, _, _, _, _, err, _ in rows if err]
    if bad:
        print(f"not counted ({len(bad)}): " + ", ".join(bad))


def report(doc, markdown, steady_state=False, startup=None, robigo_startup=None, gnur_startup=None,
           startup_threshold=STARTUP_DOMINATED_PCT, suite_pkgs=None):
    if steady_state:
        return _report_steady_state(
            doc,
            markdown,
            startup=startup,
            robigo_startup=robigo_startup,
            gnur_startup=gnur_startup,
            startup_threshold=startup_threshold,
            suite_pkgs=suite_pkgs,
        )
    rows = []
    for name, r in sorted(doc["results"].items()):
        ro, gn = r.get("robigo", {}), r.get("gnur", {})
        row = [name]
        for k in ("instr", "secs"):
            a, b = ro.get(k), gn.get(k)
            oracle_ok = "error" not in gn and gn.get("status", 0) == 0
            row += [a, b, (a / b) if a and b and oracle_ok else None]
        err = ro.get("error") or ("robigo failed" if ro.get("status", 0) != 0 else "") or ("wrong output" if r.get("wrong") else "")
        if r.get("oracle_warning") or "error" in gn or gn.get("status", 0) != 0:
            err = (err + "; " if err else "") + "GNU R measurement failed; ratio unavailable"
        rows.append(row + [err])
    if markdown:
        print("| benchmark | robigo instr | GNU R instr | ratio | robigo s | GNU R s | ratio | |")
        print("|---|---|---|---|---|---|---|---|")
    for row in rows:
        f = lambda x, fmt: "" if x is None else format(x, fmt)
        cells = [row[0], f(row[1], ","), f(row[2], ","), f(row[3], ".2f"), f(row[4], ".3f"), f(row[5], ".3f"),
                 f(row[6], ".2f"), row[7]]
        print(("| " + " | ".join(cells) + " |") if markdown else
              f"{cells[0]:40} {cells[1]:>16} {cells[2]:>16} {cells[3]:>6} {cells[4]:>8} {cells[5]:>8} {cells[6]:>6} {cells[7]}")
    for i, label in ((3, "instructions"), (6, "wall time")):
        ok = [r[i] for r in rows if r[i] is not None and not r[7]]
        if ok:
            faster = sum(1 for x in ok if x < 1)
            print(f"\n{label}: robigo/GNU R geometric mean {geomean(ok):.3f} over {len(ok)} correct programs; "
                  f"faster on {faster}")
    bad = [r[0] for r in rows if r[7]]
    if bad:
        print(f"not counted ({len(bad)}): " + ", ".join(bad))


def cmd_startup(a):
    use_rt = bool(getattr(a, "rt", False)) or is_rt_binary(a.robigo)
    robigo = rt_robigo_path(a.robigo) if getattr(a, "rt", False) else robigo_path(a.robigo)
    runtimes = ["robigo", "gnur"] if a.runtime == "both" else [a.runtime]
    valgrind = valgrind_path()
    if not os.path.exists(valgrind):
        valgrind = "valgrind"
    pks = list(a.packages) if a.packages else ["utils,stats"]
    startup = measure_startup_baselines(pks, runtimes, robigo, a.metric, a.runs, valgrind, a.timeout, rt=use_rt)
    doc = {"metric": a.metric, "robigo": robigo, "startup": startup}
    if a.out:
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        with open(a.out, "w") as f:
            json.dump(doc, f, indent=1, sort_keys=True)
    else:
        print(json.dumps(doc, indent=1, sort_keys=True))
    return 0


def cmd_report(a):
    with open(a.file) as f:
        doc = json.load(f)
    if getattr(a, "steady_state", False):
        startup = None
        if getattr(a, "startup_json", None):
            with open(a.startup_json) as f:
                startup = json.load(f)
        has_doc_startup = bool(_unwrap_startup(startup if startup is not None else doc.get("startup")))
        if not has_doc_startup and getattr(a, "robigo_startup", None) is None and getattr(a, "gnur_startup", None) is None:
            print("perf.py report --steady-state: no startup baseline found; pass --startup-json FILE, "
                  "--robigo-startup/--gnur-startup, or measure with `perf.py run --measure-startup` "
                  "or `perf.py startup`", file=sys.stderr)
            return 2
        report(doc, a.markdown, steady_state=True, startup=startup,
               robigo_startup=getattr(a, "robigo_startup", None),
               gnur_startup=getattr(a, "gnur_startup", None),
               startup_threshold=getattr(a, "startup_threshold", STARTUP_DOMINATED_PCT))
        return 0
    report(doc, a.markdown)


def not_selected(doc, name):
    """True if `doc` is a narrowed run (`selection` recorded by `run
    --filter/--suite`) that left `name` out on purpose."""
    sel = doc.get("selection")
    if not sel:
        return False
    if sel.get("suite") and not name.startswith(sel["suite"] + "/"):
        return True
    return bool(sel.get("filter")) and not re.search(sel["filter"], name)


def load_instr(path, verb):
    """A result file that carries instruction counts; any other metric
    (time, or the diagnostic cache) exits 2 rather than gating on nothing."""
    with open(path) as f:
        doc = json.load(f)
    if doc.get("metric") not in (None, "instr", "both"):
        print(f"{verb} needs instruction counts: {path} was measured with "
              f"--metric {doc['metric']} (diagnostic only; the gate is instr)", file=sys.stderr)
        sys.exit(2)
    return doc


def cmd_compare(a):
    base = load_instr(a.base, "compare")["results"]
    new_doc = load_instr(a.new, "compare")
    new = new_doc.get("results", {})
    updated = False
    for name, r in new.items():
        b = base.get(name, {})
        gn = b.get("gnur", {})
        ro = r.get("robigo", {})
        if "out" in ro:
            oracle_failed = "error" in gn or gn.get("status", 0) != 0
            if "out" in gn and not oracle_failed and "error" not in ro:
                r["wrong"] = (ro["out"], ro.get("status", 0)) != (gn["out"], gn.get("status", 0))
            if "gnur" not in r and "gnur" in b:
                r["gnur"] = gn
            ro.pop("out", None)
            updated = True
        elif "gnur" in b and "gnur" not in r:
            r["gnur"] = gn
            updated = True
    if updated:
        with open(a.new, "w") as f:
            json.dump(new_doc, f, indent=1, sort_keys=True)
    worse, better, broke, fixed = [], [], [], []
    skipped = 0
    for name in sorted(base.keys() - new.keys()):
        if not_selected(new_doc, name):
            skipped += 1
            continue
        print(f"REMOVED {name} (absent from candidate; no regression comparison)")
    if skipped:
        detail = " ".join(f"{k}={v}" for k, v in new_doc["selection"].items() if v)
        print(f"{skipped} baseline benchmark(s) outside this run's selection "
              f"({detail}): not compared")
    for name, r in sorted(new.items()):
        b = base.get(name, {}).get("robigo", {})
        n = r.get("robigo", {})
        base_failed = "error" in b or b.get("status", 0) != 0 or base.get(name, {}).get("wrong")
        if "error" in n or n.get("status", 0) != 0 or r.get("wrong"):
            if not base_failed:
                broke.append(name)
            else:
                print(f"UNSUPPORTED {name} (failed on base and candidate)")
            continue
        if name not in base:
            print(f"ADDED {name} (absent from base; no regression comparison)")
        if base_failed:
            # Not counted before (a wrong answer is not fast): the base
            # count measured a different run, often one that stopped early.
            if name in base:
                fixed.append(name)
            continue
        if "instr" in b and "instr" in n:
            d = 100 * (n["instr"] - b["instr"]) / b["instr"]
            if d > a.threshold:
                worse.append((name, d))
            elif d < -a.threshold:
                better.append((name, d))
    for name, d in better:
        print(f"faster  {name:40} {d:+.2f}%")
    for name, d in worse:
        print(f"SLOWER  {name:40} {d:+.2f}%")
    for name in broke:
        print(f"BROKEN  {name} (was correct, now fails or prints a different result)")
    for name in fixed:
        print(f"FIXED   {name} (failed or printed a different result, now correct)")
    print(f"{len(better)} faster, {len(worse)} slower (> {a.threshold}%), {len(broke)} broken, {len(fixed)} fixed")
    return 1 if worse or broke else 0


def cmd_recheck(a):
    """`compare`, after measuring every benchmark it finds slower once more
    (`--robigo`) and keeping the lower of the two counts: a regression is
    slower in both runs, a one-off outlier is not. The result file is
    updated in place."""
    base = load_instr(a.base, "recheck")["results"]
    doc = load_instr(a.new, "recheck")
    new = doc["results"]

    def slower(name):
        b = base.get(name, {}).get("robigo", {})
        n = new[name].get("robigo", {})
        return "instr" in b and "instr" in n and 100 * (n["instr"] - b["instr"]) / b["instr"] > a.threshold

    slow = {name for name in new if slower(name)}
    if slow:
        use_rt = bool(getattr(a, "rt", False)) or is_rt_binary(a.robigo)
        robigo = rt_robigo_path(a.robigo) if getattr(a, "rt", False) else robigo_path(a.robigo)
        valgrind = valgrind_path()
        if not os.path.exists(valgrind):
            valgrind = "valgrind"
        progs = [p for p in programs(conf()) if p[0] in slow]
        with concurrent.futures.ThreadPoolExecutor(max_workers=a.jobs) as ex:
            again = list(ex.map(
                lambda p: (p[0], run_one(p, "robigo", robigo, "instr", 1, valgrind, a.timeout, rt=True)
                           if use_rt else run_one(p, "robigo", robigo, "instr", 1, valgrind, a.timeout)),
                progs,
            ))
        for name, r in again:
            if "instr" not in r:
                continue
            first = new[name]["robigo"]["instr"]
            new[name]["robigo"]["instr"] = min(first, r["instr"])
            print(f"re-measured {name}: {first:,} then {r['instr']:,}")
        with open(a.new, "w") as f:
            json.dump(doc, f, indent=1, sort_keys=True)
    return cmd_compare(a)


# The heap shifts the address-sensitive rows are measured over (k unrelated
# strings before the row's setup; idiom-vs-r.py --shifts): their counts
# follow where the strings were allocated, so one layout's count is noise.
# The gate compares the medians (docs/ledger/g3/2026-11-17-address-rows.md).
ADDRESS_SHIFTS = (0, 300, 1000, 3000, 5000)


def rt_instr(binary, rows, jobs, outdir, tag, cycles=False, ranges=None, colls=None, renv=None):
    """Instructions per iteration of `rows` (names of
    benchmarks/rt/calls-rows.toml rows), as the M1 bars measure them:
    scripts/idiom-vs-r.py --rows, callgrind N against 2N; robigo-rt's
    (`binary`), or GNU R's (`binary` None: RSCRIPT_BIN). The rows are split
    over up to `jobs` parallel runs, the long ones (fib, binarytrees) first.
    With `cycles`, also the estimated cycles under PINNED_CACHE: ({row:
    instr}, {row: cycles}); without, {row: instr}. An address-sensitive row
    reports the median over ADDRESS_SHIFTS. `renv`: robigo-rt's run
    environment (rt_env(): its ROBIGO_RT_BOOT, named for every run so that
    no row depends on a binary's default, and ROBIGO_RT_CHECKOUT, the home
    of its own trees). `ranges` (a dict) gets its
    {row: (lowest, highest)} count over them. `colls` (a dict) gets each
    row's collections at N and 2N, [n, 2n] (idiom-vs-r.py refuses a row
    whose window holds one unless it is marked `collects`)."""
    if not rows:
        return ({}, {}) if cycles else {}
    long = [r for r in ("fib", "binarytrees") if r in rows]
    order = long + [r for r in rows if r not in long]
    n = max(1, min(jobs, len(order)))
    groups = [order[i::n] for i in range(n)]
    script = os.path.join(ROOT, "scripts", "idiom-vs-r.py")
    who = "robigo" if binary else "gnur"
    # every binary is run by one path string, and each group's scripts lie
    # in one directory, whichever binary this is: both are in the measured
    # process's argv and environment (robigo-rt exports its own path), and
    # their lengths move where its allocations fall
    measured = measured_binary(binary, outdir) if binary else None

    def one(i):
        out = os.path.join(outdir, f"{tag}-{i}.json")
        rx = "^(" + "|".join(re.escape(r) for r in groups[i]) + ")$"
        side = ["--robigo", measured, "--no-r", *robigo_env_args(renv)] if binary else ["--no-robigo"]
        cmd = [sys.executable, script, "--rows", RT_ROWS, "--filter", rx, *side, "--json", out,
               "--work", os.path.join(outdir, "work", str(i)),
               "--shifts", ",".join(map(str, ADDRESS_SHIFTS)),
               *(["--cycles", "--cache-model", "pinned"] if cycles else [])]
        p = subprocess.run(cmd, capture_output=True, text=True)
        if p.returncode:
            what = f" (measuring {binary})" if binary else ""
            raise SystemExit(f"rt-bars: {' '.join(cmd)}{what} failed:\n{p.stderr[-3000:]}")
        with open(out) as f:
            return json.load(f)["rows"]

    instr, cyc = {}, {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=n) as ex:
        for got in ex.map(one, range(n)):
            instr.update({name: v[f"{who}_instr"] for name, v in got.items()})
            cyc.update({name: v[f"{who}_est_cycles"] for name, v in got.items()})
            if colls is not None:
                colls.update({name: v["collections"][who] for name, v in got.items()
                              if who in v.get("collections", {})})
            if ranges is not None:
                for name, v in got.items():
                    if "shifts" in v:
                        ks = [x[f"{who}_instr"] for x in v["shifts"].values()]
                        ranges[name] = (min(ks), max(ks))
    missing = sorted(set(rows) - set(instr))
    if missing:
        raise SystemExit(f"rt-bars: no measurement of {', '.join(missing)}")
    return (instr, cyc) if cycles else instr


# where rt_instr links the binary it measures, under its scratch directory:
# one path string for every binary of an invocation (new and main)
MEASURED_BINARY = os.path.join("measured", "robigo-rt")


def measured_binary(binary, outdir):
    """`binary` at `outdir`/MEASURED_BINARY, replacing what was there: a hard
    link, or a copy across file systems, never a symbolic link. robigo-rt
    exports the path it was started by (std::env::current_exe(): the path
    exec'd, which for a symbolic link is its target's), so a link keeps that
    string fixed. Its bytes are the binary's, so its sha256 (the trees'
    stamp) and its build ID (the translation cache's key, read from
    /proc/self/exe) are the real binary's."""
    path = os.path.join(outdir, MEASURED_BINARY)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".new"
    if os.path.lexists(tmp):
        os.unlink(tmp)
    # (the link's target, not a symbolic link given as `binary`: before
    # Python 3.14 os.link links a symbolic link itself)
    real = os.path.realpath(binary)
    try:
        os.link(real, tmp)
    except OSError:
        shutil.copy2(real, tmp)
    os.replace(tmp, path)
    return path


def rt_env(boot, home):
    """robigo-rt's run environment in rt-bars (rows and peak RSS alike): the
    boot (rt-startup.py's BOOTS value), and the home of the binary's own
    trees (rt-startup.py's trees_home()), which ROBIGO_RT_CHECKOUT points
    it at: main's binary boots main's trees, not this checkout's."""
    return {"ROBIGO_RT_BOOT": boot, "ROBIGO_RT_CHECKOUT": os.path.abspath(home)}


def robigo_env_args(env):
    """`env` as idiom-vs-r.py's and rss.py's --robigo-env arguments."""
    return [x for k, v in sorted((env or {}).items()) for x in ("--robigo-env", f"{k}={v}")]


def rt_rss(binary, files, runs, outdir, tag, renv=None, cold=False):
    """Peak RSS of each program in KiB, scripts/rss.py's median of `runs`:
    robigo-rt's (`binary`), or GNU R's (`binary` None). `renv`: robigo-rt's
    run environment, rt_instr's, so the RSS rows run under the boot and the
    trees the instruction rows do. A bars file may name no program (jit-bars.toml):
    then there is nothing to run, and rss.py refuses a call without files."""
    if not files:
        return {}
    out = os.path.join(outdir, f"{tag}-rss.json")
    side = ["--robigo", binary, "--no-r", *robigo_env_args(renv)] if binary else ["--no-robigo"]
    cold_flag = ["--cold"] if cold else []
    cmd = [sys.executable, os.path.join(ROOT, "scripts", "rss.py"), "--runs", str(runs), *cold_flag, *side,
           "--json", out, *files]
    p = subprocess.run(cmd, capture_output=True, text=True, cwd=ROOT)
    if p.returncode:
        # (rss.py's own lines whole, whatever the tail cuts: a refusal names
        # every file it found pages of; a line the tail holds whole is not
        # repeated; a line the cut falls in is only its end there, so it is
        # not one of the tail's lines and comes whole)
        tail = p.stderr[-3000:]
        shown = set(tail.splitlines())
        own = "\n".join(line for line in p.stderr.splitlines() if line.startswith("rss.py:") and line not in shown)
        raise SystemExit(f"rt-bars: {' '.join(cmd)} failed:\n{tail}" + (f"\n{own}" if own else ""))
    # (a drop of the cache that needed rss.py's longer wait: its evidence)
    for line in p.stderr.splitlines():
        if line.startswith("rss.py: note:"):
            print(line, file=sys.stderr, flush=True)
    with open(out) as f:
        results = json.load(f)["results"]
    return {name: results[name]["robigo" if binary else "gnur"]["median_kib"] for name in files}


def cpu_signature(cpuinfo="/proc/cpuinfo", cache_dir="/sys/devices/system/cpu/cpu0/cache"):
    """(model name, signature) of this machine's CPU. The signature hashes
    what the C library's CPU dispatch reads, and so what moves callgrind's
    counts: vendor, family, model, stepping, the feature flags and the cache
    sizes (glibc's memcpy tunables come from them)."""
    info = {}
    with open(cpuinfo) as f:
        for line in f:
            if not line.strip():
                break  # the first processor's block
            k, _, v = line.partition(":")
            info[k.strip()] = v.strip()
    caches = []
    for d in sorted(glob.glob(os.path.join(cache_dir, "index*"))):
        fields = []
        for x in ("level", "type", "size", "ways_of_associativity", "coherency_line_size"):
            try:
                with open(os.path.join(d, x)) as f:
                    fields.append(f.read().strip())
            except OSError:
                fields.append("?")
        caches.append(":".join(fields))
    parts = [info.get(k, "") for k in ("vendor_id", "cpu family", "model", "stepping", "model name")]
    parts += [" ".join(sorted(info.get("flags", "").split()))] + caches
    return info.get("model name", "unknown"), hashlib.sha256("\n".join(parts).encode()).hexdigest()[:16]


def gnur_version():
    """The version of the GNU R that RSCRIPT_BIN runs."""
    r_bin = os.environ.get("RSCRIPT_BIN", "/usr/lib/R/bin/exec/R")
    r_home = os.environ.get("R_HOME_DIR", "/usr/lib/R")
    with tempfile.NamedTemporaryFile("w", suffix=".R", delete=False) as f:
        f.write("cat(format(getRversion()))\n")
    env = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES="NULL", R_HOME=r_home,
               LD_LIBRARY_PATH=os.path.join(r_home, "lib"))
    p = subprocess.run([r_bin, "--vanilla", "--no-echo", "-f", f.name], env=env, capture_output=True, text=True)
    os.unlink(f.name)
    if p.returncode:
        raise SystemExit(f"rt-gnur: {r_bin} failed:\n{p.stderr[-2000:]}")
    return p.stdout.strip()


def cmd_rt_gnur(a):
    """GNU R's side of the bars on this machine: its rows' instructions and
    estimated cycles (PINNED_CACHE), its peak RSS, the CPU and its signature."""
    with open(a.bars, "rb") as f:
        spec = tomllib.load(f)
    rows = sorted({b["row"] for b in spec["bar"] if b["against"] == "gnur"})
    files = sorted({r["program"] for r in spec["rss"] if "gnur" in r["against"]})
    work = scratch_dir("rt-gnur-")
    version = gnur_version()
    instr, cycles = rt_instr(None, rows, a.jobs, work, "gnur", cycles=True)
    cold = bool(getattr(a, "cold", False))
    method = RSS_METHOD_COLD if cold else RSS_METHOD
    rss = rt_rss(None, files, a.runs, work, "gnur", cold=cold)
    # GNU R's starts, shown beside robigo-rt's (report-only)
    startup = rt_startup().run_gnur(valgrind=valgrind_path()) if spec.get("startup") else {}
    model, sig = cpu_signature()
    doc = {"version": version, "cpu": model, "cpu_signature": sig, "cache_model": PINNED_CACHE,
           "valgrind": subprocess.run([valgrind_path(), "--version"], capture_output=True, text=True).stdout.strip(),
           "instr": instr, "cycles": cycles, "rss": rss, "rss_method": method, "startup": startup}
    with open(a.out, "w") as f:
        json.dump(doc, f, indent=1, sort_keys=True)
    print(f"GNU R {version} on {model} (signature {sig}): {len(instr)} rows, {len(rss)} programs -> {a.out}")
    return 0


def rt_with_gnur(spec, doc):
    """The bars file `spec` with GNU R's side replaced by `rt-gnur`'s
    measurement `doc`: its instructions per row, and its peak RSS where it
    measured a program."""
    return {**spec, "gnur": {**spec["gnur"], "instr": doc["instr"],
                             "rss": {**spec["gnur"].get("rss", {}), **doc.get("rss", {})}}}


def rt_gnur_errors(doc, pin, sig, method=RSS_METHOD):
    """Why a GNU R file (`rt-gnur`'s) cannot gate here: measured for another
    GNU R than the rt pin, or on another CPU signature (a bar would mix
    CPUs)."""
    errors = []
    if doc.get("version") != pin:
        errors.append(f"it holds GNU R {doc.get('version')}'s numbers, but the rt pin is {pin}")
    if doc.get("cpu_signature") != sig:
        errors.append(f"it was measured on CPU signature {doc.get('cpu_signature')} ({doc.get('cpu')}), "
                      f"and this machine's is {sig}")
    if doc.get("cache_model") != PINNED_CACHE:
        errors.append(f"its cycles were counted under {doc.get('cache_model')}, not {PINNED_CACHE}")
    if doc.get("rss") and doc.get("rss_method") != method:
        errors.append(f"its peak RSS was read by {doc.get('rss_method') or 'an older rss.py (wait4 ru_maxrss)'}, "
                      f"not {method}: measure GNU R again (rt-gnur)")
    return errors


def rt_rss_method_errors(spec, measured=(), method=RSS_METHOD):
    """Why the bars file's own GNU R peak-RSS caps ([gnur.rss]) cannot gate:
    read another way than rss.py reads robigo-rt's (`method`). A cap is
    used for each program held against GNU R that no rt-gnur file measured
    (`measured`, its programs)."""
    against = {r["program"] for r in spec.get("rss", []) if "gnur" in r["against"]} - set(measured)
    if not against or spec["gnur"].get("rss_method") == method:
        return []
    return [f"its [gnur.rss] caps were read by {spec['gnur'].get('rss_method') or 'wait4 ru_maxrss'}, not "
            f"{method}: re-record them with scripts/rss.py, or give an rt-gnur file (--gnur)"]


def pct(new, base):
    return 100 * (new - base) / base


def rt_acceptance_errors(bar):
    """What is wrong with a bar's acceptance, if it has one: `accepted` and
    `ceiling` go together, only on an unmet bar, with a record that exists
    and a ceiling above the bar. rt-bars refuses a bars file with any."""
    keys = sorted({"accepted", "ceiling"} & bar.keys())
    if not keys:
        return []
    row = bar["row"]
    if len(keys) == 1:
        return [f"`{row}`: `accepted` and `ceiling` go together, but it has only `{keys[0]}`"]
    errors = []
    if bar.get("met", True):
        errors.append(f"`{row}`: an accepted regression is unmet by definition, so it needs `met = false`")
    if not os.path.exists(os.path.join(ROOT, bar["accepted"])):
        errors.append(f"`{row}`: its acceptance record {bar['accepted']} does not exist")
    if not bar["ceiling"] > bar["max"]:
        errors.append(f"`{row}`: its ceiling {bar['ceiling']}x is not above its bar of {bar['max']}x")
    return errors


def rt_guard_errors(spec, row_names):
    """What is wrong with the bars file's guard rows: each is a row of
    benchmarks/rt/calls-rows.toml (`row_names`), named once, and not also a
    bar's row (a bar already holds its row to main). rt-bars refuses a bars
    file with any."""
    bars = {b["row"] for b in spec["bar"]}
    errors, seen = [], set()
    for g in spec.get("guard", []):
        row = g["row"]
        if row not in row_names:
            errors.append(f"guard `{row}`: no row of that name in benchmarks/rt/calls-rows.toml")
        if row in bars:
            errors.append(f"guard `{row}`: a bar's row already, which holds it to main")
        if row in seen:
            errors.append(f"guard `{row}`: named twice")
        seen.add(row)
    return errors


def rss_margin(kib, cap):
    """How far `kib` is under `cap`, in percent of the cap (negative above it)."""
    return (cap - kib) / cap * 100


def rt_verdict(spec, instr, rss, main=None, rss_caps=True):
    """The rt-bars gate's findings: (failures, notes, table). `spec` is
    benchmarks/rt/m1-bars.toml; `instr` and `rss` this binary's numbers;
    `main` the same numbers of main's binary, measured on the same machine
    ({"instr": ..., "rss": ...}), or None for the bars only. `rss_caps`
    False (no --gnur: the caps were measured in perf-rt's image) leaves the
    absolute peak-RSS caps unjudged; main's binary still judges peak RSS."""
    failures, notes, table = [], [], []
    for b in spec["bar"]:
        row, against, cap, met = b["row"], b["against"], b["max"], b.get("met", True)
        ref = spec[against]["instr"][row]
        v = instr[row]
        ratio = v / ref
        m = main["instr"][row] if main else None
        status = "ok" if ratio <= cap else ("BROKEN" if met else "not met yet")
        if met:
            if ratio > cap:
                failures.append(f"`{row}`: {ratio:.3f}x {against} breaks its bar of {cap}x")
        elif ratio <= cap:
            todo = ("the accepted regression is no longer needed: remove `accepted` and `ceiling` and set it to met"
                    if "accepted" in b else "set it to met")
            notes.append(f"`{row}`: {ratio:.3f}x {against} meets its bar of {cap}x, so {todo} in "
                         f"benchmarks/rt/m1-bars.toml")
        elif "ceiling" in b:
            # an accepted regression, unmet by definition, holds only up to its ceiling
            status = f"accepted up to {b['ceiling']}x"
            if ratio > b["ceiling"]:
                failures.append(f"`{row}`: {ratio:.3f}x {against} is above the ceiling of {b['ceiling']}x that its "
                                f"acceptance holds to ({b.get('accepted', 'no record named')})")
                status = "ABOVE CEILING"
        if m and pct(v, m) > THRESHOLD:
            failures.append(f"`{row}`: {pct(v, m):+.2f}% instructions against main ({m:,.1f} -> {v:,.1f})")
            status += ", SLOWER"
        table.append((row, v, m, against, ratio, cap, met, status))
    # a guard row has no reference: only main holds it, to the same 0.5% rule
    for g in spec.get("guard", []):
        row = g["row"]
        v = instr[row]
        m = main["instr"][row] if main else None
        status = "guard"
        if m and pct(v, m) > THRESHOLD:
            failures.append(f"`{row}`: {pct(v, m):+.2f}% instructions against main ({m:,.1f} -> {v:,.1f})")
            status += ", SLOWER"
        table.append((row, v, m, "main", None, None, True, status))
    if not rss_caps and spec["rss"]:
        notes.append(f"peak RSS caps: {RSS_CAPS_ELSEWHERE}; peak RSS is judged against "
                     + ("main's binary only" if main else "nothing (give --main, or --gnur from rt-gnur on this CPU)"))
    for r in spec["rss"]:
        f = r["program"]
        for against in r["against"] if rss_caps else ():
            ref = spec[against]["rss"][f]
            if rss[f] > ref:
                failures.append(f"`{f}`: peak RSS {rss[f]:,} KiB, above {against}'s {ref:,}")
            elif rss_margin(rss[f], ref) < RSS_MARGIN_WARN:
                notes.append(f"`{f}`: peak RSS {rss[f]:,} KiB is {rss_margin(rss[f], ref):.1f}% under {against}'s "
                             f"cap of {ref:,} (warned under {RSS_MARGIN_WARN:g}%): the next change that grows it "
                             "fails the bar")
        m = main["rss"][f] if main else None
        if m and pct(rss[f], m) > RSS_THRESHOLD:
            failures.append(f"`{f}`: peak RSS {pct(rss[f], m):+.1f}% against main ({m:,} -> {rss[f]:,} KiB)")
    return failures, notes, table


def rt_unchecked_notes(colls):
    """Notes for a binary whose rows came back without collection counts
    (`colls`: {"new"/"main": {row: [n, 2n]}}, None for a binary that makes
    no ROBIGO_GC_STATS report, today's robigo): its rows were measured
    without the check that their windows hold no collection. idiom-vs-r.py
    warns on its stderr, which rt-bars does not show."""
    notes = []
    for tag, rows in colls.items():
        rs = sorted(r for r, c in rows.items() if unchecked(c))
        if rs:
            notes.append(f"{tag}'s binary reports no collections: {len(rs)} row(s) measured without the "
                         f"check that their windows hold none ({', '.join(rs[:5])}"
                         f"{', ...' if len(rs) > 5 else ''})")
    return notes


def unchecked(c):
    """Whether a row's collection counts `c` ([n, 2n]) are missing: no entry,
    or a binary that makes no ROBIGO_GC_STATS report ([None, None])."""
    return c is None or c[0] is None


def fmt_colls(c):
    """A row's collections at N and 2N as `n→2n`, or `-` without counts."""
    return "-" if unchecked(c) else f"{c[0]}→{c[1]}"


def rt_collection_notes(collects, new, main):
    """Warnings for the rows marked `collects` (`collects`: their names)
    whose collections at N and 2N (`new`, `main`: {row: [n, 2n]}) differ
    between the binaries: then the row's difference against main holds a
    collection, not only the row's own work. Never a failure. A side
    without counts (unchecked()) is rt_unchecked_notes' to report."""
    notes = []
    for row in collects:
        n, m = new.get(row), main.get(row)
        if not unchecked(n) and not unchecked(m) and list(n) != list(m):
            notes.append(f"`{row}`: robigo-rt collects {n[0]}→{n[1]} times at N→2N, main {m[0]}→{m[1]}: the "
                         "row's change against main holds a collection's cost, not only its own work")
    return notes


def cmd_rt_bars(a):
    # every robigo-rt run names its boot (--boot): one this checkout's
    # rt-startup.py does not know is refused, never replaced by another
    boots = rt_startup().BOOTS
    if a.boot not in boots:
        print(f"rt-bars: --boot {a.boot!r} is not a boot of scripts/rt-startup.py (BOOTS: {', '.join(sorted(boots))})")
        return 1
    with open(a.bars, "rb") as f:
        spec = tomllib.load(f)
    pin = pins().get("rt")
    if spec["gnur"]["version"] != pin:
        print(f"rt-bars: {os.path.relpath(a.bars, ROOT)} holds GNU R {spec['gnur']['version']}'s numbers, but the "
              f"rt pin (scripts/oracle-versions) is {pin}: measure GNU R {pin} in its oracle image "
              f"({spec['gnur']['source']}) and update them")
        return 1
    errors = [e for b in spec["bar"] for e in rt_acceptance_errors(b)]
    with open(RT_ROWS, "rb") as f:
        errors += rt_guard_errors(spec, {r["name"] for r in tomllib.load(f)["row"]})
    # (a misspelled start fails here, before minutes of measurement)
    if spec.get("startup"):
        errors += rt_startup().spec_errors(spec["startup"])
    if errors:
        for e in errors:
            print(f"rt-bars: {os.path.relpath(a.bars, ROOT)}: {e}")
        return 1
    cold = bool(getattr(a, "cold", False))
    method = RSS_METHOD_COLD if cold else RSS_METHOD
    model, sig = cpu_signature()
    gnur_source = f"{spec['gnur']['source']} (measured on another machine)"
    doc = None
    if a.gnur:
        with open(a.gnur) as f:
            doc = json.load(f)
        errors = rt_gnur_errors(doc, pin, sig, method=method)
        if errors:
            for e in errors:
                print(f"rt-bars: {a.gnur}: {e}")
            return 1
    # (rt_gnur_errors lets a file without RSS pass: the caps then gate every
    # program; without --gnur they gate none, so how they were read is moot)
    errors = rt_rss_method_errors(spec, doc.get("rss", {}), method=method) if doc is not None else []
    if errors:
        for e in errors:
            print(f"rt-bars: {os.path.relpath(a.bars, ROOT)}: {e}")
        return 1
    if doc:
        spec = rt_with_gnur(spec, doc)
        gnur_source = f"GNU R {doc['version']} measured on this CPU signature ({a.gnur})"
    shard = getattr(a, "shard", None)
    if shard:
        parse_shard(shard)
        all_rows = [b["row"] for b in spec["bar"]] + [g["row"] for g in spec.get("guard", [])]
        # Spread heavy rows (fib, binarytrees) across different shards before round-robin partitioning.
        long = [r for r in ("fib", "binarytrees") if r in all_rows]
        ordered_rows = long + [r for r in all_rows if r not in long]
        keep_rows = set(shard_items(ordered_rows, shard))
        spec = {
            **spec,
            "bar": [b for b in spec["bar"] if b["row"] in keep_rows],
            "guard": [g for g in spec.get("guard", []) if g["row"] in keep_rows],
            "rss": shard_items(spec["rss"], shard),
        }
    rows = [b["row"] for b in spec["bar"]] + [g["row"] for g in spec.get("guard", [])]
    files = [r["program"] for r in spec["rss"]]
    # each binary boots its own build's trees, as in rt-starts: packed by
    # perf-rt-build in CI (--trees, --main-trees), built here otherwise
    # (refused in CI); one without the boot's tree is refused by name now,
    # not minutes into the measurement
    su = rt_startup()
    boot = su.BOOTS[a.boot]
    sides = [("robigo-rt", a.robigo_rt, a.trees)] + ([("main", a.main, a.main_trees)] if a.main else [])
    homes = {label: su.trees_home(binary, trees or True) for label, binary, trees in sides}
    errors = [e for label, binary, _ in sides if (e := su.tree_error(label, binary, homes[label], boot))]
    # each binary's home is in its run's environment (ROBIGO_RT_CHECKOUT,
    # and the R_HOME robigo-rt derives from it): different lengths would
    # put the two sides' allocations in different places
    # (docs/ledger/g4/2026-12-09-perf-fixed-layout.md)
    if len({len(os.path.abspath(h)) for h in homes.values()}) > 1:
        errors.append("the binaries' trees homes differ in length ("
                      + ", ".join(f"{label} {os.path.abspath(h)}" for label, h in homes.items()) + ")")
    if errors:
        for e in errors:
            print(f"rt-bars: {e}")
        return 1
    work = scratch_dir("rt-bars-")

    ranges = {"new": {}, "main": {}}
    colls = {"new": {}, "main": {}}

    def measure(binary, tag, label):
        renv = rt_env(boot, homes[label])
        got = rt_instr(binary, rows, a.jobs, work, tag, cycles=a.cycles, ranges=ranges[tag], colls=colls[tag],
                       renv=renv)
        instr, cyc = got if a.cycles else (got, None)
        return instr, cyc, rt_rss(binary, files, a.runs, work, tag, renv=renv, cold=cold)

    # which binaries these are: printed in the header and kept in the JSON.
    # main's is another commit by design, so only robigo-rt is checked
    # against this checkout's sources
    idents = {"robigo-rt": binary_identity(a.robigo_rt, "robigo-rtapi")}
    if a.main:
        idents["main"] = binary_identity(a.main)
    instr, cycles, rss = measure(a.robigo_rt, "new", "robigo-rt")
    # main's binary is measured on this machine too: instruction counts differ
    # between CPUs (the C library's dispatch), so another machine's numbers
    # would hide or invent a slowdown
    main = None
    if a.main:
        mi, mc, mr = measure(a.main, "main", "main")
        main = {"instr": mi, "rss": mr, "cycles": mc}
    # (the starts, [[startup]], are `rt-starts`: an invocation of their own)
    out = a.out or os.path.join(STATE, "perf", "rt-bars.json")
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, "w") as f:
        json.dump({"instr": instr, "rss": rss, "cycles": cycles, "main": main, "cpu": model, "cpu_signature": sig,
                   "shift_ranges": ranges, "collections": colls, "binaries": idents}, f, indent=1, sort_keys=True)
    # the caps judge only a run given --gnur (RSS_CAPS_ELSEWHERE)
    rss_caps = doc is not None
    failures, notes, table = rt_verdict(spec, instr, rss, main, rss_caps=rss_caps)
    with open(RT_ROWS, "rb") as f:
        collects = [r["name"] for r in tomllib.load(f)["row"] if r.get("collects") and r["name"] in rows]
    notes += rt_collection_notes(collects, colls["new"], colls["main"])
    notes += rt_unchecked_notes(colls)
    print(f"### robigo-rt's M1 bars (scripts/perf.py rt-bars{f', shard {shard}' if shard else ''})\n")
    print(f"CPU: {model}, signature {sig}.")
    for label, ident in idents.items():
        report_identity(label, ident, out=sys.stdout)
    print(f"Callgrind instructions per iteration; bars against {gnur_source} and today's robigo.")
    against = "main's binary of the merge's base, on this runner" if main else "none (the bars only)"
    print(f"Against main: {against}. Boot: {a.boot} (ROBIGO_RT_BOOT={rt_startup().BOOTS[a.boot]!r}), both binaries.")
    if a.cycles:
        print(f"Estimated cycles under `{PINNED_CACHE}`: reported only, never failed on.")
    print()
    cyc_cols = " est. cycles | cycles change |" if a.cycles else ""
    print(f"| row | instructions | main | change | against | ratio | bar | |{cyc_cols}")
    print("|---|---:|---:|---:|---|---:|---:|---|" + ("---:|---:|" if a.cycles else ""))
    for row, v, m, against, ratio, cap, met, status in table:
        change = f"{pct(v, m):+.2f}%" if m else ""
        main_s = f"{m:,.1f}" if m else ""
        cyc = ""
        if a.cycles:
            mc = main["cycles"][row] if main else None
            cyc = f" {cycles[row]:,.1f} | {f'{pct(cycles[row], mc):+.2f}%' if mc else ''} |"
        if cap is None:
            # a guard row: main is its only reference
            print(f"| {row} | {v:,.1f} | {main_s} | {change} | main | | guard | {status} |{cyc}")
            continue
        print(f"| {row} | {v:,.1f} | {main_s} | {change} | {against} | {ratio:.3f}x | "
              f"{'' if met else '('}{cap}x{'' if met else ')'} | {status} |{cyc}")
    if ranges["new"]:
        ks = ", ".join(map(str, ADDRESS_SHIFTS))
        print(f"\nAddress-sensitive rows: the median over heap shifts k ∈ {{{ks}}} (k unrelated strings before "
              "the setup), with the range over them:")
        for row, (lo, hi) in sorted(ranges["new"].items()):
            m = ranges["main"].get(row)
            print(f"- {row}: {lo:,.1f}–{hi:,.1f}" + (f"; main {m[0]:,.1f}–{m[1]:,.1f}" if m else ""))
    if collects:
        print("\nRows that collect by design (`collects = true`): robigo-rt's collections at N→2N, so that a "
              "change in them is seen:")
        for row in collects:
            n, m = colls["new"].get(row), colls["main"].get(row)
            print(f"- {row}: {fmt_colls(n)}" + (f"; main {fmt_colls(m)}" if main else ""))
    print("\n| program | peak RSS KiB | main | bars |")
    print("|---|---:|---:|---|")
    for r in spec["rss"]:
        f = r["program"]
        m = main["rss"][f] if main else None
        refs = ", ".join(f"{ag} {spec[ag]['rss'][f]:,} ({rss_margin(rss[f], spec[ag]['rss'][f]):+.1f}% margin)"
                         for ag in r["against"])
        bars = f"≤ {refs}" if rss_caps else f"{refs}: {RSS_CAPS_ELSEWHERE}"
        print(f"| {f} | {rss[f]:,} | {f'{m:,}' if m else ''} | {bars} |")
    print("\n(A bar in parentheses is not met yet: only regressions against main fail it, and an accepted "
          "regression's ceiling. A guard row has no bar: only regressions against main fail it.)")
    for n in notes:
        print(f"\nNOTE {n}")
    for x in failures:
        print(f"\nFAIL {x}")
    print(f"\n{len(failures)} failure(s); thresholds: {THRESHOLD}% instructions, {RSS_THRESHOLD}% peak RSS against main")
    return 1 if failures else 0


def cmd_rt_starts(a):
    """robigo-rt's starts ([[startup]] of the bars file, scripts/rt-startup.py)
    against main's binary: an invocation of its own, with its own JSON, so
    that it can run as a job of its own beside rt-bars."""
    with open(a.bars, "rb") as f:
        spec = tomllib.load(f)
    su = rt_startup()
    errors = su.spec_errors(spec.get("startup", []))
    if errors:
        for e in errors:
            print(f"rt-starts: {os.path.relpath(a.bars, ROOT)}: {e}")
        return 1
    starts = [e["name"] for e in spec.get("startup", [])]
    if not starts:
        print(f"rt-starts: {os.path.relpath(a.bars, ROOT)} names no [[startup]]: nothing to measure")
        return 0
    gnur = None
    if a.gnur:
        with open(a.gnur) as f:
            gnur = json.load(f).get("startup")
    idents = {"robigo-rt": binary_identity(a.robigo_rt, "robigo-rtapi")}
    if a.main:
        idents["main"] = binary_identity(a.main)
    # each binary from the trees its own build writes: packed by perf-rt-build
    # in CI (--trees, --main-trees), built here otherwise (refused in CI)
    new = su.run(a.robigo_rt, starts, ROOT, a.runs, trees=a.trees or True, valgrind=valgrind_path())
    main = su.run(a.main, starts, ROOT, a.runs, trees=a.main_trees or True, valgrind=valgrind_path()) \
        if a.main else {}
    out = a.out or os.path.join(STATE, "perf", "rt-starts.json")
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, "w") as f:
        json.dump({"new": new, "main": main or None, "binaries": idents, "lengths": list(su.LAYOUT_LENGTHS)},
                  f, indent=1, sort_keys=True)
    failures = su.verdict(new, main)
    print("### robigo-rt's starts (scripts/perf.py rt-starts)\n")
    for label, ident in idents.items():
        report_identity(label, ident, out=sys.stdout)
    print(f"\n`--vanilla -e 1`, R_DEFAULT_PACKAGES=NULL (scripts/rt-startup.py): callgrind's total instructions and "
          f"peak anonymous memory, the mean over {len(su.LAYOUT_SHIFTS)} layout shifts (the home's path "
          f"{su.LAYOUT_LENGTHS[0]}-{su.LAYOUT_LENGTHS[-1]} characters long with glibc malloc's top_pad, the same for "
          f"both binaries); peak RSS, the median of {a.runs} runs; a fixed environment, address randomization off. "
          f"Boots named for both binaries (rt-startup.py's STARTS). Against main: instructions +{su.INSTR_LIMIT}%, "
          f"peak malloc'd bytes (DHAT's t-gmax, one run at the first shift) +{su.HEAP_LIMIT}% (at least "
          f"{su.HEAP_FLOOR_BYTES // 1024} KiB), peak RSS +{su.RSS_LIMIT}%; the anonymous peak reported only. "
          + ("GNU R's beside them, measured on this runner, report only." if gnur else "GNU R's not measured here.")
          + "\n")
    for ln in su.table(spec["startup"], new, main, gnur):
        print(ln)
    for x in failures:
        print(f"\nFAIL {x}")
    print(f"\n{len(failures)} failure(s)")
    return 1 if failures else 0


def cmd_list(_):
    for p in programs(conf()):
        print(p[0])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list")
    sub.add_parser("fetch")
    sub.add_parser("gnur-inputs", help="the files the perf job's GNU R records depend on (its cache key)")
    p = sub.add_parser("run")
    p.add_argument("--metric", choices=["instr", "time", "both", "cache"], default="instr",
                   help="cache adds callgrind's simulated cache and branch counters "
                        "(diagnostic; never a gate input)")
    p.add_argument("--runtime", choices=["robigo", "gnur", "both"], default="both")
    p.add_argument("--suite")
    p.add_argument("--filter")
    p.add_argument("--shard", help="run only shard K/N (1-based round-robin, e.g. 1/3)")
    p.add_argument("--jobs", type=int, default=os.cpu_count())
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--timeout", type=int, default=120, help="seconds per run (x60 under callgrind)")
    p.add_argument("--robigo")
    p.add_argument("--rt", action="store_true",
                   help="benchmark robigo-rt (uses .robigo/rt-home-db without setting R_HOME)")
    p.add_argument("--oracle", help="path to baseline perf.json providing GNU R oracle outputs and counts")
    p.add_argument("--out")
    p.add_argument("--merge", action="store_true", help="keep results of other runtimes from --out")
    p.add_argument("--measure-startup", action="store_true",
                   help="also measure `--vanilla -e 1` startup baselines with matching R_DEFAULT_PACKAGES")
    p.add_argument("--quiet", action="store_true")
    p = sub.add_parser("startup", help="measure `--vanilla -e 1` startup baseline(s) for steady-state reporting")
    p.add_argument("--metric", choices=["instr", "time", "both", "cache"], default="instr")
    p.add_argument("--runtime", choices=["robigo", "gnur", "both"], default="both")
    p.add_argument("--packages", action="append",
                   help="R_DEFAULT_PACKAGES value (repeatable; default: utils,stats)")
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--timeout", type=int, default=120, help="seconds per run (x60 under callgrind)")
    p.add_argument("--robigo")
    p.add_argument("--rt", action="store_true",
                   help="measure robigo-rt (uses .robigo/rt-home-db without setting R_HOME)")
    p.add_argument("--out", help="write startup baseline JSON to FILE (default: stdout)")
    p = sub.add_parser("compare")
    p.add_argument("base")
    p.add_argument("new")
    p.add_argument("--threshold", type=float, default=THRESHOLD)
    p = sub.add_parser("recheck", help="compare, re-measuring the benchmarks found slower once")
    p.add_argument("base")
    p.add_argument("new")
    p.add_argument("--threshold", type=float, default=THRESHOLD)
    p.add_argument("--robigo")
    p.add_argument("--rt", action="store_true",
                   help="benchmark robigo-rt (uses .robigo/rt-home-db without setting R_HOME)")
    p.add_argument("--jobs", type=int, default=os.cpu_count())
    p.add_argument("--timeout", type=int, default=120, help="seconds per run (x60 under callgrind)")
    p = sub.add_parser("report")
    p.add_argument("file")
    p.add_argument("--markdown", action="store_true")
    p.add_argument("--steady-state", action="store_true",
                   help="report startup-excluded steady-state instructions and ratios alongside end-to-end")
    p.add_argument("--startup-json", help="JSON file with `--vanilla -e 1` startup baselines (`perf.py startup`)")
    p.add_argument("--robigo-startup", type=int, help="override robigo startup instruction baseline")
    p.add_argument("--gnur-startup", type=int, help="override GNU R startup instruction baseline")
    p.add_argument("--startup-threshold", type=float, default=STARTUP_DOMINATED_PCT,
                   help=f"flag benchmarks where startup exceeds this %% of total (default: {STARTUP_DOMINATED_PCT:g})")
    p = sub.add_parser("rt-bars", help="robigo-rt's M1 bars (benchmarks/rt/m1-bars.toml)")
    p.add_argument("--robigo-rt", required=True, help="the robigo-rt binary")
    p.add_argument("--main", help="main's robigo-rt (the merge's base), measured beside it")
    p.add_argument("--bars", default=RT_BARS)
    p.add_argument("--jobs", type=int, default=os.cpu_count())
    p.add_argument("--runs", type=int, default=3, help="peak RSS: scripts/rss.py runs per program")
    p.add_argument("--cold", action="store_true", help="measure peak RSS cold (scripts/rss.py --cold)")
    p.add_argument("--out", help="this run's numbers (default .robigo/perf/rt-bars.json)")
    p.add_argument("--gnur", help="GNU R's side, measured on this machine by `rt-gnur` (default: the bars file's). "
                                  "Only a run given it holds peak RSS to fixed caps (its GNU R peaks, the bars "
                                  "file's for the rest); without it the bars file's caps, measured in perf-rt's "
                                  "image, are printed as not comparable on this host and peak RSS is judged "
                                  "against --main only")
    p.add_argument("--cycles", action="store_true", help="also estimated cycles (PINNED_CACHE), reported only")
    p.add_argument("--boot", choices=sorted(rt_startup().BOOTS), default="rdb",
                   help="robigo-rt's boot for the rows, both binaries (rdb, the binary's default)")
    p.add_argument("--trees", help="the R_HOME trees robigo-rt's build wrote, a tarball (rt-startup.py "
                                   "--pack-trees); built here in a scratch directory when not given (not in CI)")
    p.add_argument("--main-trees", help="the same for main's binary")
    p.add_argument("--shard", help="run only shard K/N of rows and peak-RSS programs (1-based round-robin, e.g. 1/3)")
    p = sub.add_parser("rt-starts", help="robigo-rt's starts ([[startup]] of the bars file) against main's")
    p.add_argument("--robigo-rt", required=True, help="the robigo-rt binary")
    p.add_argument("--main", help="main's robigo-rt (the merge's base), measured beside it")
    p.add_argument("--bars", default=RT_BARS)
    p.add_argument("--runs", type=int, default=9, help="the memory runs per start (default 9)")
    p.add_argument("--trees", help="the R_HOME trees robigo-rt's build wrote, a tarball (rt-startup.py "
                                   "--pack-trees); built here in a scratch directory when not given (not in CI)")
    p.add_argument("--main-trees", help="the same for main's binary")
    p.add_argument("--gnur", help="GNU R's starts beside them: `rt-gnur`'s JSON, measured on this machine")
    p.add_argument("--out", help="this run's numbers (default .robigo/perf/rt-starts.json)")
    p = sub.add_parser("rt-gnur", help="GNU R's side of the M1 bars, measured on this machine")
    p.add_argument("--bars", default=RT_BARS)
    p.add_argument("--jobs", type=int, default=os.cpu_count())
    p.add_argument("--runs", type=int, default=3, help="peak RSS: scripts/rss.py runs per program")
    p.add_argument("--cold", action="store_true", help="measure peak RSS cold (scripts/rss.py --cold)")
    p.add_argument("--out", required=True)
    a = ap.parse_args()
    fn = {"list": cmd_list, "fetch": cmd_fetch, "run": cmd_run, "startup": cmd_startup,
          "compare": cmd_compare, "recheck": cmd_recheck, "report": cmd_report,
          "rt-bars": cmd_rt_bars, "rt-starts": cmd_rt_starts,
          "rt-gnur": cmd_rt_gnur, "gnur-inputs": cmd_gnur_inputs}[a.cmd]
    sys.exit(fn(a) or 0)


if __name__ == "__main__":
    main()
