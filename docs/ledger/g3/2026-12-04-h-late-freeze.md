## 2026-12-04: the late freeze (values lazy-loaded after the boot freeze with their promise)

The design is `H-latefreeze-design.md`, revision 8 with Fable's r8 findings
applied, approved by the foreman (PR (ii) of that note). PR (i) was #1120
(`2026-12-03-h-frozen-counts.md`: frozen objects keep their counts), and
#1122 made `grow_in_place` refuse a length that does not convert to
`isize` (#1121).

This entry supersedes one row of `2026-11-23-h-frozen-pass.md`. That entry
is not edited (README); this one names it:
- its roots list (line 11) names "the C API's constants" among the freeze
  roots, and its table row "the C API's constants (`CGlobals`) | a root
  edge | written at boot only" (line 57). Sol's design review (r6, finding 1)
  showed that native code can write them: Rinternals.h defines them as
  writable lvalues, as GNU R's `LibExtern SEXP` globals are. They are no
  longer freeze roots (below), so a native write into a slot is an ordinary
  root write.

**Why.** robigo's collector is not generational: every collection traces
every object that is not frozen. The boot heap's freeze freezes what the
boot left reachable, which includes base's lazy-load promises, but the
values those promises produce when forced are allocated after the boundary
and stay ordinary. Every later collection traces them. GNU R pays this once:
a lazy-loaded value is promoted to the old generation, and level-0
collections do not trace it. On C1's head (2b1aa63d1), with the compiler's
bindings forced, a plain loop cost about 600 µs per collection instead of
21 µs, and the E9 retry-torture step took 612 s instead of 161 s with the
bindings forced before the boundary (the note's "Why").

**The change.**
- **Seeds.** `lazyLoadDBfetch` registers the value it returns
  (`Cx::note_fetched`, robigo-rt `serialize/mod.rs`), unless the stream's
  reference callbacks (the persistence hook, `findPackageEnv`,
  `..getNamespace`) returned something other than an environment: such a
  value is not only the stream's (`Reader::foreign`). A promise value is
  not registered (it is evaluated, not fetched), nor an immortal object.
- **Candidates.** (a) The store barrier's slow path, on a store into a
  frozen promise's PRVALUE of a non-null, non-immortal object, queues the
  promise (`queue_late`, robigo-heap `gc.rs`; the queue lives beside the
  log, `Remembered`'s fourth field, at most 4,096 entries, the rest dropped
  and counted). (b) The boundary walk's promises whose value it stopped.
- **The late step** (`Core::freeze_late`), at every collection after the
  frozen-reachability pass and before the check and marking. Its exits:
  off (the freeze or the late freeze off, or nothing frozen): the lists are
  dropped; deferred (a DIRTY or PATH_WRITTEN note left, or a pending
  unfreeze): dropped and counted; empty (nothing fetched, or no candidate):
  dropped and counted, with no visitor, key scan or sort; a batch: each
  candidate is tried once, and a frozen promise with tag 0 whose PRVALUE
  is a registered, non-immortal value freezes it with what it reaches, as
  the boot walk does, stopping at every environment (`FreezeMark`'s late
  mode) and counting no pins. A frozen parent with a stopped child is
  logged (I1); the new objects are appended to the frozen list once (I3).
- **The witness.** A batch may run without freeze roots (a clean pass
  decides without them), so its I2 rests on the last deciding pass's
  witness. That holds only while every removal from the root set's logical
  freeze roots is reported before the next collection. The heap's entry
  point is therefore `unsafe fn Core::enable_late_freeze`, whose safety
  section states that contract; rtcore's safe `Cx::enable_late_freeze`
  names the writers that keep it: base bindings (`note_overwritten`), the
  internals table, and the search path (`set_enclos`'s PATH_WRITTEN).
- **The C API's constants leave the freeze roots** (`trace_freeze_roots`,
  rtcore `isolate.rs`; `trace_freeze_constants` renamed `trace_constants`).
  They contributed no frozen object: of the 54 slots, 46 are immortal (the
  five shared constants and the 41 symbols) and the other 8 are marked
  `SEEN_BY_C` when the isolate is made, and the walk refuses both. The
  slots stay ordinary roots.
- **The check.** A collection whose late step froze anything is due under
  `ROBIGO_GC_FREEZE_CHECK` and runs a full check, whatever the period and
  stride. If that check could not run I2 (no freeze roots shown, or an
  undecided pass), I2 is pending, and every later due check runs
  `check_frozen_reach` until one runs I2.
- **Weak keys.** One enumerator, `Core::weak_keys()`, skips a null weak
  reference (a finalizer pass's hole) and a null or immortal key, for the
  boundary's key set, the boot walk's stops and the late walk's stops.
- **`grow_in_place` is growth-only** (rtcore `edit.rs`): after the `isize`
  conversion of #1122 and before the shared and capacity tests it asserts
  `newlen >= len` ("robigo: grow_in_place shrinks a vector"): the guard for
  #1120's widened precondition, under which a frozen vector at count 1 is
  not shared and can reach `grow_in_place`. A shrink would leave the cut
  tail's counts unreleased. (A frozen vector's shrink is still noted:
  `Sexp::set_std_len` notes DIRTY. The note's §6 said the cut would go
  unnoted; Sol's code review, round 4, corrected it.) The only caller,
  `enlarge_vector`, always grows, as GNU R's `EnlargeVector` does; equality
  stays valid. The converted length has one
  name, `newlen` (#1122's third review finding).
- **The switch.** `ROBIGO_GC_LATE_FREEZE=0`, read by robigo-rtapi at start,
  leaves the late freeze off: no registration, no queue push, no late step.
  On by default. rt-starts has a start `rdb-late-off` with it, kept in
  `benchmarks/rt/m1-bars.toml` while the switch exists.
- **Counts.** The late freeze sets no count: a late-frozen object keeps the
  count it had as an ordinary object, as a boot-frozen one does (#1120).
- **Statistics** (`ROBIGO_GC_STATS`): the freeze line gains the collections
  after the boot boundary; a late-freeze line (registrations, queued and
  dropped pushes, batches and the objects they froze, empty and deferred
  exits, the longest queue and fetched list); an unfreeze line (queued for a
  weak reference's key, for C's `DATAPTR`; the objects and bytes the passes
  thawed, queued and unreached).

**Decisions** (where the note left a choice, the option closest to GNU R
4.6.2, or the narrower one):
- The weak-key guard (a null reference, a null or immortal key) lives in the
  one enumerator, `weak_keys()`, not at its three callers.
- `Cx::note_fetched` takes a `Ref` with `&self`, as `Cx::global` does: a
  registration allocates nothing and cannot collect. Its ownership check is
  tested with another isolate's bound object.
- Every exit of the late step but "off" is counted.
- `grow_in_place`'s assertion sits after the `isize` conversion and before
  the shared and capacity tests.
- No rt crate makes EXTDATA, so the EXTDATA C test stays the heap's.
- No lazy base list is left unforced at a session's start. The two list
  tests use a real `lazyLoadDBfetch` list, stored into `month.abb`'s frozen
  promise with `set_promise_value`.
- The robigo-rtapi tests clear torture and the movers, and collect once
  after the start (the boot freeze runs at the first collection).
- `tests/rt/memory/freeze-counts.R` (#1120) had no ratchet marker; it has
  one now. It and its late variant require `inplace-identity`: they read
  back what a replacement internal wrote in place, and under
  `ROBIGO_NO_INPLACE=1` that write goes to a copy (`NULL` read back; the
  case passes under `ROBIGO_MATERIALIZE=1`).
- The native-slot test uses `R_DeviceSymbol` (index 8), the slot no
  robigo-rt code reads back.
- `enable_late_freeze` panics once anything is frozen. With the late freeze
  on, an eager `Core::freeze` notes DIRTY, so the next collection decides
  the frozen set from its own freeze roots before any batch (Sol's code
  review, rounds 1 and 2). rtcore freezes nothing eagerly, so this costs it
  nothing.

**Measurements.** Six CPUs (`taskset -c 0-5`). "main" is 37fa6912f, "on"
and "off" this change with `ROBIGO_GC_LATE_FREEZE` unset and `=0`. The
workloads ran 5 times each (11 where noted); times are medians.

- **Start-up** (`perf.py rt-starts` against main): 0 failures. rdb-jit
  79,856,241 instructions against 79,876,508 (−0.03%), rdb-nojit −0.03%,
  rdb-nocache −0.00%, rdb-late-off 79,860,192 against 79,889,086 (−0.04%).
  Peak RSS 16,424 KB against 16,456 (rdb-jit) and 16,448 (rdb-late-off);
  malloc peak +221 bytes. A `-e 1` start runs no collection, so none after
  the boundary, with the switch on and off.
- **rt-bars** (instructions against main): 0 failures over 28 rows. The
  largest increases: d0-names +0.18%, grow-dbl +0.06%, e7-match +0.05%.
  Peak RSS: binarytrees 29,408 KB against 29,448, listgrow 52,952 against
  52,916, churn 87,128 against 87,092. The callgrind quick check was not
  run first; the full run passed.
- **E9's retry-torture conformance** (the CHECK_FEATURES build,
  `ROBIGO_TORTURE_AFTER_START=1`, `ROBIGO_CONF_TIMEOUT=600`; the conformance
  runner's default 2 jobs, not rt-ci's 6 slots; the three runs compare with
  each other, not with CI's step time): C1's head (2b1aa63d1) 1,762 s; C1
  with this change 1,244 s; the same with the switch off 1,770 s. Measured
  by rt-ci at 6 slots on C1 rebased onto this change (2e0ba0206), the
  feature-builds shard took 10.40 min (of its 17-minute budget) and its E9
  step 7.87 min. The slowest cases, in that order: simple-internals-compile-time
  157.9 / 104.7 / 161.0 s, compile-route-value-jump-shapes 89.7 / 63.3 /
  91.4 s, cycle_reclamation 89.5 / 75.0 / 91.5 s, loop-closed-form 76.4 /
  53.5 / 79.6 s, compile-route-assign-refused 66.4 / 42.5 / 66.3 s.
- **gcw1s** (one `cmpfun`, then a GC-heavy loop): 12 collections in each
  build. Collection time main 33.5 ms (2,795 µs per collection), on 29.0 ms
  (2,417 µs), off 33.4 ms (2,779 µs); wall 0.526 / 0.517 / 0.530 s. One
  batch froze 9,766 objects; the frozen set is 52,180 objects against
  42,414.
- **Base's lazy functions forced** (every binding of base, then 20
  collections): frozen 41,804 objects / 2,543,328 bytes on main, 204,848 /
  12,127,664 on, 41,804 / 2,543,232 off. Instructions (`perf stat`, two runs
  each): main 643.9M, off 643.8M, on 428.0M (−33.5%). Collection time over
  11 runs: main 59.6 ms, on 15.5 ms, off 69.9 ms (a first batch of 5 runs
  read 36.6 / 11.5 / 55.5 ms: main and off vary between batches while their
  instruction counts match). Log entries 4,995 on, 2,836 off.
- **The compiler's bindings forced** on C1 (the compiler loaded at boot):
  frozen 64,610 objects / 3,885,456 bytes with this change, 42,353 /
  2,594,736 on C1's head and with the switch off, against 115,931 when the
  bindings are forced before the boundary (the note's §1). The rest is what
  the late walk leaves ordinary: it stops at every environment. Collection
  time over 21 collections: C1 14.1 to 14.6 ms, on 10.8 to 11.5 ms, off 14.4
  to 15.0 ms.
- **The late step** (the measurement build's timer): a first batch costs
  0.90 ms for 9,766 objects (gcw1s), 17.0 ms for 163,044 objects in 2
  batches (base), 1.79 ms for 22,257 objects in 2 batches (compiler). An
  empty exit costs 21 ns in a loop of 200 collections (4,270 ns in all,
  against 4,820 ns for the switch-off exits), and 99 ns on average over the
  conformance (1,331 exits, 132,028 ns). A collection in that loop costs
  30.2 µs on, 30.7 µs off and on main. Over the conformance (1,409 cases):
  123 batches froze 64,797 objects; the longest queue was 20 and the longest
  fetched list 112 (1,040 and 1,045 in the base workload); no push was
  dropped; no exit was deferred. E9's cases: 89 batches; the compiler cases:
  15.
- **Dirty passes:** one base binding alternated between two frozen values,
  `gc()` after each store: 200 passes in main, on and off. Per collection
  (11 runs): main 737.8 µs, on 735.8, off 726.1. The steady-state store test
  (`boot_db.rs`'s `no_frozen_reachability_pass_in_steady_state`, each shape
  at both JIT levels, warm-up alone against warm-up and 5 rounds): no pass,
  and the queue's push count is the same with and without the 5 rounds in
  every shape, so the measured rounds push nothing. The dedicated workload
  is then the base one: 1,040 pushes, one per forced promise (a frozen
  promise's value is stored once). Passes over the conformance: 25 in 1,454
  collections on, 24 off.
- **Unfreezes** (H's L5 note), on and off alike: 1,407 cases report; 2
  queued for a weak reference's key, 0 for DATAPTR; the passes thawed 2
  queued and 158 unreached objects, 11,072 bytes. Passes 25 on, 24 off: the
  one more is `freeze-counts-late.R`'s own cut. Against the note's "before"
  (22 passes, 154 unreached, 10,672 bytes), the two `freeze-counts` cases
  account for 2 passes, 4 objects and 480 bytes; the other −80 bytes are not
  attributed (the "before" kept no per-case record).
- **Copies** (#1120's counter, per case and per type, on against off): equal
  in every run of the 1,409 plain cases, the 776 E9 cases and the 110
  compiler cases, but one. `tests/rt/files/files.R` read 2,104 on and 2,110
  off where the batch ran the two at once in the case's directory; six
  serial runs read 2,104 with the same per-type counts both ways. No run
  timed out, and every exit status matched.
- **Fork proxy** (frozen pages, and those written by counts), on against
  off: plain 48,028 / 2,725 against 46,689 / 1,880; E9 30,659 / 1,821
  against 29,390 / 1,073; compiler 10,946 / 1,268 against 8,640 / 502.
- **The boundary** (rdb, one collection): 42,422 objects frozen on main and
  off; 2,600,544 bytes against 2,600,416. The 128 bytes are CHARSXPs (432
  bytes fewer allocated, same count): robigo-rt takes R_HOME from its
  checkout, and main's measuring checkout path is 18 characters longer.
