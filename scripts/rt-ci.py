#!/usr/bin/env python3
"""CI's `rt` job: G3's runtime crates (docs/g3.md §14.1, §16).

    scripts/rt-ci.py            # the rt crates' tests, the conformance and its
                                # modes: every step (the crates' tests in the quick profile)
    scripts/rt-ci.py --shard NAME  # one CI job's steps (SHARDS); CI runs each in parallel
    scripts/rt-ci.py --shard debug-assertions  # the conformance (release) with
                                # debug assertions on (a build of its own, in
                                # the target directory + "-debug-assertions";
                                # the plain run above does not include it)
    scripts/rt-ci.py --shard debug-assertions-crates  # the crates' tests (quick
                                # profile) with debug assertions on, split from
                                # debug-assertions so both build in parallel
    scripts/rt-ci.py --shard release-crate-tests  # the crates' tests on the full release
                                # profile, as main's push runs do (not in the plain run)
    scripts/rt-ci.py --keep-going  # (with any of the above) every step, even after one
                                # fails; the status is the first failure's
    scripts/rt-ci.py --list     # the rt crates, one per line
    scripts/rt-ci.py --check    # verify RT_CRATES match the workspace and stop
    scripts/rt-ci.py --full-move  # the nightly's run: every collection moves everything
    scripts/rt-ci.py --shard NAME --full-torture  # the nightly's run of a torture shard: no ROBIGO_TORTURE_BUDGET
    scripts/rt-ci.py --boot-move  # the nightly's run: the same with the freeze off (the boot objects move)
    scripts/rt-ci.py --freeze-check  # the nightly's run: gctorture, the freeze's direct check at every collection

The rt crates are listed in `RT_CRATES` (matching
`crates/robigo-rt/tests/isolate_state.rs`). After the M7 flip, `robigo`
(`robigo-cli`) links `robigo-rtapi` directly, and this script drives G3's
runtime test shards and verification modes.

Then `cargo test --release` on the rt crates; the `robigo-rt` binary's
conformance (`tests/rt` and the `tests/r` cases it has ratcheted, against GNU
R 4.6.2: crates/robigo-rtapi/tests/conformance.rs, in the binary's own
crate) with its report in the log, then again under each observation mode,
`ROBIGO_NO_INPLACE=1` and `ROBIGO_MATERIALIZE=1` (docs/g3.md §15.3 E5: the
production recordings, without the cases whose `.requires` names the
identity the mode gives up); the crates' tests under `ROBIGO_NO_INPLACE=1`;
and the
crates' tests again under `ROBIGO_GCTORTURE=1` (a collection at every
allocation) with `ROBIGO_GC_STATS=check` (a large `&Cx` request while a
collection is due panics); under `ROBIGO_GC_MOVE=1` with gctorture (every
collection moves what it may and poisons the old copies: a raw `Sexp` kept
across a safepoint outside the roots reads poison or faults); and with
`ROBIGO_GC_PIN_REPORT` (a weak reference decided dead while a C word reaches
its key: the rt slice's package code protects what it keeps, so any report
but those of experiment A's two probes, which hold unprotected pointers on
purpose, fails the job).
Then the conformance again under gctorture and under the moving collector
(E3; `young:N`, which moves the young objects at each collection and
everything at every N-th, H8), the stress script in a few fresh processes (E3, scripts/rt-stress.sh),
the overshoot of every slice (E4, scripts/rt-overshoot.py), and E9: the
conformance under a small vector limit, allocations refused once after
visible effects (scripts/rt-fail-alloc.py), and, last, the conformance with
every `&Cx` build's retry run once (`ROBIGO_RETRY_TORTURE=1`), in a build with
robigo-rtcore's `retry-torture` feature made for the last steps alone, and in
the same build robigo-rt's tests and the conformance with every dead slot
poisoned (`ROBIGO_POISON_DEAD=1`, robigo-rt's `poison-dead` feature); then
the build without the native JIT (no `jit` feature), the database tree its
binary writes and the conformance on it. The verification modes of g3.md
§16 add their steps here as they land.
"""
import argparse
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

sys.path.insert(0, os.path.join(ROOT, "scripts"))
import conf_slots  # noqa: E402

_spec = importlib.util.spec_from_file_location("rt_cmp_dispatch", os.path.join(ROOT, "scripts", "rt-cmp-dispatch.py"))
rt_cmp_dispatch = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(rt_cmp_dispatch)


# G3's runtime crates (matching crates/robigo-rt/tests/isolate_state.rs).
RT_CRATES = (
    "robigo-heap",
    "robigo-heap-derive",
    "robigo-rt",
    "robigo-rtapi",
    "robigo-rtbuiltins",
    "robigo-rtcore",
    "robigo-session",
    "robigo-stdpkgs",
)


def rt_crates(meta):
    """Names of the workspace members in RT_CRATES."""
    members = set(meta["workspace_members"])
    want = set(RT_CRATES)
    out = []
    for p in meta["packages"]:
        if p["id"] not in members:
            continue
        if p["name"] in want:
            out.append(p["name"])
    return sorted(out)


# robigo-rtapi's conformance test of the binary (crates/robigo-rtapi/tests/conformance.rs): its
# own step, so that its report reaches the log; the others skip it.
CONFORMANCE = "rt_conformance"


# where the pin report step writes (appended to by every process)
PIN_REPORT = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-pin-report-{os.getpid()}.txt")


# the boot heap's freeze (robigo-heap's freeze.rs), named on in its checked
# steps so that they do not depend on the default
FREEZE_ON = {"ROBIGO_GC_FREEZE": "1"}
# and off: on by default since the fold (step 2, the ledger's
# 2026-11-23-h-freeze-fold.md), so the steps that test the heap without it
# say so, and the moving collector's steps, which leave it off anyway,
# turn it off explicitly
FREEZE_OFF = {"ROBIGO_GC_FREEZE": "0"}


# where the freeze's check writes a failure (appended to by every process):
# a step with a line in it fails, whatever the case's own output (an
# unratcheted case's panic would otherwise pass: Sol r7 S14)
FREEZE_REPORT = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-freeze-check-{os.getpid()}.txt")


# where the byte-code crosscheck step writes (V3: one line per translated
# closure whose code differs from the from-source compiler's; base's
# closures from base.rdb)
BC_REPORT_RDB = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-bc-crosscheck-rdb-{os.getpid()}.txt")
# The fewest closures each crosscheck report must compare. Under the rdb
# boot base.rdb's closures and, since #942, the compiler namespace's: 97,485
# on main b0c49e869, the same with 24 conformance jobs and with 1, so the
# count is fixed for a given tree. The floor catches lost coverage (a boot
# that stops loading the compiler's namespace compares about half), not
# noise. Counts recorded before the report's records were written whole
# (95,302 on #961, CI's 93,591) were low by merged lines. Since the JIT's
# routing (#1029, step 3) the crosscheck compiles as the routing does, and
# compares 174,701 (with conformance's processes); the floor sits under it
# by the margin that caught nothing when the routing's first cut skipped
# 29 boot closures in every process (151,961).
BC_FLOORS = {BC_REPORT_RDB: 170000}

# the kinds of line the crosscheck writes (crates/robigo-rt/src/compile/crosscheck.rs),
# each the line's first word, then ":" (or a class in parentheses, then ":")
BC_KINDS = ("same", "expected", "unexpected", "untranslated", "skipped")
# a record's start straight after other text (no space or quote before it):
# where a second record begins in a merged line ("...; from source Bsame:
# ..."), not a kind's name inside an R string in a deparsed body. Every
# merge also leaves an empty line, which bc_report_check counts: that is the
# complete check; this one only names the suspect lines once it fired
BC_SECOND_RECORD = re.compile(r"[^\s\"'`](?:same|unexpected|untranslated|skipped|expected \(.+?\)): ")


# The routing's witness (the council's ruling of 2026-12-01 on #1029, point
# 6; crates/robigo-rt/src/witness.rs): at each JIT compile the routing keeps
# for robigo-rt's compiler, cmp.R compiles too, under watch. Its report holds
# a `violation` line per thing seen (a closure outside base and the compiler
# applied, a condition signalled, a promise forced that is no lazy-load
# fetch, an outcome or translated IR that differs) and a `watched` line per
# process that watched a compile; the hand-off report, a line per compile
# the routing gave cmp.R (the script and the reason), is checked against
# JIT_HANDOFFS, the cases expected to hand off with their triggers.
WITNESS_REPORT = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-jit-witness-{os.getpid()}.txt")
HANDOFF_REPORT = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-jit-handoffs-{os.getpid()}.txt")
JIT_HANDOFFS = "tests/rt/jit-handoffs.txt"
# The fewest compiles the witness step must watch: the conformance watched
# 1,000 and more on the branch that added it, so a floor of 200 catches a
# witness that stopped watching (an auto that is no longer the default, a
# lost report), not noise.
WITNESS_FLOOR = 200


def witness_report_check(path, floor=WITNESS_FLOOR):
    """The witness report's errors and how many compiles it watched: each
    `violation` line is an error, as is a line of another kind and a report
    that watched fewer than `floor` compiles (none at all: no report)."""
    errors = []
    watched = 0
    try:
        with open(path) as f:
            lines = [line.rstrip("\n") for line in f]
    except FileNotFoundError:
        lines = []
    for line in lines:
        if not line.strip():
            continue
        parts = line.split("\t")
        if parts[0] == "watched" and len(parts) == 3 and parts[2].isdigit():
            watched += int(parts[2])
        elif parts[0] == "violation" and len(parts) >= 4:
            errors.append(f"the routing's witness: {parts[1]}: {parts[2]}: {' '.join(parts[3:])}")
        else:
            errors.append(f"the routing's witness: a line of no kind it writes: {line[:300]}")
    if watched < floor:
        errors.append(f"the routing's witness watched {watched} compile(s), fewer than {floor}: a broken setup")
    return errors, watched


def case_id(script):
    """A script's path as the hand-off list names it: relative to the
    checkout when it is in it."""
    p = os.path.normpath(script)
    if os.path.isabs(p) and p.startswith(ROOT + os.sep):
        p = os.path.relpath(p, ROOT)
    return p


def read_handoffs(path, counted=False):
    """The hand-offs of a hand-off list or report, as {(case, reason):
    count}: one tab-separated line per hand-off in a report (a case and
    reason that a run handed off n times has n lines), one per case and
    reason in a list (`counted`), whose third field is that count; `#`
    starts a comment line."""
    pairs = {}
    with open(path) as f:
        for line in f:
            line = line.rstrip("\n")
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 2:
                raise ValueError(f"{path}: a line with no reason of hand-off: {line}")
            case, reason, *rest = parts
            if counted:
                if len(rest) != 1 or not rest[0].isdigit() or int(rest[0]) == 0:
                    raise ValueError(f"{path}: a line with no count of hand-offs: {line}")
                n = int(rest[0])
            elif rest:
                raise ValueError(f"{path}: a report line with more than a case and a reason: {line}")
            else:
                n = 1
            key = (case_id(case), reason)
            if counted and key in pairs:
                raise ValueError(f"{path}: {key[0]} ({key[1]}) is listed twice")
            pairs[key] = pairs.get(key, 0) + n
    return pairs


def handoff_report_check(path, expected=None):
    """The hand-off report against the checked-in list (JIT_HANDOFFS),
    case by case and reason by reason, with how many hand-offs each made:
    a case and reason the run handed off that the list does not name, one
    the list names that the run did not, and one handed off another number
    of times than the list says are errors (a second compile handed off for
    the same reason, which a set of pairs could not tell, is a routing
    change too). Cases outside tests/rt (the ratcheted tests/r) are not
    listed. Returns the errors and how many hand-offs the run made in
    tests/rt."""
    expected = read_handoffs(expected or os.path.join(ROOT, JIT_HANDOFFS), counted=True)
    try:
        report = read_handoffs(path)
    except FileNotFoundError:
        report = {}
    except ValueError as e:
        # (a malformed line is the check's error, reported as the others
        # are, not a traceback that stops the run)
        return [f"the hand-off report is malformed: {e}"], 0
    # (a V2 compile no routing decided, jit.rs count_unrouted: an error in
    # any case, tests/r's too)
    unrouted = sorted((c, r) for c, r in report if r.startswith("unrouted-"))
    seen = {(c, r): n for (c, r), n in report.items() if c.startswith("tests/rt/") and not r.startswith("unrouted-")}
    errors = [f"{c} made a V2 compile no routing decided ({r}): an effectful fold could run (#1029)" for c, r in unrouted]
    for c, r in sorted(seen.keys() | expected.keys()):
        got, want = seen.get((c, r), 0), expected.get((c, r), 0)
        if want == 0:
            errors.append(f"the routing handed off {c} ({r}) {got} time(s), which {JIT_HANDOFFS} does not list")
        elif got == 0:
            errors.append(f"{JIT_HANDOFFS} lists {c} ({r}), which the routing did not hand off")
        elif got != want:
            errors.append(f"the routing handed off {c} ({r}) {got} time(s), where {JIT_HANDOFFS} says {want}")
    return errors, sum(seen.values())


def bc_report_check(path, floor=1):
    """The crosscheck report's errors and its counts, each kind's (and each
    expected class's) and "compared". An error is an unexpected difference,
    an untranslated closure, a line of no kind the crosscheck writes, or
    fewer than `floor` closures compared (BC_FLOORS): every closure compared
    has its line (same, expected or unexpected), so a step that compares
    fewer than it should, or has no report at all, is a broken setup, never
    a pass. And a report that lost or merged records:
    - the conformance's parallel cases append to one file; a record written
      in two parts let another process's land between them, giving one line
      with two records and an empty line. crosscheck.rs now writes each
      record whole under the file's lock, and each empty line is an error
      (once there is one, the lines where a second record starts are named);
    - a record that could not be written leaves `<path>.lost` (crosscheck.rs
      makes it when the write fails), which is an error whatever case lost it:
      a case without a ratchet marker fails without failing the run.
    So neither can lower the count silently."""
    errors = []
    if os.path.exists(path + ".lost"):
        errors.append(f"the crosscheck could not write a record to {path} ({path}.lost): the report is incomplete")
    try:
        with open(path) as f:
            raw = [line.rstrip("\n") for line in f]
    except FileNotFoundError:
        raw = []
    empty = sum(1 for x in raw if not x.strip())
    if empty:
        errors.append(f"{empty} empty line(s) in the crosscheck report {path}: records were merged")
    # (only where empty lines show a merge: a clean record's closure may
    # hold a kind's name, "notsame: ...", which the pattern would match)
    merged = [x for x in raw if empty and x.strip() and not x.startswith("    ") and BC_SECOND_RECORD.search(x)]
    for x in merged[:5]:
        errors.append(f"two records in one line: {x[:300]}")
    if len(merged) > 5:
        errors.append(f"... and {len(merged) - 5} more line(s) holding two records")
    lines = [x for x in raw if x.strip()]
    counts = {}
    compared = 0
    for x in lines:
        if x.startswith("    "):
            # (ROBIGO_BC_CROSSCHECK_DUMP's instruction lines)
            continue
        head = x.split(":", 1)[0] if ":" in x else ""
        kind = head.split(" ", 1)[0]
        if kind not in BC_KINDS or (kind != "expected" and head != kind):
            errors.append(f"malformed: {x}")
            continue
        if kind in ("unexpected", "untranslated"):
            errors.append(x)
        compared += kind in ("same", "expected", "unexpected")
        counts[head] = counts.get(head, 0) + 1
    if compared < floor:
        errors.append(f"compared {compared} closures, fewer than the {floor} the crosscheck report {path} "
                      f"must (BC_FLOORS)")
    counts["compared"] = compared
    return errors, counts


# Experiment A's probes and the allocation-parity probe built on them
# (crates/robigo-rtapi/tests/support/capi_test.c, docs/g3.md §15.1) keep
# external pointers only in C locals on purpose: the report may name them,
# and nothing else may appear.
EXPECTED_PIN_ROUTINES = ("capi_pp_probe", "capi_eb_probe", "rt_collects_in")


def pin_report_hits(path):
    """The pin report's lines (none if the file is missing), but the probes'."""
    try:
        with open(path) as f:
            lines = [line.rstrip("\n") for line in f if line.strip()]
    except FileNotFoundError:
        return []
    return [x for x in lines if not any(f" routine={r} " in x for r in EXPECTED_PIN_ROUTINES)]


# H8: the moving collector's policy in the job's gctorture conformance step.
# `young:N` moves the young objects at each collection and everything at
# every N-th (crates/robigo-heap/src/gc/mover.rs): a torture collection then
# costs about a plain one. N was chosen by measurement
# (docs/ledger/g3/2026-11-17-h8-young-torture.md). The nightly's full run
# (`--full-move`, .github/workflows/nightly.yml) moves everything at every
# collection, so a path that runs once is still caught by some run.
GC_MOVE_YOUNG = "young:16"

# The cases that need longer than the slow modes' 600 s in the full run,
# and how long they get: there every collection moves the whole live heap.
# The cases still run: only their timeout differs.
FULL_MOVE_SLOW = {
    # 2.4M collections of a ~5k-object live heap: ~470 s here, ~536 s for
    # main's whole step on CI, so 600 s fails on a slow runner; with the boot
    # heap frozen (the default boot since 2026-11-29) every full collection
    # also forwards the 42k frozen objects' fields: 1,319 s alone (load 4-8)
    "tests/r/memory/finalizers-self-ref-envs.R": 2700,
    # the same: killed at 600 s in the composed run, 769 s alone (load 4-8)
    "tests/r/jit/loop-closed-form.R": 1600,
    # On the nightlies of 2026-11-27 and 11-28 (runs 45984641144,
    # 46133794093) the first three were killed at 600 s and the other two
    # passed at over half of it; measured alone in this step's settings on
    # the 24-CPU workstation, eleven at once (load 23-40, 2026-11-29, main
    # ffef56b2f), each given about twice the larger of that and CI's:
    "tests/r/conditions/c-stack-overflow.R": 1500,  # 309 s here; > 600 s on CI
    "tests/r/env/cycle_reclamation.R": 3000,  # 1,493 s
    "tests/rt/jit/early-bytecode-depth.R": 1800,  # 902 s; 480 s and > 600 s on CI
    "tests/rt/jit/serialize-write.R": 1700,  # 821 s; 455-588 s on CI
    "tests/r/lang/tailcall-frames.R": 1200,  # 517 s; 461-466 s on CI
}


# The cases that need longer than the slow modes' 600 s in the job's
# GC_MOVE=young:16 gctorture step, and how long they get. Each still runs;
# every other case keeps the 600 s, so a hung unlisted case still fails in
# ten minutes (a listed one in its own time). The runner starts the listed
# cases first, so they do not start late:
YOUNG_MOVE_SLOW = {
    # a C stack overflow's deep recursion, each frame under gctorture with
    # the moving collector. In that step on CI: about 360 s (run
    # 44865825323, 2026-11-21 04:22), about 600 s (run 44883150235, 08:27,
    # passed at the limit), over 600 s (run 44896845237, #927: failed);
    # 134-248 s on the 24-CPU workstation, with its load. Not a regression:
    # the step's settings count 832-839 G user instructions at dc404c7da
    # (run 44865825323's tree) and 822 G at main 6b5d719a8 (perf stat, two
    # runs each, 2026-11-21), so the spread on CI is the runner's
    "tests/r/conditions/c-stack-overflow.R": 1200,
    # The three below, alone in this step (2026-11-21): each passed, and each
    # timed out at 600 s in it for five delegates at load 45-130. B measured
    # them on the workstation, A1 too (at load 18-24):
    #   finalizers-self-ref-envs.R  346 s (B), 267 s (A1)
    #   active-binding-read.R       302 s (B)
    #   serialize-write.R           503 s (B), 185 s (A1); it loads the compiler
    "tests/r/memory/finalizers-self-ref-envs.R": 1200,
    "tests/rt/jit/active-binding-read.R": 1200,
    "tests/rt/jit/serialize-write.R": 1200,
    # (tests/rt/jit/lazy-promise-code.R, 347 s here, is `volume` since #966:
    # its small twin runs in this step instead, in about a second)
}

# The cases the young:16 step also starts first, at its 600 s: under 300 s
# alone there (A1, 2026-11-21, load 22-48), so they need no allowance, but
# started in id order they ran alone at the step's end (#963's first run,
# loaded: 416-453 s)
YOUNG_MOVE_FIRST = {
    "tests/rt/capi/closure-mutation.R": 600,     # 177 s alone
    "tests/rt/bytecode/jit.R": 600,              # 111 s alone
    "tests/r/lang/tailcall-frames.R": 600,       # 152 s alone
}


# The cases the two gctorture conformance steps start first, at the step's
# own limit (600 s): each takes minutes under gctorture, and started in id
# order it ran alone at the step's end. (tests/rt/jit/shared-body.R, 177 s
# under gctorture and 200 s under GC_MOVE=young:16, is `volume` since #966:
# its small twin runs in these steps instead.) In #952's run 44927530340 the two steps
# took 2.7 and 3.1 minutes longer than in #941's, its 8 new cases' doing.
# The longest cases alone under the plain gctorture step (A1, 2026-11-21,
# load 20-34): serialize-write.R 256 s, active-binding-read.R 181 s,
# finalizers-self-ref-envs.R 139 s, shared-body.R 76 s (177 s at load 45),
# c-stack-overflow.R 72 s; under retry torture none is over 300 s
# (serialize-write.R 269 s, active-binding-read.R 169 s, shared-body.R 161 s),
# so neither step gives a case longer than its limit
GCTORTURE_FIRST = {
    "tests/r/conditions/c-stack-overflow.R": 600,
    "tests/rt/jit/serialize-write.R": 600,
    "tests/rt/jit/active-binding-read.R": 600,
    "tests/r/memory/finalizers-self-ref-envs.R": 600,
}


# The cases that need longer than the plain gctorture step's 600 s, and how
# long they get (the runner starts them first, as GCTORTURE_FIRST's).
# Interim: remove or lower each when its cure lands.
GCTORTURE_SLOW = {
    # Deep recursion through lapply, a collection at every allocation: on
    # main, 315.5-332.9 s on normal runners (runs 45106626186, 45108072544,
    # 45163092712), 454.3 s on a slow one (45104024474), and killed at 600 s
    # twice on 2026-11-23 (45153365818 at 66c1b0206, 45163005843 for #1004),
    # where the runner was ~1.4x slow on ordinary steps and the case >=1.8x.
    # 780 s is the most the gctorture shard's budget (26 min) holds: the
    # case starts first, so the step takes about its time, and the shard's
    # other steps took 12.26 min on the slow runner (9.38 on a normal one,
    # about 13 on a kill-class one): 26 - 13 = 13 min, about 780 s.
    # By runner image (131 jobs, 2026-11-21 to 11-23): ubuntu24/20261116.133
    # 311-342 s, no kill; .376 302-600 s, both kills (its passed runs on
    # the slowest hosts 554-589 s). #959 put the freeze's check at every
    # 16th collection on this step, which costs this case 1.37x (244 s ->
    # 335 s on .133, the case-times artifacts): the deepest stack in the
    # slice, so the largest root set to trace. H's cheaper check (#1015:
    # the direct loop at every 16th collection, the full check at every
    # 256th) takes the case under E3's environment from 670.3 to 500.6 G
    # instructions under the interim boot and from 897.4 to 493.0 G under
    # rdb (`perf stat` instructions on main 6a6a923de, before #999), and
    # #999 (the kept lapply call) cut the case's own work by about 39%
    # locally; at CI's ~2 G instructions a second that is well under 600 s.
    # Lowering or removing this allowance is A1's, on the next CI readings
    # of the case with both in
    "tests/r/conditions/c-stack-overflow.R": 780,
}


def case_timeouts(slow):
    """ROBIGO_CONF_TIMEOUTS's value for `slow` (case -> seconds)."""
    return ",".join(f"{c}={secs}" for c, secs in sorted(slow.items()))


# The crates' own tests build in the `quick` profile (release's opt-level,
# no LTO, 256 codegen units): with release's thin LTO and one codegen unit
# each test binary of robigo-rt or robigo-rtapi costs ~4-6 min of a CPU to
# build (one per crate since 2026-12-09, tests/all.rs: a cold build of all
# of them 14m51s at -j4, against 4m00s in `quick`;
# docs/ledger/g4/2026-12-08-release-crate-tests.md). Everything that judges the binary users get stays on
# release: every conformance step and mode, the boot_db step and the
# scripts that run the binary, the differential, perf. (The crates' tests
# that spawn the binary through CARGO_BIN_EXE_robigo-rt, alloc, front_end,
# sigint, cli, now spawn the quick one: they test the crates' code, and the
# release binary keeps its own steps.) The crates' tests on the full release
# profile run in the release-crate-tests shard, on main's push runs.
CRATE_TEST = ["cargo", "test", "--profile", "quick", "--locked"]

# #1035: the quick profile's robigo-rt costs more C stack per R call level
# than release's (1,392 bytes against 928; 1,904 before rtcore's
# `#[inline]`s on Cx::scope and function_context_raw), and every other
# conformance step runs release. This step runs the case that needs the most
# depth, eval-depth-limit.R (GNU R's 5,000 expressions), on the quick
# robigo-rt the crates' tests built, at GNU R's usual 8 MiB stack (the
# soft limit, as a shell's `ulimit -s` sets it): if quick's frames grow back,
# it reaches R_CStackLimit first and fails. The command is the crates' tests'
# own, packages and all, so cargo builds nothing more (a narrower `-p` would
# resolve other features and rebuild).
QUICK_STACK_CASE = "tests/r/conditions/eval-depth-limit"
QUICK_STACK_KIB = 8192


def quick_stack_step(pkgs):
    cmd = [*CRATE_TEST, *pkgs, "--test", "conformance", "--", "--exact", CONFORMANCE, "--nocapture"]
    return (f"{QUICK_STACK_CASE}.R on the quick profile's robigo-rt at an 8 MiB C stack (#1035)",
            {"ROBIGO_CONF_FILTER": QUICK_STACK_CASE},
            ["bash", "-c", f'ulimit -Ss {QUICK_STACK_KIB} && exec "$@"', "rt-ci", *cmd])


# Every run of the crates' tests comes after base's database tree is made in
# its shard, and says it must be there: robigo-rtapi's boot_db tests then run
# instead of skipping, and a tree that is missing fails them
TREE_RUNS = {"ROBIGO_RT_HOME_DB": "1"}


# The step that builds the release binary (with the conformance test), whose
# tree the next step writes. Every step that can run the rdb boot (no
# ROBIGO_RT_BOOT, once rdb is the default, or ROBIGO_RT_BOOT=rdb) needs base's
# database tree written by its own binary before it, so these two run in
# every shard of `steps` whose steps do (TREE_SHARDS), not only in modes:
# about 0.2-0.45 min for the tree; the build is one the shard made anyway.
RELEASE_BUILD_TITLE = "the release binary and the conformance, built (cargo test --release --no-run)"


def release_build():
    return (RELEASE_BUILD_TITLE, {},
            ["cargo", "test", "--release", "--locked", "-p", "robigo-rtapi", "--test", "conformance", "--no-run"])


def db_tree(binary, env=None):
    """The step that writes base's database tree with `binary`, the release
    robigo-rt its shard built first (rt_binary; scripts/rt-home-db.sh is
    given it by name)."""
    return ("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)", env or {},
            ["scripts/rt-home-db.sh", "--robigo-rt", binary])


def conformance_command():
    test = ["cargo", "test", "--release", "--locked"]
    return [*test, "-p", "robigo-rtapi", "--test", "conformance", "--", "--exact", CONFORMANCE, "--nocapture"]


# (a case under a collector mode runs many times longer than the runner's
# default 20 s allow)
SLOW = {"ROBIGO_CONF_TIMEOUT": "600"}

# The torture modes' conformance steps torture each case, not its start:
# the runtime holds them until the start is over (robigo-heap's
# ROBIGO_TORTURE_AFTER_START, a test hook; GNU R itself tortures the start,
# init_gctorture in InitMemory). The start keeps its own step, the rdb boot
# (start_torture_step), under the moving collector and gctorture from the start.
AFTER_START = {"ROBIGO_TORTURE_AFTER_START": "1"}

# The long torture steps' budget (robigo-heap's TortureBudget, a test hook):
# each process's first 20,000 forced collections (or refused builds) all run,
# then every 61st. Most cases never reach it; the ones that do are loops that
# meet the same sites again and again, and took most of these steps' time
# (docs/ledger/test-infra.md, 2026-12-23). The nightly runs the same shards
# without it (--full-torture). The start's own torture keeps no budget.
BUDGET = {"ROBIGO_TORTURE_BUDGET": "20000,61"}


def full_torture(plan):
    """`plan` with every torture step at every event (no BUDGET)."""
    return [(t, {k: v for k, v in e.items() if k not in BUDGET}, c) for t, e, c in plan]


# The start itself, tortured: under the moving collector and gctorture from
# the heap's creation (no ROBIGO_TORTURE_AFTER_START), the rdb boot runs
# this, whose start is the point (the rdb loader and its lazy-load fetches,
# the system profile, the compiler's load when the JIT is on): an
# unrooted object anywhere in it is moved under its holder and read as
# poison. The JIT is on (R_ENABLE_JIT=3, set, not the default's), so the
# compiler's namespace loads in the start; the script then fetches a few of
# base's lazy-loaded bindings and runs a loop the JIT compiles. (A package
# load, library(stats), waits for the tree to have one.)
START_SCRIPT = ('invisible(lapply(c("paste", "format", "sprintf", "regmatches", "Reduce", "tryCatch"), '
                'function(f) get(f, baseenv()))); '
                'f <- function(n) { s <- 0; for (i in seq_len(n)) s <- s + i; s }; '
                'stopifnot(f(10) == 55, f(20) == 210); cat("started\\n")')
# (GNU R's boot loads the compiler's namespace in the start when the JIT is
# on, main.c R_init_jit_enabled)
START_COMPILER = 'stopifnot("compiler" %in% loadedNamespaces()); '


def start_torture_step():
    """The step that runs START_SCRIPT under the default boot (rdb, pinned)
    with the start tortured."""
    return ("the start tortured: the rdb boot under ROBIGO_GC_MOVE=1 and gctorture from the heap's creation",
            # (set outright: an inherited hold or R_GCTORTURE=0 would take
            # the start's torture away)
            {"ROBIGO_RT_BOOT": "rdb", "R_GCTORTURE": "1", "R_GCTORTURE_WAIT": "1", "ROBIGO_GCTORTURE": "1",
             "ROBIGO_GC_MOVE": "1", **FREEZE_OFF, "ROBIGO_TORTURE_AFTER_START": "0", "R_ENABLE_JIT": "3"},
            [rt_binary(), "--vanilla", "-e", START_COMPILER + START_SCRIPT])


# TEMPORARY (2026-11-23): two cases given 60 s in the conformance steps
# that run at the runner's default 20 s, because each failed local gates
# three times tonight on a box at load 46-66 (24 CPUs):
#   tests/rt/env/large-frames.R       6.7-7.3 s alone under the rdb boot (E),
#                                     20.0 s at load ~26; 5.6-6.3 s on CI
#   tests/rt/stress/finalizer-depths.R 12.1-15.6 s on a loaded box, 25 s once
# To be re-decided from the first quiet measurement with the machine-wide
# slot pool (ROBIGO_CONF_SLOTS_DIR), which starts a case's clock when it
# takes its slot: dropped then if both sit well under 10 s.
DEFAULT_STEP_SLOW = {
    "tests/rt/env/large-frames.R": 60,
    "tests/rt/stress/finalizer-depths.R": 60,
}


def every_cpu(steps):
    """The steps, with the conformance runner given a case per CPU in each
    conformance step: those run one test alone (`--exact`), so the cases may
    use every CPU (the runner's default, 2, is for a cargo test that shares
    the machine with other test binaries). The runner starts the cases named
    in ROBIGO_CONF_TIMEOUTS first. And each conformance step at the default
    timeout (no ROBIGO_CONF_TIMEOUT) gets DEFAULT_STEP_SLOW's allowances."""
    jobs = str(os.cpu_count() or 2)
    out = []
    for t, e, c in steps:
        if CONFORMANCE in c and "--exact" in c:
            e = {**e, "ROBIGO_CONF_JOBS": jobs}
            # (the effective environment: the step's over the caller's, as
            # run_steps runs it. A global timeout, the step's or the
            # caller's, means no default-timeout allowances; the case lists
            # merge, the defaults first, then the caller's, then the step's)
            # (present, even empty, is set: the runner reads it so)
            if "ROBIGO_CONF_TIMEOUT" not in e and "ROBIGO_CONF_TIMEOUT" not in os.environ:
                def named(v):
                    out = {}
                    for i in v.split(","):
                        if not i.strip():
                            continue
                        k, _, s = i.rpartition("=")
                        if not k.strip() or not s.strip().isdigit():
                            # (the runner's own message for it)
                            raise SystemExit(f"rt-ci: ROBIGO_CONF_TIMEOUTS: {i!r} is not CASE=SECS")
                        if k.strip() in out:
                            # (the runner refuses one list naming a case twice)
                            raise SystemExit(f"rt-ci: ROBIGO_CONF_TIMEOUTS names {k.strip()!r} twice")
                        out[k.strip()] = int(s)
                    return out
                e["ROBIGO_CONF_TIMEOUTS"] = case_timeouts({**DEFAULT_STEP_SLOW,
                                                           **named(os.environ.get("ROBIGO_CONF_TIMEOUTS", "")),
                                                           **named(e.get("ROBIGO_CONF_TIMEOUTS", ""))})
        out.append((t, e, c))
    return out


def full_move_steps():
    """The nightly's full run (`--full-move`): the conformance slice under
    gctorture, every collection moving everything it may."""
    full_slow = case_timeouts(FULL_MOVE_SLOW)
    return every_cpu([
        ("the R_HOME tree (scripts/rt-home.sh)", {}, ["scripts/rt-home.sh"]),
        release_build(),
        db_tree(rt_binary()),
        # the default boot with the boot heap frozen, as the young:16 step
        # (docs/ledger/g3/2026-11-29-h-mover-freeze.md): everything but the
        # frozen objects moves at every collection
        ("conformance under ROBIGO_GC_MOVE=1 with gctorture (every collection moves everything), "
         "the boot heap frozen",
         {**MOVING_PINNED, "ROBIGO_GCTORTURE": "1", "ROBIGO_GC_MOVE": "1", **FREEZE_ON, **AFTER_START, **SLOW,
          "ROBIGO_CONF_TIMEOUTS": full_slow},
         conformance_command()),
    ])


# What the moving conformance plans pin, whatever the caller's shell says:
# the default boot (not the source boot, which an exported
# ROBIGO_RT_BOOT=stage0 would select), no freeze check (refused under a mover: the start would
# abort) and no skips but their own.
MOVING_PINNED = {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_GC_FREEZE_CHECK": "0", "ROBIGO_CONF_SKIP": ""}


# The cases --boot-move does not run: with the freeze off every collection
# moves the boot heap too (base and the compiler, 42k objects), and these did
# not finish in their time there (docs/verification.md, "The boot objects
# moved after the start": 18 on the flip's branch, 9 more on main 7e97e9f9a,
# 2026-11-29, each at 600 s or its allowance, none with a wrong output). Each still runs in --full-move (test-rt-ci checks
# it). The list may only shrink: a case that fits again leaves it, and a new
# case that does not fit is given an allowance or made smaller, not listed.
BOOT_MOVE_SKIP = [
    "tests/r/basics/for-seq-by.R",
    "tests/r/basics/for-seq-length.R",
    "tests/r/basics/frame-self-cycles.R",
    "tests/r/conditions/c-stack-overflow.R",
    "tests/r/conditions/eval-depth-limit.R",
    "tests/r/env/cycle_reclamation.R",
    "tests/r/jit/loop-closed-form-super.R",
    "tests/r/jit/loop-closed-form.R",
    "tests/r/jit/loop-seq-length.R",
    "tests/r/jit/loop-vectors.R",
    "tests/r/jit/native-closures-lists.R",
    "tests/r/jit/native-closures-setindex.R",
    "tests/r/jit/native-closures-state.R",
    "tests/r/jit/nested-arith-args.R",
    "tests/r/lang/exec-tail-frames.R",
    "tests/r/lang/tailcall-frames.R",
    "tests/r/memory/auto-cycles.R",
    "tests/r/memory/finalizers-self-ref-envs.R",
    "tests/r/subset/copy-semantics-loops.R",
    "tests/rt/jit/serialize-write.R",
    "tests/rt/memory/freeze-phase1-parent.R",
    "tests/rt/parse/parse-grammar-error-remainder.R",
    "tests/rt/parse/parse-if-else-lookahead.R",
    "tests/rt/rng/rngkind.R",
    "tests/rt/rng/set-seed.R",
    "tests/rt/sort/random.R",
    "tests/rt/stress/finalizer-depths.R",
]


def boot_move_steps():
    """The nightly's boot-move run (`--boot-move`): the conformance slice
    under gctorture, every collection moving everything, the boot heap's
    freeze off, so that the boot objects (base and the compiler) move after
    the start too. The steps that move with the freeze on leave them where
    they are; this keeps a stale pointer into one caught (the council's
    ruling, docs/ledger/g3/2026-11-29-h-mover-freeze.md). One collection
    after the start moves 42,727 objects here and 339 with the freeze on."""
    return every_cpu([
        ("the R_HOME tree (scripts/rt-home.sh)", {}, ["scripts/rt-home.sh"]),
        release_build(),
        db_tree(rt_binary()),
        # the witness: the boot objects do move here, every night (a step
        # whose freeze came back on would pass its cases and move none)
        ("one collection after the start moves the boot objects (the witness, ROBIGO_GC_STATS)",
         {**MOVING_PINNED, "ROBIGO_GC_MOVE": "1", **FREEZE_OFF, **AFTER_START, "ROBIGO_GC_STATS": "1",
          "ROBIGO_GCTORTURE": "0", "R_DEFAULT_PACKAGES": "NULL"},
         [sys.executable, "-c", BOOT_MOVE_WITNESS, rt_binary()]),
        ("conformance under ROBIGO_GC_MOVE=1 with gctorture, the boot heap's freeze off (the boot objects move)",
         {**MOVING_PINNED, "ROBIGO_GCTORTURE": "1", "ROBIGO_GC_MOVE": "1", **FREEZE_OFF, **AFTER_START, **SLOW,
          "ROBIGO_CONF_TIMEOUTS": case_timeouts({k: v for k, v in FULL_MOVE_SLOW.items() if k not in BOOT_MOVE_SKIP}),
          "ROBIGO_CONF_SKIP": ",".join(BOOT_MOVE_SKIP)},
         conformance_command()),
    ])


# --boot-move's witness: robigo-rt (argv[1]) collects once after its start
# (the step's environment: the mover on, held until the start is over, so
# that only that collection's moves count; the freeze off; ROBIGO_GC_STATS),
# and the stats it prints at exit must say the collection moved at least
# BOOT_MOVE_WITNESS_MIN objects: the boot heap is 42,388 frozen objects with
# the freeze on (339 moved then), 42,727 moved with it off (2026-11-29).
BOOT_MOVE_WITNESS_MIN = 40000
BOOT_MOVE_WITNESS = f"""
import re, subprocess, sys
p = subprocess.run([sys.argv[1], "--vanilla", "-e", "invisible(gc())"], capture_output=True, text=True)
m = re.search(r"robigo gc: moved ([0-9]+) objects", p.stderr)
n = int(m.group(1)) if m else -1
print(f"rt: the boot-move witness: one collection after the start moved {{n}} objects (at least {BOOT_MOVE_WITNESS_MIN})")
sys.exit(0 if p.returncode == 0 and n >= {BOOT_MOVE_WITNESS_MIN} else 1)
"""


# The cases that need longer than the slow modes' 600 s in the nightly's
# freeze check (`--freeze-check`), and how long they get: there every
# collection runs the check's direct loop over the frozen objects, and
# every 16th its full check too (the independent trace and the
# comparison). Measured under gctorture at ROBIGO_GC_FREEZE_CHECK=1 under
# M1's loader on the 24-CPU workstation, the seven at once (load 35-40,
# 2026-11-21; jit.R alone: 536 s), each given about twice that; under the
# default boot (rdb, the compiler frozen, ROBIGO_GC_FREEZE_CHECK=1,16;
# 2026-11-29, main ba6bb64b7, the slice at once on 24 CPUs) most take far
# less (jit.R 1.6 s, serialize-write.R 161 s), and the ones the rdb run
# needs are named below it:
FREEZE_CHECK_SLOW = {
    "tests/r/jit/loop-closed-form-super.R": 1500,  # 719 s
    "tests/rt/bytecode/jit.R": 2400,  # 1,150 s
    "tests/rt/capi/closure-mutation.R": 2400,  # 1,160 s
    "tests/r/conditions/c-stack-overflow.R": 2800,  # 1,387 s
    "tests/rt/jit/active-binding-read.R": 2900,  # 1,431 s
    "tests/rt/jit/serialize-write.R": 3600,  # 1,795 s
    "tests/r/memory/finalizers-self-ref-envs.R": 4400,  # 2,180 s
    # killed at 600 s on the nightlies of 2026-11-27 and 11-28; measured
    # alone as FULL_MOVE_SLOW's (eleven at once, load 23-40, 2026-11-29)
    "tests/r/env/cycle_reclamation.R": 4200,  # 2,053 s
    "tests/rt/jit/early-bytecode-depth.R": 2500,  # 1,233 s
    "tests/r/lang/tailcall-frames.R": 2500,  # 867 s under M1; 1,211 s under rdb
    # ratcheted for robigo-rt on 2026-11-29 (#1071): killed at 600 s under
    # M1's loader (load 25-30, main 7e97e9f9a); 1,146 s under rdb
    "tests/r/jit/loop-closed-form.R": 2400,
    # under rdb, in the slice at once (ba6bb64b7, 2026-11-29): the first
    # timed out, the others finished under 600 s and are given headroom:
    "tests/r/lang/exec-tail-frames.R": 1200,  # killed at 600 s; 241 s alone
    "tests/r/memory/auto-cycles.R": 1000,  # 477 s
    "tests/r/jit/nested-arith-args.R": 900,  # 407 s
    "tests/rt/stress/finalizer-depths.R": 800,  # 372 s
    "tests/r/jit/loop-vectors.R": 800,  # 352 s
    "tests/rt/rng/set-seed.R": 700,  # 306 s
}


# --freeze-check's period: the direct loop at every collection, the full
# check (the independent trace, I2, I3, the comparison) at every 16th. The
# full check at every collection over the default boot's 42k frozen
# objects ran over 100 minutes without finishing the slice (3.7M full
# checks, none failing; 2026-11-29), past the nightly job's 120; at 1,16
# the slice took 35.8 minutes (M1's loader at 1: 29.6). CI's E3 step checks
# every 16th collection, and its full check every 16th check (its
# ROBIGO_GC_FREEZE_CHECK=16,16,524288).
FREEZE_CHECK_NIGHTLY = "1,16"


def freeze_check_steps():
    """The nightly's freeze check (`--freeze-check`): the conformance slice
    under gctorture with the freeze's direct check (each ordinary child of
    a frozen object marked) at every collection, and its full check (the
    frozen graph's reachability and list, against an independent trace) at
    the freezing collection and every 16th after (FREEZE_CHECK_NIGHTLY).
    CI's E3 step checks every 16th collection (the ledger's amendment to
    #948 (c), docs/ledger/g3/2026-11-21-h-boot-freeze-check.md); this run
    keeps the direct check at every collection, and the full check far
    more often than E3's."""
    return every_cpu([
        # (the tools cases need the tree: without it they skip, Sol r7 S13)
        ("the R_HOME tree (scripts/rt-home.sh)", {}, ["scripts/rt-home.sh"]),
        release_build(),
        db_tree(rt_binary()),
        # (the default boot, pinned: an exported ROBIGO_RT_BOOT=stage0 would
        # check the source boot's heap instead; and no mover, under which
        # the heap refuses the check at its start)
        ("conformance under gctorture, the freeze checked at every collection (in full at every 16th)",
         {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_GC_MOVE": "0", "ROBIGO_GCTORTURE": "1", **FREEZE_ON, "ROBIGO_GC_FREEZE_CHECK": FREEZE_CHECK_NIGHTLY,
          "ROBIGO_GC_FREEZE_CHECK_REPORT": FREEZE_REPORT,
          **AFTER_START, **SLOW, "ROBIGO_CONF_TIMEOUTS": case_timeouts(FREEZE_CHECK_SLOW)},
         conformance_command()),
    ])


# The cargo features that compile ROBIGO_RETRY_TORTURE and ROBIGO_POISON_DEAD
# in (robigo-rtcore's and robigo-rt's Cargo.toml): only the last steps build
# with them, all with both, so that they share one build.
CHECK_FEATURES = "robigo-rtcore/retry-torture,robigo-rt/poison-dead"

# The steps' name for the build without robigo-rt's `jit` feature (the
# feature-builds shard): the VM as the top tier, no Cranelift
NO_JIT = "robigo-rt without the native JIT (no `jit` feature)"


def rt_binary(target=None):
    """The release robigo-rt the release tests built in `target` (default:
    cargo's target directory, as `metadata()` gives it), which
    scripts/rt-home-db.sh is given by name. The one place that names the
    binary's path in a target."""
    return os.path.join(target or metadata()["target_directory"], "release", "robigo-rt")


# The jit slice under GNU R's compile path (the council's ruling of
# 2026-12-01 on #1029, its step 2): robigo-rt's ROBIGO_RT_COMPILER=always,
# every JIT compile cmp.R's (R_cmpfun1's tryCmpfun for a closure,
# R_compileAndExecute's tryCompile for a top-level loop), its byte code
# translated. Every compile case must pass here, marked or not
# (ROBIGO_CONF_REQUIRE, the ids in ALWAYS_REQUIRED, each of which must
# run): the unmarked ones fail at the default compiler, robigo-rt's Rust
# one, until the ruling's step 3 routes them to cmp.R.
ALWAYS_REQUIRED = "tests/rt/always-required.txt"
# The S3 dispatches cmp.R makes in that step, logged (ROBIGO_DISPATCH_LOG,
# crates/robigo-rt/src/dispatch_log.rs) and checked after it against
# CMP_DISPATCH, the closed table of the method names the routing watches
# (scripts/rt-cmp-dispatch.py, whose own step checks cmp.R's compile of
# every closure of base and the compiler)
DISPATCH_LOG = os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-cmp-dispatch-{os.getpid()}.txt")
CMP_DISPATCH = "tests/rt/cmp-dispatch.txt"
# The fewest dispatches the jit slice's log must hold: 68,701 when the
# table was made, so a floor of 10,000 catches a log that stopped writing
DISPATCH_FLOOR = 10000
ALWAYS_COMPILER = {"ROBIGO_RT_COMPILER": "always", "ROBIGO_CONF_FILTER": "tests/rt/jit/",
                   "ROBIGO_CONF_REQUIRE": os.path.join(ROOT, ALWAYS_REQUIRED), "ROBIGO_DISPATCH_LOG": DISPATCH_LOG}


def witness_step(conformance):
    """The step that runs the conformance with the routing witnessed and
    its hand-offs reported (both checked after it: run_steps)."""
    return ("conformance with the JIT's routing witnessed (ROBIGO_JIT_WITNESS: cmp.R compiles each compile "
            "robigo-rt keeps, with nothing to see) and its hand-offs checked against " + JIT_HANDOFFS,
            {"ROBIGO_JIT_WITNESS": WITNESS_REPORT, "ROBIGO_JIT_HANDOFF_REPORT": HANDOFF_REPORT}, conformance)


def always_compiler_step(conformance):
    """The step that runs the jit slice with the JIT's compiles by cmp.R."""
    return ("conformance of the jit slice with the JIT's compiles by cmp.R (ROBIGO_RT_COMPILER=always), "
            "every compile case required", ALWAYS_COMPILER, conformance)


def cmp_dispatch_step():
    """The step that compiles every closure of base and the compiler with
    cmp.R, its dispatches checked against CMP_DISPATCH."""
    return ("cmp.R's S3 dispatches in a compile of every closure of base and the compiler, against "
            + CMP_DISPATCH + " (scripts/rt-cmp-dispatch.py)", {},
            ["python3", "scripts/rt-cmp-dispatch.py", "--robigo-rt", rt_binary()])


def jit_sweep_step():
    """The step that compiles malformed calls of every handler of cmp.R's
    tables, routed and by cmp.R, against GNU R's recorded outcomes: the
    routing hands off (`stop`) each call cmp.R stops on, and keeps only
    what cmp.R compiles, witnessed (scripts/rt-jit-sweep.py)."""
    return ("the JIT's compile of malformed calls of cmp.R's inline handlers, routed and by cmp.R, against GNU R's "
            "recorded outcomes (scripts/rt-jit-sweep.py)", {},
            ["python3", "scripts/rt-jit-sweep.py", "--robigo-rt", rt_binary()])


def steps(crates):
    """(title, extra environment, command) for each step of the job."""
    pkgs = [x for c in crates for x in ("-p", c)]
    test = ["cargo", "test", "--release", "--locked"]
    crate = CRATE_TEST
    skip = ["--", "--skip", CONFORMANCE]
    conformance = conformance_command()
    slow = SLOW
    out = [
        # robigo-rt's R_HOME tree (scripts/rt-home.sh): the
        # conformance cases that need it (`.requires` r-home-tools) run
        ("the R_HOME tree (scripts/rt-home.sh)", {}, ["scripts/rt-home.sh"]),
        # the release binary users get, which the steps below run (base's
        # database tree, boot_db, the scripts): built as the conformance step
        # builds it (its features), since the crates' tests build quick
        release_build(),
        # robigo-rt's default boot (L5, GNU R's: base from base's database):
        # the database, written by this robigo-rt booted from base's source,
        # then base booted from it (crates/robigo-rtapi/tests/boot_db.rs). Before every
        # step whose tests read it (robigo-rtapi's boot_db tests, in each run
        # of the crates' tests), so a stale tree is rebuilt first (its stamp
        # names the source tree, the script and the binary) and those tests
        # run instead of skipping on a fresh checkout (TREE_RUNS)
        db_tree(rt_binary()),
        start_torture_step(),
        ("the crates' tests (quick profile)", TREE_RUNS, [*crate, *pkgs, *skip]),
        *([quick_stack_step(pkgs)] if "robigo-rtapi" in crates else []),
        ("boot from base's database (ROBIGO_RT_BOOT=rdb)", {"ROBIGO_RT_HOME_DB": "1"},
         [*test, "-p", "robigo-rtapi", "--test", "boot_db", *skip]),
        # the default boot (L5: base from the tree's base.rdb, as GNU R
        # boots): the ratcheted conformance under it, plain and with the
        # byte-code crosscheck, each failing on a ratcheted case that fails
        # or an unexpected or untranslated closure.
        # The tree has its translation cache (C1, crates/robigo-rt/src/tcache.rs,
        # beside it: rt-home-db.sh), so these steps run with it; the crosscheck
        # step compares every cached translation with a fresh one too. The
        # same cases with the cache off must pass as well: the cache changes
        # nothing a case sees
        ("conformance (tests/rt, ratcheted tests/r; GNU R 4.6.2; the default boot, rdb)", {}, conformance),
        ("conformance under the rdb boot without the translation cache (ROBIGO_TRANSLATION_CACHE=0)",
         {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_TRANSLATION_CACHE": "0"}, conformance),
        # G6 start images (docs/namespace-snapshot.md, Verification): the rdb
        # conformance slice with start images on (warm hits) and under
        # ROBIGO_START_IMAGE=verify (structural Isolate + heap comparison) must
        # match the images-off run identically.
        ("conformance under the rdb boot with start images on (ROBIGO_START_IMAGE=1)",
         {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_START_IMAGE": "1"}, conformance),
        ("conformance under the rdb boot with start-image verify (ROBIGO_START_IMAGE=verify)",
         {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_START_IMAGE": "verify"}, conformance),
        # the cache as damaged input: a corrupted file's entries are misses,
        # every start ends as a start does (no signal, no panic, no hang); and
        # a database changed under its stamp (two records swapped) makes its
        # entries stale-record misses, never other code
        ("the translation cache as damaged input (scripts/rt-tcache-mutate.py)", {},
         ["python3", "scripts/rt-tcache-mutate.py", "--robigo-rt", rt_binary(), "--pkg", "base", "--pkg", "compiler",
          "--runs", "300", "--seed", "1", "--swap-runs", "40"]),
        # the same for a package the tree's writer covers beyond base and
        # the compiler (stats4, under a start that uses it) and for an
        # installed package's cache, which its CMD INSTALL writes
        ("the translation cache as damaged input: stats4 and an installed package (scripts/rt-tcache-mutate.py)", {},
         ["python3", "scripts/rt-tcache-mutate.py", "--robigo-rt", rt_binary(), "--pkg", "stats4", "--pkg", "installed",
          "--runs", "150", "--seed", "1"]),
        # G6's heap images (crates/robigo-heap/src/image) as damaged input:
        # an image whose header or tables are damaged, or whose length
        # changed, is a miss with a reason, never a load, a signal, a panic
        # or a hang; tables forged under the key end the tables' own checks
        # as a miss or an accepted table. The image is robigo-heap's
        # (its heap_image example, which the script builds), not a tree's
        ("heap images as damaged input (scripts/heap-image-mutate.py)", {},
         ["python3", "scripts/heap-image-mutate.py", "--runs", "300", "--rehash-runs", "150", "--seed", "1"]),
        # #976: hostile byte code (mutated code vectors through mkCode and
        # bcClose) ends as R code ends: no signal, no panic, and a start
        # still running at the limit stops at SIGINT. The corpus (the
        # mutations that crashed before) replayed, then a fixed random batch.
        # A fixed seed makes this a regression test, not a search, so a PR
        # never fails on a seed its own log cannot reproduce. The search
        # (--seed auto, a new seed each run, its failures written out for
        # the corpus with --failures-out) is run by hand today; no workflow
        # runs it yet (the nightly's wiring is A1's third runner PR)
        ("hostile byte code through the translator (scripts/rt-bc-mutate.py, #976)", {},
         ["python3", "scripts/rt-bc-mutate.py", "--robigo-rt", rt_binary(), "--processes", "24", "--batch", "100",
          "--seed", "1", "--limit", "10"]),
        ("conformance under the rdb boot with ROBIGO_BC_CROSSCHECK=1 (base.rdb's closures against the "
         "from-source compiler's)",
         {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_BC_CROSSCHECK": "1", "ROBIGO_BC_CROSSCHECK_REPORT": BC_REPORT_RDB},
         conformance),
        # the boot heap's freeze is on by default (the steps above run with
        # it, its check off); the heap without it
        ("conformance with the boot heap's freeze off (ROBIGO_GC_FREEZE=0)", FREEZE_OFF, conformance),
        always_compiler_step(conformance),
        cmp_dispatch_step(),
        jit_sweep_step(),
        witness_step(conformance),
        # docs/g3.md §15.3 E5: the same cases and recordings under each
        # observation mode, but those whose `.requires` names the identity
        # the mode gives up (robigo-conformance's KNOWN_FEATURES)
        ("conformance under ROBIGO_NO_INPLACE=1 (every in-place write copies)",
         {"ROBIGO_NO_INPLACE": "1"}, conformance),
        ("conformance under ROBIGO_MATERIALIZE=1 (every argument slot materialized)",
         {"ROBIGO_MATERIALIZE": "1"}, conformance),
        # the identity tests pin production and check the mode's side
        # themselves (tests/attrib.rs, tests/subset.rs)
        ("ROBIGO_NO_INPLACE=1 (every in-place write copies)",
         {**TREE_RUNS, **{"ROBIGO_NO_INPLACE": "1"}}, [*crate, *pkgs, *skip]),
        # with a collection due almost always, the check makes any &Cx
        # request of LARGE bytes or more panic where it is made: such a
        # request goes through cx.alloc_rooted (docs/g3.md §3 item 3)
        # the boot heap's freeze (robigo-heap's freeze.rs): its invariant
        # checked at every collection here, where every allocation collects
        # (the move modes below leave the freeze off). The robigo-rt these
        # tests spawn tortures each case, not its start (AFTER_START, as the
        # torture conformance steps; the start's own torture is the
        # start-torture step's): a tortured rdb start costs ~8 s, and cli.rs
        # and alloc.rs spawn dozens. The in-process tests torture from the
        # heap's creation (only robigo-rtapi's front end reads the variable)
        ("gctorture (collect at every allocation) and the GC stats check",
         {**TREE_RUNS, **{"ROBIGO_GCTORTURE": "1", "ROBIGO_GC_STATS": "check", **FREEZE_ON, "ROBIGO_GC_FREEZE_CHECK": "1",
                          **AFTER_START, **BUDGET}},
         [*crate, *pkgs, *skip]),
        # docs/g3.md §15.3 E3: the rt slice under the collector modes. The
        # freeze's check at every 16th collection for the first 524,288
        # collections and every 64th after: at every one it traces the heap
        # twice per allocation (tests/rt/bytecode/jit.R: 536 s against 97 s
        # without it, past the case timeout). Under rdb's 42k frozen objects,
        # only the three >1M-collection outliers (finalizers-self-ref-envs,
        # cycle_reclamation, tailcall-frames; 64% of the slice's collections)
        # cross 524,288, leaving the other 973/976 cases at their full 16,16
        # rate. Its comparison with the independent trace, whose cost grows
        # with the stack (c-stack-overflow.R 1.37x at every check), and I2
        # and I3: the persistent-state parts, a full check at each process's
        # freezing collection (checked whatever the period: a marking defect
        # is caught where it first runs) and every 16th check after, so every
        # case gets one; the direct loop, whose defect is transient, at every
        # check (the 2026-11-21 check ledger's notes of 2026-11-24 and
        # 2026-11-27); the step fails if no full check ran (run_steps)
        ("conformance under gctorture (E3)",
         {"ROBIGO_GCTORTURE": "1", **FREEZE_ON, "ROBIGO_GC_FREEZE_CHECK": "16,16,524288", "ROBIGO_GC_FREEZE_CHECK_REPORT": FREEZE_REPORT,
          **AFTER_START, **BUDGET, **slow, "ROBIGO_CONF_TIMEOUTS": case_timeouts({**GCTORTURE_FIRST, **GCTORTURE_SLOW})}, conformance),
        # every argument a PROMSXP at call entry (GNU R's representation,
        # through the same binding-kind transitions): docs/g3.md §16's
        # ROBIGO_MATERIALIZE=1. Every rt crate, as the steps above: cargo
        # turns a selected crate's dev-dependency features on (robigo-rtcore's
        # robigo-heap/test-support), so `-p robigo-rt` alone rebuilt heap and
        # every crate above it (6 minutes in CI)
        ("ROBIGO_MATERIALIZE=1 (every argument slot materialized)",
         {**TREE_RUNS, **{"ROBIGO_MATERIALIZE": "1"}}, [*crate, *pkgs, *skip]),
        # docs/g3.md §16 (H3): the debug moving collector, at every
        # collection gctorture makes due; the spawned robigo-rt's from the end
        # of its start (AFTER_START, as above): with the freeze off its heap
        # moves whole, base and the compiler too (one rdb spawn: 374
        # collections after the start, 15,967,295 objects moved)
        ("ROBIGO_GC_MOVE (move every movable object at every collection), with gctorture",
         {**TREE_RUNS, **{"ROBIGO_GCTORTURE": "1", "ROBIGO_GC_MOVE": "1", **FREEZE_OFF, **AFTER_START, **BUDGET}},
         [*crate, *pkgs, *skip]),
        # H8: the young objects at each collection, everything at every N-th;
        # the nightly runs it with every collection moving everything. The
        # default boot with the boot heap frozen (the council's ruling,
        # docs/ledger/g3/2026-11-29-h-mover-freeze.md): the frozen objects
        # stay where they are and the rest moves; the boot objects move in
        # the start-torture steps and in the nightly's --boot-move
        (f"conformance under ROBIGO_GC_MOVE={GC_MOVE_YOUNG} with gctorture, the boot heap frozen (E3)",
         {**MOVING_PINNED, "ROBIGO_GCTORTURE": "1", "ROBIGO_GC_MOVE": GC_MOVE_YOUNG, **FREEZE_ON, **AFTER_START, **BUDGET, **slow,
          "ROBIGO_CONF_TIMEOUTS": case_timeouts({**GCTORTURE_FIRST, **YOUNG_MOVE_FIRST, **YOUNG_MOVE_SLOW})}, conformance),
        # D5's frame recycling (docs/g3.md §16): every frame that would be recycled
        # is poisoned and held back instead, so a frame that escaped without
        # its ESCAPED bit panics where it is used next
        ("ROBIGO_FRAME_QUARANTINE=1 (recycled frames poisoned and held back)",
         {**TREE_RUNS, **{"ROBIGO_FRAME_QUARANTINE": "1"}}, [*crate, *pkgs, *skip]),
        ("ROBIGO_FRAME_QUARANTINE=1, conformance",
         {"ROBIGO_FRAME_QUARANTINE": "1"},
         conformance),
        # docs/g3.md §16 (H3): the pin report; `main` fails the job on any line
        ("ROBIGO_GC_PIN_REPORT (no weak reference decided while a C word reaches its key)",
         {**TREE_RUNS, **{"ROBIGO_GC_PIN_REPORT": PIN_REPORT}}, [*crate, *pkgs, *skip]),
        # docs/g3.md §15.3 E3 and E4, on the release binary the steps above
        # built: the stress script in fresh processes (the ledger's runs take
        # 30 per profile), and the overshoot of every slice against max(32
        # MiB, 10% of the live heap)
        ("the stress script, 3 runs per profile (E3, scripts/rt-stress.sh)", {}, ["scripts/rt-stress.sh", "--runs", "3"]),
        ("overshoot on every slice (E4, scripts/rt-overshoot.py)", {}, ["python3", "scripts/rt-overshoot.py"]),
        # E9: the slice under a small vector heap and limit, and allocations
        # refused once after visible effects (ROBIGO_FAIL_ALLOC_AT)
        ("conformance under a small vector limit (E9)", {"R_VSIZE": "4M", "R_MAX_VSIZE": "16M"}, conformance),
        ("injected allocation failures (E9, scripts/rt-fail-alloc.py)", {},
         ["python3", "scripts/rt-fail-alloc.py", "--points", "400"]),
        # A4 (docs/g3.md §16, ROBIGO_BUILTIN_DIFF): every row of
        # tests/builtin-diff/rows.toml against GNU R 4.6.2's records (CI's
        # builtin-diff-data job; locally made with docker), the known/
        # ratchet held, then the planted-divergence check on a build with
        # robigo-rtbuiltins/diff-plant (before the retry-torture step, which
        # rebuilds without it)
        ("builtin differential and its planted divergences (A4, scripts/builtin-diff.py ci)", {},
         ["python3", "scripts/builtin-diff.py", "ci"]),
        # E9 (docs/g3.md §16): every `&Cx` build's first allocation refused
        # once, so each build's retry runs. The mode is compiled in only with
        # robigo-rtcore's feature, in a build (CHECK_FEATURES, with robigo-rt's
        # poison-dead) made for the last steps alone, this one and the two
        # poison-dead steps after it: every step above tests the binary users
        # get (cargo keeps both builds). With ROBIGO_GC_MOVE=1 as well it takes
        # about 20 minutes, so that run is by hand (g3.md §16).
        # this build's binary (it replaces the release one) and base's
        # database tree written by it, before any step runs it: at an rdb
        # default every one of them boots from that tree
        ("ROBIGO_RETRY_TORTURE's build (with poison-dead), built (cargo test --release --no-run)", {},
         [*test, "-p", "robigo-rtapi", "--features", CHECK_FEATURES, "--test", "conformance", "--no-run"]),
        ("base's database tree for ROBIGO_RETRY_TORTURE's build (scripts/rt-home-db.sh)", {},
         ["scripts/rt-home-db.sh", "--robigo-rt", rt_binary()]),
        ("conformance under ROBIGO_RETRY_TORTURE=1 (E9: every build's retry runs once)",
         {"ROBIGO_RETRY_TORTURE": "1", **AFTER_START, **BUDGET, **slow},
         [*test, "-p", "robigo-rtapi", "--features", CHECK_FEATURES, "--test", "conformance", "--",
          "--exact", CONFORMANCE, "--nocapture"]),
        # C1 (#979, the bot's round 2): a translation-cache verification whose
        # fresh translation stops for a retry compares nothing. Under
        # ROBIGO_RETRY_TORTURE every fresh translation of a verification
        # stops once inside it, so the case is certain, not lucky: the boot
        # test that verifies a start under the knob, on the tree above
        # (TREE_RUNS: a missing or stale tree fails, not skips; and the test
        # fails, not skips, if the build has no retry-torture)
        ("a translation-cache verification under ROBIGO_RETRY_TORTURE=1 compares nothing for a retry "
         "(tests/boot_db.rs)", {**TREE_RUNS, "ROBIGO_REQUIRE_RETRY_TORTURE": "1"},
         [*test, "-p", "robigo-rtapi", "--features", CHECK_FEATURES, "--test", "boot_db", "--",
          "--exact", "a_verification_stopped_for_a_retry_compares_nothing"]),
        # C1-PZ (docs/g3.md §16): a dead slot (a register's last use, D9's
        # clears; the slots a scope's restore frees) holds a poison naming
        # where it died, and a read of it panics: robigo-rt's tests, with
        # tests/poison.rs's planted early clear, then the conformance
        ("ROBIGO_POISON_DEAD=1 (dead slots poisoned), robigo-rt's tests and the planted early clear",
         {"ROBIGO_POISON_DEAD": "1"},
         [*crate, "-p", "robigo-rt", "--features", CHECK_FEATURES, *skip]),
        ("ROBIGO_POISON_DEAD=1, conformance",
         {"ROBIGO_POISON_DEAD": "1"},
         [*test, "-p", "robigo-rtapi", "--features", CHECK_FEATURES, "--test", "conformance", "--",
          "--exact", CONFORMANCE, "--nocapture"]),
        # robigo-rt without its `jit` feature (G5 W1): the bytecode VM as the
        # top tier, Cranelift not compiled, as on wasm32. Its conformance on
        # the same recordings shows the build without the native tier is the
        # ROBIGO_JIT=0 runtime (crates/robigo-rt/src/native_jit/mod.rs), on
        # its own binary and tree (it replaces the retry-torture build's, so
        # it comes after every step that runs that one)
        (f"{NO_JIT}, built (cargo test --release --no-run --no-default-features)", {},
         [*test, "-p", "robigo-rtapi", "--no-default-features", "--test", "conformance", "--no-run"]),
        (f"base's database tree for {NO_JIT} (scripts/rt-home-db.sh)", {},
         ["scripts/rt-home-db.sh", "--robigo-rt", rt_binary()]),
        (f"conformance of {NO_JIT}", {},
         [*test, "-p", "robigo-rtapi", "--no-default-features", "--test", "conformance", "--",
          "--exact", CONFORMANCE, "--nocapture"]),
    ]
    return every_cpu(out)


# CI's rt jobs (.github/workflows/ci.yml), each one shard of the steps,
# built in each job and run in parallel. Each is named for what it runs.
# Before 2026-11-21 one job ran them all (29-38 minutes against a 40-minute
# limit); #910 split them in three; with the fourth job they were rebalanced
# from run 44883150235's step times, so that the crates' test build is paid
# where crate tests run and nowhere else, and since then that build is in the
# quick profile (CRATE_TEST):
# The gctorture shards (crate-torture, gctorture, feature-builds) and
# release-crate-tests are main's only: ci.yml does not run them on a pull
# request (its header says why, and how to run them before a merge).
#   modes         the release binary and its tree, boot_db, the
#                 conformance and its short modes, tcache/heap-image mutation,
#                 stress, overshoot, E9's small limit and failures
#   crate-modes   the crates' tests (quick profile), their quick database
#                 tree, every quick mode they run under but gctorture's
#                 (no-inplace, materialize, quarantine, the pin report), and
#                 eval-depth-limit (#1035)
#   jit           hostile byte code, the
#                 byte-code crosscheck, and the JIT compiler/routing checks
#                 (ROBIGO_RT_COMPILER=always, cmp.R dispatches, jit sweep,
#                 routing witness)
#   crate-torture the crates' tests under gctorture (with the stats check;
#                 with ROBIGO_GC_MOVE=1)
#   start-torture the tortured start (ROBIGO_GC_MOVE=1 and gctorture from
#                 creation, with R_ENABLE_JIT=3)
#   gctorture     plain E3 conformance under gctorture (a conformance build only)
#   gctorture-move  conformance under ROBIGO_GC_MOVE=young:16 with gctorture,
#                 the boot heap frozen (split from gctorture so both run in parallel)
#   feature-builds  retry-torture's conformance, then, in its build
#                 (CHECK_FEATURES), the poison-dead steps
#   no-jit        the build without the native JIT (NO_JIT), its tree and
#                 its conformance
#   builtin-diff  A4's builtin differential with its planted divergences
#                 (their own build), against builtin-diff-data's GNU R records
#   debug-assertions  the conformance (release) with `-C debug-assertions=on`
#                 (heap's debug_assert!s see compiled code; not opt-level 0,
#                 where conditions/eval-depth-limit.R fails only because debug
#                 C frames are larger), in a target of its own; only in its own
#                 job: a plain local run does not build it
#   debug-assertions-crates  the crates' tests (quick profile) with
#                 `-C debug-assertions=on`, split from debug-assertions so the
#                 release conformance and quick crate-test builds run in parallel
#   release-crate-tests  the crates' tests on the full release profile, the
#                 code users get (main's push runs only, so a codegen-dependent
#                 failure of a crate test shows within one main run of its
#                 merge); a plain local run does not build it either
# The R_HOME tree (seconds) is made in every shard; every other step is in
# exactly one (scripts/test-rt-ci.py checks both).
SHARDS = ("modes", "crate-modes", "jit", "crate-torture", "start-torture", "gctorture", "gctorture-move", "feature-builds", "no-jit", "builtin-diff", "debug-assertions", "debug-assertions-crates", "release-crate-tests")
# the shards whose steps are their own, not a part of a plain run's
OWN_STEPS = ("debug-assertions", "debug-assertions-crates", "release-crate-tests")

# Each shard's budget, in minutes: its steps' total in a CI run plus about
# 20%, rounded up. Its job's timeout-minutes is twice the budget, but no
# less than TIMEOUT_FLOOR (timeout_of), and the end-of-log table warns at
# WARN_AT of the budget, so a drift shows long before the
# timeout (scripts/test-rt-ci.py pins the three relations). When a warning
# fires, rebalance or remeasure: the dates say how old each measurement is.
# Hosted runners come in speed classes, so measure the slowest class: the
# steps that torture nothing (the crates' tests, the release build, base's
# database tree) say which class a job ran on. Over 15 successful runs of
# 2026-12-09/10 (docs/ledger/g4/2026-12-10-ci-shard-times.md), in minutes:
#   modes: fast 37.3-37.7 (2 runs), mid 45.2-51.9 (10), slow 60.3-70.6 (3);
#          slow/mid about 1.3, and about 15% apart within one class
#   jit:   fast 21.5-22.6 (9 runs), slow 30.1-33.8 (6)
# A budget from runs that held no slow job (modes' and jit's of 2026-12-09)
# warns on the first one.
BUDGETS = {  # shard: (budget, measured minutes, where measured)
    # each the slowest of main's three runs of 2026-11-23 (45104024474,
    # 45106626186, 45108072544), before #979; #979's steps added at C1's
    # slow-runner estimates (its two modes steps timed locally, C1,
    # 2026-11-23, scaled by 1.6: run 45072863916's conformance steps against
    # the same local run's, 1.34 against 0.84 min)
    # modes split into modes + jit from PR #1148's green run on main ab9846483
    # (2026-12-06, run 47580896207, job 145881335329: 38.55 min total before
    # the split, hitting 148% of its 26-min budget; start_torture alone grew
    # to 12.63 min, 17.54 min on a slower runner in run 47580891609).
    # re-set 2026-12-09 from the slowest completed job of 30 runs (2026-12-08/09,
    # job wall time: about a minute over the shard's own total; the 30-run
    # mean was above 83% of the old budget, so the rule's 1.2 no longer held)
    # (2026-12-24: quick crate-test modes split into crate-modes so rt builds
    # only release and rt-crate-modes builds only quick)
    "modes": (23, 18.5, "2026-12-24, split from run 51082171074 / main run 51633346244: release build, db tree, boot_db, conformance modes, mutation, stress, overshoot and E9 without the quick crate-test build/modes"),
    "crate-modes": (21, 17.0, "2026-12-24, split from run 51082171074 / main run 51633346244: quick crate-test build, quick test db tree, 5 quick crate-test observation modes and eval-depth-limit (#1035)"),
    # ceil(26.69 * 1.2) = 33, from a slow-class run (home-db tree 1.68; the
    # fast kind takes ~0.92 and start_torture ~12.5 there, 15.8-17.6 on the
    # slow kind). The 2026-12-06 measurement was a fast run. The crosscheck
    # conformance grew from cases: 0.83 -> 1.83 with #1152's 53 and #1145's
    # 8 tests/r markers, then ~2.4-3.0 with #1171's capi/gctorture.R
    # (docs/ledger/g4/2026-12-08-release-crate-tests.md)
    # (2026-12-23: the tortured start left for crate-torture)
    "jit": (19, 15.33, "2026-12-20, run 50643725747 (job 156269580392): its 38.14 less the tortured start's 22.81, now crate-torture's; the largest such rest of the five slowest of 121 rt-jit jobs"),
    # (2026-12-24: start_torture split into start-torture so crate-torture builds
    # only quick and start-torture builds only release; no-jit split from feature-builds)
    "crate-torture": (59, 49.0, "2026-12-24, split from run 50814874143 / 51633346244: crates' two gctorture steps 41.63 + quick build and quick test db tree ~7.4"),
    "start-torture": (38, 31.0, "2026-12-24, split from run 50596367769 / 51633346244: tortured start 24.56 + release build and db tree ~6.4"),
    # (2026-12-26: split gctorture into plain E3 and GC_MOVE=young:16 so main's
    # longest ~30m job runs in two ~16.5m parallel shards; slow-class ~28m each)
    "gctorture": (34, 28.0, "2026-12-26, split from gctorture (52.0 min slow-class / 30.5 min main run 51897036272): release build, db tree, and plain E3 conformance under gctorture; ceil(28.0 * 1.2) = 34"),
    "gctorture-move": (34, 28.0, "2026-12-26, split from gctorture (52.0 min slow-class / 30.5 min main run 51897036272): release build, db tree, and ROBIGO_GC_MOVE=young:16 conformance under gctorture; ceil(28.0 * 1.2) = 34"),
    # re-set 2026-12-09 from the slowest completed job of 30 runs (2026-12-08/09,
    # job wall time: about a minute over the shard's own total; the 30-run
    # mean was above 83% of the old budget, so the rule's 1.2 no longer held)
    # plus G5 W1's build without the native JIT (NO_JIT): its three steps
    # in #1228's run 48194714000 (job 147951055763, head 37f258222): 2.01
    # build + 1.40 tree + 1.76 conformance = 5.17, added to main's 51.3
    "feature-builds": (62, 51.3, "2026-12-24, split from run 48107656236 (51.3 min slowest completed of 30 runs; NO_JIT moved to no-jit): ceil(51.3 * 1.2) = 62"),
    "no-jit": (12, 10.0, "2026-12-24, split from feature-builds (5.17 min fast runner in run 48194714000, ~9.5 min main run 51633346244): ceil(10.0 * 1.2) = 12"),
    # re-set 2026-12-09 from the slowest completed job of 30 runs (2026-12-08/09,
    # job wall time: about a minute over the shard's own total; the 30-run
    # mean was above 83% of the old budget, so the rule's 1.2 no longer held)
    "builtin-diff": (20, 16.4, "2026-12-08, run 48091635584 (slowest completed of 30 runs; mean 13.1 against the old 12): ceil(16.4 * 1.2) = 20"),
    # (2026-12-26: split into release conformance and quick crate tests so the
    # two builds and test runs execute in parallel instead of serially in ~15m)
    "debug-assertions": (12, 10.0, "2026-12-26, split from debug-assertions (19.9 min slow-class / 6.3 min PR median): release build, db tree, and conformance with -C debug-assertions=on; ceil(10.0 * 1.2) = 12"),
    "debug-assertions-crates": (12, 10.0, "2026-12-26, split from debug-assertions (19.9 min slow-class / 7.4 min PR median): quick build, quick test db tree, and crate tests with -C debug-assertions=on; ceil(10.0 * 1.2) = 12"),
    # one integration test binary per rt crate since 2026-12-09 (from 90
    # LTO-linked release test binaries to 40; main's runs hit the 34-minute
    # timeout: docs/ledger/g4/2026-12-08-release-crate-tests.md)
    "release-crate-tests": (15, 12.13, "2026-12-09, run 48181395593 (job 147890681956): 0.08 R_HOME tree + 8.95 build + 1.20 home-db tree + 1.89 tests (the rounded parts sum to 12.12)"),
}
# A job's timeout is twice its budget, but no less than this: a build from a
# cold cache (a Cargo.lock change, an evicted entry) takes up to about 12
# minutes on its own (rt-debug-assertions' first run, #941)
TIMEOUT_FLOOR = 20


def timeout_of(budget):
    """A shard's job timeout, in minutes, for its budget."""
    return max(2 * budget, TIMEOUT_FLOOR)
WARN_AT = 0.9


def budget_warning(shard, minutes):
    """The warning for a shard whose steps took `minutes`, or None below
    WARN_AT of its budget."""
    if shard not in BUDGETS:
        return None
    budget, measured, where = BUDGETS[shard]
    if minutes < WARN_AT * budget:
        return None
    return (f"::warning::rt: shard {shard} took {minutes:.1f} min, {100 * minutes / budget:.0f}% of its "
            f"{budget}-minute budget ({measured} min measured {where}); rebalance the shards or remeasure "
            f"(scripts/rt-ci.py's BUDGETS) before it reaches the job's {timeout_of(budget)}-minute timeout")


def target_dir():
    """cargo's target directory for this checkout (CARGO_TARGET_DIR, the
    configs' build.target-dir, else ROOT/target)."""
    return metadata()["target_directory"]


def _debug_assertions_env():
    return {"RUSTFLAGS": "-C debug-assertions=on", "CARGO_TARGET_DIR": target_dir() + "-debug-assertions"}


def debug_assertions_steps(_crates):
    """The debug-assertions shard: the R_HOME tree and the conformance
    (release), with debug assertions on, in a target directory of its own
    (the normal build stays as it is). The R_HOME step builds robigo-heap for
    its headers, so it gets the same flags and target: nothing in this shard
    builds into the normal one."""
    env = _debug_assertions_env()
    test = ["cargo", "test", "--release", "--locked"]
    return every_cpu([
        ("the R_HOME tree (scripts/rt-home.sh)", env, ["scripts/rt-home.sh"]),
        ("the release binary and the conformance with debug assertions, built (cargo test --release --no-run)", env,
         [*test, "-p", "robigo-rtapi", "--test", "conformance", "--no-run"]),
        db_tree(rt_binary(env["CARGO_TARGET_DIR"]), env),
        ("conformance with debug assertions (-C debug-assertions=on)", env, conformance_command()),
    ])


def debug_assertions_crates_steps(crates):
    """The debug-assertions-crates shard: the R_HOME tree and the crates'
    tests (quick profile) with debug assertions on, in the debug-assertions
    target directory. Split from debug-assertions so release conformance and
    quick crate tests build and run in parallel."""
    pkgs = [x for c in crates for x in ("-p", c)]
    env = _debug_assertions_env()
    return every_cpu([
        ("the R_HOME tree (scripts/rt-home.sh)", env, ["scripts/rt-home.sh"]),
        ("the crates' tests with debug assertions (-C debug-assertions=on, quick profile)", {**env, **TREE_RUNS},
         [*CRATE_TEST, *pkgs, "--", "--skip", CONFORMANCE]),
    ])


def release_crate_tests_steps(crates):
    """The release-crate-tests shard (main's push runs): the crates' tests on
    the full release profile (thin LTO, one codegen unit), the code users get,
    which the other shards' quick-profile crate tests do not build."""
    pkgs = [x for c in crates for x in ("-p", c)]
    test = ["cargo", "test", "--release", "--locked", *pkgs]
    return every_cpu([
        ("the R_HOME tree (scripts/rt-home.sh)", {}, ["scripts/rt-home.sh"]),
        # built first (the same command, so the run below builds nothing):
        # its release binary writes the database tree the tests read
        ("the crates' tests (release profile), built", {}, [*test, "--no-run"]),
        db_tree(rt_binary()),
        ("the crates' tests (release profile)", TREE_RUNS, [*test, "--", "--skip", CONFORMANCE]),
    ])


def shard_of(title):
    """The shard a step of `steps` runs in, or None for every shard."""
    if title.startswith("the R_HOME tree"):
        return None
    if title.startswith("conformance under gctorture"):
        return "gctorture"
    if title.startswith("conformance under ROBIGO_GC_MOVE"):
        return "gctorture-move"
    if title.startswith("the start tortured"):
        return "start-torture"
    if (title.startswith("gctorture (collect at every allocation)")
            or title.startswith("ROBIGO_GC_MOVE (move every movable object")):
        return "crate-torture"
    if title.startswith("builtin differential"):
        return "builtin-diff"
    if NO_JIT in title:
        return "no-jit"
    if "RETRY_TORTURE" in title or "POISON_DEAD" in title:
        return "feature-builds"
    if (title.startswith("hostile byte code")
            or "ROBIGO_BC_CROSSCHECK" in title
            or "ROBIGO_RT_COMPILER=always" in title
            or "scripts/rt-cmp-dispatch.py" in title
            or "scripts/rt-jit-sweep.py" in title
            or "ROBIGO_JIT_WITNESS" in title):
        return "jit"
    if (title.startswith("the crates' tests (quick profile)")
            or title.endswith("at an 8 MiB C stack (#1035)")
            or title.startswith("ROBIGO_NO_INPLACE=1 ")
            or title.startswith("ROBIGO_MATERIALIZE=1 ")
            or title.startswith("ROBIGO_FRAME_QUARANTINE=1 (")
            or title.startswith("ROBIGO_GC_PIN_REPORT ")):
        return "crate-modes"
    return "modes"


def shard_steps(crates, shard):
    """The steps of one shard, in `steps`' order (debug-assertions and
    release-crate-tests: their own, which `steps` does not have)."""
    if shard == "debug-assertions":
        return builds_first(debug_assertions_steps(crates))
    if shard == "debug-assertions-crates":
        plan = builds_first(debug_assertions_crates_steps(crates))
        build_idx = next((i for i, (_, _, c) in enumerate(plan) if c[:2] == ["cargo", "test"] and "--no-run" in c), None)
        if build_idx is None:
            raise SystemExit("rt-ci: shard debug-assertions-crates has no quick --no-run build to warm the quick test tree after")
        plan.insert(build_idx + 1,
                    ("base's database tree for the crates' tests (scripts/rt-test-tree.sh --profile quick)",
                     _debug_assertions_env(),
                     ["scripts/rt-test-tree.sh", "--profile", "quick"]))
        return plan
    if shard == "release-crate-tests":
        return builds_first(release_crate_tests_steps(crates))
    shared = (RELEASE_BUILD_TITLE, db_tree("")[0])
    plan = builds_first([s for s in steps(crates)
                         if shard_of(s[0]) in (None, shard) or (s[0] in shared and shard in TREE_SHARDS)])
    if shard in ("crate-modes", "crate-torture"):
        # crate-modes and crate-torture build only the quick profile (no release
        # build); warm the quick binary's test database tree right after its
        # --no-run build so ensure_db_tree finds it fresh and its time is
        # reported on its own line.
        build_idx = next((i for i, (_, _, c) in enumerate(plan) if c[:2] == ["cargo", "test"] and "--no-run" in c), None)
        if build_idx is None:
            raise SystemExit(f"rt-ci: shard {shard} has no quick --no-run build to warm the quick test tree after")
        plan.insert(build_idx + 1,
                    ("base's database tree for the crates' tests (scripts/rt-test-tree.sh --profile quick)", {},
                     ["scripts/rt-test-tree.sh", "--profile", "quick"]))
    return plan


# The shards of `steps` besides modes (where they are) that run the release
# binary at the default boot: each builds it and writes its tree first.
# `builtin-diff` is excluded: `scripts/builtin-diff.py ci` builds the plain
# `robigo-rt` binary (without test dev-dependencies) and writes its database
# tree itself, so building `conformance` here was duplicate work.
TREE_SHARDS = ("jit", "start-torture", "gctorture", "gctorture-move")


# the environment that decides what cargo builds (the modes' variables are
# read by the tests at run time, not by the build)
BUILD_ENV = ("RUSTFLAGS", "CARGO_TARGET_DIR")


def builds_first(plan):
    """`plan` with each crate-test build in a step of its own (`--no-run`,
    the same command and build environment) before the first step that runs
    it: the build of the test binaries is then its own line in the times
    (#989's gate: debug-assertions' crate tests took 3.0 min, nearly all of
    it that build under load). The run's line still holds the doctests'
    compilation and, in a local run, its wait for a slot. A build the plan
    already has before the run (release-crate-tests') is not made twice,
    and one it has only after the run moves ahead of it."""
    def key(env, cmd):
        return (tuple(cmd[:cmd.index("--")] if "--" in cmd else [x for x in cmd if x != "--no-run"]),
                tuple((k, env.get(k)) for k in BUILD_ENV))
    def is_build(c):
        return c[:2] == ["cargo", "test"] and "--no-run" in c
    later = {}
    for i, (_t, e, c) in enumerate(plan):
        if is_build(c):
            later.setdefault(key(e, c), i)
    built, moved, out = set(), set(), []
    for i, (t, e, c) in enumerate(plan):
        if i in moved:
            continue
        if is_build(c):
            built.add(key(e, c))
        elif crate_test_threads(c) and key(e, c) not in built:
            k = key(e, c)
            built.add(k)
            if k in later:
                moved.add(later[k])
                out.append(plan[later[k]])
            else:
                out.append((f"{t}: its tests built (--no-run)", {x: e[x] for x in BUILD_ENV if x in e},
                            [*c[:c.index("--")], "--no-run"]))
        out.append((t, e, c))
    return out


def timings_report(done, shard=None, *, budgeted=True):
    """Each step's wall time, slowest first, for the end of the log, and for
    a shard its budget's warning: the next drift shows here before it
    becomes a timeout. `budgeted=False` skips the budget check (e.g. the
    nightly's `--full-torture` run, which intentionally runs unbudgeted)."""
    lines = ["rt: step times (wall), slowest first:"]
    for title, secs, ok in sorted(done, key=lambda d: -d[1]):
        lines.append(f"  {secs / 60:6.2f} min  {'' if ok else 'FAILED  '}{title}")
    total = sum(d[1] for d in done) / 60
    lines.append(f"  {total:6.2f} min  in all")
    if budgeted and shard in BUDGETS:
        budget = BUDGETS[shard][0]
        lines.append(f"  {total:6.2f} min of shard {shard}'s {budget}-minute budget ({100 * total / budget:.0f}%)")
        w = budget_warning(shard, total)
        if w:
            lines.append(w)
    return "\n".join(lines)


def conf_slots_dir(env=None):
    """The machine-wide pool of conformance case slots a local run shares
    with every other local rt-ci run of this user (robigo-conformance's
    ROBIGO_CONF_SLOTS_DIR: a case takes a slot before it starts, its time
    limit counting from its start). The rule is conf_slots.default_dir's:
    the caller's own ROBIGO_CONF_SLOTS_DIR wins (empty: no pool), CI has
    none. None: leave it as it is."""
    return conf_slots.default_dir(env)


# A crate-test step runs at least this many test threads, however few slots
# were free: up to 3 threads over its slots per run cost 24 CPUs'
# conformance cases nothing measurable, and the gctorture modes' long tests
# are not left to one thread. Measured 2026-11-23, built beforehand,
# alternating: ROBIGO_GC_MOVE's crate step (the longest gctorture one) took
# 1.72/1.86 min at one thread and 1.57/1.21 at four (load 16-34); the
# debug-assertions step 0.53/0.71 and 0.56/0.59 (its 3.0 min in #989's gate
# was its build under load, now builds_first's own step). It never waits
# for more slots: a step that waits on several at once is the shape that
# starves under load.
CRATE_TEST_MIN_THREADS = 4


def crate_test_threads(cmd):
    """Whether `cmd` is a run of the crates' own tests (a cargo test that
    runs tests, other than a conformance step), which take their threads
    from the slot pool: libtest runs one thread per CPU, and two local runs'
    crate-test steps at once, or one beside another run's conformance cases,
    stacked to twice the box."""
    return (cmd[:2] == ["cargo", "test"] and "--" in cmd and "--no-run" not in cmd
            and not (CONFORMANCE in cmd and "--exact" in cmd))


def metadata():
    p = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
                       cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True)
    return json.loads(p.stdout)


def main(argv):
    # robigo-rt's R_HOME is its own tree; an inherited one (the CI image's
    # GNU R, /usr/lib/R) it ignores with GNU R's warning on stdout, which
    # every compared output would then carry: none for what this runs
    os.environ.pop("R_HOME", None)
    # and its trees are this checkout's: every plan writes base's database
    # tree here, so an inherited ROBIGO_RT_CHECKOUT must not send a step's
    # binary to another checkout's
    os.environ["ROBIGO_RT_CHECKOUT"] = ROOT
    slots = conf_slots_dir()
    if slots is not None:
        os.environ["ROBIGO_CONF_SLOTS_DIR"] = slots
    elif os.environ.get("ROBIGO_CONF_SLOTS_DIR"):
        # the caller's, absolute: the runner resolves it from its package's
        # directory, this from the caller's
        os.environ["ROBIGO_CONF_SLOTS_DIR"] = conf_slots.absolute(os.environ["ROBIGO_CONF_SLOTS_DIR"])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--list", action="store_true", help="print the rt crates and stop")
    ap.add_argument("--check", action="store_true", help="verify RT_CRATES match the workspace and stop")
    ap.add_argument("--full-move", action="store_true",
                    help="only the conformance slice with every collection moving everything (the nightly's run)")
    ap.add_argument("--freeze-check", action="store_true",
                    help="only the conformance slice under gctorture with the freeze's direct check at every "
                         "collection, its full check at the freezing one and every 16th after (the nightly's run)")
    ap.add_argument("--boot-move", action="store_true",
                    help="only the conformance slice with every collection moving everything, the boot heap's "
                         "freeze off (the nightly's run)")
    ap.add_argument("--shard", choices=SHARDS, help="only this CI job's steps (default: every step)")
    ap.add_argument("--full-torture", action="store_true",
                    help="(with --shard) torture at every event: no ROBIGO_TORTURE_BUDGET (the nightly's run)")
    ap.add_argument("--keep-going", action="store_true",
                    help="run every step even after one fails, and fail at the end (a platform lane's "
                         "measurement, .github/workflows/platforms.yml)")
    a = ap.parse_args(argv)
    if a.full_torture and not a.shard:
        ap.error("--full-torture goes with --shard")
    if a.full_move and a.shard:
        # (--full-move is the nightly's one step; a shard would be ignored)
        ap.error("--full-move and --shard select different steps: give one")
    if a.freeze_check and (a.shard or a.full_move):
        ap.error("--freeze-check, --full-move and --shard select different steps: give one")
    if a.boot_move and (a.shard or a.full_move or a.freeze_check):
        ap.error("--boot-move, --freeze-check, --full-move and --shard select different steps: give one")

    meta = metadata()
    crates = rt_crates(meta)
    if not crates:
        print("rt-ci: no workspace member matches RT_CRATES", file=sys.stderr)
        return 1
    if a.list:
        print("\n".join(crates))
        return 0
    print(f"rt crates: {' '.join(crates)}")
    if a.check:
        return 0

    raw = os.environ.get("RT_CI_MIN_FREE_GB", str(MIN_FREE_GB))
    try:
        min_gb = float(raw)
    except ValueError:
        print(f"::error::rt-ci: RT_CI_MIN_FREE_GB={raw!r} is not a number of GB (0 turns the check off)")
        return 2
    if min_gb > 0:
        problem = free_space_problem([meta["target_directory"], tempfile.gettempdir()], min_gb)
        if problem:
            # (workflow commands on stdout: Actions annotates only those)
            print(f"::error::{problem}")
            return 2
    plan = (full_move_steps() if a.full_move else freeze_check_steps() if a.freeze_check else
            boot_move_steps() if a.boot_move else shard_steps(crates, a.shard) if a.shard else
            builds_first(steps(crates)))
    if a.full_torture:
        plan = full_torture(plan)
    done = []
    try:
        return run_steps(plan, done, a.keep_going)
    finally:
        print(timings_report(done, a.shard, budgeted=not a.full_torture), flush=True)


# Every conformance step writes each case's wall time (the runner's
# ROBIGO_CONF_TIMES_REPORT) into this directory, one file per step, and its
# end lists the cases over SLOW_FRACTION of their limit: report-only. The
# rule (docs/ledger/g3/2026-11-21-a1-rt-shards.md): a case over half its
# step's limit alone is named in that step with an allowance and its
# measured time, or is made smaller. RT_CI_TIMES_DIR keeps the files where
# CI can upload them, and they balance the shards.
TIMES_DIR = os.environ.get("RT_CI_TIMES_DIR") or os.path.join(tempfile.gettempdir(), f"robigo-rt-ci-times-{os.getpid()}")
SLOW_FRACTION = 0.5


def step_timeout(env):
    """A conformance step's limit for a case not named in
    ROBIGO_CONF_TIMEOUTS: its ROBIGO_CONF_TIMEOUT, or the runner's 20 s."""
    return int(env.get("ROBIGO_CONF_TIMEOUT") or 20)


def times_file(index, title):
    """The times report of a plan's `index`-th step, titled `title`: the index
    keeps two steps whose titles differ only in punctuation apart."""
    slug = re.sub(r"[^A-Za-z0-9]+", "-", title).strip("-")[:80]
    return os.path.join(TIMES_DIR, f"{index:02d}-{slug}.tsv")


def slow_cases(path, fraction=SLOW_FRACTION, default=None):
    """A times report's cases over `fraction` of their limit, slowest first:
    (secs, limit, status, case); with the step's `default` limit, also each
    case given longer than it (a named allowance), whatever its time."""
    try:
        with open(path) as f:
            lines = [line.rstrip("\n").split("\t") for line in f if line.strip() and not line.startswith("#")]
    except FileNotFoundError:
        return []
    rows = [(float(s), int(lim), status, case) for s, lim, status, case in lines]
    return [r for r in rows if r[0] > fraction * r[1] or (default is not None and r[1] > default)]


def slow_cases_report(title, path, default=None):
    """The end of a conformance step's log: its cases over half their limit,
    and (with the step's `default` limit) each case with an allowance above
    it, so an allowance's case keeps showing its time against it."""
    over = slow_cases(path)
    allowed = [r for r in slow_cases(path, default=default) if r not in over]
    if not over and not allowed:
        return f"rt: case times: {title}: no case over {SLOW_FRACTION:.0%} of its limit ({path})"
    if over:
        lines = [f"rt: case times: {title}: {len(over)} case(s) over {SLOW_FRACTION:.0%} of their limit "
                 f"(name each with an allowance and its time, or make it smaller; {path}):"]
    else:
        lines = [f"rt: case times: {title}: no case over {SLOW_FRACTION:.0%} of its limit ({path})"]
    lines += [f"  {s:7.1f} s of {lim:4d} s  {status}  {case}" for s, lim, status, case in over]
    if allowed:
        lines.append(f"rt: case times: {title}: the cases with an allowance above the step's {default} s:")
        lines += [f"  {s:7.1f} s of {lim:4d} s  {status}  {case}" for s, lim, status, case in allowed]
    return "\n".join(lines)


# rt-ci stops at its start when cargo's target directory or TMPDIR has less
# free space than this (GB): a release link of the test binaries needs about
# 5 GB, and a full disk otherwise fails a run mid-link, where it reads as a
# code failure (2026-11-21, the shared workstation's /). RT_CI_MIN_FREE_GB
# overrides it (0: no check)
MIN_FREE_GB = 8


def existing_ancestor(path):
    """`path`, or its nearest ancestor that exists (cargo's target directory
    does not exist on a fresh checkout until the first build), or None."""
    p = os.path.abspath(path)
    while not os.path.exists(p):
        parent = os.path.dirname(p)
        if parent == p:
            return None
        p = parent
    return p


def free_space_problem(paths, min_gb):
    """The message for the first of `paths` with under `min_gb` GB free, or
    None. Each path's volume is measured at its nearest existing ancestor;
    one that cannot be measured (no ancestor exists, or the measurement
    fails) is reported on stderr and skipped: this check gives a clear
    message, and must never be what fails a run."""
    import shutil
    for p in paths:
        at = existing_ancestor(p)
        try:
            if at is None:
                raise FileNotFoundError(p)
            free = shutil.disk_usage(at).free / 1e9
        except OSError as e:
            print(f"::warning::rt-ci: cannot tell the free space for {p} ({e}): not checked")
            continue
        if free < min_gb:
            return (f"rt-ci: {free:.1f} GB free on the volume of {p} (< {min_gb} GB): a release link of the "
                    f"test binaries needs about 5 GB; free space first, or set RT_CI_MIN_FREE_GB "
                    f"(docs/verification.md; killed tools' leftovers in /tmp: its rule under \"A tool's "
                    f"temporary directories\")")
    return None


# robigo-heap's freeze.rs FULL_CHECK_TALLY: a line per full check (I2, I3
# and the comparison with the independent trace); every other line of the
# report is a failure
FULL_CHECK_TALLY = "robigo: ROBIGO_GC_FREEZE_CHECK: full check "
# the whole record, its newline included: anything else, a torn or
# truncated tally too, is a failure line (Sol's R4 on the check-cost PR)
FULL_CHECK_RECORD = re.compile(re.escape(FULL_CHECK_TALLY) + r"([1-9][0-9]*) in process ([1-9][0-9]*)\n")


def freeze_report(path):
    """ROBIGO_GC_FREEZE_CHECK_REPORT's failures, its full checks, and the
    processes that ran one (a missing report: none of either)."""
    if not os.path.exists(path):
        return [], 0, 0
    failures, full, processes = [], 0, set()
    with open(path) as f:
        for record in f:
            line = record.rstrip("\n")
            if not line.strip():
                continue
            m = FULL_CHECK_RECORD.fullmatch(record)
            if m:
                full += 1
                processes.add(m.group(2))
            else:
                failures.append(line)
    return failures, full, len(processes)


def run_steps(plan, done, keep_going=False):
    """Run `plan`'s steps in order, recording (title, seconds, ok) in `done`;
    stop at the first that fails, or with `keep_going` run every step and
    return the first failure's status (a platform lane's measurement: every
    step's cases, not only the first failing step's)."""
    status = 0
    for index, (title, env, cmd) in enumerate(plan):
        r = run_step(index, title, env, cmd, done)
        if r != 0:
            if not keep_going:
                return r
            status = status or r
    return status


def run_step(index, title, env, cmd, done):
    """Run one step of a plan (its `index`-th), appending (title, seconds, ok)
    to `done`; its status, 0 when it passed."""
    report = env.get("ROBIGO_GC_PIN_REPORT")
    if report and os.path.exists(report):
        os.remove(report)
    bc = env.get("ROBIGO_BC_CROSSCHECK_REPORT")
    for stale in (bc, bc and bc + ".lost"):
        if stale and os.path.exists(stale):
            os.remove(stale)
    freeze = env.get("ROBIGO_GC_FREEZE_CHECK_REPORT")
    if freeze and os.path.exists(freeze):
        os.remove(freeze)
    witness = env.get("ROBIGO_JIT_WITNESS")
    handoffs = env.get("ROBIGO_JIT_HANDOFF_REPORT")
    dispatches = env.get("ROBIGO_DISPATCH_LOG")
    for stale in (witness, handoffs, dispatches):
        if stale and os.path.exists(stale):
            os.remove(stale)
    times = None
    if CONFORMANCE in cmd and "--exact" in cmd:
        times = times_file(index, title)
        os.makedirs(TIMES_DIR, exist_ok=True)
        if os.path.exists(times):
            os.remove(times)
        env = {**env, "ROBIGO_CONF_TIMES_REPORT": times}
    print(f"::group::{title}", flush=True)
    t0 = time.monotonic()
    # as many threads as slots, CRATE_TEST_MIN_THREADS at least: one it
    # waits for, then whatever else of the pool is free (all of it on a
    # quiet box), held until the step ends. The tests get no pool of their own: the step's slots
    # count their threads already, and a test waiting for a slot its
    # own step holds would wait forever
    try:
        pool = conf_slots.from_env({**os.environ, **env}) if crate_test_threads(cmd) else None
        held = pool.take(pool.n, who=f"rt-ci's step '{title}'") if pool else None
    except conf_slots.PoolError as e:
        print(f"::error::rt: {title}: {e}")
        print("::endgroup::", flush=True)
        done.append((title, 0.0, False))
        return 2
    if held:
        with held:
            threads = max(held.count, CRATE_TEST_MIN_THREADS)
            print(f"rt-ci: {held.count} of {pool.n} slots, --test-threads={threads}", flush=True)
            r = subprocess.run([*cmd, f"--test-threads={threads}"], cwd=ROOT,
                               env={**os.environ, **env, "ROBIGO_CONF_SLOTS_DIR": ""})
    else:
        try:
            r = subprocess.run(cmd, cwd=ROOT, env={**os.environ, **env})
        except OSError as e:
            # (a program an earlier step failed to build: the step fails,
            # and a --keep-going run goes on to the next)
            print(f"rt: {title}: {e}", flush=True)
            r = subprocess.CompletedProcess(cmd, 127)
    done.append((title, time.monotonic() - t0, r.returncode == 0))
    print("::endgroup::", flush=True)
    if times:
        # (also when the step failed: a timeout is when the times matter)
        print(slow_cases_report(title, times, step_timeout({**os.environ, **env})), flush=True)
    if r.returncode != 0:
        print(f"::error::rt: {title} failed")
        return r.returncode
    if freeze:
        failures, full, processes = freeze_report(freeze)
        for line in failures:
            print(f"::error::rt: {line}")
        if failures:
            print(f"::error::rt: {title}: the freeze's check failed {len(failures)} time(s)")
            done[-1] = (title, done[-1][1], False)
            return 1
        print(f"rt: {title}: the freeze's check: {full} full check(s) (I2, I3, the comparison) in {processes} process(es)")
        if full == 0:
            print(f"::error::rt: {title}: the freeze's check ran no full check (I2, I3, the comparison)")
            done[-1] = (title, done[-1][1], False)
            return 1
    if report:
        hits = pin_report_hits(report)
        for line in hits:
            print(f"::error::rt: {line}")
        if hits:
            print(f"::error::rt: {title}: {len(hits)} report(s)")
            done[-1] = (title, done[-1][1], False)
            return 1
    if witness or handoffs:
        errors = []
        if witness:
            errs, watched = witness_report_check(witness)
            errors += errs
            print(f"rt: {title}: the witness watched {watched} compile(s)")
        if handoffs:
            errs, n = handoff_report_check(handoffs)
            errors += errs
            print(f"rt: {title}: {n} hand-off(s) in tests/rt")
        for line in errors:
            print(f"::error::rt: {line}")
        if errors:
            print(f"::error::rt: {title}: {len(errors)} report problem(s)")
            done[-1] = (title, done[-1][1], False)
            return 1
    if dispatches:
        errors, counts = rt_cmp_dispatch.check([dispatches], rt_cmp_dispatch.read_table(), DISPATCH_FLOOR)
        if os.path.exists(dispatches):
            os.remove(dispatches)
        print(f"rt: {title}: {counts['lines']} dispatch(es) logged, {counts['cmp']} cmp.R's")
        for line in errors:
            print(f"::error::rt: {line}")
        if errors:
            print(f"::error::rt: {title}: {len(errors)} dispatch(es) not in {CMP_DISPATCH}")
            done[-1] = (title, done[-1][1], False)
            return 1
    if bc:
        errors, classes = bc_report_check(bc, BC_FLOORS.get(bc, 1))
        for c, n in sorted(classes.items()):
            print(f"rt: bc crosscheck: {n} x {c}")
        for line in errors:
            print(f"::error::rt: {line}")
        if errors:
            # (an error is a closure's line, a malformed line or a
            # report that compared nothing: bc_report_check)
            print(f"::error::rt: {title}: {len(errors)} report problem(s)")
            done[-1] = (title, done[-1][1], False)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
