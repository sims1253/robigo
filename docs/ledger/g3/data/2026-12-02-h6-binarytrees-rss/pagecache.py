#!/usr/bin/env python3
"""Supporting measurement for H6's premise 2, after Sol's round 1: one
binary's peak RSS (M1's loader, binarytrees) after its cached pages are
evicted and then filled in one of four ways. Run from the checkout:

    pagecache.py BIN"""
import hashlib
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def evict(b):
    fd = os.open(b, os.O_RDONLY)
    try:
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    finally:
        os.close(fd)


def sha(b):
    # as pair.py's ident() reads it
    h = hashlib.sha256()
    with open(b, "rb") as f:
        for c in iter(lambda: f.read(1 << 16), b""):
            h.update(c)


def cat(b):
    subprocess.run(["cat", b], stdout=subprocess.DEVNULL, check=True)


def run(b):
    # --no-evict: the run sees the cache as the fill left it
    p = subprocess.run(["setarch", "-R", sys.executable, os.path.join(HERE, "exitmaps.py"), "--runs", "1",
                        "--no-evict", "--repo", ".", "--program", "benchmarks/suite/binarytrees.R",
                        "--out", os.devnull, f"x={b},ROBIGO_RT_BOOT=m1"], capture_output=True, text=True, check=True)
    return p.stdout.strip()


def main():
    b = sys.argv[1]
    fills = [("evicted: the exec's own faults", None), ("read in 64 KiB chunks (sha256)", sha),
             ("read with cat", cat), ("evicted again", None)]
    for name, fill in fills:
        evict(b)
        if fill:
            fill(b)
        print(f"{name}: {run(b)}", flush=True)


if __name__ == "__main__":
    main()
