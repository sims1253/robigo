# robigo and ry

[ry](https://github.com/sims1253/ry) is a static type checker for R. robigo is a
runtime. This file records what each can give the other on the G3 runtime
(`robigo-rt`, `docs/g3.md`) and why robigo takes no static facts for now
(#286).

## Runtime types as an oracle for ry

The old runtime could record the types it observed, in the same "scope exit"
shape that `ry dump-facts` exports, and `scripts/compare-ry-types.py` compared
the two:

```sh
ry dump-facts script.R --format json > facts.json
ROBIGO_TYPE_PROFILE=observed.json robigo script.R   # old runtime only
scripts/compare-ry-types.py facts.json observed.json   # in git history: 0bdfb148a
```

The recorder went with `robigo-runtime` in #1188; `robigo-rt` has no
`ROBIGO_TYPE_PROFILE`, so the script has no producer today. The comparison is
still the useful one. For each binding of the top level and of every function
scope that ran it reports:

- `agree`: ry's mode and length match every observed value;
- `CONFLICT`: ry claims something a real run contradicted, an unsound fact or
  a code path ry does not model;
- `opportunity`: ry says `opaque`/unknown, but every run saw one mode.

A G3 recorder would hook scope exit in the VM, key scopes by the position of
the `function` keyword as ry does, and cover `source()`, `sys.source()` and
package closures, which the old one missed (#284). Running it over the
corpora and the G4 packages' tests gives ry counterexamples and missed
precision without hand-written expectations. Fixing ry's soundness bugs
against this oracle is the work worth doing now.

## Static types for the runtime: not planned

Adding NA-freeness, attribute information or exact mode to ry's facts would
not make them usable by a runtime, and most of the uses once planned for
them already exist dynamically in `robigo-rt`:

- **Specialized closures without frames.** Tier 1 compiles hot pure
  closures, self-recursive ones included, specialized on the argument types
  it sees, with no frame and no promises, and bails to the VM on any guard
  failure (`crates/robigo-rt/src/native_jit/closures.rs`).
- **Loop unboxing.** Tier 1 types loop variables at loop entry and falls
  back to the VM (`native_jit/loops.rs`). A static fact would also be wrong
  after the loop: `for (i in seq_len(0)) NULL` leaves `i` as `NULL`
  (sims1253/ry#860).
- **Frames.** Every closure frame is already a slot frame with inline,
  possibly unboxed slots (`docs/g3.md` §5.1). Reflection (`environment()`,
  `assign`, `eval`, `sys.function`, C's `FRAME()`) is served from the slot
  frame or by materializing it on demand, so no proof that a function never
  reflects is needed. ry could not give one anyway: its reference blockers
  are one reason for a same-file prefix, not proof, and any callee can
  reach the frame through `parent.frame()` or a promise.
- **Evaluating arguments early.** A caller may evaluate an argument early;
  the slot stays a delayed binding with the value attached, so
  `substitute`, `match.call`, `sys.call` and binding-kind queries see an
  unforced promise as in GNU R (`docs/g3.md` §6.2). Removing the promise
  itself would need a fact ry does not have: the formal is forced before
  any observable effect and its promise is never inspected. "Always forced"
  is not enough: `late()` in `tests/r/basics/caller-forced-promises.R`
  changes the caller's variable before forcing.

Two more reasons the facts could not be used as they are:

- **Spans.** Facts are keyed by source span. Closures from `parse()` and
  lazy-loaded base and package code, most of what runs, carry no source
  reference to join against.
- **Guards.** A guard that a symbol still resolves to base cannot validate a
  fact about a value. This prints `"dispatched"` while `+` still resolves to
  base, and ry reports `x` and `r` as classless integers:

  ```r
  Ops.foo <- function(e1, e2) "dispatched"
  h <- function() assign("x", structure(1L, class = "foo"), envir = parent.frame())
  f <- function() { x <- 1L; h(); r <- x + 1L; print(r) }
  f()
  ```

  Any consumer needs value checks on the value it holds, which is what the
  JIT's guards already do.

Measured over 386 scripts (342 `tests/r`, 31 benchmarks, 13 r-intro) on the
old runtime, for values observed as attribute-free scalars of one atomic
mode (#286):

| | ry identifies exactly | weighted by calls |
|---|---|---|
| locals in functions | 163 of 359 | 206 of 5,054 |
| formals (excluding default-derived) | 0 of 273 | 0 of 1,522,636 |
| benchmark locals | 8 of 54 | 9 of 4,286 |

Reference facts resolved 5 of 23,710 reads.

Not planned: a `--runtime` export or schema; `attrs`, `na` or `mode_exact`
fields; base-binding dependency lists; a facts-only loop fixpoint; span
persistence to compile time; fact ingestion in the VM or the JIT.

**Reopen when** the G8 optimizing tier's rejection data shows hot code
refused for knowledge only static analysis can supply, with a single
benchmark and a measured gain beyond what the JIT's own type feedback gives.
Facts would then enter as guarded hints, checked on the value at run time,
never trusted, since R lets almost everything be redefined.
