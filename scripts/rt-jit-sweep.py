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
  the user's and make the code V2 made) saw no violation;
- auto against always, as each runs the form (f(1000L), but for the forms
  that may loop, wait or read): the same value, visibility or error, and
  the same output on stderr (each form's, by the script's "#form" lines);
- auto witnessed against a plain auto run (no witness, no report): the
  same rows and output, so that the witness checks what a plain run runs;
- always's run of each form of RUN_CHECKED (the script's msweep cut: a
  value reaching an index's end by a jump; its x1 cut: a `next` taken
  out of a complex assignment's value) against GNU R's, recorded: a
  value the translation gets wrong silently is the same in both modes and,
  where the compile is handed off, watched by no witness.

A form of KNOWN_STOPS that GNU R stops on and robigo-rt's cmp.R compiles,
in both modes, is excused its "always: outcome" and "auto: stop kept": a
runtime function cmp.R calls that does not stop as GNU R's does, not the
routing's to fix. A run of KNOWN_RUNS (its form and its value) is excused
its "always: run", and the form's value (f(1L)) in either mode where it is
the same refusal (a closure the translation refuses is refused at each
call). Each pattern must excuse some run, so a fix removes it.

    scripts/rt-jit-sweep.py --robigo-rt BIN [--jobs N]
    scripts/rt-jit-sweep.py --record RSCRIPT    # GNU R 4.6.2's Rscript
"""
import argparse
import hashlib
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "scripts", "rt-jit-sweep.R")
RECORDING = os.path.join(ROOT, "tests", "rt", "jit-sweep-gnu.txt")
# every form's value: f(1L) takes the branch without the form
VALUE = "2"
# (id pattern, the runtime gap): GNU R's stops robigo-rt's cmp.R does not
# make, in either mode (C1's round 8 follow-ups)
KNOWN_STOPS = [
    (r"/(tagbad|symbad[23])$", "deparse() of a call with a name not valid in UTF-8: GNU R's errors (\"invalid "
     "multibyte string at '<ff>'\"), robigo-rt's prints it; cmp.R's checkCall deparses the call into its "
     "message"),
    (r"^(strfun:bytes/|<-/placefun:bytes$)", "switch() on a \"bytes\" string: GNU R's translateChar errors "
     "(\"translating strings with \"bytes\" encoding is not allowed\"), robigo-rt's does not; cmp.R's "
     "findLocals1 switches on the head's name"),
]
# the forms whose run (f(1000L)) is checked against GNU R's
RUN_CHECKED = r"^(top:)?[mx]:"
# (id pattern, run pattern, the gap): runs of RUN_CHECKED's forms that may
# differ from GNU R's, loudly: none (C1's follow-up f13, #1113, was the last)
KNOWN_RUNS = []
HEADER = """\
# GNU R 4.6.2's outcome of each form of scripts/rt-jit-sweep.R
# (scripts/rt-jit-sweep.py --record RSCRIPT, R_DEFAULT_PACKAGES=NULL): the
# form count and the sha256 of its ids (one per line), every form's value,
# the forms whose compile cmp.R stops on (typeof(bodyCode(f)) is
# "language"), one per line, and the run of each form whose run is checked
# (rt-jit-sweep.py's RUN_CHECKED). Regenerate after changing the script.
"""


def env_for(extra):
    env = {k: v for k, v in os.environ.items() if k not in ("R_HOME", "ROBIGO_RT_COMPILER")}
    env.update(R_DEFAULT_PACKAGES="NULL", LANGUAGE="en", LC_ALL="C.UTF-8", TZ="UTC", **extra)
    return env


def parse_rows(text):
    """(count printed, [(id, type, value, run)]) of a run's output."""
    count, rows = None, []
    for line in text.splitlines():
        parts = line.split("\t")
        if parts[0] == "forms" and len(parts) == 2:
            count = int(parts[1])
        elif len(parts) == 4:
            rows.append(tuple(parts))
    return count, rows


def form_output(text):
    """{id: [line, ...]} of a run's stderr: what each form printed, after
    the script's "#form<TAB>id" line."""
    out, cur = {}, None
    for line in text.splitlines():
        if line.startswith("#form\t"):
            cur = line.split("\t", 1)[1]
            out[cur] = []
        elif cur is not None:
            out[cur].append(line)
    return out


def ids_digest(ids):
    return hashlib.sha256("".join(i + "\n" for i in ids).encode()).hexdigest()


def read_recording(path=RECORDING):
    """{"count", "sha", "value", "stops"} of the recording."""
    rec = {"stops": set(), "runs": {}}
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
            elif parts[0] == "run" and len(parts) == 3:
                rec["runs"][parts[1]] = parts[2]
            else:
                raise ValueError(f"{path}:{n}: not a line of the recording: {line}")
    if not {"count", "sha", "value"} <= set(rec):
        raise ValueError(f"{path}: no forms or value line")
    return rec


# How long a run of the script may take (a shard's, or the recording's),
# in seconds: a form that loops (a dead `repeat next` a translation made
# reachable, MR2's `retnx2`) fails the sweep naming the form, rather than
# stall the step until the job's timeout. A shard takes about a minute.
RUN_TIMEOUT = 900


def record(rscript):
    try:
        p = subprocess.run([rscript, "--vanilla", "-"], stdin=open(SCRIPT), capture_output=True, text=True,
                           errors="replace", env=env_for({}), cwd=tempfile.gettempdir(), timeout=RUN_TIMEOUT)
    except subprocess.TimeoutExpired:
        sys.exit(f"rt-jit-sweep: {rscript} did not finish in {RUN_TIMEOUT} s")
    count, rows = parse_rows(p.stdout)
    if p.returncode or count is None or len(rows) != count:
        sys.exit(f"rt-jit-sweep: {rscript} exited {p.returncode} with {len(rows)} of {count} forms:\n{p.stderr[-2000:]}")
    values = {v for _, _, v, _ in rows}
    if values != {VALUE}:
        sys.exit(f"rt-jit-sweep: GNU R's values are {sorted(values)}, not {VALUE!r} alone")
    with open(RECORDING, "w") as f:
        f.write(HEADER)
        f.write(f"forms\t{count}\t{ids_digest([i for i, _, _, _ in rows])}\n")
        f.write(f"value\t{VALUE}\n")
        for i, t, _, _ in rows:
            if t == "language":
                f.write(f"stop\t{i}\n")
        for i, _, _, r in rows:
            if re.search(RUN_CHECKED, i):
                f.write(f"run\t{i}\t{r}\n")
    stops = sum(t == "language" for _, t, _, _ in rows)
    runs = sum(1 for i, _, _, _ in rows if re.search(RUN_CHECKED, i))
    print(f"rt-jit-sweep: recorded {count} forms, {stops} stopped, {runs} runs, into {os.path.relpath(RECORDING, ROOT)}")
    return 0


def handoffs(path):
    """{id: [reason, ...]} of a hand-off report the script marked: those
    after a form's mark, up to its run's (\"#form<TAB>id<TAB>run\", whose
    compiles are not the form's)."""
    out, cur = {}, None
    try:
        f = open(path, errors="replace")
    except FileNotFoundError:
        return out
    with f:
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if parts[0] == "#form":
                cur = parts[1] if len(parts) == 2 else None
            elif len(parts) >= 2 and cur is not None:
                out.setdefault(cur, []).append(parts[-1])
    return out


def witness(path):
    """(violation lines, compiles watched) of a witness report."""
    bad, watched = [], 0
    try:
        f = open(path, errors="replace")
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
        for mode in ("always", "auto", "plain"):
            extra = {"ROBIGO_RT_COMPILER": "auto" if mode == "plain" else mode, "ROBIGO_SWEEP_SHARD": f"{i}/{shards}"}
            if mode == "auto":
                extra.update(ROBIGO_JIT_WITNESS=os.path.join(tmp, f"w{i}.txt"),
                             ROBIGO_JIT_HANDOFF_REPORT=os.path.join(tmp, f"h{i}.txt"))
            out = open(os.path.join(tmp, f"{mode}{i}.out"), "w+", errors="replace")
            err = open(os.path.join(tmp, f"{mode}{i}.err"), "w+", errors="replace")
            p = subprocess.Popen([binary, "--vanilla", "-f", SCRIPT], cwd=tmp, env=env_for(extra), stdout=out,
                                 stderr=err, text=True)
            procs.append((mode, i, p, out, err))
    problems = []
    rows = {"always": {}, "auto": {}, "plain": {}}
    output = {"always": {}, "auto": {}, "plain": {}}
    counts = set()
    deadline = time.monotonic() + RUN_TIMEOUT
    timed_out = False
    for mode, i, p, out, err in procs:
        try:
            code = p.wait(timeout=max(1.0, deadline - time.monotonic()))
            late = False
        except subprocess.TimeoutExpired:
            p.kill()
            code = p.wait()
            late = timed_out = True
        out.seek(0)
        err.seek(0)
        count, got = parse_rows(out.read())
        text = err.read()
        if late:
            # (the shard's own stderr marks each form it starts)
            marks = [line[len("#form\t"):] for line in text.splitlines() if line.startswith("#form\t")]
            problems.append(f"robigo-rt ({mode}, shard {i}/{shards}) did not finish in {RUN_TIMEOUT} s; "
                            f"its last form started: {marks[-1] if marks else 'none'}")
        elif code:
            problems.append(f"robigo-rt ({mode}, shard {i}/{shards}) exited {code}: {text[-2000:]}")
        counts.add(count)
        rows[mode].update((r[0], r[1:]) for r in got)
        output[mode].update(form_output(text))
        out.close()
        err.close()
    if timed_out:
        # (a killed shard's rows are partial: judging them would add a
        # problem for each form it did not reach)
        return problems, {"forms": rec["count"], "stops": len(rec["stops"]), "kept": 0, "watched": 0,
                          "reasons": {}, "shards": shards}
    ho, bad, watched = {}, [], 0
    for i in range(shards):
        ho.update(handoffs(os.path.join(tmp, f"h{i}.txt")))
        b, w = witness(os.path.join(tmp, f"w{i}.txt"))
        bad += b
        watched += w
    stats = {}
    problems += judge(rec, counts, rows, interleave(tmp, shards), ho, bad, watched, output, stats=stats)
    reasons = {}
    for h in ho.values():
        for r in h:
            reasons[r] = reasons.get(r, 0) + 1
    kept = sum(1 for id_ in rows["auto"] if not ho.get(id_))
    return problems, {"forms": rec["count"], "stops": len(rec["stops"]), "kept": kept, "watched": watched,
                      "reasons": reasons, "shards": shards, **stats}


def judge(rec, counts, rows, ids, ho, bad, watched, output=None, known=None, known_runs=None, stats=None):
    """The problems of a sweep's results against the recording `rec`: the
    form counts the runs printed, {"always": {id: (type, value, run)},
    "auto": ...}, the ids in the script's order, the hand-offs ({id:
    [reason]}), the witness's violation lines, the compiles it watched,
    and what each form printed on stderr ({"always": {id: [line]}, "auto":
    ...}); `known`, KNOWN_STOPS by default; `known_runs`, KNOWN_RUNS. A
    "plain" entry of `rows` (and `output`), the auto run without the
    witness, must be the witnessed's; always's run of each form the
    recording has a run of (`rec["runs"]`), GNU R's. `stats`, a dict,
    gets the runs checked and those excused."""
    problems = []
    if counts != {rec["count"]}:
        problems.append(f"the script printed {sorted(map(str, counts))} forms, the recording has {rec['count']}: "
                        "re-record it (--record)")
    for mode in rows:
        if len(rows[mode]) != rec["count"]:
            problems.append(f"{mode}: forms run: {len(rows[mode])} of {rec['count']}")
    if ids_digest(ids) != rec["sha"]:
        problems.append("the forms' ids differ from the recording's: re-record it (--record)")
    stops = rec["stops"]
    kept_stop, false_stop, kept = [], [], 0
    known_stops = KNOWN_STOPS if known is None else known
    excused = {pat: 0 for pat, _ in known_stops}
    known_runs = KNOWN_RUNS if known_runs is None else known_runs
    excused_values = 0

    def known_run(id_, got):
        """The KNOWN_RUNS row that excuses form `id_`'s run `got`, or None."""
        return next((k for k, (ip, rp, _) in enumerate(known_runs) if re.search(ip, id_) and re.search(rp, got)), None)

    def value_ok(id_, v):
        # (a closure the translation refuses is refused at each call,
        # f(1L)'s too: its known run's refusal)
        nonlocal excused_values
        if v == rec["value"]:
            return True
        if re.search(RUN_CHECKED, id_) and known_run(id_, v) is not None:
            excused_values += 1
            return True
        return False

    def excuse(id_):
        pat = next((p for p, _ in known_stops if re.search(p, id_)), None)
        if pat is not None:
            excused[pat] += 1
        return pat is not None

    for id_ in sorted(rows["always"]):
        t, v, _ = rows["always"][id_]
        gnu = "language" if id_ in stops else "bytecode"
        if t != gnu and not (gnu == "language" and excuse(id_)):
            problems.append(f"always: outcome: {id_}: {t}, GNU R's {gnu}")
        if not value_ok(id_, v):
            problems.append(f"always: value: {id_}: {v!r}, GNU R's {rec['value']!r}")
    for id_ in sorted(rows["auto"]):
        t, v, run = rows["auto"][id_]
        h = ho.get(id_, [])
        if not h:
            kept += 1
        # a compile V2 kept leaves no byte code (bodyCode is the language)
        got = "bytecode" if not h else t
        want = rows["always"].get(id_, (None,))[0]
        if want is not None and got != want:
            problems.append(f"auto: outcome: {id_}: {'kept by V2' if not h else t + ' (handed off: ' + ','.join(h) + ')'}, "
                            f"always's {want}")
        if not value_ok(id_, v):
            problems.append(f"auto: value: {id_}: {v!r}, GNU R's {rec['value']!r}")
        if id_ in rows["always"] and run != rows["always"][id_][2]:
            problems.append(f"auto: run: {id_}: {run!r}, always's {rows['always'][id_][2]!r}")
        if output is not None and output["auto"].get(id_, []) != output["always"].get(id_, []):
            problems.append(f"auto: output: {id_}: {output['auto'].get(id_, [])!r}, always's "
                            f"{output['always'].get(id_, [])!r}")
        if id_ in stops and not h and not (rows["always"].get(id_, ("",))[0] == "bytecode" and excuse(id_)):
            kept_stop.append(id_)
        if "stop" in h and id_ not in stops:
            false_stop.append(id_)
    for id_ in sorted(rows.get("plain", {})):
        if id_ in rows["auto"] and rows["plain"][id_] != rows["auto"][id_]:
            problems.append(f"plain: run: {id_}: {rows['plain'][id_]!r}, witnessed {rows['auto'][id_]!r}")
        if output is not None and "plain" in output and output["plain"].get(id_, []) != output["auto"].get(id_, []):
            problems.append(f"plain: output: {id_}: {output['plain'].get(id_, [])!r}, witnessed "
                            f"{output['auto'].get(id_, [])!r}")
    for id_ in kept_stop:
        problems.append(f"auto: stop kept: {id_}: cmp.R stops on it, and V2 kept the compile (no hand-off)")
    for id_ in false_stop:
        problems.append(f"auto: false stop: {id_}: handed off as stop, and cmp.R compiles it")
    for pat, why in known_stops:
        if rows["always"] and not excused[pat]:
            problems.append(f"known stop: {pat}: excused no form: the runtime gap ({why}) is fixed, remove it")
    excused_runs = [0] * len(known_runs)
    for id_, gnu in sorted(rec.get("runs", {}).items()):
        got = rows["always"].get(id_)
        if got is None or got[2] == gnu:
            continue
        k = known_run(id_, got[2])
        if k is None:
            problems.append(f"always: run: {id_}: {got[2]!r}, GNU R's {gnu!r}")
        else:
            excused_runs[k] += 1
    if stats is not None:
        stats.update(runs=len(rec.get("runs", {})), excused_runs=sum(excused_runs), excused_values=excused_values)
    for (ip, rp, why), n in zip(known_runs, excused_runs):
        if rec.get("runs") and rows["always"] and not n:
            problems.append(f"known run: {ip}: excused no run: the gap ({why}) is fixed, remove it")
    problems += [f"witness: violation: {b}" for b in bad]
    if kept and watched < kept:
        problems.append(f"witness: watched: {watched} compile(s), fewer than the {kept} forms V2 kept")
    return problems


def interleave(tmp, shards):
    """The forms' ids in the script's order, from the always runs' output
    (shard i ran forms i, i + n, ...)."""
    lists = []
    for i in range(shards):
        with open(os.path.join(tmp, f"always{i}.out"), errors="replace") as f:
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
                    help="shards times two (each shard runs always, auto witnessed and auto plain; default: the "
                         "CPUs, at most 8)")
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
        k = ": ".join(p.split(": ")[:2]) if p.startswith(("always: ", "auto: ", "plain: ", "witness: ")) else "run"
        kinds[k] = kinds.get(k, 0) + 1
    for k, n in sorted(kinds.items()):
        print(f"rt-jit-sweep: {k}: {n} problem(s)")
    reasons = ", ".join(f"{r} {n}" for r, n in sorted(c["reasons"].items())) or "none"
    print(f"rt-jit-sweep: {c['forms']} forms ({c['stops']} stopped by cmp.R in GNU R), {c['kept']} kept by V2 "
          f"({c['watched']} compile(s) witnessed), hand-offs: {reasons}; {c.get('runs', 0)} run(s) against GNU R's "
          f"({c.get('excused_runs', 0)} excused: KNOWN_RUNS, and {c.get('excused_values', 0)} value(s)); "
          f"{c['shards']} shard(s), "
          f"{time.monotonic() - start:.0f} s; {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
