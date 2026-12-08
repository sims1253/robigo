# 2026-12-08: G4 track P, C-boundary scalar allocation and compact `*_ELT` (#1191)

Two C API operations cost 3 to 5 times GNU R 4.6.2's instructions in the M8
exit ledger (`docs/ledger/g3/2026-12-07-m8-exit.md` §3):
`Rf_allocVector(REALSXP, 1)` and `INTEGER_ELT` on the compact `1:1e6`. Both
are now at or below 1.5x GNU R, and so are most of their neighbours.

## The harness (reproducible, gated)

§3's harness was not in the repository. It is now a row group of
`benchmarks/rt/calls-rows.toml`, `capi`, run by `scripts/idiom-vs-r.py` like
every other row (callgrind, `(Ir(2N) - Ir(N)) / N`):

- `benchmarks/rt/capi/crossings.c` holds one routine per crossing. Each one
  except the two no-ops makes k = 1,000 crossings of one kind in a C loop, so
  a row's count over 1,000 is one operation's. The `.Call` around them adds
  about 3 instructions per operation on either side.
- The shared `capi` setup compiles it with `cc -O2 -shared -fPIC` against the
  running R's own headers (`R.home("include")`; robigo-rt's include holds
  only its own headers, so GNU R 4.6.2's `src/include` follows them, as
  `scripts/rt-capi-build.sh` does) and loads it. It finds the file through
  `ROBIGO_BENCHMARKS`, which `idiom-vs-r.py` now sets for both sides
  (`RUN_ENV`).
- The allocating rows size the heap (`R_VSIZE=256M`, `R_NSIZE=4M`) so that
  robigo-rt's window holds no collection (idiom-vs-r.py refuses a row whose
  window does). GNU R's windows hold no collection either, except the two
  no-op rows' (one minor collection between N and 2N, in its count as in
  §3).
- `benchmarks/rt/m1-bars.toml`: `capi-alloc-real1` and
  `capi-integer-elt-intseq` are bars, at most 1.5x GNU R, met. GNU R's numbers
  are in `[gnur.instr]`; CI's perf-rt measures its own (`rt-gnur`).
  `capi-call-noop3`, `capi-scalar-logical`, `capi-real-elt-realseq` and
  `capi-integer-elt-plain` are guards (0.5% against main).

GNU R's side is the stock build (`scripts/gnur-stock.sh`, the rival of the
bars), run in `robigo-oracle:4.6.2` with valgrind added, as perf-rt runs it.
All numbers below come from one session on one machine (24-CPU box, CPU set
0-5): GNU R once, robigo-rt main `2b3cfff9c` and this branch's release build
(`robigo-rtapi --bin robigo-rt`, the rdb boot).

## Before and after

Instructions per operation (each row's per-iteration count over 1,000; the
two no-op rows are per crossing):

| Row | Operation | GNU R 4.6.2 | main `2b3cfff9c` | ratio | this branch | ratio |
|---|---|---:|---:|---:|---:|---:|
| capi-call-noop3 | `.Call` of a 3-argument no-op | 4,056 | 4,828 | 1.19x | 4,824 | 1.19x |
| capi-external-noop | `.External` of a no-op | 4,231 | 6,476 | 1.53x | 6,470 | 1.53x |
| capi-protect | `PROTECT`/`UNPROTECT(1)` | 23.8 | 32.7 | 1.37x | 32.7 | 1.37x |
| **capi-alloc-real1** | `allocVector(REALSXP, 1)` | 86.7 | 314.0 | 3.62x | **128.2** | **1.48x** |
| capi-alloc-int1 | `allocVector(INTSXP, 1)` | 86.7 | 314.0 | 3.62x | 128.2 | 1.48x |
| capi-alloc-lgl1 | `allocVector(LGLSXP, 1)` | 83.7 | 314.0 | 3.75x | 128.2 | 1.53x |
| capi-alloc-str1 | `allocVector(STRSXP, 1)` | 165.7 | 346.0 | 2.09x | 139.2 | 0.84x |
| capi-scalar-real | `ScalarReal` | 122.5 | 279.8 | 2.28x | 129.0 | 1.05x |
| capi-scalar-integer | `ScalarInteger` | 122.6 | 279.9 | 2.28x | 129.0 | 1.05x |
| capi-scalar-logical | `ScalarLogical` | 17.9 | 107.7 | 6.01x | 33.7 | 1.88x |
| capi-mkstring | `mkString` of a cached string | 449.1 | 530.4 | 1.18x | 530.4 | 1.18x |
| capi-eval | `Rf_eval` of a pre-built `f(x)` | 2,642.0 | 3,815.7 | 1.44x | 3,815.8 | 1.44x |
| capi-tryeval | `R_tryEval` of a pre-built `f(x)` | 3,036.2 | 4,042.7 | 1.33x | 4,042.7 | 1.33x |
| **capi-integer-elt-intseq** | `INTEGER_ELT` of the compact `1:1e6` | 57.7 | 340.0 | 5.89x | **39.0** | **0.68x** |
| capi-real-elt-realseq | `REAL_ELT` of a compact real sequence | 56.6 | 342.0 | 6.04x | 40.0 | 0.71x |
| capi-integer-elt-plain | `INTEGER_ELT` of a standard vector | 30.7 | 49.0 | 1.59x | 32.0 | 1.04x |
| capi-real-elt-plain | `REAL_ELT` of a standard vector | 29.6 | 49.0 | 1.65x | 33.0 | 1.11x |

§3 measured 328.2 and 342.0 for the two rows on `5a25db8ba` with GNU R at
107.3 and 65.0. Its harness was not kept, so its GNU R counts may include
collections or a different loop. These rows are the reproducible
replacement.

## Where the cost was

`allocVector(REALSXP, 1)` on main, per call (callgrind's inclusive counts
over 200,000 calls): about 17 in the export's machine-entry stub, 87 in the
body's `enter_export` (segment, scope, capability), 76 in the safepoint and
`build` (the out-root, the retry closure), and 118 in `Core::alloc_vector`.
Of those 118, 14 went to `vec_cells`' call and 9 to the block's start bit.

`INTEGER_ELT` on an ALTREP vector made two machine-entry crossings per call:
`XLENGTH` (for `CHECK_BOUNDS_ELT`) went to `robigo_rtapi_length_slow`, and
the element to `robigo_rtapi_altinteger_elt`. Each crossing costs about 150
instructions.

## What changed

1. **allocVector's quiet path** (GNU R's `allocVector3` small-vector branch,
   which takes a node from its page without collecting). `Rf_allocVector`,
   `Rf_ScalarInteger` and `Rf_ScalarReal` are C in `api.c`. Each one first
   calls `robigo_rtapi_alloc_vector_quiet`, a Rust leaf with no machine
   entry. That leaf allocates only when the export would neither collect nor
   fail:
   - the moving debug collector is off;
   - the isolate's poll word is clear, so the export's entry safepoint would
     do nothing;
   - the type is atomic, character or list, with a payload of at most 224
     bytes (a small size class);
   - the allocation stays below the trigger. Gctorture, the statistics and
     the allocation-failure knob all zero the trigger, so under them the
     path always declines;
   - the current block of the size class has a slot.

   The leaf is `robigo_heap::Core::alloc_vector_quiet`. It is the same
   allocation `alloc_object` makes (header, lengths, fill, the block's and the
   heap's counts), with no `poll_slow`. Otherwise it returns null, having
   changed nothing, and `api.c` calls the export (`robigo_rtapi_alloc_vector`,
   formerly `Rf_allocVector`'s entry). The export collects first when a
   collection is due, as before. The L8 rule holds: a collection still
   happens only on paths where GNU R allocates.

   In the heap, the quiet path finds the element size with a table and the
   cell count with a table (`payload_cells`, unit-tested against
   `vec_cells`), and passes the size class straight to `Heap::alloc_fast_class`
   (`alloc_fast` now calls it). Measured steps for capi-alloc-real1: 314.0
   (main), 162.2 (quiet path through `Core::alloc_vector`'s checks), 151.2
   (type table, inline cells), 143.2 (payload of at most 224 bytes, which
   drops `class_index`'s medium search), 128.2 (cell table, direct class).
   All kept.
2. **robigo-rt's own compact sequences in C.** `INTEGER_ELT`, `REAL_ELT`,
   `XLENGTH` and `LENGTH` read an ALTREP vector with the `OWN_ALTREP` extra bit
   as `altclasses.c`'s `compact_intseq_Elt`, `compact_realseq_Elt` and
   `Length` do. The info is data1, data2 is the expansion. No crossing is
   needed. The bit is now in `robigo_layout.h` (`EXTRA_VEC_OWN_ALTREP`).
   The element at index `XLENGTH(x)`, which `CHECK_BOUNDS_ELT` lets through,
   is the formula's value in C too, as `altrep.rs` already has it. A package class
   still dispatches through its methods.
3. **`CHECK_BOUNDS_ELT` inlines the length.** `api.c` is compiled with `-fPIC`,
   so the exported `XLENGTH` was a call. It is now a static inline `xlength`
   under the export, which brings the plain `*_ELT` rows from about 1.6x to
   1.04-1.11x.
4. **`ScalarLogical` is a leaf.** It allocates nothing in GNU R, but it was a
   machine entry. It now reads the isolate's three shared values with no
   capability (`robigo_rtcore::logical_for_c`), and marks the value as seen
   under the moving collector. 107.7 → 33.7.

## Left as they are (numbers above)

- `ScalarLogical` at 1.88x: a TLS read, a C wrapper and a Rust leaf, against
  GNU R's two loads. The values could sit in `robigo_cg`, but that changes
  `robigo_capi.h`'s block (the package ABI), so it is left for a change of
  its own.
- `PROTECT`/`UNPROTECT` 1.37x, `.External` 1.53x, `Rf_eval` 1.44x,
  `R_tryEval` 1.33x, `mkString` 1.18x, `allocVector(LGLSXP, 1)` 1.53x (GNU R's
  LGLSXP path is 3 instructions shorter than its INTSXP one). None of them is
  served by the quiet path. `mkString`'s `mkChar` may allocate, so its
  vector needs the export's root.
- api.c reads an `OWN_ALTREP` vector as a compact sequence without
  reading its class, as robigo-rt's other readers do. That holds while every
  own class is one: `OwnClass::reads_as_compact_seq` (an exhaustive match,
  asserted at compile time over every class) and the layout's
  `own_seq::INFO_*` pin it. The first new own class (`deferred_string`,
  `wrapper_integer`, ...) decides between "is a compact sequence" and "takes
  its own header bit".
- The quiet path needs an open C segment, as the export it declines to
  does (`enter_export` aborts without one); debug builds assert it. A
  library initializer that `dlopen` runs inside a bare `Cx::call_out` has
  none, so until the loader entry (track R2) gives `dlopen` a record and a
  segment, an initializer's export call aborts, and so does its first
  declined allocation.
- `as.double(1:1e6)` is an expanded vector in robigo and a compact real
  sequence in GNU R 4.6.2 (`compact_intseq_Coerce`). The realseq row uses
  `2147483648:2148483647`, compact in both, so it measures the sequence
  read; the coercion gap is for a change of its own.

## What the remaining 0.48x of allocVector is

`capi-alloc-real1` is 128.2 instructions per call against GNU R's 86.7.
Callgrind's self counts per call (`(Ir(100) - Ir(50)) / 50,000`), both
sides measured in one session:

| Part | GNU R | robigo-rt |
|---|---:|---:|
| the C loop in `crossings.c` | 8.0 | 8.0 |
| `Rf_allocVector`, the C entry | 2.0 | 19.0 |
| robigo: the leaf's checks (`gc_move`, poll word, retry torture, isolate) | | 11.0 |
| the allocation (GNU R: `allocVector3` 57.0 + `GetNewPage` 14.5, amortized; robigo: `alloc_vector_quiet`, inlined) | 71.5 | 85.0 |
| total | 86.7 | 128.2 |

So 28 of the 41.5 come from the two-level call: GNU R's `Rf_allocVector` is a
jump into `allocVector3`, robigo-rt's is a C function that reads the
isolate's TLS globals, calls the Rust leaf (which saves five registers) and
checks the result for the export's fallback. The other 13.5 are the heap's
own bookkeeping that GNU R does not have: the block's start bit (about 7),
the trigger checked against two counters, and the payload-size guard that
keeps the path to small classes.

A next step exists: allocate in C over the heap's layout (the class's
current block, free list and bump pointer, as `api.c` already reads
vectors), which removes most of the 28 and would put the row near 1.16x.
It is a second copy of the allocator, kept in step with the Rust heap by
hand, so it is not worth it unless a package row needs it. Calling straight
into Rust instead needs a tail call from Rust to the machine entry for the
slow path, which stable Rust lacks.

The margin is not noise. Over five heap layouts (k unrelated strings before
the setup, k in {0, 300, 1000, 3000, 5000}) the row moved between 128,179.6
and 128,186.6 instructions per 1,000 calls; 1.5x (130,064) is about 1,880
above the highest.

## Verification

- `tests/rt/capi/alloc-vector.R` (new, recorded with GNU R 4.6.2, marker
  added) covers every type at lengths around the quiet path's limit (0, 1, 2,
  14, 15, 28, 29, 56, 57, 224, 225, 1000), what a character vector and a list
  start with, the scalars and the shared logicals, `allocVector`'s errors
  (through the export), and 2,000 small vectors of each of four types kept
  across a full collection after every 500th.
  `tests/rt/capi/compact-seq.R` already covers the compact `*_ELT` and length
  paths (unexpanded, expanded, past the end, decreasing, real).
- `alloc-vector.R` matches GNU R under gctorture (1 s), gctorture with
  `ROBIGO_GC_MOVE=1` (59 s) and gctorture with `ROBIGO_GC_MOVE=young:4`
  (5 s), on the workstation at load 5-6. Its first version kept 20,000
  vectors of each type and ran past 900 s under gctorture, where every
  allocation collects and traces all of them.
- `closure-mutation.R`, `suspended-body-write.R` and
  `weak-keys-collections.R`, the slowest `tests/rt/capi` cases under
  gctorture with `ROBIGO_GC_MOVE=1`, give main's output in about main's time
  (`weak-keys-collections.R`: 164 s, main 193 s).
- The gate ran on `b3e0bb3e5`, locally (CPU set 0-5, 6 jobs):
  `scripts/rt-ci.py` exit 0 with all 43 steps run (conformance 1529/1542,
  no ratcheted case regressed; under gctorture, `ROBIGO_GC_MOVE=1` and
  `young:16` with gctorture, the freeze off, retry torture, poison-dead,
  frame quarantine, injected allocation failures, overshoot and the builtin
  differential), `scripts/rt-ci.py --shard debug-assertions` exit 0,
  `scripts/perf.py rt-bars` against main `2b3cfff9c` (both bars met, every
  guard better, no row worse than +0.01%) and `rt-starts` (instructions
  +0.01% at most, peak RSS +0.30% to +0.54%).
