#!/usr/bin/env python3
"""Supporting measurement for H6's premise 2, after Sol's round 1 on its PR:
where a configuration's resident pages are, read at the exit stop where
scripts/rss.py reads VmHWM (rt-startup.py's memory(), no system-call stops,
ASLR off as rss.py runs it), the binary's cached pages first evicted with
POSIX_FADV_DONTNEED (--no-evict keeps them). rss.py itself does not evict
(Sol's round 2: the hint leaves pages another process maps, and on overlayfs
unsynced ones); here nothing else mapped the binaries.
Each mapping of /proc/PID/smaps is split into
its anonymous pages and its file pages, the file pages grouped as the
binary's own, the R_HOME trees' (a path under `.robigo/` or the rsrc), shared
libraries and other files. /proc/PID/status' VmRSS beside VmHWM says how far
the exit stop is from the peak: where they are equal, the split at the exit
is the split at the peak. Where the heap is unmapped before the exit, the
exit split still bounds the peak's file pages of mappings that stay mapped
(the binary, the libraries): without memory pressure their pages are not
reclaimed, so they hold at least as many pages at the exit as at the peak.

With --stops, the runs instead stop at every system call (as
rt-startup.py's anonymous peak does) and the split is also read at the stop
with the highest VmRSS: the split at that run's own peak, which is within
the pages touched between two system calls of the true peak. System-call
stops change the total, so these runs' VmHWM is recorded beside it and is
not rss.py's.

    exitmaps.py [--stops] --repo DIR --program FILE.R --out OUT.json NAME=BIN[,K=V...] ...

Run it under `setarch -R`."""
import argparse
import json
import os
import sys


def groups(pid, exe):
    """KiB resident per group at this moment, from /proc/PID/smaps."""
    out = {"anon": 0, "file:binary": 0, "file:trees": 0, "file:libs": 0, "file:other": 0}
    path, rss, anon = None, 0, 0

    def flush():
        if path is None:
            return
        out["anon"] += anon
        f = rss - anon
        if not f:
            return
        if path == exe:
            out["file:binary"] += f
        elif "/.robigo/" in path or "/rsrc/" in path or "/rt-home" in path:
            out["file:trees"] += f
        elif ".so" in os.path.basename(path):
            out["file:libs"] += f
        else:
            out["file:other"] += f
    with open(f"/proc/{pid}/smaps") as fh:
        for ln in fh:
            parts = ln.split()
            if "-" in parts[0] and len(parts) >= 5 and not parts[0].endswith(":"):
                flush()
                path = parts[5] if len(parts) > 5 and parts[5].startswith("/") else None
                path = path or ""  # anonymous: only its Anonymous pages count
                rss, anon = 0, 0
            elif parts[0] == "Rss:":
                rss = int(parts[1])
            elif parts[0] == "Anonymous:":
                anon = int(parts[1])
    flush()
    return out


def evict(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    finally:
        os.close(fd)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--program", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--no-evict", action="store_true", help="keep the binary's cached pages as they are")
    ap.add_argument("--stops", action="store_true", help="also split the peak at the highest system-call stop")
    ap.add_argument("configs", nargs="+")
    a = ap.parse_args()
    sys.path.insert(0, os.path.join(a.repo, "scripts"))
    import perf  # noqa: E402
    su = perf.rt_startup()
    status_kib = su.status_kib
    seen = []

    def at_exit(pid):
        st = status_kib(pid)
        exe = os.path.realpath(f"/proc/{pid}/exe")
        seen.append({"status": {k: st[k] for k in ("VmHWM", "VmRSS", "RssAnon", "RssFile", "RssShmem") if k in st},
                     "groups": groups(pid, exe)})
        return st
    su.status_kib = at_exit  # memory() calls it once, at the leader's exit stop
    anon_kib = su.anon_kib
    top = {}

    def at_stop(tid):
        # memory() reads each stopped thread's anonymous memory here (with
        # system-call stops): the split is read when VmRSS is a new high
        k = anon_kib(tid)
        rss = status_kib(tid).get("VmRSS", 0)
        if rss > top.get("VmRSS", 0):
            top.clear()
            top.update(VmRSS=rss, groups=groups(tid, os.path.realpath(f"/proc/{tid}/exe")))
        return k
    su.anon_kib = at_stop
    base = dict(os.environ, **perf.BASE_ENV, R_DEFAULT_PACKAGES="NULL")
    doc = {}
    for c in a.configs:
        name, rest = c.split("=", 1)
        parts = rest.split(",")
        env = dict(base, **dict(p.split("=", 1) for p in parts[1:]))
        runs = []
        for _ in range(a.runs):
            seen.clear()
            top.clear()
            if not a.no_evict:
                evict(parts[0])
            anon, hwm, status, _, _ = su.memory([parts[0], "--vanilla", a.program], env, syscalls=a.stops)
            if status or len(seen) != 1:
                raise SystemExit(f"{name} exited {status} ({len(seen)} exit reads)")
            runs.append({"hwm_kib": hwm, **seen[0], **({"anon_peak_kib": anon, "at_top": dict(top)} if a.stops else {})})
        doc[name] = runs
        r = runs[-1]
        print(f"{name}: VmHWM {[x['hwm_kib'] for x in runs]}; last run at exit: {r['status']}; {r['groups']}"
              + (f"; at the highest stop: {r['at_top']}" if a.stops else ""))
    with open(a.out, "w") as f:
        json.dump({"stops": a.stops, "runs": doc}, f, indent=1)


if __name__ == "__main__":
    main()
