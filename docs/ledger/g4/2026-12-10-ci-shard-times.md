# 2026-12-10: rt shard times by runner class; one test's tail; no retry-volume tag

Track C (`g4-packages`, #1190). Branch `test/g4-split-1136`, on `main` at
a6f8fe28a.

## Why

#1259's run 48508201974 (d8eb0e606) warned on two rt shards: modes at
70.6 min, 126% of its 56-minute budget, and jit at 33.8 min, 102% of its
33. #1259 added no test that runs in either.

## Runner classes

This section uses the step-time table at the end of the rt (modes) and
rt-jit jobs of 15 successful ci runs (2026-12-09 19:40 to 2026-12-10
09:06, main and PRs). Runner classes are told apart by the steps that
torture nothing: the crates' tests (quick profile), the release build and
base's database tree. Times are in minutes.

| shard | class | runs | total | crates' tests | home-db tree |
|---|---|---:|---:|---:|---:|
| modes | fast | 2 | 37.3-37.7 | 1.93-1.98 | 0.91-0.94 |
| modes | mid | 10 | 45.2-49.1, one 51.9 | 2.34-2.47 | 1.14-1.39 |
| modes | slow | 3 | 60.3, 61.1, 70.6 | 3.20-3.36 | 1.96-2.04 |
| jit | fast | 9 | 21.5-22.6 | | 1.04-1.21 |
| jit | slow | 6 | 30.1-33.8 | | 1.78-2.03 |

- Main did not grow within a class over those runs. modes on mid runners
  read 46.25 (2026-12-09 19:40), 45.89 (903793cb3), 46.13 (bbe30f2cf) and
  45.40 (d37e1485b).
- 70.6 is a slow-class job, about 15% above the other two slow ones. A PR
  that adds no conformance case (78a2d93df, run 48511064647) shows the
  same +15% within the mid class (51.9). So this is spread within a
  class, not #1259's cases.
- The budgets of 2026-12-09 came from 30 runs with no slow job in them.
  Slow runners have since taken about 1 in 5 modes jobs and 2 in 5 jit
  jobs.

Decision (foreman, 2026-12-10):
- jit takes the rule on its slowest job: ceil(33.79 × 1.2) = 41, with a
  timeout of 82.
- modes stays at 56/112. Its 112-minute timeout still leaves 41 minutes of
  margin over the worst slow job. The rule's numbers, ceil(70.6 × 1.2) =
  85 and a 170-minute timeout, would let a hung job hold a slot of the
  20-job cap for almost 3 hours.
- The class table goes into rt-ci.py's BUDGETS note.

## One test, 31 minutes of modes on a slow runner

The modes shard's two largest steps run the crates' tests under
gctorture: "gctorture (collect at every allocation) and the GC stats
check" and "ROBIGO_GC_MOVE … with gctorture". These are not
conformance. In both steps one test binary, robigo-rtapi's `all`, takes
96% of the time. The completion stamps on its test lines show one test
outliving the rest: `cli::c1_complex_assignment_edge_cases_1136`, from
#1213 (cdbf007cc, 2026-12-09).

| job | step | binary | second-last test done | 1136 done | alone |
|---|---|---:|---:|---:|---:|
| 149021232004 (slow) | gctorture | 26.09 | 7.38 | 26.09 | 18.7 |
| 149021232004 (slow) | GC_MOVE + gctorture | 16.30 | 3.76 | 16.30 | 12.5 |
| 149050280173 (mid) | gctorture | 16.04 | 5.02 | 16.04 | 11.0 |
| 149050280173 (mid) | GC_MOVE + gctorture | 11.29 | 2.88 | 11.29 | 8.4 |

The test ran six robigo-rt processes one after another: its script under
`ROBIGO_RT_COMPILER=auto`, then `=always`, then four `return()` probes.
Under that step's environment (local), started at once side by side, one
process per CPU, they took:
- always: about 802 s;
- auto: about 452 s;
- the four probes: 5 to 35 s each.

This branch splits the test into three tests (each script mode, and the
probes), so libtest runs them side by side. The quick-profile `all`
binary, whole, under the step's gctorture environment, in one local slot
(6 threads):
- old: 1,416 s, with 1136 last and the second-last test done at 208 s;
- split: 954 s, with `always` last.

That is 33% less. Applied to the binary's time in modes' two gctorture
steps (42.4 minutes on the slow job, 27.3 on the mid one), the expected
effect is about −14 minutes on a slow runner and −9 on a mid one. modes
keeps its budget until this branch's own runs show the drop. The `always`
script is not split further here, since each part would pay the compile
setup again. Measure that first.

## The retry-volume tag: not made

The follow-up from R1's volume PR proposed a `retry-volume` tag. It would
be dropped only under `ROBIGO_RETRY_TORTURE`, so that the methods/S4
cases #1149 tagged `volume` would run under gctorture again. A case moves
only if its slowest gctorture conformance step stays under 25% of the
600-second case limit (150 s).

The 18 candidates are the 17 methods/S4 cases plus
`tests/rt/methods/setclass-in-eval.R`. They were measured with each
step's own environment, taken from rt-ci.py, at 6 jobs in a local slot,
with `ROBIGO_CONF_TIMES_REPORT`. Times are in seconds; 600 means the case
timed out.

| case | E3 | young:16 | full-move (nightly) | boot-move (nightly) | freeze-check 1,16 (nightly) |
|---|---:|---:|---:|---:|---:|
| s4/set-dispatch | 6 | 8 | 44 | 97 | 13.5 (alone) |
| s4/invalidation-active-metadata | 23 | 32 | 181 | 242 | |
| methods/setclass-in-eval | 35 | 44 | 182 | 250 | |
| s4/invalidation-slot-guard | 32 | 54 | 246 | 317 | |
| s4/introspection | 44 | 74 | 374 | 399 | |
| s4/s3-dispatch | 53 | 84 | 383 | 496 | |
| s4/inherits-nameofclass | 51 | 86 | 409 | 452 | |
| s4/invalidation-scope | 57 | 90 | 439 | 502 | |
| s4/invalidation-metadata | 62 | 98 | 489 | 562 | |
| s4/table-cache | 147 | 241 | 600 | 600 | |
| s4/refclass_finalizer | 161 | 264 | 600 | 600 | |
| s4/serialize-bindings | 173 | 290 | 600 | 600 | |
| s4/invalidation-mutation | 177 | 266 | 600 | 600 | |
| s4/replace | 179 | 293 | 600 | 600 | |
| methods/classes_and_methods | 266 | 335 | 600 | 600 | |
| s4/dispatch-arg-error | 282 | 358 | 600 | 600 | |
| s4/refclass2 | 516 | 600 | 600 | 600 | |
| s4/features | 585 | 600 | 600 | 600 | |

set-dispatch's slowest step is boot-move's 97 s (its freeze-check run,
measured last and alone, took 13.5 s), under the line. Every other
candidate is over 25% in the nightly move steps, and 9 time out there;
refclass2 and features time out under young:16 on every PR. The tag would
carry one case, whose retry-torture cost is small anyway.

Decision (foreman, 2026-12-10): no `retry-volume` tag. Every case keeps
`volume`, and the queue item is closed. The freeze-check column is left
empty for the cases already over 150 s in another step, since the 25%
rule is decided by a case's slowest step.

Raw data:
- `~/.cache/robigo-research/g4-c/shard-times/`: the step tables and two
  full job logs.
- `~/.cache/robigo-research/g4-c/split-bins/`: the split's proof.
- `~/.cache/robigo-research/g4-c/retry-volume/`: per-step case times and
  freeze-check reports.
