#!/usr/bin/env python3
"""Run M8 large-live-heap and scalar-heavy GC benchmarks against GNU R 4.6.2.

Usage:
    benchmarks/gc/run.py [--robigo BIN] [--r-bin BIN] [--runs N] [SCRIPT ...]

Measures live heap MiB after build-phase gc(), total wall time, steady-phase
wall time, GC time (gc.time()), exact steady-phase GC count (from gcinfo(TRUE)),
per-collection p50/p99/max GC pause (including sub-ms collections), and peak
RSS (via /usr/bin/time -v when available, else per-child os.wait4 ru_maxrss).
"""
import argparse
import math
import os
import re
import statistics
import subprocess
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_R = os.path.expanduser("~/.cache/robigo-research/R-4.6.2/bin/Rscript")
DEFAULT_SCRIPTS = [
    os.path.join(ROOT, "benchmarks/gc/large-live-heap.R"),
    os.path.join(ROOT, "benchmarks/gc/scalar-heavy-heap.R"),
]


def quantile(sorted_vals, prob):
    if not sorted_vals:
        return 0.0
    idx = max(0, min(len(sorted_vals) - 1, math.ceil(prob * len(sorted_vals)) - 1))
    return sorted_vals[idx]


def run_one(cmd, env):
    t0 = time.monotonic()
    use_time = os.path.isfile("/usr/bin/time")
    full_cmd = ["/usr/bin/time", "-v", *cmd] if use_time else cmd
    proc = subprocess.Popen(full_cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    stdout_chunks = []
    stderr_chunks = []
    t_out = threading.Thread(target=lambda: stdout_chunks.append(proc.stdout.read()))
    t_err = threading.Thread(target=lambda: stderr_chunks.append(proc.stderr.read()))
    t_out.start()
    t_err.start()
    t_out.join()
    t_err.join()
    _, status, rusage = os.wait4(proc.pid, 0)
    proc.stdout.close()
    proc.stderr.close()
    wall = time.monotonic() - t0
    stdout = "".join(stdout_chunks)
    stderr = "".join(stderr_chunks)
    returncode = os.waitstatus_to_exitcode(status)
    if returncode != 0:
        raise RuntimeError(
            f"command failed ({returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{stdout}\nstderr:\n{stderr}"
        )
    rss_kib = None
    if use_time:
        m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", stderr)
        if m:
            rss_kib = int(m.group(1))
    if rss_kib is None:
        rss_kib = rusage.ru_maxrss

    # Count exact steady-phase collections emitted by gcinfo(TRUE).
    combined = stdout + "\n" + stderr
    gc_exact = len(re.findall(r"^Garbage collection \d+ =", combined, re.M))

    pos_pauses = []
    res_line = None
    for line in stdout.splitlines():
        if line.startswith("PAUSES_MS"):
            rest = line[len("PAUSES_MS"):].strip()
            if rest:
                pos_pauses = [float(x) for x in rest.split(",")]
        elif line.startswith("RESULT "):
            res_line = line
    if not res_line:
        raise RuntimeError(f"no RESULT line in output:\n{stdout}\nstderr:\n{stderr}")

    # Pad with 0.0 ms for any steady-phase collections below timer resolution
    # so sub-ms collections are never dropped from p50/p99/max.
    n_samples = max(gc_exact, len(pos_pauses))
    all_pauses = sorted([0.0] * (n_samples - len(pos_pauses)) + pos_pauses)

    kv = {}
    for tok in res_line.split()[1:]:
        k, v = tok.split("=", 1)
        kv[k] = float(v)
    kv["gc_events"] = float(n_samples)
    kv["p50_ms"] = quantile(all_pauses, 0.50)
    kv["p99_ms"] = quantile(all_pauses, 0.99)
    kv["max_ms"] = all_pauses[-1] if all_pauses else 0.0
    kv["wall_s"] = wall
    kv["rss_mib"] = rss_kib / 1024.0
    return kv, stderr


def summarize(runs):
    keys = ["live_mib", "build_s", "steady_s", "total_s", "gc_s", "gc_events", "p50_ms", "p99_ms", "max_ms", "rss_mib"]
    return {k: statistics.median([r[k] for r in runs]) for k in keys}


def fmt(label, m):
    return (
        f"{label}: live={m['live_mib']:.0f} MiB total={m['total_s']:.2f}s steady={m['steady_s']:.2f}s "
        f"gc={m['gc_s']:.3f}s events={int(m['gc_events'])} "
        f"p50={m['p50_ms']:.1f}ms p99={m['p99_ms']:.1f}ms max={m['max_ms']:.1f}ms "
        f"rss={m['rss_mib']:.0f} MiB"
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--robigo", default=os.path.join(ROOT, ".robigo/bin/robigo-rt-base"))
    ap.add_argument("--r-bin", default=DEFAULT_R)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--robigo-env", action="append", default=[])
    ap.add_argument("--no-r", action="store_true")
    ap.add_argument("--no-robigo", action="store_true")
    ap.add_argument("scripts", nargs="*", default=DEFAULT_SCRIPTS)
    args = ap.parse_args()

    base_env = {**os.environ, "R_DEFAULT_PACKAGES": "NULL", "LC_ALL": "C"}
    robigo_env = dict(base_env)
    for kv in args.robigo_env:
        k, v = kv.split("=", 1)
        robigo_env[k] = v

    for script in args.scripts:
        name = os.path.basename(script)
        print(f"\n=== {name} (runs={args.runs}) ===", flush=True)
        r_runs = []
        rt_runs = []
        for i in range(args.runs):
            if not args.no_r:
                kv, _ = run_one([args.r_bin, "--vanilla", script], base_env)
                r_runs.append(kv)
                print(f"  [run {i+1}] {fmt('GNU R    ', kv)}", flush=True)
            if not args.no_robigo:
                kv, _ = run_one([args.robigo, "--vanilla", script], robigo_env)
                rt_runs.append(kv)
                print(f"  [run {i+1}] {fmt('robigo-rt', kv)}", flush=True)
        if r_runs:
            print(f"  {fmt('MEDIAN GNU R    ', summarize(r_runs))}", flush=True)
        if rt_runs:
            print(f"  {fmt('MEDIAN robigo-rt', summarize(rt_runs))}", flush=True)


if __name__ == "__main__":
    main()
