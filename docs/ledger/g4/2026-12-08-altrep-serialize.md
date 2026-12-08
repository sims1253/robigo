# G4 R3: the C stream API (R_Serialize / R_Unserialize with hooks)

Track R3 (nanonext, mirai, mori, future), batch 1.

## Metric

| Check | Before | After |
|---|---|---|
| capi `serialize_pstream` (all formats, hooks, read errors) | fails: no `R_InitInPStream`, `R_Unserialize` | passes, same output under gctorture and moving-GC torture |
| capi `pstream_env` (`CAR`/`SETCDR` of an env, `R_tryEvalSilent`, `R_getAttributes`) | fails: missing symbols, `CAR(env)` not the frame | passes |
| capi `serialize_pstream_enclos` (a hooked environment as another's enclosure) | fails: the reader's look-ahead misparses the hook's bytes | passes |
| nanonext install (cran-gate, robigo-rt) | fails to load: undefined `R_InitInPStream` | installs, loads |
| mori install | fails to load: undefined `R_getAttributes` | installs, loads |
| probe: nanonext serial send/recv, mori `share()` serialize round trip, `mirai(sum(x), x = v)[]` | errors / hang | output identical to GNU R 4.6.2 |

## Experiments

- Kept: native streams in the reader as a new `Source::Native` that reads
  exactly what the grammar asks for, by `InBytes` and, for an ascii
  stream's words and strings, by `InChar` (GNU R's InWord/InString), so a
  hook that reads the stream itself (nanonext's) finds the bytes after the
  reader's. Not kept: handing a hook the reader's look-ahead through
  temporarily replaced `InBytes`/`InChar` (first in a `thread_local!`,
  which `isolate_state.rs` rejects, then in an isolate extension): with the
  look-ahead stopping before a hooked object (next item) the reader has
  consumed every byte it took when a hook runs, so the hand-back was
  unreachable and is gone; a hook that would need it is an error.
- Kept: the environment look-ahead (`peek_env_hashed`, which exists because
  a hashed and an unhashed environment are different objects in robigo and
  the shell is registered before its contents) stops at a hooked
  `PERSISTSXP` of a native stream, whose bytes only the hook can parse, and
  takes the environment as hashed. Not kept: always skipping the enclosure
  by the stream grammar, which misreads the hook's bytes and, on a socket,
  could ask for any length the misread gives.
- Kept: a failed `OutBytes` ends the stream's writes (round 1 of review
  found the final delivery resumed after it: 28 further calls where GNU R
  makes none).
- Kept: the writer buffers chunks as before and delivers them to `OutBytes`
  before each persistent-name hook call, so a hook that writes the stream
  directly (nanonext) lands its bytes in order. Chunks follow GNU R's call
  pattern: an empty string is a zero-length `OutBytes`, an ascii string's
  terminating newline goes by `OutChar`.
- Kept: `CAR(env)` returns the frame snapshot (GNU R's FRAME) and
  `SETCDR(env, x)` sets the enclosure, both used by nanonext.

- Kept: `R_getAttributes` shares `attributes()`'s builder and does GNU R's
  `R_CheckStack()` for an environment in the C API entry. Not kept: the
  check in the shared builder, as in GNU R (`do_attributes` calls
  `R_getAttributes`): rt-bars' `d0-attributes` +1.47% instructions
  (2,178.1 -> 2,210.1) out of line, +0.60% inlined with a cold check; the
  cost is the second read of `x`'s type, which the builder's retry
  closure cannot take over (it cannot signal). `attributes()` stays
  without the check, as on main (next item).

## Gaps recorded without a marker

- `attributes(env)` does not check the C stack first, where GNU R's
  `do_attributes` does (through `R_getAttributes`); as on main. Seen only
  at C stack exhaustion. Follow-up: a check that costs no second type read.

- `tests/rt/serialize/deferred-string.R`: robigo has no `deferred_string`
  ALTREP class, so `serialize(as.character(1:n))` writes a STRSXP where GNU R
  writes the ALTREP form.
- `tests/corpora/capi/cases/serialize_pstream_enclos_unhashed.R`: an
  unhashed environment (`new.env(hash = FALSE)`, or a call frame, as a
  nested closure's) whose enclosure holds, anywhere in it, an object a
  stream's hook restores: the look-ahead cannot see its shape and takes it
  as hashed; robigo raises "robigo: an unhashed environment whose enclosure
  holds an object a stream's hook restores is not implemented yet".
- Native binary vectors are read by one `InBytes` of the whole vector
  where GNU R reads blocks of 8096 elements (call count differs above
  8096 elements; same bytes). Follow-up.

## Notes

- Probing package daemons (mirai's ephemeral daemon runs `Rscript -e`
  without `--vanilla`) needs an isolated `HOME`: a user `~/.Renviron` that
  points at a library built by another R loads foreign shared objects
  (seen as a crash in `R_init_cli`).
