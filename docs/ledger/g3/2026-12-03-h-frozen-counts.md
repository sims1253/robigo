## 2026-12-03: frozen objects keep their reference counts

Replaces premise 7's mechanism ("amendment 3") in
`2026-11-21-h-boot-freeze-bar.md`. That entry is not edited (README); this
one names it.

**Why.** Amendment 3 set a frozen object's count to the maximum. Immortal
objects skip reference counts, so a frozen count would otherwise stop at its
value, and a count stopped at 1 would let `y <- base_value; y[1] <- 0` modify
base's copy. Saturating the count stopped that, but it also changed R
values. After `gc()`, run `.Internal("comment<-"(base::nchar, "B"))` and then
`comment(base::nchar)`:

| | result |
|---|---|
| GNU R 4.6.2 | `"B"` |
| robigo main, freeze on | `NULL` |
| robigo main, `ROBIGO_GC_FREEZE=0` | `"B"` |

GNU R's count of the closure is 1: its promise's PRVALUE holds it, and
evalList's argument list counts nothing. So `comment<-` writes into it. On
main the frozen closure read shared, so `comment<-` wrote into a copy, and
the binding kept the original. Any value base held at the freeze behaved the
same way. The late freeze (`H-latefreeze-design.md`, PR (ii)) would add every
lazy-loaded value to this. Sol found the defect in its review of that design
(r2, finding 3); the probe above is the reproduction. The foreman approved
dropping amendment 3, on three conditions:
- the counts stay isolate-local;
- the perf gate passes, judged by instructions;
- every reader of the old saturation is accounted for.

**The change.** Remove the cause: a frozen object is counted.
- `Sexp::counts()` is true when an object is not immortal, or is frozen.
  - `incref`, `decref` and the eight `MARK_NOT_MUTABLE` sites test it. Those
    sites are `env/chain.rs`, `edit.rs`, and robigo-rt's `eval.rs`,
    `args.rs`, `compile.rs` and `vm.rs` ×3.
  - The other immortal objects stay uncounted, as before: the process's
    shared constants, the symbols, and pinned objects.
- Neither freeze sets the count any more. A frozen object's count is the one
  marking found, which is the count it had as an ordinary object, and the
  counts go on from there. A thaw keeps the count.
- `pin_frozen` sets the count to the maximum on a non-CHARSXP. A pinned
  object stops counting, so it reads as shared for good, as every frozen
  object did before.
- **Frame recycling** (`env/recycle.rs`, `offer`) refuses an immortal frame,
  and `cleanup_envir` (`R_CleanupEnvir`) leaves one alone. Both used to test
  the count only, and a frozen frame never read 0. No call's frame is frozen
  today, because the boundary is drawn with no closure call active.
- `set_flags` treats FROZEN as the heap's own bit, as it does IMMORTAL and
  BARRIER: debug builds assert that it does not change. `freeze()` asserts
  that it never freezes a shared object.

**The guarantee is robigo's own count, not GNU R's.** A frozen object's count
equals its count with the freeze off. robigo's counts already differ from GNU
R's in places, and this change neither fixes nor widens those differences.
Sol's r3 found two:
- the VM saturates the elements of a `for` loop over a list or pairlist where
  GNU R's `ENSURE_NAMEDMAX` is a no-op under REFCNT;
- the primitive cache holds primitives uncounted.

They are reported for filing separately. The rtcore test
`a_frozen_object_is_counted_as_with_the_freeze_off` checks the guarantee. It
reads the same count sequence on an isolate with the freeze on and on one
with it off, through the freeze, a second binding, its removal, a
collection and `MARK_NOT_MUTABLE`: `[1, 1, 2, 1, 1, 65535]`.

**Condition 1: the counts stay isolate-local.** `incref`/`decref` now write
frozen objects' headers.
- Each isolate owns its heap (`Isolate.core`, rtcore `isolate.rs`), and `Cx`
  is `!Send + !Sync`.
- The freeze's walks run on the heap's own objects. They return at every
  immortal edge before writing anything. The shared constants (heap
  `shared.rs`) and the symbols (heap `arena.rs`) are immortal from their
  creation, so they are never frozen, and they stay uncounted.
- The mapped files (the translation cache, `map_file_readonly`) and the
  lazy-load databases are bytes. Every object made from them is allocated in
  the reading isolate's heap.
- On the safe Rust path, `check_owns` refuses another isolate's object.
  Native code storing through `robigo_rtapi_store` has the same-heap
  precondition as any C API call. A package with process-global C state
  cannot run in two isolates at once (core.md §10).
- core.md §10's planned shared "frozen segment" is not built. It must use
  IMMORTAL without FROZEN, and an object that could be modified in place is
  copied there at the maximum count. That rule is now written in core.md
  §10 and in `flags::FROZEN`'s documentation.
- A `fork` child shares the parent's pages copy-on-write, and count writes
  into frozen headers can now copy them. GNU R writes counts and mark bits
  into headers too. Measured below.

**Condition 3: the readers of the old saturation.**

| reader | after |
|---|---|
| `FROZEN_REFCNT`, freeze.rs | removed |
| the test "a frozen object reads as shared" | replaced: the counts survive the freeze and go on through stores (`a_frozen_graph_keeps_the_invariant_through_a_store`), the thaw keeps them (`a_thawed_object_keeps_the_count_it_was_given_while_frozen`), a pinned object is saturated (`a_frozen_object_made_immortal_is_pinned`) |
| `incref`/`decref`, the eight `MARK_NOT_MUTABLE` sites | `Sexp::counts()` |
| `make_mortal` (the thaw) | keeps the count |
| `pin_frozen` | saturates (above) |
| `maybe_shared`/`maybe_referenced`, `Cx::shared`/`referenced`, the in-place paths (edit.rs, rtbuiltins' setters, vm.rs `refcnt() <= 1`), rtapi `R_MakeWeakRef`'s copy test | read the count as with the freeze off |
| `R_CleanupEnvir` (`cleanup_envir`, `cycle_refs`, `release_value`, `cleanupEnvDots`), `end_call`'s residue cleanup, `unpromise_args`, `set_last_value` | GNU R's rules on the count as with the freeze off; `clear_promise` writes through the barrier (a frozen promise's cleared fields note DIRTY); an immortal frame is left alone |
| frame recycling (`offer`) | refuses an immortal frame |
| the C API (`api.c` `seen`, DATAPTR) | tests flags, not counts: unchanged. robigo-rtapi exports no NAMED, REFCNT or MAYBE_SHARED |
| premise 7's copy counter | a one-off measurement, not in the code; replaced by the freeze on/off copy counts below |

**Tests.**
- `tests/rt/memory/freeze-counts.R`, recorded on GNU R 4.6.2:
  - the probe, on a value frozen at the boundary (`nchar`);
  - a value forced after the boot, before and after a second collection (`nlevels`);
  - a doubly referenced value, which copies in GNU R too (`trimws`);
  - a modify through a binding, which leaves base's value alone.
- The heap and rtcore tests named above.

**Measured.** (filled from the runs)
