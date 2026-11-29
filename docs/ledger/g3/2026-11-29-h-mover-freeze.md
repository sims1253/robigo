## 2026-11-29: the moving collector with the boot heap frozen

**Why.** M1's loader could not be deleted while three checks needed it: rt-ci's young:16 step and the nightly's
`--full-move` and `--freeze-check` (docs/verification.md, "Steps under M1's loader"). The moving modes ran
with the freeze off. Under the rdb boot that meant marking, and moving, base and the compiler (42k
objects) at every collection: tailcall-frames.R ran 3,803 G instructions under young:16 without printing a
line, and `--full-move` timed out 18 cases.

**The ruling.** The council (Fable 5.2, Opus 5.5, Astra 6.2, Sol 6.2; Gemini 4 Neon had no quota on
either route) ruled, with H's costed design (h-gc-cost/step2-sweep-design.md, Appendix):

- unanimous: the mover works with the frozen heap, before sweep steps 2a/2b;
- 3/4: the freeze's check is refused under a moving mode;
- 3/4: a bounded nightly step keeps moving the boot objects (the freeze off).

The ruling also asked for three PRs:

1. #1072: the mover's OLD gets a bit of its own (`extra::MOVED`), not FROZEN.
2. this one: the freeze runs under the movers.
3. rt-ci and the nightly move to rdb.

## What changes (PR 2)

- `Core::freeze_enabled` is `freeze_on`. It was `freeze_on && !gc_move`.
- A mover still cannot *start* after the boot boundary: `set_gc_move` and `set_gc_move_young` refuse it, as
  before. SEEN_BY_C was not recorded before the mover started, so an object C keeps could move. The modes
  are chosen when the heap is made (`ROBIGO_GC_MOVE`), before the boundary.
- `ROBIGO_GC_FREEZE_CHECK` under a moving mode stops the process: at `Core::new`, in the movers' setters
  and in `set_freeze_enabled` (`refuse_check_under_mover`). The check takes addresses before marking, and a
  young collection copies while it marks. Opus would allow it under `=1`, where marking moves nothing; the
  majority refused both.
- A frozen object handed to C under the mover is marked SEEN_BY_C (`Sexp::mark_seen_by_c`, api.c's
  `seen`), as `exposed_to_c` already marks one whose payload C takes. An immortal object that is not
  frozen is still not written. Without it, a frozen object C keeps in a static could thaw (`make_mortal`)
  and move under C.
- `make_mortal` clears MOVED. A thawed object is young, so the collection that thaws it (the pass runs
  before marking) moves it unless C has it.
- `forward_heap` checks I1. A frozen object that is not in the log (BARRIER still set) and names an object
  the collection moved is a failed check (`check_failed`, `ROBIGO_GC_FREEZE_CHECK_REPORT`), not a silent
  repair.

## Why it holds

The frozen objects are immortal: `may_move` refuses them, `evacuate` skips them, and `mark_young` returns
at IMMORTAL. They never move.

The edges *from* frozen objects to movable ones are the invariant **I1**: every frozen object with an
ordinary child is in the log. In edge form, every such edge is in a logged object's fields. The rows of the
pass's table (b) are the ways such an edge appears:

- barrier stores;
- `store_uncounted`;
- C's DATAPTR (`exposed_to_c`);
- `pin_frozen`;
- a thaw's referrers.

Each logs the parent. With I1 in edge form, each mover rewrites every such edge:

- **young collection:** `mark_heap_roots_as` pushes the log onto the mark stack, so a logged frozen
  parent's fields go through `MarkYoung`, which rewrites the edge to a copy. An unlogged frozen object
  names no movable object, so it holds no edge to rewrite.
- **full collection:** `forward_heap` visits the fields of every marked or immortal object, so a frozen
  parent's edges are forwarded whether or not it is logged. The new check verifies the unlogged ones.
- **phase 1 inside a moving collection** (the first collection after the boundary): `freeze_from` flags
  and logs only. It clears its stopped marks before phase 2, and nothing moves until the marker or
  `evacuate` runs after it.
- **address-keyed state:** what the freeze keeps holds frozen, unmovable objects only: the frozen list,
  the pins (kept if FROZEN), the log (kept if IMMORTAL), and the path snapshot. `pending_unfreeze` is
  consumed by the pass before marking. So no address it keeps can go stale through a move.

**What is lost:** a stale raw pointer into an object that stays frozen is not caught by a move, since
frozen objects never move. The start-torture steps still move the boot objects during the start. PR 3
keeps a nightly freeze-off step after it, and the crates' tests' `ROBIGO_GC_MOVE=1` step keeps the freeze
off. A thawed object is a new kind of coverage: it moves, or dies, at the collection that thaws it.

## Measured (this box, load ~5–15)

| run | M1, freeze off | rdb, freeze on |
|---|---:|---:|
| tailcall-frames.R, young:16 + gctorture | 71 s | 64 s |
| tailcall-frames.R, `=1` + gctorture | 267 s | 446 s |
| the conformance slice, young:16 + gctorture (rt-ci's step) | 7.26 min (the gate's step) | 8.0 min, 1019/1029, no ratcheted case failing |

For `=1` the remaining cost is `forward_heap`'s walk over the 42k frozen objects' fields at every full
collection; the council's proposed skip (unlogged frozen objects) is not taken here. It fits the nightly's
allowance (FULL_MOVE_SLOW: tailcall-frames.R 1,200 s); PR 3 measures the 18 timed-out cases.

The frozen set does not shrink under the movers, though SEEN_BY_C is recorded while they run:

| mode | frozen | bytes | after `gc()` |
|---|---:|---:|---|
| default | 42,388 | 2,598,912 | |
| `=1` | 42,388 | 2,598,912 | 339 objects moved |
| young:16 | 42,388 | 2,598,912 | 339 moved, 1 young collection |
| young:16 + gctorture | 42,388 | 2,598,912 | 725 moved, 20 young collections |

## Tests

robigo-heap's freeze.rs:

- `the_first_collection_after_the_boundary_freezes_and_moves`: young and full. Frozen in place, a later
  object only a frozen parent reaches moved, its old copy poison, the parent logged. Stopping the mover
  keeps FROZEN (Sol's nit on #1072).
- `a_thawed_object_moves_unless_c_has_it`: young and full, with and without SEEN_BY_C. The frozen
  referrer follows the copy.
- `an_unlogged_frozen_parent_of_a_moved_object_fails_the_check`: a raw store that skips the barrier is
  reported with "(I1)".
- `the_freeze_check_is_refused_under_a_mover`.
