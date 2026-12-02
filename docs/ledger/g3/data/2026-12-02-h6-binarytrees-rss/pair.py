#!/usr/bin/env python3
"""One session of H6's premise 2 (2026-12-02-h6-premise2-amendment.md):
each pair's binaries run interleaved, `--rounds` rounds of one run each, the
order alternating, every run scripts/rss.py's peak() (VmHWM at the exit
stop, ASLR off). Run it under `setarch -R`.

    pair.py --repo DIR --program FILE.R --out SESSION.json \
        --pair NAME A=BIN[,K=V...] B=BIN[,K=V...] [--pair ...] [--rounds 5]

The session is valid only if each binary's range is at most --max-range
percent of its median and /proc/vmstat's pswpin and pswpout did not move.
A binary whose smallest run is not rss.py's FLOOR_RATIO times /bin/true's
peak, measured the same way, stops the session (rss.floor_check()).
It records the load, MemAvailable, THP and each binary's ROBIGO_GC_STATS=1
heap peak beside the runs, and exits 1 for an invalid session."""
import argparse
import hashlib
import importlib.util
import json
import os
import re
import statistics
import subprocess
import sys
import time


def load_rss(repo):
    sys.path.insert(0, os.path.join(repo, "scripts"))
    spec = importlib.util.spec_from_file_location("rss", os.path.join(repo, "scripts", "rss.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def side(arg):
    """NAME=BIN[,K=V...] -> (name, bin, env)."""
    name, rest = arg.split("=", 1)
    parts = rest.split(",")
    return name, parts[0], dict(p.split("=", 1) for p in parts[1:])


def vmstat():
    out = {}
    with open("/proc/vmstat") as f:
        for ln in f:
            k, v = ln.split()
            if k in ("pswpin", "pswpout"):
                out[k] = int(v)
    return out


def meminfo(key):
    with open("/proc/meminfo") as f:
        for ln in f:
            if ln.startswith(key + ":"):
                return int(ln.split()[1])


def thp():
    base = "/sys/kernel/mm/transparent_hugepage"
    out = {}
    for k in ("enabled", "defrag"):
        try:
            with open(os.path.join(base, k)) as f:
                out[k] = f.read().strip()
        except OSError:
            out[k] = None
    return out


def state():
    with open("/proc/loadavg") as f:
        load = f.read().split()[:3]
    return {"time": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "loadavg": load,
            "mem_available_kib": meminfo("MemAvailable"), **vmstat()}


def ident(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    # (CI's image has no `file`: then no build ID, and the sha256 names it)
    try:
        p = subprocess.run(["file", "-L", path], capture_output=True, text=True)
    except FileNotFoundError:
        return {"sha256": h.hexdigest(), "build_id": None}
    m = re.search(r"BuildID\[\w+\]=([0-9a-f]+)", p.stdout)
    return {"sha256": h.hexdigest(), "build_id": m.group(1) if m else None}


GC_PEAK = re.compile(r"^robigo gc: peak bytes in use.*$", re.M)


def heap_peak(binary, env, program):
    p = subprocess.run([binary, "--vanilla", program], env=dict(env, ROBIGO_GC_STATS="1"),
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    m = GC_PEAK.search(p.stderr)
    return {"status": p.returncode, "peak_line": m.group(0) if m else None,
            "stats": [ln for ln in p.stderr.splitlines() if ln.startswith("robigo gc")]}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", required=True, help="the checkout whose scripts/rss.py measures")
    ap.add_argument("--program", required=True)
    ap.add_argument("--pair", nargs=3, action="append", required=True, metavar=("NAME", "A", "B"))
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--max-range", type=float, default=0.5, help="percent of the median")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    rss = load_rss(a.repo)
    base = dict(os.environ, **rss.BASE_ENV, R_DEFAULT_PACKAGES="NULL")
    with open("/proc/self/personality") if os.path.exists("/proc/self/personality") else open(os.devnull) as f:
        personality = f.read().strip() or None
    doc = {"program": a.program, "rounds": a.rounds, "max_range_pct": a.max_range, "thp": thp(),
           "personality": personality, "floor_kib": rss.floor_kib(base), "start": state(), "pairs": {}}
    valid = True
    for name, sa, sb in a.pair:
        sides = [side(sa), side(sb)]
        runs = {s[0]: [] for s in sides}
        for r in range(a.rounds):
            order = sides if r % 2 == 0 else sides[::-1]
            for label, binary, extra in order:
                k, status, _ = rss.peak([binary, "--vanilla", a.program], dict(base, **extra))
                if status:
                    raise SystemExit(f"{label} ({binary}) exited {status}")
                runs[label].append(k)
        pair = {}
        for label, binary, extra in sides:
            ks = runs[label]
            rss.floor_check(doc["floor_kib"], f"{name} {label} ({binary})", {"min_kib": min(ks)})
            med = statistics.median(ks)
            rng = max(ks) - min(ks)
            ok = rng <= med * a.max_range / 100
            valid &= ok
            pair[label] = {"binary": binary, "env": extra, **ident(binary), "runs_kib": ks, "median_kib": med,
                           "range_kib": rng, "range_pct": round(100 * rng / med, 3), "range_ok": ok,
                           "heap": heap_peak(binary, dict(base, **extra), a.program)}
        la, lb = sides[0][0], sides[1][0]
        diff = pair[lb]["median_kib"] - pair[la]["median_kib"]
        pair["diff_kib"] = diff
        pair["diff_pct"] = round(100 * diff / pair[la]["median_kib"], 3)
        pair["inside_spread"] = abs(diff) <= max(pair[la]["range_kib"], pair[lb]["range_kib"])
        doc["pairs"][name] = pair
        for label in (la, lb):
            p = pair[label]
            print(f"{name} {label}: median {p['median_kib']:,} KiB, range {p['range_kib']:,} ({p['range_pct']}%), "
                  f"runs {p['runs_kib']}; heap: {p['heap']['peak_line']}")
        print(f"{name}: {lb} - {la} = {diff:+,} KiB ({pair['diff_pct']:+}%), inside spread: {pair['inside_spread']}")
    doc["end"] = state()
    swapped = any(doc["end"][k] != doc["start"][k] for k in ("pswpin", "pswpout"))
    valid &= not swapped
    doc["swap_moved"] = swapped
    doc["valid"] = valid
    with open(a.out, "w") as f:
        json.dump(doc, f, indent=1)
    print(f"floor {doc['floor_kib']} KiB; load {doc['start']['loadavg']} -> {doc['end']['loadavg']}; "
          f"MemAvailable {doc['start']['mem_available_kib']:,} KiB; THP {doc['thp']}; swap moved: {swapped}; "
          f"valid: {valid}")
    return 0 if valid else 1


if __name__ == "__main__":
    sys.exit(main())
