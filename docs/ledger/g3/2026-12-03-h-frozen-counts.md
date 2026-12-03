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
- **The encoding is the count.** `incref` and `decref` no longer test a
  flag. They skip only a count at the maximum (GNU R's REFCNTMAX, where a
  count already stopped), so every object of a heap is counted, immortal and
  frozen ones included.
  - The process's objects, which every isolate reads, are made at the
    maximum: the five shared constants (heap `shared.rs`) and the symbols
    and their names (heap `arena.rs`). So no count ever writes their
    headers. Debug builds assert in `incref` that it never counts a shared
    object. GNU R marks R_NilValue not mutable too (memory.c:2276).
  - The eight `MARK_NOT_MUTABLE` sites call one heap function,
    `Sexp::mark_not_mutable`, which writes only a count below the maximum.
    The sites are `env/chain.rs`, `edit.rs`, and robigo-rt's `eval.rs`,
    `args.rs`, `compile.rs` and `vm.rs` ×3.
  - A first version kept the flag test (`IMMORTAL` without `FROZEN`). It
    failed the perf gate on 11 rows (+0.52% to +1.12% instructions). All
    eight flag bits are in use, so the fallback is this count sentinel, not
    a new bit.
- Neither freeze sets the count any more. A frozen object's count is the one
  marking found, which is the count it had as an ordinary object, and the
  counts go on from there. A thaw keeps the count.
- An object a heap makes immortal (`make_immortal`: the isolate's
  PRINTNAMEs; `pin_frozen`) is counted too. On main its count stopped where
  it was. Now it goes on as with the freeze off, where the same object is
  made immortal without having been frozen.
- `links::walk` (robigo-rt `links.rs`, GNU R's `INCLNK_stack`/`DECLNK_stack`):
  with the shorter `incref` inlined, LLVM gave the head scan a second
  induction variable, one more instruction per slot scanned (+0.55% to
  +0.72% on five assignment rows). The scan now finds the head with `find`
  and computes its index from the address, and the direction is a const
  parameter. The scan has one instruction per slot fewer than main's.
- **Frame recycling** (`env/recycle.rs`, `offer`) refuses an immortal frame,
  and `cleanup_envir` (`R_CleanupEnvir`) leaves one alone. Both used to test
  the count only, and a frozen frame never read 0. No call's frame is frozen
  today, because the boundary is drawn with no closure call active.
- `set_flags` treats FROZEN as the heap's own bit, as it does IMMORTAL and
  BARRIER: debug builds assert that it does not change. `freeze()` asserts
  that it never freezes a shared object.
- **Nothing outside the heap writes a count but the three count functions.**
  `set_refcnt` is the heap's own now. rtcore's C logicals use
  `mark_not_mutable`. The count functions' contracts name the owning
  thread, and the process's shared objects, whose maximum they never write.
- **A symbol rule cannot give a symbol a heap bit.** `install` refuses, before
  it makes the symbol, any header bit from the rule (`set_symbol_bits`)
  other than `NO_TRACKREFS`. A rule giving FROZEN would have let two
  isolates write one shared symbol's header (`mark_seen_by_c`). The stock
  rule gives only `NO_TRACKREFS`, to `.Last.value`.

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
  `shared.rs`) and the symbols and their names (heap `arena.rs`) are
  immortal from their creation, so they are never frozen (`freeze()`
  asserts it), and they are made at the maximum count, which no count
  writes.
- The mapped files (the translation cache, `map_file_readonly`) and the
  lazy-load databases are bytes. Every object made from them is allocated in
  the reading isolate's heap.
- On the safe Rust path, `check_owns` refuses another isolate's object.
  Native code storing through `robigo_rtapi_store` has the same-heap
  precondition as any C API call. A package with process-global C state
  cannot run in two isolates at once (core.md §10).
- core.md §10's planned shared "frozen segment" is not built. It must use
  IMMORTAL without FROZEN, and every object in it holds the maximum count,
  whatever its type: the counts skip only that count. That rule is now
  written in core.md §10 and in `flags::FROZEN`'s documentation.
- The count functions' contracts (`refcnt`, `incref`, `decref`,
  `mark_not_mutable`, `store`, robigo-rt's `increment_links`,
  `decrement_links` and `mark_not_mutable`) name the owning thread: a
  frozen object's count is now written, so reading or writing it from
  another thread is a data race, where the saturated count was not.
- A `fork` child shares the parent's pages copy-on-write, and count writes
  into frozen headers can now copy them. GNU R writes counts and mark bits
  into headers too. A proxy is measured below; the child's private dirty
  memory is not.

**Condition 3: the readers of the old saturation.**

| reader | after |
|---|---|
| `FROZEN_REFCNT`, freeze.rs | removed |
| the test "a frozen object reads as shared" | replaced: the counts survive the freeze and go on through stores (`a_frozen_graph_keeps_the_invariant_through_a_store`), the thaw keeps them (`a_thawed_object_keeps_the_count_it_was_given_while_frozen`), a pinned object keeps its count and is counted (`a_frozen_object_made_immortal_is_pinned`) |
| `incref`/`decref` | skip the maximum only (above) |
| the eight `MARK_NOT_MUTABLE` sites | `Sexp::mark_not_mutable` |
| the five shared constants, the symbols and their names | made at the maximum |
| `make_mortal` (the thaw) | keeps the count |
| `pin_frozen`, `make_immortal` | the count goes on |
| rtcore `capi.rs` `logicals` (a heap's `R_TrueValue`, `R_FalseValue`, `R_LogicalNAValue`) | made at the maximum, as before; frozen, they stay there |
| `maybe_shared`/`maybe_referenced`, `Cx::shared`/`referenced`, the in-place paths (edit.rs, rtbuiltins' setters, vm.rs `refcnt() <= 1`), rtapi `R_MakeWeakRef`'s copy test | read the count as with the freeze off |
| `R_CleanupEnvir` (`cleanup_envir`, `cycle_refs`, `release_value`, `cleanupEnvDots`), `end_call`'s residue cleanup, `unpromise_args`, `set_last_value` | GNU R's rules on the count as with the freeze off; `clear_promise` writes through the barrier (a frozen promise's cleared fields note DIRTY); an immortal frame is left alone. `unpromise_args` can now clear a frozen promise that only an argument list holds: tested (`unpromise_args_clears_a_frozen_promise_at_count_one`). `end_call`'s residues are promises the returning call made, after the boot boundary (no call is active at it), and the freeze freezes only objects made before the boundary, so they are never frozen. A call's frame is never frozen for the same reason, but its bindings can hold frozen values (a value bound in base before the freeze, passed on): `R_CleanupEnvir` then clears a frozen promise only that frame holds, through the barrier: tested (`cleanup_envir_clears_a_frozen_promise_at_count_one`). Both tests fail if `clear_promise` clears PRENV without the barrier (checked by mutation) |
| frame recycling (`offer`) | refuses an immortal frame |
| the C API (`api.c` `seen`, DATAPTR) | tests flags, not counts: unchanged. robigo-rtapi exports no NAMED, REFCNT or MAYBE_SHARED |
| premise 7's copy counter | a one-off measurement, not in the code; replaced by the freeze on/off copy counts below |

**Tests.**
- `tests/rt/memory/freeze-counts.R`, recorded on GNU R 4.6.2:
  - the probe, on a value frozen at the boundary (`nchar`);
  - a value forced after the boot, before and after a second collection (`nlevels`);
  - a doubly referenced value, which copies in GNU R too (`trimws`);
  - a modify through a binding, which leaves base's value alone.
- robigo-heap `tests/symbol_rule.rs`: a rule giving FROZEN is refused, and
  the arena's lock is released after the refusal.
- rtcore `unpromise_args_clears_a_frozen_promise_at_count_one` (above).
- The heap and rtcore tests named above, and the heap's
  `the_process_objects_are_never_counted`: the shared constants, a symbol
  and its name stay at the maximum through `incref`, `decref` and
  `mark_not_mutable`; a heap's immortal object is counted.

**Measured** (2026-12-03, release builds of main 1d7cffab5 and of this
change, on the same machine).

*The perf gate*, on b0cadeef5. Later commits change code too (a symbol's
charge and statistics after the arena makes it, `gc.rs`): the run on the
final head is part of the gate; its result follows this run's.

    scripts/perf.py rt-bars --robigo-rt <this change> --main <main> --jobs 6

- this change: release robigo-rt of b0cadeef5, sha256 6cc0088e…11ed, build
  ID 367b24ce…;
- main: release robigo-rt of 1d7cffab5, sha256 48e33070…c467, build ID
  93cc04f8….

No failure, over 28 rows (limits: 0.5% instructions, 2.0% peak RSS).
- The worst signed instruction change is `d0-attributes`, +0.0001%
  (2,222.555 against 2,222.553 per iteration). No other row is above main.
- The rows the first version failed are faster: `guard-dollar-assign`
  −3.17%, `guard-subassign-dbl` −2.56%, `d0-names` −2.48%, `grow-dbl`
  −2.06%, `scalars` −1.88%, `guard-dots` −0.42%. The first version failed
  11 rows (+0.52% to +1.12%); the count sentinel alone, 5 (+0.55% to +0.72%,
  the `links::walk` scan).
- Peak RSS: binarytrees 29,492 against 29,492 KiB, listgrow 53,088 against
  52,960 (+0.24%, 2.3% under GNU R's cap), churn 87,272 against 87,136.

*The perf gate on the final head*, 98443e012, the same command and the
same main binary, run as the gate's second step (2026-12-03):

- this change: release robigo-rt of 98443e012, sha256 b37819187e92…acaf8,
  build ID 00efb5be….

No failure, over 28 rows (limits: 0.5% instructions, 2.0% peak RSS).
- The worst signed instruction change is `env-fn`, +0.0002% (1,932.395
  against 1,932.390 per iteration), then `d0-attributes`, +0.0001%. No
  other row is above main.
- The faster rows are those of b0cadeef5, to the last digit shown:
  `guard-dollar-assign` −3.17%, `guard-subassign-dbl` −2.56%, `d0-names`
  −2.48%, `grow-dbl` −2.06%, `scalars` −1.88%, `guard-dots` −0.42%.
- Peak RSS: binarytrees 29,488 against 29,496 KiB, listgrow 53,096 against
  53,104 (2.3% under GNU R's cap), churn 87,272 against 87,280.

*Copies.* A measurement build counts every `duplicate` and
`shallow_duplicate` call, by the type of the object copied, and prints the
totals when the session ends. Main's build is 1d7cffab5 and this change's
is 8442fbe41; the later commits change no copy (an assertion, and
`set_refcnt` replaced by `mark_not_mutable` on a fresh object). It ran
every `tests/r` and `tests/rt` case (1,408), one session each, with the
freeze on and off. Two cases (`alloc-too-large.R`, `compact-seq-lazy.R`)
abort in all four runs (signal 6) before the counter prints, so each run
has 1,406 counter records; the totals below are theirs. (robigo-rt aborts
on their 8e15- and 1e15-byte requests, "memory allocation of … bytes
failed", main's release build and this change's alike: a gap of robigo-rt's
that this change does not touch, reported for filing.)

| | freeze on | freeze off | cases whose on/off counts differ |
|---|---:|---:|---:|
| main | 5,781,964 | 5,781,963 | 1 (`freeze-counts.R`: 2,049 against 2,048) |
| this change | 5,797,131 | 5,797,132 | 1 (`rng-taocp.R`: 2,240 against 2,241) |

The difference, this change less main, by type:

| type | freeze on | freeze off |
|---|---:|---:|
| NILSXP | +15,039 | +15,039 |
| SYMSXP | +130 | +130 |
| CLOSXP | −1 | 0 |
| LANGSXP | −1 | 0 |
| total | +15,167 | +15,169 |

- The CLOSXP copy is the defect: with the freeze on, main's
  `freeze-counts.R` copies `nchar` to write its comment, and this change
  writes into it, as GNU R does.
- `rng-taocp.R` gives a different count from run to run, on main as here (a
  first run of the same builds gave 5,781,969/5,781,965 and
  5,797,131/5,797,138, with `rng-taocp.R`, `files.R` and `files-r.R`
  differing). The LANGSXP copy is that variation.
- NULL: +10 in 1,359 of the 1,406 sessions, the boot's, and more in the
  other 47, which use NULL further (`registered.R` +561). Symbols: +130 in
  all.
- For NULL and symbols `duplicate` returns the object itself, so nothing is
  allocated and no value changes. Both now hold the maximum count, so the
  copy-on-modify tests read them as shared. GNU R does so too: R_NilValue
  is marked not mutable (memory.c:2276), and a symbol is counted like any
  other object, so it reads shared once two objects hold it.

*Frozen pages the counts write (a proxy for fork).* robigo-rt has no
R-level `fork`, so a child's private dirty memory, main against this
change, is **not measured**: it is pending until robigo-rt can fork from R.
As a proxy, a measurement build counted the 4 KiB pages that hold frozen
objects, and those whose frozen headers a count wrote after the freeze. A
written page is not always a new private page: the same page may be dirty
already through another store, in either process. And the probe records a
write only while the header is frozen: once an object is thawed or pinned,
its count changes are not recorded, where main's saturated count did not
change. So the pages below are the copies the observed writes into frozen
headers could cause, not a bound on all count writes into boot pages, and
not the child's cost. On main no count writes a frozen header.
- The freeze is lazy: it runs at the first collection, and 53 of the 1,408
  cases collect.
- In those cases, 855–866 pages hold frozen objects. The counts wrote 6–256
  of them: median 28, 90th percentile 58. The 256 are in
  `lazy-load-promise.R`, which loads the tools namespace.
- In the memory benchmarks that collect, they wrote 9–25 pages; in
  `calls.R`, 33. That is 1%–4% of the frozen pages.
- GNU R is not measured here. Its collector writes a mark bit into the
  header of every object it marks, and its counts write every header.
