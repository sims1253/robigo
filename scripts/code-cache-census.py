#!/usr/bin/env python3
"""What a cross-run code cache could skip (#377): per workload, callgrind's
instructions in each kind of compile work robigo does again on every run.

    scripts/code-cache-census.py [--robigo BIN] [--suite S] [--filter RE]
                                 [--script FILE ...] [--expr CODE ...]
                                 [--no-suites] [--jobs N] [--out FILE.json]
                                 [--keep DIR]

Each workload runs once under callgrind (instructions are exact and
repeatable on one machine), in the environment scripts/perf.py gives
robigo, with ROBIGO_JIT_OPT=report (added to the caller's tokens, e.g. eager), ROBIGO_JIT_STATS=1 and
ROBIGO_TRANSLATION_CACHE_STATS=1 so the run also says what it compiled.
Workloads: `--expr` (`robigo --vanilla -e CODE`, the suite's default
packages unless R_DEFAULT_PACKAGES is set), `--script` files, and the
programs of benchmarks/benchmarks.toml (perf.py's selection: --suite,
--filter; --no-suites skips them).

Inclusive instructions of these entry points (callgrind_annotate
--inclusive=yes), each its own column:

  native   Tier 1 Cranelift compiles: native_jit loops::compile_loop +
           closures::compile_closure + closures::compile_ast_apply_closure
           + Engine::new, less closures::compile_pure_callee (called from
           the first two, so it would count twice). Analysis, CLIF
           building, codegen and finalize; not the guard checks or entries.
  rjit     GNU R's JIT compiles routed to cmp.R (jit::cmpfun1, a closure;
           jit::compile_top_loop, a top-level loop), everything they run.
  ircomp   robigo-rt's own compiler to its IR, both profiles
           (compile::compile): Eval-profile code and V2's Bc compiles.
           Part of it can run inside rjit.
  transl   byte code (BCODESXP) to IR (compile::translate_code), hits of
           the .rtc translation cache included. Part of it can run inside
           rjit.
  fresh    the part of transl translated fresh (Comp::translate): what no
           .rtc had (the tree's packages and installed packages have one
           each; cmp.R's byte code made at run time has none).
  rtchit   the part of transl materialized from .rtc entries
           (tcache::decode_resolve_body).

A column is an upper bound on what caching that kind of code would save.
ircomp and transl can overlap rjit (cmp.R's own code compiles and
translates as it runs), so the columns are not added up here.

Output: a table on stdout, and every number with the stats lines in
--out (default .robigo/perf/code-cache-census.json). --keep DIR keeps the
callgrind files (DIR/<name>.cg) for callgrind_annotate.
docs/ledger/g6/2026-12-08-code-cache-measurements.md has the method and
the results.
"""
import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from corpus import robigo_path  # noqa: E402
from perf_suite import conf, programs, run_env, valgrind_path  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# (column, sign, function-name regex matched against callgrind_annotate's
# symbol, anchored at its end so a closure inside it is not taken)
ENTRIES = [
    ("native", +1, r"robigo_rt::native_jit::loops::compile_loop"),
    ("native", +1, r"robigo_rt::native_jit::closures::compile_closure"),
    ("native", +1, r"robigo_rt::native_jit::closures::compile_ast_apply_closure"),
    ("native", +1, r"robigo_rt::native_jit::engine::Engine::new"),
    ("native", -1, r"robigo_rt::native_jit::closures::compile_pure_callee"),
    ("rjit", +1, r"robigo_rt::jit::cmpfun1"),
    ("rjit", +1, r"robigo_rt::jit::compile_top_loop"),
    ("ircomp", +1, r"robigo_rt::compile::compile"),
    ("transl", +1, r"robigo_rt::compile::translate_code"),
    ("fresh", +1, r"robigo_rt::compile::Comp>::translate"),
    ("rtchit", +1, r"robigo_rt::tcache::decode_resolve_body"),
]
COLUMNS = ["native", "rjit", "ircomp", "transl", "fresh", "rtchit"]
LINE = re.compile(r"^\s*([\d,]+)\s+\([^)]*\)\s+(?:\S*?:)?(.+?)(?:\s+\[[^\]]*\])?\s*$")


def inclusive(cg):
    """{symbol: inclusive instructions} from one callgrind file."""
    p = subprocess.run(["callgrind_annotate", "--inclusive=yes", "--threshold=100", "--auto=no", cg],
                       capture_output=True, text=True, check=True)
    out = {}
    for line in p.stdout.splitlines():
        m = LINE.match(line)
        if m:
            sym = m.group(2)
            out[sym] = max(out.get(sym, 0), int(m.group(1).replace(",", "")))
    return out


def attribute(incl):
    cols = dict.fromkeys(COLUMNS, 0)
    for col, sign, rx in ENTRIES:
        r = re.compile(rf"(^|[ :<]){rx}(::h[0-9a-f]{{16}})?$")
        n = max((v for s, v in incl.items() if r.search(s)), default=0)
        cols[col] += sign * n
    return cols


def stats_lines(stderr):
    keep = ("ROBIGO_JIT_OPT=report", "ROBIGO_JIT_STATS", "translation cache")
    return [ln for ln in stderr.splitlines() if any(k in ln for k in keep)]


def report_counts(lines):
    for ln in lines:
        m = re.search(r"loops compiled=(\d+).*closures compiled=(\d+)", ln)
        if m:
            return int(m.group(1)), int(m.group(2))
    return 0, 0


def run(work, robigo, valgrind, keep, timeout):
    name, argv, pk = work
    env = run_env("robigo", robigo, pk)
    if "R_DEFAULT_PACKAGES" in os.environ:
        env["R_DEFAULT_PACKAGES"] = os.environ["R_DEFAULT_PACKAGES"]
    opt = ",".join(x for x in (os.environ.get("ROBIGO_JIT_OPT"), "report") if x)
    env.update(ROBIGO_JIT_OPT=opt, ROBIGO_JIT_STATS="1", ROBIGO_TRANSLATION_CACHE_STATS="1")
    with tempfile.TemporaryDirectory(prefix="robigo-census-") as tmp:
        args = []
        for a in argv:
            if isinstance(a, tuple):  # (file name, text): a program to write
                path = os.path.join(tmp, a[0])
                with open(path, "w") as f:
                    f.write(a[1])
                args.append(path)
            else:
                args.append(a)
        cg = os.path.join(keep, re.sub(r"[^\w.-]", "_", name) + ".cg") if keep else os.path.join(tmp, "cg.out")
        try:
            p = subprocess.run([valgrind, "--tool=callgrind", f"--callgrind-out-file={cg}", robigo, "--vanilla",
                                *args], cwd=tmp, env=env, capture_output=True, text=True, errors="replace",
                               timeout=timeout)
        except subprocess.TimeoutExpired:
            return name, {"error": "timeout"}
        m = re.search(r"refs:\s+([\d,]+)", p.stderr)
        if not m:
            return name, {"error": "valgrind: " + p.stderr[-300:]}
        res = {"instr": int(m.group(1).replace(",", "")), "status": p.returncode}
        try:
            res.update(attribute(inclusive(cg)))
        except (OSError, subprocess.CalledProcessError) as e:
            return name, {"error": f"callgrind_annotate: {e}"}
        res["stats"] = stats_lines(p.stderr)
        res["loops"], res["closures"] = report_counts(res["stats"])
        return name, res


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--robigo", help="the binary (default as scripts/corpus.py chooses)")
    ap.add_argument("--suite")
    ap.add_argument("--filter")
    ap.add_argument("--no-suites", action="store_true")
    ap.add_argument("--script", action="append", default=[])
    ap.add_argument("--expr", action="append", default=[])
    ap.add_argument("--jobs", type=int, default=os.cpu_count())
    ap.add_argument("--timeout", type=int, default=7200, help="seconds per callgrind run")
    ap.add_argument("--out", default=os.path.join(ROOT, ".robigo", "perf", "code-cache-census.json"))
    ap.add_argument("--keep", help="directory for the callgrind files")
    a = ap.parse_args()
    robigo = robigo_path(a.robigo)
    valgrind = valgrind_path()
    if not os.path.exists(valgrind):
        valgrind = "valgrind"
    pk = "utils,stats"
    work = [(f"expr/{e}", ["-e", e], pk) for e in a.expr]
    for s in a.script:
        with open(s) as f:
            work.append((f"script/{os.path.basename(s)[:-2]}", [(os.path.basename(s), f.read())], pk))
    if not a.no_suites:
        work += [(n, [("bench.R", text)], k) for n, _, text, k in programs(conf(), a.suite, a.filter)]
    if a.keep:
        # valgrind runs in each workload's temporary directory
        a.keep = os.path.abspath(a.keep)
        os.makedirs(a.keep, exist_ok=True)
    results = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        for name, r in ex.map(lambda w: run(w, robigo, valgrind, a.keep, a.timeout), work):
            results[name] = r
            print(f"{name:45} {r.get('error') or r['instr']}", file=sys.stderr, flush=True)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w") as f:
        json.dump({"robigo": robigo, "results": results}, f, indent=1, sort_keys=True)
    print(f"| workload | instr | loops | closures | {' | '.join(COLUMNS)} |")
    print("|---|---:|---:|---:|" + "---:|" * len(COLUMNS))
    for name, r in results.items():
        if "error" in r:
            print(f"| {name} | {r['error']} |")
            continue
        cells = " | ".join(f"{r[c] / 1e6:.2f}M ({100 * r[c] / r['instr']:.2f}%)" for c in COLUMNS)
        print(f"| {name} | {r['instr'] / 1e6:.1f}M | {r['loops']} | {r['closures']} | {cells} |")


if __name__ == "__main__":
    main()
