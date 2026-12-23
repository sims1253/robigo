#!/usr/bin/env python3
"""Where a start's or a library() load's lazy-load work goes (#1210):
per workload, callgrind's instructions in the lazy-load fetch and what
it is made of, for the namespace-snapshot design (docs/namespace-snapshot.md).

    scripts/lazyload-census.py [--robigo BIN] [--expr CODE ...] [--null-expr CODE ...]
                               [--default-expr CODE ...] [--jobs N] [--out FILE.json]
                               [--keep DIR] [--phases NAMES] [--fetch-log]

Workloads: `--expr CODE` runs `robigo --vanilla -e CODE` with
scripts/perf.py's environment (R_DEFAULT_PACKAGES=utils,stats);
`--null-expr` with R_DEFAULT_PACKAGES=NULL; `--default-expr` with
R_DEFAULT_PACKAGES unset (GNU R's six default packages).

Each workload runs under callgrind twice:

1. The whole process. Its total, and the inclusive instructions of
   INCLUSIVE's entry points (callgrind_annotate --inclusive=yes): the
   fetch (`lazyLoadDBfetch`), the other unserializes (`readRDS`, `load`),
   the lazy-load promises' maker (`makeLazy`), the `.rtc` translation
   cache's materialization and fresh translation, `dyn.load`.
2. Only inside the fetch (`--toggle-collect` of do_lazyload_dbfetch):
   its instructions by the function they are spent in, summed into
   BUCKETS (decompression, CHARSXP interning, symbols, allocation, the
   reader proper, ...). A nested fetch (a record that is a promise, forced
   inside the fetch) would toggle collection off; none was seen.

With `robigo_rt::g6probe` (built into robigo, zero-cost when unset):
`--phases a,b,...` runs with `G6_MARK` set and reports the inclusive
instructions (under Callgrind) or native wall time (`--wall`, using
`G6_MARK_REPORT`) of each named R closure's outermost call
(loadNamespace, cacheMetaData, registerS3methods, assignNativeRoutines,
lazyLoadDBexec, ...), and `--fetch-log` writes a per-fetch TSV log via
`G6_FETCH_LOG`.
"""
import argparse
import concurrent.futures
import json
import os
import re
import statistics
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from corpus import robigo_path  # noqa: E402
from perf_suite import run_env, valgrind_path  # noqa: E402
from scratch import remove, scratch_dir  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FETCH = "robigo_rt::serialize::do_lazyload_dbfetch"

# column -> function-name regex (anchored at the symbol's end)
INCLUSIVE = {
    "fetch": FETCH,
    "fetch_read": r"robigo_rt::serialize::read_raw_from_file",
    "unserialize_conn": r"robigo_rt::serialize::do_unserialize_from_conn",
    "makelazy": r"robigo_rt::serialize::saveload::do_makelazy",
    "rtc_hit": r"robigo_rt::tcache::decode_resolve_body",
    "translate": r"robigo_rt::compile::translate_code",
    "dynload": r"robigo_rtapi::rdynload::do_dynload",
    "boot_start": r"robigo_rtapi::boot::start",
    "stage0_base": r"robigo_rt::base::stage0",
    "after_profile": r"robigo_rt::base::after_profile",
    "init_jit": r"robigo_rt::base::init_jit",
    "gc": r"robigo_heap::gc::Core::collect_needing",
}

# fetch-only self cost: bucket -> regex on the function name, first match wins
BUCKETS = [
    ("inflate", r"libdeflate|deflate_decompress|build_decode_table|adler32|inflate|lzma"),
    ("charsxp_intern", r"mk_char|mkchar|cx_string|read_char_bytes|CharTable|robigo_heap::chars"),
    ("symbol_install", r"robigo_heap::arena|robigo_heap::symtab|install|SymTable"),
    ("tcache_key", r"robigo_rt::tcache"),
    ("alloc", r"robigo_heap::gc::Core>::alloc|robigo_heap::heap|alloc_node|alloc_vector|vec_cells|retry_alloc|"
              r"robigo_heap::heapsize"),
    ("bytecode", r"read_bc|bc_encode|robigo_rtbuiltins::bytecode"),
    ("reader", r"robigo_rt::serialize|robigo_rt::stream|InStream"),
    ("libc_mem", r"memcpy|memmove|memset|memcmp|malloc|free|realloc|_int_|cfree|^mi_"),
    ("gc", r"robigo_heap::gc::Core>::(trace|finish_collection|collect|mark|sweep)|robigo_heap::gc"),
    ("eval", r"robigo_rt::(eval|vm|args|call|ref_eval)"),
]

REUSE = False
LINE = re.compile(r"^\s*([\d,]+)\s+\([^)]*\)\s+(?:\S*?:)?(.+?)(?:\s+\[[^\]]*\])?\s*$")


def annotate(cg, inclusive):
    """{function: instructions}: inclusive (the largest line of a function,
    callgrind_annotate --inclusive=yes; a recursion level, fn'2, is its own
    entry) or self (summed over the lines a function's inlined code splits
    into, recursion levels folded)."""
    p = subprocess.run(["callgrind_annotate", f"--inclusive={'yes' if inclusive else 'no'}", "--threshold=100",
                        "--auto=no", cg], capture_output=True, text=True, check=True,
                       env=dict(os.environ, LC_ALL="C"))
    out = {}
    for line in p.stdout.splitlines():
        m = LINE.match(line)
        if m:
            sym = m.group(2) if inclusive else re.sub(r"'\d+$", "", m.group(2))
            if sym == "PROGRAM TOTALS":
                continue
            v = int(m.group(1).replace(",", ""))
            out[sym] = max(out.get(sym, 0), v) if inclusive else out.get(sym, 0) + v
    return out


def pick(incl, rx):
    r = re.compile(rf"(^|[ :<])({rx})(::h[0-9a-f]{{16}})?$")
    return max((v for s, v in incl.items() if r.search(s)), default=0)


def buckets(selfc):
    out = {b: 0 for b, _ in BUCKETS}
    out["other"] = 0
    top_other = {}
    for sym, v in selfc.items():
        for b, rx in BUCKETS:
            if re.search(rx, sym):
                out[b] += v
                break
        else:
            out["other"] += v
            top_other[sym] = v
    out["other_top"] = sorted(top_other.items(), key=lambda kv: -kv[1])[:8]
    return out


def callgrind(valgrind, robigo, argv, env, cg, extra=()):
    if REUSE and os.path.exists(cg):
        with open(cg, errors="replace") as f:
            for line in f:
                if line.startswith("summary:") or line.startswith("totals:"):
                    return int(line.split()[1]), subprocess.CompletedProcess([], 0)
    tmp = scratch_dir("lazyload-census-")
    try:
        p = subprocess.run([valgrind, "--tool=callgrind", f"--callgrind-out-file={cg}", *extra, robigo, "--vanilla",
                            *argv], cwd=tmp, env=env, capture_output=True, text=True, errors="replace")
    finally:
        remove(tmp)
    m = re.search(r"refs:\s+([\d,]+)", p.stderr)
    if not m:
        raise RuntimeError("valgrind: " + p.stderr[-400:])
    return int(m.group(1).replace(",", "")), p


def run(work, robigo, valgrind, keep, phases, fetch_log):
    name, argv, pk = work
    env = run_env("robigo", robigo, pk or "")
    if pk is None:
        env.pop("R_DEFAULT_PACKAGES", None)
    stem = os.path.join(keep, re.sub(r"[^\w.-]", "_", name))
    res = {"argv": argv, "default_packages": pk}
    res["instr"], p = callgrind(valgrind, robigo, argv, env, stem + ".cg")
    res["status"] = p.returncode
    incl = annotate(stem + ".cg", True)
    res["inclusive"] = {k: pick(incl, rx) for k, rx in INCLUSIVE.items()}
    n, _ = callgrind(valgrind, robigo, argv, env, stem + ".fetch.cg", [f"--toggle-collect={FETCH}"])
    res["fetch_only"] = buckets(annotate(stem + ".fetch.cg", False))
    res["fetch_only"]["total"] = sum(v for k, v in res["fetch_only"].items() if k != "other_top")
    if phases:
        penv = dict(env, G6_MARK=phases)
        res["probe_instr"], _ = callgrind(valgrind, robigo, argv, penv, stem + ".phases.cg")
        pincl = annotate(stem + ".phases.cg", True)
        res["phases"] = {nm: pick(pincl, rf"robigo_rt::g6probe::mark_{i:02d}")
                         for i, nm in enumerate(phases.split(","))}
        res["phases_fetch"] = pick(pincl, FETCH)
    if fetch_log:
        log = stem + ".fetches.tsv"
        if os.path.exists(log):
            os.remove(log)
        lenv = dict(env, G6_FETCH_LOG=log, G6_WALK="1", G6_MARK=phases or "loadNamespace")
        tmp = scratch_dir("lazyload-census-")
        try:
            subprocess.run([robigo, "--vanilla", *argv], cwd=tmp, env=lenv, capture_output=True)
        finally:
            remove(tmp)
        res["fetch_log"] = log
    return name, res


def run_wall(work, robigo, keep, phases, fetch_log, runs):
    """Run natively without Valgrind using G6_MARK_REPORT=FILE for phase timing."""
    name, argv, pk = work
    env = run_env("robigo", robigo, pk or "")
    if pk is None:
        env.pop("R_DEFAULT_PACKAGES", None)
    stem = os.path.join(keep, re.sub(r"[^\w.-]", "_", name))
    res = {"argv": argv, "default_packages": pk, "mode": "wall"}
    times_ms = []
    statuses = []
    phase_samples = {}
    flog = stem + ".fetches.tsv"
    if fetch_log and os.path.exists(flog):
        os.remove(flog)
    for i in range(runs):
        renv = dict(env)
        rep = f"{stem}.phases.{i}.tsv"
        if phases:
            if os.path.exists(rep):
                os.remove(rep)
            renv["G6_MARK"] = phases
            renv["G6_MARK_REPORT"] = rep
        if fetch_log and i == 0:
            renv["G6_FETCH_LOG"] = flog
        tmp = scratch_dir("lazyload-census-")
        try:
            t0 = time.perf_counter()
            p = subprocess.run(
                [robigo, "--vanilla", *argv], cwd=tmp, env=renv, capture_output=True, text=True, errors="replace"
            )
            dt_ms = (time.perf_counter() - t0) * 1e3
        finally:
            remove(tmp)
        statuses.append(p.returncode)
        if p.returncode != 0:
            continue
        times_ms.append(dt_ms)
        if phases and os.path.exists(rep):
            with open(rep) as f:
                next(f, None)
                for line in f:
                    parts = line.rstrip("\n").split("\t")
                    if len(parts) >= 5:
                        ph = parts[0]
                        phase_samples.setdefault(ph, []).append(
                            (float(parts[1]), int(parts[2]), int(parts[3]), int(parts[4]))
                        )
    if not times_ms:
        raise RuntimeError(f"all {runs} wall run(s) exited non-zero: statuses={statuses}")
    res["status"] = 0 if all(s == 0 for s in statuses) else next(s for s in statuses if s != 0)
    res["statuses"] = statuses
    res["wall_ms_median"] = statistics.median(times_ms)
    res["wall_ms_runs"] = times_ms
    if phases:
        res["phases_wall"] = {
            ph: {
                "ms_median": statistics.median(s[0] for s in samples),
                "outer_calls": samples[-1][1],
                "total_calls": samples[-1][2],
                "fetches": samples[-1][3],
            }
            for ph, samples in phase_samples.items()
        }
    if fetch_log and os.path.exists(flog):
        res["fetch_log"] = flog
    return name, res


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--robigo")
    ap.add_argument("--expr", action="append", default=[])
    ap.add_argument("--null-expr", action="append", default=[])
    ap.add_argument("--default-expr", action="append", default=[])
    ap.add_argument("--jobs", type=int, default=os.cpu_count())
    ap.add_argument("--out", default=os.path.join(ROOT, ".robigo", "perf", "lazyload-census.json"))
    ap.add_argument("--keep", required=True, help="directory for the callgrind files and fetch logs")
    ap.add_argument("--phases", help="comma-separated R closure names (uses G6_MARK)")
    ap.add_argument("--fetch-log", action="store_true", help="per-fetch log (uses G6_FETCH_LOG)")
    ap.add_argument("--wall", action="store_true", help="measure native wall time via G6_MARK_REPORT (no valgrind)")
    ap.add_argument("--runs", type=int, default=5, help="repetitions per workload in --wall mode")
    ap.add_argument("--reuse", action="store_true", help="re-annotate the callgrind files in --keep, run nothing new")
    a = ap.parse_args()
    if a.runs < 1:
        ap.error(f"--runs must be >= 1, got {a.runs}")
    if a.wall and a.reuse:
        ap.error("--reuse applies only to callgrind mode, not --wall")
    global REUSE
    REUSE = a.reuse
    robigo = robigo_path(a.robigo)
    keep = os.path.abspath(a.keep)
    os.makedirs(keep, exist_ok=True)
    work = [(f"expr/{e}", ["-e", e], "utils,stats") for e in a.expr]
    work += [(f"null/{e}", ["-e", e], "NULL") for e in a.null_expr]
    work += [(f"default/{e}", ["-e", e], None) for e in a.default_expr]
    results = {}
    if a.wall:
        for w in work:
            try:
                name, r = run_wall(w, robigo, keep, a.phases, a.fetch_log, a.runs)
                summary = f"{r['wall_ms_median']:.1f}ms"
            except Exception as e:  # noqa: BLE001
                name, r = w[0], {"argv": w[1], "default_packages": w[2], "mode": "wall", "error": str(e)}
                summary = r["error"]
            results[name] = r
            print(f"{name:45} {summary}", file=sys.stderr, flush=True)
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        with open(a.out, "w") as f:
            json.dump({"robigo": robigo, "results": results}, f, indent=1, sort_keys=True)
        print("| workload | wall ms | phases |")
        print("|---|---:|---|")
        for name, r in sorted(results.items()):
            if "error" in r:
                print(f"| {name} | ERROR | {r['error']} |")
                continue
            ph = ", ".join(
                f"{k}={v['ms_median']:.1f}ms({v['fetches']}f)"
                for k, v in r.get("phases_wall", {}).items()
                if v["outer_calls"] > 0
            )
            print(f"| {name} | {r['wall_ms_median']:.1f} | {ph} |")
        return
    valgrind = valgrind_path()
    if not os.path.exists(valgrind):
        valgrind = "valgrind"
    with concurrent.futures.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        futs = {ex.submit(run, w, robigo, valgrind, keep, a.phases, a.fetch_log): w for w in work}
        for f in concurrent.futures.as_completed(futs):
            try:
                name, r = f.result()
            except Exception as e:  # noqa: BLE001
                name, r = futs[f][0], {"error": str(e)}
            results[name] = r
            print(f"{name:45} {r.get('error') or r['instr']}", file=sys.stderr, flush=True)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w") as f:
        json.dump({"robigo": robigo, "results": results}, f, indent=1, sort_keys=True)
    print("| workload | instr | fetch | fetch % | inflate | unserialize (rest) |")
    print("|---|---:|---:|---:|---:|---:|")
    for name, r in sorted(results.items()):
        if "error" in r:
            print(f"| {name} | {r['error'][:60]} |")
            continue
        fo = r["fetch_only"]
        infl = fo["inflate"]
        fe = r["inclusive"]["fetch"]
        print(f"| {name} | {r['instr'] / 1e6:.1f}M | {fe / 1e6:.1f}M | {100 * fe / r['instr']:.1f}% | "
              f"{infl / 1e6:.1f}M | {(fo['total'] - infl) / 1e6:.1f}M |")


if __name__ == "__main__":
    main()
