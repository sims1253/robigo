#!/usr/bin/env python3
"""The JIT's compile of malformed calls, against GNU R's recorded outcomes.

cmp.R's inline handlers index the call they compile (`e[[2]]`), bind its
arguments and subset what they find; a call of another shape than the
parser makes, which code can build, makes them stop with an R error, and
GNU R leaves the code uncompiled, or decline it. robigo-rt's JIT routing
(crates/robigo-rt/src/purity.rs) keeps a compile for its own compiler
(V2) only where cmp.R's would succeed and run nothing of the user's: V2
states each handler's shape (crates/robigo-rt/src/compile/shape.rs) and
hands a call cmp.R stops on to cmp.R (`stop`). scripts/rt-jit-sweep.R
compiles each form of every handler of cmp.R's tables in a closure; this
script runs it in robigo-rt with the JIT's compiles by cmp.R
(ROBIGO_RT_COMPILER=always) and with the routing (auto, witnessed and its
hand-offs reported), and checks:

- always: each form's outcome (compiled or not) and value are GNU R's
  (the recording, tests/rt/jit-sweep-gnu.txt);
- auto: the same outcome as always, the forms V2 kept counting as
  compiled; every form cmp.R stops on handed off, and a `stop` hand-off
  only for a form cmp.R stops on; the witness (ROBIGO_JIT_WITNESS: cmp.R
  run on each compile V2 kept, checked to signal nothing, run nothing of
  the user's and make the code V2 made) saw no violation.

    scripts/rt-jit-sweep.py --robigo-rt BIN [--jobs N]
    scripts/rt-jit-sweep.py --record RSCRIPT    # GNU R 4.6.2's Rscript
"""
import argparse
import hashlib
import os
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "scripts", "rt-jit-sweep.R")
RECORDING = os.path.join(ROOT, "tests", "rt", "jit-sweep-gnu.txt")
# every form's value: f(1L) takes the branch without the form
VALUE = "2"
HEADER = """\
# GNU R 4.6.2's outcome of each form of scripts/rt-jit-sweep.R
# (scripts/rt-jit-sweep.py --record RSCRIPT, R_DEFAULT_PACKAGES=NULL): the
# form count and the sha256 of its ids (one per line), every form's value,
# and the forms whose compile cmp.R stops on (typeof(bodyCode(f)) is
# "language"), one per line. Regenerate after changing the script.
"""


def env_for(extra):
    env = {k: v for k, v in os.environ.items() if k not in ("R_HOME", "ROBIGO_RT_COMPILER")}
    env.update(R_DEFAULT_PACKAGES="NULL", LANGUAGE="en", LC_ALL="C.UTF-8", TZ="UTC", **extra)
    return env


def parse_rows(text):
    """(count printed, [(id, type, value)]) of a run's output."""
    count, rows = None, []
    for line in text.splitlines():
        parts = line.split("\t")
        if parts[0] == "forms" and len(parts) == 2:
            count = int(parts[1])
        elif len(parts) == 3:
            rows.append(tuple(parts))
    return count, rows


def ids_digest(ids):
    return hashlib.sha256("".join(i + "\n" for i in ids).encode()).hexdigest()


def read_recording(path=RECORDING):
    """{"count", "sha", "value", "stops"} of the recording."""
    rec = {"stops": set()}
    with open(path) as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if parts[0] == "forms" and len(parts) == 3:
                rec["count"], rec["sha"] = int(parts[1]), parts[2]
            elif parts[0] == "value" and len(parts) == 2:
                rec["value"] = parts[1]
            elif parts[0] == "stop" and len(parts) == 2:
                rec["stops"].add(parts[1])
            else:
                raise ValueError(f"{path}:{n}: not a line of the recording: {line}")
    if not {"count", "sha", "value"} <= set(rec):
        raise ValueError(f"{path}: no forms or value line")
    return rec


def record(rscript):
    p = subprocess.run([rscript, "--vanilla", "-"], stdin=open(SCRIPT), capture_output=True, text=True,
                       env=env_for({}), cwd=tempfile.gettempdir())
    count, rows = parse_rows(p.stdout)
    if p.returncode or count is None or len(rows) != count:
        sys.exit(f"rt-jit-sweep: {rscript} exited {p.returncode} with {len(rows)} of {count} forms:\n{p.stderr[-2000:]}")
    values = {v for _, _, v in rows}
    if values != {VALUE}:
        sys.exit(f"rt-jit-sweep: GNU R's values are {sorted(values)}, not {VALUE!r} alone")
    with open(RECORDING, "w") as f:
        f.write(HEADER)
        f.write(f"forms\t{count}\t{ids_digest([i for i, _, _ in rows])}\n")
        f.write(f"value\t{VALUE}\n")
        for i, t, _ in rows:
            if t == "language":
                f.write(f"stop\t{i}\n")
    stops = sum(t == "language" for _, t, _ in rows)
    print(f"rt-jit-sweep: recorded {count} forms, {stops} stopped, into {os.path.relpath(RECORDING, ROOT)}")
    return 0


def handoffs(path):
    """{id: [reason, ...]} of a hand-off report the script marked."""
    out, cur = {}, None
    try:
        f = open(path)
    except FileNotFoundError:
        return out
    with f:
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if parts[0] == "#form" and len(parts) == 2:
                cur = parts[1]
            elif len(parts) >= 2 and cur is not None:
                out.setdefault(cur, []).append(parts[-1])
    return out


def witness(path):
    """(violation lines, compiles watched) of a witness report."""
    bad, watched = [], 0
    try:
        f = open(path)
    except FileNotFoundError:
        return bad, watched
    with f:
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if parts[0] == "violation":
                bad.append(line.rstrip("\n"))
            elif parts[0] == "watched" and len(parts) >= 3:
                watched += int(parts[-1])
    return bad, watched


def run(binary, jobs, tmp):
    """The problems of a sweep by `binary` (its files in `tmp`), and its
    counts."""
    sys.path.insert(0, os.path.join(ROOT, "scripts"))
    import rt_trees
    rt_trees.ensure(binary, ROOT)
    rec = read_recording()
    shards = max(1, jobs // 2)
    procs = []
    for i in range(shards):
        for mode in ("always", "auto"):
            extra = {"ROBIGO_RT_COMPILER": mode, "ROBIGO_SWEEP_SHARD": f"{i}/{shards}"}
            if mode == "auto":
                extra.update(ROBIGO_JIT_WITNESS=os.path.join(tmp, f"w{i}.txt"),
                             ROBIGO_JIT_HANDOFF_REPORT=os.path.join(tmp, f"h{i}.txt"))
            out = open(os.path.join(tmp, f"{mode}{i}.out"), "w+")
            err = open(os.path.join(tmp, f"{mode}{i}.err"), "w+")
            p = subprocess.Popen([binary, "--vanilla", "-f", SCRIPT], cwd=tmp, env=env_for(extra), stdout=out,
                                 stderr=err, text=True)
            procs.append((mode, i, p, out, err))
    problems = []
    rows = {"always": {}, "auto": {}}
    counts = set()
    for mode, i, p, out, err in procs:
        code = p.wait()
        out.seek(0)
        err.seek(0)
        count, got = parse_rows(out.read())
        if code:
            problems.append(f"robigo-rt ({mode}, shard {i}/{shards}) exited {code}: {err.read()[-2000:]}")
        counts.add(count)
        rows[mode].update((r[0], r[1:]) for r in got)
        out.close()
        err.close()
    ho, bad, watched = {}, [], 0
    for i in range(shards):
        ho.update(handoffs(os.path.join(tmp, f"h{i}.txt")))
        b, w = witness(os.path.join(tmp, f"w{i}.txt"))
        bad += b
        watched += w
    problems += judge(rec, counts, rows, interleave(tmp, shards), ho, bad, watched)
    reasons = {}
    for h in ho.values():
        for r in h:
            reasons[r] = reasons.get(r, 0) + 1
    kept = sum(1 for id_ in rows["auto"] if not ho.get(id_))
    return problems, {"forms": rec["count"], "stops": len(rec["stops"]), "kept": kept, "watched": watched,
                      "reasons": reasons, "shards": shards}


def judge(rec, counts, rows, ids, ho, bad, watched):
    """The problems of a sweep's results against the recording `rec`: the
    form counts the runs printed, {"always": {id: (type, value)}, "auto":
    ...}, the ids in the script's order, the hand-offs ({id: [reason]}),
    the witness's violation lines and the compiles it watched."""
    problems = []
    if counts != {rec["count"]}:
        problems.append(f"the script printed {sorted(map(str, counts))} forms, the recording has {rec['count']}: "
                        "re-record it (--record)")
    for mode in ("always", "auto"):
        if len(rows[mode]) != rec["count"]:
            problems.append(f"{mode}: forms run: {len(rows[mode])} of {rec['count']}")
    if ids_digest(ids) != rec["sha"]:
        problems.append("the forms' ids differ from the recording's: re-record it (--record)")
    stops = rec["stops"]
    kept_stop, false_stop, kept = [], [], 0
    for id_ in sorted(rows["always"]):
        t, v = rows["always"][id_]
        gnu = "language" if id_ in stops else "bytecode"
        if t != gnu:
            problems.append(f"always: outcome: {id_}: {t}, GNU R's {gnu}")
        if v != rec["value"]:
            problems.append(f"always: value: {id_}: {v!r}, GNU R's {rec['value']!r}")
    for id_ in sorted(rows["auto"]):
        t, v = rows["auto"][id_]
        h = ho.get(id_, [])
        if not h:
            kept += 1
        # a compile V2 kept leaves no byte code (bodyCode is the language)
        got = "bytecode" if not h else t
        want = rows["always"].get(id_, (None,))[0]
        if want is not None and got != want:
            problems.append(f"auto: outcome: {id_}: {'kept by V2' if not h else t + ' (handed off: ' + ','.join(h) + ')'}, "
                            f"always's {want}")
        if v != rec["value"]:
            problems.append(f"auto: value: {id_}: {v!r}, GNU R's {rec['value']!r}")
        if id_ in stops and not h:
            kept_stop.append(id_)
        if "stop" in h and id_ not in stops:
            false_stop.append(id_)
    for id_ in kept_stop:
        problems.append(f"auto: stop kept: {id_}: cmp.R stops on it, and V2 kept the compile (no hand-off)")
    for id_ in false_stop:
        problems.append(f"auto: false stop: {id_}: handed off as stop, and cmp.R compiles it")
    problems += [f"witness: violation: {b}" for b in bad]
    if kept and watched < kept:
        problems.append(f"witness: watched: {watched} compile(s), fewer than the {kept} forms V2 kept")
    return problems


def interleave(tmp, shards):
    """The forms' ids in the script's order, from the always runs' output
    (shard i ran forms i, i + n, ...)."""
    lists = []
    for i in range(shards):
        with open(os.path.join(tmp, f"always{i}.out")) as f:
            lists.append([r[0] for r in parse_rows(f.read())[1]])
    ids = []
    for j in range(max((len(x) for x in lists), default=0)):
        for x in lists:
            if j < len(x):
                ids.append(x[j])
    return ids


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--robigo-rt", help="sweep with this binary")
    ap.add_argument("--jobs", type=int, default=min(os.cpu_count() or 2, 8),
                    help="processes at once (half always, half auto; default: the CPUs, at most 8)")
    ap.add_argument("--record", metavar="RSCRIPT", help="record GNU R's outcomes with this Rscript")
    a = ap.parse_args(argv)
    if bool(a.robigo_rt) == bool(a.record):
        ap.error("one of --robigo-rt and --record")
    if a.record:
        return record(a.record)
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="robigo-jit-sweep-") as tmp:
        problems, c = run(os.path.abspath(a.robigo_rt), a.jobs, tmp)
    for p in problems[:200]:
        print(f"::error::rt-jit-sweep: {p}")
    if len(problems) > 200:
        print(f"::error::rt-jit-sweep: ... and {len(problems) - 200} more")
    kinds = {}
    for p in problems:
        k = ": ".join(p.split(": ")[:2]) if p.startswith(("always: ", "auto: ", "witness: ")) else "run"
        kinds[k] = kinds.get(k, 0) + 1
    for k, n in sorted(kinds.items()):
        print(f"rt-jit-sweep: {k}: {n} problem(s)")
    reasons = ", ".join(f"{r} {n}" for r, n in sorted(c["reasons"].items())) or "none"
    print(f"rt-jit-sweep: {c['forms']} forms ({c['stops']} stopped by cmp.R in GNU R), {c['kept']} kept by V2 "
          f"({c['watched']} compile(s) witnessed), hand-offs: {reasons}; {c['shards']} shard(s), "
          f"{time.monotonic() - start:.0f} s; {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
