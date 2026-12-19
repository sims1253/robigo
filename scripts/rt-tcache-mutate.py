#!/usr/bin/env python3
"""The translation cache as untrusted input (C1, crates/robigo-rt/src/tcache.rs).

Copies this checkout's rdb tree and its cache (.robigo/rt-home-db and
.robigo/rt-home-db-cache) into a scratch checkout, corrupts one package's
cache file at random positions (bit flips, overwritten bytes, a cut end), and
starts robigo-rt from the copied tree (ROBIGO_RT_CHECKOUT, which points the
binary at a checkout's whole tree: the cache is read only beside R_HOME). Every start must end as a start ends: by exit
status 0 or 1 (an R error), never by a signal or a Rust panic. Damage, which
breaks an entry's keyed checksum, makes that entry a miss: it is translated as
with no cache. A start that does not end in START_LIMIT (30 s) counts as failed
too. --rehash fixes the checksum after damaging an entry, which is forgery,
not damage: a forged entry must meet the same contract as damage (exit
status 0 or 1, never a signal or a Rust panic; #976's verifier adds
that guarantee), so a crash or a panic fails the gate too; only a hang
is reported, not failed. The script's own output is the count of starts by
outcome.

A package other than base and compiler is damaged under a start that also
uses it (PKG_USE). --pkg installed damages an installed package's cache
instead: a small package with R code (INSTALLED_PKG) is installed into a
scratch library with the binary (`CMD INSTALL`, whose lazy-load step writes
its cache, `<lib>/<pkg>/R/.<pkg>.rtc`), and each start loads and runs it.

    scripts/rt-tcache-mutate.py --robigo-rt BIN [--runs N] [--seed S] [--pkg base [--pkg compiler] [--pkg installed]] [--swap-runs N]
"""

import argparse
import os
import random
import re
import resource
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# Every start's address space is capped, by this script for each start it
# makes (not left to the caller): mutated input that makes robigo-rt
# allocate without end (a forged entry, or hostile byte code: #976's seed
# 300014 grew by 0.8 GB a second) then ends in an R allocation error, not
# in the shared machine's OOM killer. robigo-rt starts in well under 1 GB.
MEM_CAP = 2 << 30
# A start's limit: a start takes a fraction of a second, so one past this is
# a hang. In the damage modes the first hang ends the run with its report,
# so the script reports well before rt-ci's job could be stopped (the step
# has no limit of its own below the job's).
START_LIMIT = 30


def cap_memory():
    resource.setrlimit(resource.RLIMIT_AS, (MEM_CAP, MEM_CAP))


def start(cmd, home, env, limit=START_LIMIT):
    """One robigo-rt start under the memory cap, its output captured; a
    start that does not end in `limit` seconds raises TimeoutExpired."""
    return subprocess.run(cmd, cwd=home, env=env, capture_output=True, timeout=limit, preexec_fn=cap_memory)


def check_cap(cmd, home, env):
    """Fail unless the cap is in force: an allocation of more than it must
    be an R error."""
    p = start(cmd[:2] + ["-e", f"x <- numeric({2 * MEM_CAP // 8})"], home, dict(env, ROBIGO_TRANSLATION_CACHE="0"))
    if p.returncode != 1 or b"cannot allocate" not in p.stderr:
        sys.exit(f"rt-tcache-mutate: the memory cap is not in force (exit {p.returncode}): "
                 f"{p.stderr.decode(errors='replace')[-300:]}")

# a start that runs translated base code: closures, promises, a JIT compile
SCRIPT = """
f <- function(x, y = x * 2) { s <- 0; for (i in seq_len(x)) s <- s + i * y; s }
print(f(10)); print(f(3, 1))
print(paste0("a", 1:3, collapse = "+"))
print(sapply(list(1:3, 4:6), function(v) sum(v^2)))
g <- compiler::cmpfun(function(a) if (a > 1) a else -a)
print(g(-2))
print(tryCatch(stop("boom"), error = function(e) conditionMessage(e)))
"""


# what a start adds to SCRIPT when it damages one of these packages' cache:
# the package loaded and some of its closures run (any other package is
# loaded only)
PKG_USE = {
    "stats4": """suppressPackageStartupMessages(library(stats4))
x <- c(2.1, 3.3, 1.9, 2.8)
fit <- mle(function(m = 1) -sum(stats::dnorm(x, m, log = TRUE)), method = "BFGS")
print(round(coef(fit), 4)); print(round(vcov(fit), 4))
""",
    "splines": """print(round(splines::bs(1:5, df = 3)[2, ], 4))
print(round(predict(splines::interpSpline(1:6, c(1, 4, 2, 5, 3, 6)), 2.5)$y, 4))
""",
    "parallel": """print(parallel::splitIndices(10, 3))
""",
    "tools": """print(tools::file_ext(c("a.R", "b.tar.gz"))); print(tools::toTitleCase("a tale of two cities"))
""",
}

# --pkg installed: the package installed into the scratch library (its R
# code byte-compiled at the install, as R CMD INSTALL does), and its use
INSTALLED_PKG = "rtcmut"
INSTALLED_FILES = {
    "DESCRIPTION": """Package: rtcmut
Version: 0.1
Title: Translation Cache Mutation Target
Description: Closures for scripts/rt-tcache-mutate.py's installed-package runs.
License: GPL-2
Author: robigo
Maintainer: robigo <robigo@example.invalid>
""",
    "NAMESPACE": "export(acc, compose, counter)\n",
    "R/f.R": """acc <- function(x, f = function(v) v * 2) {
    s <- 0
    for (v in x) s <- s + f(v)
    s
}
compose <- function(...) {
    fs <- list(...)
    function(x) Reduce(function(a, g) g(a), fs, x)
}
counter <- function() {
    n <- 0L
    list(inc = function(by = 1L) { n <<- n + by; invisible(n) }, get = function() n)
}
""",
}
INSTALLED_USE = """suppressPackageStartupMessages(library(rtcmut))
print(acc(1:10)); print(acc(c(1, 4), function(v) v^2))
h <- compose(function(x) x + 1, sqrt, function(x) round(x, 3)); print(h(8))
k <- counter(); k$inc(); k$inc(5L); print(k$get())
"""


def install_package(binary, tmp, home, env):
    """INSTALLED_PKG installed into `tmp`/lib with `binary`; the path of the
    cache its install wrote (exits if it wrote none)."""
    src = os.path.join(tmp, "src", INSTALLED_PKG)
    for name, text in INSTALLED_FILES.items():
        os.makedirs(os.path.dirname(os.path.join(src, name)), exist_ok=True)
        with open(os.path.join(src, name), "w") as f:
            f.write(text)
    lib = os.path.join(tmp, "lib")
    os.makedirs(lib, exist_ok=True)
    # (an install: R CMD INSTALL's own R sessions, so a longer limit)
    p = start([binary, "CMD", "INSTALL", f"--library={lib}", src], home, env, limit=600)
    cache = os.path.join(lib, INSTALLED_PKG, "R", f".{INSTALLED_PKG}.rtc")
    if p.returncode != 0 or not os.path.isfile(cache):
        sys.exit(f"rt-tcache-mutate: installing {INSTALLED_PKG} wrote no {cache} (exit {p.returncode}): "
                 f"{(p.stdout + p.stderr).decode(errors='replace')[-600:]}")
    return lib, cache


def mutate(data, rng):
    """One corruption of `data` (bytes): a bit flip, a few overwritten
    bytes, or a cut end."""
    b = bytearray(data)
    kind = rng.choice(["flip", "flip", "bytes", "cut"])
    if kind == "flip":
        i = rng.randrange(len(b))
        b[i] ^= 1 << rng.randrange(8)
    elif kind == "bytes":
        i = rng.randrange(len(b))
        for j in range(i, min(len(b), i + rng.randrange(1, 9))):
            b[j] = rng.randrange(256)
    else:
        b = b[: rng.randrange(len(b))]
    return bytes(b), kind


MASK = (1 << 64) - 1


def checksum(b):
    """format.rs's `checksum`: a 64-bit multiply-rotate hash (a row's is over its
    key, the row's first 20 bytes, then the entry's data: `keyed_checksum`)."""
    k = 0x9E3779B97F4A7C15
    h = (len(b) * k) & MASK
    n = len(b) // 8 * 8
    for i in range(0, n, 8):
        h = ((h ^ int.from_bytes(b[i:i + 8], "little")) * k) & MASK
        h = ((h << 29) | (h >> 35)) & MASK
    h = ((h ^ int.from_bytes(b[n:].ljust(8, b"\0"), "little")) * k) & MASK
    return h ^ (h >> 32)


def rows(data):
    """The entry table: per entry (row offset, data offset, data length)."""
    at = 8
    at += 1 + data[at]
    at += 4 + int.from_bytes(data[at:at + 4], "little")
    n = int.from_bytes(data[at:at + 4], "little")
    at += 4
    out = []
    for i in range(n):
        r = at + i * 36
        out.append((r, int.from_bytes(data[r + 20:r + 24], "little"), int.from_bytes(data[r + 24:r + 28], "little")))
    return out


def mutate_rehashed(data, table, rng):
    """One entry's data damaged, its checksum made to match again: the
    entry is then decoded and checked, as hostile input would be."""
    b = bytearray(data)
    r, at, n = rng.choice(table)
    kind = rng.choice(["flip", "flip", "bytes"])
    if kind == "flip":
        i = at + rng.randrange(n)
        b[i] ^= 1 << rng.randrange(8)
    else:
        i = at + rng.randrange(n)
        for j in range(i, min(at + n, i + rng.randrange(1, 9))):
            b[j] = rng.randrange(256)
    b[r + 28:r + 36] = checksum(bytes(b[r:r + 20]) + bytes(b[at:at + n])).to_bytes(8, "little")
    return bytes(b), kind + " rehashed"


def parse_stale_count(err):
    """Return the integer `stale record N` from the last `translation cache:`
    stats line in `err`, or None if the stats line or field is absent or malformed."""
    lines = [l for l in err.splitlines() if l.startswith("translation cache: hit ")]
    if not lines:
        return None
    for field in lines[-1].split(", "):
        m = re.fullmatch(r"stale record (\d+)", field)
        if m:
            return int(m.group(1))
    return None


def non_negative_int(value):
    n = int(value)
    if n < 0:
        raise argparse.ArgumentTypeError(f"must be >= 0, got {n}")
    return n


def swap_runs(runs, seed, tree, tmp, home, env, cmd, ref):
    """--swap / --swap-runs: swap two records of equal stored length that both
    have entries, start each swapped database both with the cache and without
    it (each with its own fresh HOME and isolated R_HOME checkout so
    filesystem writes do not leak between them, requiring identical exit status
    and stdout), require at least one start to report a stale-record miss, and
    verify the unswapped tree still matches the reference output afterward
    (#1116)."""
    rdb = os.path.join(tmp, ".robigo", "rt-home-db", "library", "base", "R", "base.rdb")
    keys = start(cmd[:2] + ["-e", 'k <- readRDS(file.path(R.home(), "library/base/R/base.rdx"))$variables; '
                            'for (x in k) cat(x[1], x[2], "\\n")'],
                 home, dict(env, ROBIGO_TRANSLATION_CACHE="0"))
    if keys.returncode != 0:
        sys.exit(f"rt-tcache-mutate: listing base.rdb's records failed (exit {keys.returncode}): "
                 f"{keys.stderr.decode(errors='replace')[-300:]}")
    recs = sorted({tuple(map(int, l.split())) for l in keys.stdout.decode().splitlines() if l.strip()})
    cache = open(os.path.join(tmp, ".robigo", "rt-home-db-cache", "base.rtc"), "rb").read()
    keyed = {int.from_bytes(cache[r:r + 8], "little") for r, _, _ in rows(cache)}
    by_len = {}
    for off, n in recs:
        if off in keyed:
            by_len.setdefault(n, []).append(off)
    pairs = [(v[i], v[j], n) for n, v in by_len.items() for i in range(len(v)) for j in range(i + 1, len(v))]
    if not pairs:
        sys.exit("rt-tcache-mutate: no two keyed records of equal length to swap")
    # Dedicated RNG stream shuffled once so --swap and --swap-runs replay
    # identically for the same --seed and never repeat a pair.
    swap_rng = random.Random(seed)
    swap_rng.shuffle(pairs)
    chosen = pairs[:runs]
    # Snapshot the untouched tree inside `tmp` once so each uncached control
    # starts from an identical, writable copy of the pristine database tree.
    pristine_db = os.path.join(tmp, "pristine-rt-home-db")
    shutil.copytree(tree, pristine_db, symlinks=True)
    orig = open(rdb, "rb").read()
    outcomes = {"stale": 0, "clean": 0, "no stats": 0, "mismatch": 0, "crashed": 0}
    bad = []
    samples = []
    try:
        for k, (x, y, n) in enumerate(chosen):
            b = bytearray(orig)
            b[x:x + n], b[y:y + n] = orig[y:y + n], orig[x:x + n]
            swapped = bytes(b)
            open(rdb, "wb").write(swapped)
            with (
                tempfile.TemporaryDirectory(dir=tmp, prefix=f"swap-c-{k}-") as h_cached,
                tempfile.TemporaryDirectory(dir=tmp, prefix=f"swap-u-{k}-") as u_root,
            ):
                # Give the uncached control its own writable R_HOME copy (not
                # hardlinked, so in-place writes cannot mutate `pristine_db`
                # across draws) and its own HOME.
                u_db = os.path.join(u_root, ".robigo", "rt-home-db")
                shutil.copytree(pristine_db, u_db, symlinks=True)
                u_rdb = os.path.join(u_db, "library", "base", "R", "base.rdb")
                open(u_rdb, "wb").write(swapped)
                h_uncached = os.path.join(u_root, "home")
                os.mkdir(h_uncached)
                try:
                    p = start(cmd, h_cached, dict(env, HOME=h_cached, ROBIGO_TRANSLATION_CACHE_STATS="1"))
                    p_nocache = start(
                        cmd,
                        h_uncached,
                        dict(env, HOME=h_uncached, ROBIGO_RT_CHECKOUT=u_root, ROBIGO_TRANSLATION_CACHE="0"),
                    )
                except subprocess.TimeoutExpired:
                    outcomes["crashed"] += 1
                    bad.append((k, f"swap ({x}, {y}, len {n}): a hang ({START_LIMIT} s)"))
                    break
            err = p.stderr.decode(errors="replace")
            if len(samples) < 5:
                samples.append((k, x, y, n, p.returncode, err[-200:]))
            if p.returncode < 0 or p.returncode > 1 or "panicked" in err:
                outcomes["crashed"] += 1
                bad.append((k, f"swap ({x}, {y}, len {n}): exit {p.returncode}: {err[-300:]}"))
                continue
            if p.returncode != p_nocache.returncode or p.stdout != p_nocache.stdout:
                outcomes["mismatch"] += 1
                detail = (
                    f"exit {p.returncode} != uncached exit {p_nocache.returncode}"
                    if p.returncode != p_nocache.returncode
                    else f"stdout differed (exit {p.returncode}): "
                         f"cached={p.stdout[:120]!r} vs uncached={p_nocache.stdout[:120]!r}"
                )
                bad.append((k, f"swap ({x}, {y}, len {n}): {detail}; stderr: {err[-200:]}"))
                continue
            stale = parse_stale_count(err)
            if stale is None:
                outcomes["no stats"] += 1
            elif stale > 0:
                outcomes["stale"] += 1
            else:
                outcomes["clean"] += 1
    finally:
        open(rdb, "wb").write(orig)

    # Verify no swapped start damaged the scratch tree copy (e.g. file.exists/file.remove swap).
    try:
        after = start(cmd, home, env)
    except subprocess.TimeoutExpired:
        bad.append((-1, f"post-swap unswapped check timed out ({START_LIMIT} s)"))
    else:
        if after.returncode != 0 or after.stdout != ref.stdout:
            bad.append((-1, f"post-swap unswapped check failed (exit {after.returncode}): "
                            f"stdout={after.stdout[:120]!r}, stderr={after.stderr.decode(errors='replace')[-200:]!r}"))

    summary = ", ".join(f"{k} {v}" for k, v in outcomes.items())
    print(f"rt-tcache-mutate: {len(chosen)} starts with two records of base.rdb swapped "
          f"({len(pairs)} pairs, seed {seed}): {summary}")
    for k, why in bad[:5]:
        print(f"  run {k}: {why}")
    if not bad and outcomes["stale"] == 0:
        print("  no start saw a stale record: the swap reached no record a start fetches (raise --runs)")
    if bad or outcomes["stale"] == 0:
        for k, x, y, n, rc, tail in samples:
            print(f"  sample {k} ({x}, {y}, len {n}, exit {rc}): {tail!r}")
    return 1 if bad or outcomes["stale"] == 0 else 0


def refused_entry(tmp, home, env, cmd, ref):
    """One entry made to pass every check of the file but the verifier's
    (its register count 0, its keyed checksum fixed up): an ordinary start
    must give the same output with nothing on stderr, and the stats must
    count the refusal (tcache::refused: a miss, reported only where hits
    are compared). The entry is the one a start reads first (the writer
    lays a start's own first); the file is put back after."""
    cache = os.path.join(tmp, ".robigo", "rt-home-db-cache", "base.rtc")
    with open(cache, "rb") as f:
        data = f.read()
    r, at, n = min(rows(data), key=lambda row: row[1])
    b = bytearray(data)
    # the entry's data: its source (8 bytes), then its register count (u16)
    b[at + 8:at + 10] = (0).to_bytes(2, "little")
    b[r + 28:r + 36] = checksum(bytes(b[r:r + 20]) + bytes(b[at:at + n])).to_bytes(8, "little")
    try:
        with open(cache, "wb") as f:
            f.write(bytes(b))
        p = start(cmd, home, env)
        if p.returncode != 0 or p.stdout != ref.stdout or p.stderr:
            print(f"rt-tcache-mutate: a refused entry: exit {p.returncode}, stderr {p.stderr.decode(errors='replace')[-300:]!r}")
            return 1
        stats = start(cmd, home, dict(env, ROBIGO_TRANSLATION_CACHE_STATS="1")).stderr.decode(errors="replace")
        line = [l for l in stats.splitlines() if l.startswith("translation cache: hit ")]
        refused = [f for f in line[-1].split(", ") if f.startswith("refused by the verifier ")] if line else []
        if not refused or refused[0].endswith(" 0"):
            print(f"rt-tcache-mutate: the refused entry was not counted: {line[-1] if line else stats[-300:]}")
            return 1
        print(f"rt-tcache-mutate: an entry the verifier refuses: same output, nothing on stderr, counted ({refused[0]})")
        return 0
    finally:
        with open(cache, "wb") as f:
            f.write(data)


def damage_runs(a, label, cache, rng, home, env, cmd, ref):
    """--runs starts, each with the cache file `cache` (`label`'s) damaged at
    random (--rehash: forged); the file is put back after. 0 when no start
    crashed or Rust panicked (both random damage and --rehash); with random
    damage a hang fails too (its report ends the run), with --rehash it only
    counts as `hang`."""
    with open(cache, "rb") as f:
        data = f.read()
    table = rows(data)
    # the Python mirror of format.rs's checksum, checked against the real
    # cache (not an assert: `python -O` would drop it)
    if not all(checksum(data[r:r + 20] + data[at:at + n]) == int.from_bytes(data[r + 28:r + 36], "little")
               for r, at, n in table[:50]):
        sys.exit("rt-tcache-mutate: the checksum does not match format.rs's")
    outcomes = {"same": 0, "other output": 0, "R error": 0, "hang": 0}
    bad = []
    try:
        for n in range(a.runs):
            m, kind = mutate_rehashed(data, table, rng) if a.rehash else mutate(data, rng)
            with open(cache, "wb") as f:
                f.write(m)
            try:
                p = start(cmd, home, env)
            except subprocess.TimeoutExpired:
                if a.rehash:
                    outcomes["hang"] += 1
                    continue
                # (the first hang ends the run: its report now)
                bad.append((n, kind, f"a hang ({START_LIMIT} s)", ""))
                break
            err = p.stderr.decode(errors="replace")
            if p.returncode < 0 or p.returncode > 1 or "panicked" in err:
                bad.append((n, kind, p.returncode, err[-600:]))
            elif p.returncode == 1:
                outcomes["R error"] += 1
            elif p.stdout == ref.stdout:
                outcomes["same"] += 1
            else:
                outcomes["other output"] += 1
    finally:
        with open(cache, "wb") as f:
            f.write(data)
    print(f"rt-tcache-mutate: {a.runs} corrupted {label} (seed {a.seed}): "
          + ", ".join(f"{k} {v}" for k, v in outcomes.items()) + f", crashed {len(bad)}")
    for n, kind, rc, err in bad[:5]:
        print(f"  run {n} ({kind}): exit {rc}\n{err}")
    # forged entries (--rehash) may still loop forever (counted in `hang`),
    # but any crash or Rust panic (`bad`) fails the verifier gate (#976)
    return 1 if bad else 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--robigo-rt", required=True)
    ap.add_argument("--pkg", action="append",
                    help="the package whose cache is damaged (again for more; default base); "
                         "`installed`: an installed package's (INSTALLED_PKG)")
    ap.add_argument("--runs", type=non_negative_int, default=200, help="damaged starts per package")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--swap-runs", type=non_negative_int, default=0,
                    help="then this many starts with two records of the same stored length swapped in the copy's "
                         "base.rdb, the cache as it is (each key position then holds another, well-formed "
                         "function): every entry for them must miss as a stale record, never run")
    ap.add_argument("--swap", action="store_true", help="only the swapped starts (--runs of them), no damage")
    ap.add_argument("--rehash", action="store_true",
                    help="damage one entry and fix its checksum (forgery): every start must exit 0 or 1 "
                         "without crashing or panicking (#976); hangs are reported")
    a = ap.parse_args()
    pkgs = a.pkg or ["base"]
    tree = os.path.join(ROOT, ".robigo", "rt-home-db")
    rng = random.Random(a.seed)
    env = dict(os.environ, ROBIGO_RT_BOOT="rdb", R_DEFAULT_PACKAGES="NULL")
    env.pop("R_HOME", None)
    with tempfile.TemporaryDirectory(prefix="rt-tcache-mutate-") as tmp:
        shutil.copytree(tree, os.path.join(tmp, ".robigo", "rt-home-db"), symlinks=True)
        shutil.copytree(tree + "-cache", os.path.join(tmp, ".robigo", "rt-home-db-cache"))
        home = os.path.join(tmp, "home")
        os.mkdir(home)
        env["ROBIGO_RT_CHECKOUT"] = tmp
        env["HOME"] = home
        script = os.path.join(tmp, "s.R")
        with open(script, "w") as f:
            f.write(SCRIPT)
        cmd = [a.robigo_rt, "--vanilla", script]
        check_cap(cmd, home, env)
        ref = start(cmd, home, env)
        if ref.returncode != 0:
            sys.exit(f"rt-tcache-mutate: the unmutated start failed:\n{ref.stderr.decode(errors='replace')}")
        # the unmutated start must use the cache: a run that never reads it
        # (a stale tree, another build's binary) would prove nothing
        stats = start(cmd, home, dict(env, ROBIGO_TRANSLATION_CACHE_STATS="1")).stderr.decode(errors="replace")
        hit = [l for l in stats.splitlines() if l.startswith("translation cache: hit ")]
        if not hit or hit[-1].startswith("translation cache: hit 0,"):
            sys.exit(f"rt-tcache-mutate: the unmutated start does not use the cache (rebuild the tree with this "
                     f"binary: scripts/rt-home-db.sh): {hit[-1] if hit else stats[-300:]}")
        if a.swap:
            return swap_runs(a.runs, a.seed, tree, tmp, home, env, cmd, ref)
        status = refused_entry(tmp, home, env, cmd, ref)
        if status:
            return status
        for pkg in pkgs:
            pcmd, pref, penv = cmd, ref, env
            if pkg == "installed":
                lib, cache = install_package(a.robigo_rt, tmp, home, env)
                penv = dict(env, R_LIBS=lib)
                label = f"{INSTALLED_PKG}'s installed .{INSTALLED_PKG}.rtc"
                use = INSTALLED_USE
            else:
                cache = os.path.join(tmp, ".robigo", "rt-home-db-cache", f"{pkg}.rtc")
                label = f"{pkg}.rtc"
                use = None if pkg in ("base", "compiler") else PKG_USE.get(
                    pkg, f"invisible(loadNamespace({pkg!r}))\n")
            if use is not None:
                pscript = os.path.join(tmp, f"s-{pkg}.R")
                with open(pscript, "w") as f:
                    f.write(SCRIPT + use)
                pcmd = [a.robigo_rt, "--vanilla", pscript]
                pref = start(pcmd, home, penv)
                if pref.returncode != 0:
                    sys.exit(f"rt-tcache-mutate: the unmutated start for {label} failed:\n"
                             f"{pref.stderr.decode(errors='replace')}")
                # its start must read the damaged file: the cache's hits
                # with it, against the start without it
                def hits(e):
                    err = start(pcmd, home, dict(e, ROBIGO_TRANSLATION_CACHE_STATS="1")).stderr.decode(errors="replace")
                    line = [l for l in err.splitlines() if l.startswith("translation cache: hit ")]
                    return int(line[-1].split(", ")[0].rsplit(" ", 1)[1]) if line else 0
                with open(cache, "rb") as f:
                    kept = f.read()
                try:
                    os.remove(cache)
                    without = hits(penv)
                finally:
                    with open(cache, "wb") as f:
                        f.write(kept)
                if hits(penv) <= without:
                    sys.exit(f"rt-tcache-mutate: the start for {label} makes no hit from it")
            status |= damage_runs(a, label, cache, rng, home, penv, pcmd, pref)
            if status:
                return status
        if a.swap_runs:
            status |= swap_runs(a.swap_runs, a.seed, tree, tmp, home, env, cmd, ref)
        return status


if __name__ == "__main__":
    sys.exit(main())
