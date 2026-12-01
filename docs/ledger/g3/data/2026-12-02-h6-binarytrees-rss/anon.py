#!/usr/bin/env python3
"""Supporting measurement for H6's premise 2 (not part of the amended rule):
each configuration's peak anonymous memory (rt-startup.py's memory() with
system-call stops) beside its VmHWM, three runs each, so a VmHWM difference
can be split into anonymous memory (heap, boot) and file pages (the binary).

    anon.py --repo DIR --program FILE.R --out OUT.json NAME=BIN[,K=V...] ..."""
import argparse
import json
import os
import sys

ap = argparse.ArgumentParser()
ap.add_argument("--repo", required=True)
ap.add_argument("--program", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--runs", type=int, default=3)
ap.add_argument("configs", nargs="+")
a = ap.parse_args()
sys.path.insert(0, os.path.join(a.repo, "scripts"))
import perf  # noqa: E402

su = perf.rt_startup()
base = dict(os.environ, **perf.BASE_ENV, R_DEFAULT_PACKAGES="NULL")
doc = {}
for c in a.configs:
    name, rest = c.split("=", 1)
    parts = rest.split(",")
    env = dict(base, **dict(p.split("=", 1) for p in parts[1:]))
    runs = []
    for _ in range(a.runs):
        anon, hwm, status, _, _ = su.memory([parts[0], "--vanilla", a.program], env, syscalls=True)
        if status:
            raise SystemExit(f"{name} exited {status}")
        runs.append({"anon_kib": anon, "hwm_kib": hwm})
    doc[name] = runs
    print(f"{name}: anon peak {[r['anon_kib'] for r in runs]} KiB, VmHWM (with stops) {[r['hwm_kib'] for r in runs]} KiB")
with open(a.out, "w") as f:
    json.dump(doc, f, indent=1)
