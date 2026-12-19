#!/usr/bin/env python3
"""Heap images as damaged input (G6 stage 1, crates/robigo-heap/src/image).

Writes one image with robigo-heap's `heap_image` example (a synthetic heap
after the freeze), checks that it loads, then damages copies of it and loads
each in a process of its own. The damage is to the parts a load checks before
it maps anything: the header and the tables (bit flips, overwritten bytes),
or the file's length (a cut end, bytes appended). Every damaged image must be
a miss with a reason (exit 3, "miss: <reason>"), never a load (exit 0), a
signal, a panic or a hang. The keyed checksum over the header and tables is
what makes every such change a miss.

--rehash-runs N damages the tables and then recomputes the checksum with the
key: forgery, not damage. A forged image carries no guarantee about the
heap it makes (the body is never checksummed, by design: the trust section
of docs/namespace-snapshot.md), so these runs drive only the tables' own
checks (`heap_image check`: header, checksum, tables, no mapping): each must
end as a miss or an accepted table, never as a crash or a hang.

    scripts/heap-image-mutate.py [--tool BIN] [--runs N] [--rehash-runs N] [--seed S] [--objects N]

Without --tool the example is built (`cargo build --profile quick`). The
output is the count of runs by outcome, and the misses by reason.
"""

import argparse
import collections
import json
import os
import random
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# a load of the small image takes milliseconds; one past this is a hang
LIMIT = 30
HEADER_LEN = 256


def build_tool():
    """The heap_image example, built in the quick profile; its path."""
    out = subprocess.run(
        ["cargo", "build", "--profile", "quick", "--locked", "-p", "robigo-heap", "--example", "heap_image",
         "--message-format=json"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout.decode()
    for line in out.splitlines():
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m.get("target", {}).get("name") == "heap_image" \
                and m.get("executable"):
            return m["executable"]
    sys.exit("heap-image-mutate: cargo built no heap_image example")


def checked_ranges(data):
    """The header's and the tables' byte ranges, from the header (its
    tables_off and tables_len words, format.rs's offsets 72 and 80,
    format::off; main() checks them against `heap_image ranges`)."""
    off = int.from_bytes(data[72:80], "little")
    n = int.from_bytes(data[80:88], "little")
    return (0, HEADER_LEN), (off, off + n)


def mutate(data, rng, region=None):
    """One damage of `data`: a bit flip or overwritten bytes inside the
    header or the tables (or `region`), a cut end, or bytes appended.
    Returns (bytes, kind, offset)."""
    b = bytearray(data)
    kind = rng.choice(["flip", "flip", "flip", "bytes", "cut", "append"]) if region is None else \
        rng.choice(["flip", "flip", "bytes"])
    if kind == "cut":
        at = rng.randrange(len(b))
        return bytes(b[:at]), kind, at
    if kind == "append":
        return bytes(b) + bytes(rng.randrange(256) for _ in range(rng.randrange(1, 4097))), kind, len(b)
    lo, hi = region or rng.choice(checked_ranges(data))
    at = rng.randrange(lo, hi)
    if kind == "flip":
        b[at] ^= 1 << rng.randrange(8)
    else:
        for j in range(at, min(hi, at + rng.randrange(1, 9))):
            b[j] = (b[j] + rng.randrange(1, 256)) % 256
    return bytes(b), kind, at


def run(cmd):
    """(status, stdout+stderr): status is the exit code, a negative one for
    a signal, or "hang"."""
    try:
        p = subprocess.run(cmd, capture_output=True, timeout=LIMIT)
    except subprocess.TimeoutExpired:
        return "hang", ""
    return p.returncode, (p.stdout + p.stderr).decode(errors="replace")


def judge(status, out, forged=False):
    """A run's outcome: "miss" (exit 3 with a reason), "load" (exit 0), or
    a failure ("signal", "panic", "hang", "exit N"). A forged image's
    check may also pass ("accepted")."""
    if status == "hang":
        return "hang"
    if status == 3 and out.startswith("miss: "):
        return "miss"
    if status == 0:
        return "accepted" if forged else "load"
    if status < 0:
        return "signal"
    if "panicked" in out:
        return "panic"
    return f"exit {status}"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--tool", help="the heap_image example (default: build it)")
    ap.add_argument("--runs", type=int, default=200)
    ap.add_argument("--rehash-runs", type=int, default=100)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--objects", type=int, default=20_000)
    a = ap.parse_args()
    tool = a.tool or build_tool()
    rng = random.Random(a.seed)
    with tempfile.TemporaryDirectory(prefix="heap-image-mutate-") as d:
        img = os.path.join(d, "image")
        status, out = run([tool, "write", img, "--objects", str(a.objects)])
        if status != 0:
            sys.exit(f"heap-image-mutate: write failed ({judge(status, out)}):\n{out[-2000:]}")
        status, out = run([tool, "load", img])
        if status != 0 or not out.startswith("hit: "):
            sys.exit(f"heap-image-mutate: the undamaged image does not load ({status}):\n{out[-2000:]}")
        data = open(img, "rb").read()
        # this script's header offsets against format.rs's (their one
        # definition, format::off), read by the tool
        status, out = run([tool, "ranges", img])
        (h0, h1), (t0, t1) = checked_ranges(data)
        if status != 0 or out.split() != [str(h1), str(t0), str(t1 - t0)]:
            sys.exit(f"heap-image-mutate: the header's table words are not at offsets 72 and 80 "
                     f"(heap_image ranges: {judge(status, out)}, {out.strip()!r}; here {h1} {t0} {t1 - t0})")
        bad = os.path.join(d, "bad")
        outcomes, reasons, failures = collections.Counter(), collections.Counter(), []
        for i in range(a.runs):
            b, kind, at = mutate(data, rng)
            with open(bad, "wb") as f:
                f.write(b)
            status, out = run([tool, "load", bad])
            o = judge(status, out)
            outcomes[o] += 1
            if o == "miss":
                reasons[out.splitlines()[0].removeprefix("miss: ").split(":")[0].split(" (")[0]] += 1
            else:
                failures.append(f"run {i}: {kind} at {at}: {o}: {out[-600:]}")
        tables = checked_ranges(data)[1]
        for i in range(a.rehash_runs):
            b, kind, at = mutate(data, rng, region=tables)
            with open(bad, "wb") as f:
                f.write(b)
            status, out = run([tool, "reseal", bad])
            if status != 0:
                o = "reseal " + judge(status, out)
                outcomes["forged " + o] += 1
                failures.append(f"rehash run {i}: {kind} at {at}: {o}: {out[-600:]}")
                continue
            status, out = run([tool, "check", bad])
            o = judge(status, out, forged=True)
            outcomes["forged " + o] += 1
            if o not in ("miss", "accepted"):
                failures.append(f"rehash run {i}: {kind} at {at}: {o}: {out[-600:]}")
    print(f"heap-image-mutate: seed {a.seed}: " + ", ".join(f"{k} {v}" for k, v in sorted(outcomes.items())))
    for r, n in reasons.most_common():
        print(f"  miss {n:5}  {r}")
    if failures:
        for f in failures[:20]:
            print("FAIL " + f)
        sys.exit(f"heap-image-mutate: {len(failures)} of {a.runs + a.rehash_runs} runs failed")


if __name__ == "__main__":
    main()
