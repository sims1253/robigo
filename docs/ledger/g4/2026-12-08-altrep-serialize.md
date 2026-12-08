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
  exactly what the parser asks for (GNU R calls `InBytes` per item), with
  read-ahead served back to a hook through temporarily swapped
  `InChar`/`InBytes` trampolines (nanonext's hooks read the stream directly
  in the middle of unserialization). The read-ahead state is an isolate
  extension and the trampolines are machine entries; a first version kept
  it in a `thread_local!`, which `isolate_state.rs` rejects (docs/g3.md §11).
- Kept: the environment look-ahead (`peek_env_hashed`, which exists because
  a hashed and an unhashed environment are different objects in robigo and
  the shell is registered before its contents) stops at a hooked
  `PERSISTSXP` of a native stream, whose bytes only the hook can parse, and
  takes the environment as hashed. Not kept: always skipping the enclosure
  by the stream grammar, which misreads the hook's bytes and, on a socket,
  could ask for any length the misread gives.
- Kept: the writer buffers chunks as before and delivers them to `OutBytes`
  before each persistent-name hook call, so a hook that writes the stream
  directly (nanonext) lands its bytes in order. Chunks follow GNU R's call
  pattern: an empty string is a zero-length `OutBytes`, an ascii string's
  terminating newline goes by `OutChar`.
- Kept: `CAR(env)` returns the frame snapshot (GNU R's FRAME) and
  `SETCDR(env, x)` sets the enclosure, both used by nanonext.

## Gaps recorded without a marker

- `tests/rt/serialize/deferred-string.R`: robigo has no `deferred_string`
  ALTREP class, so `serialize(as.character(1:n))` writes a STRSXP where GNU R
  writes the ALTREP form.
- `tests/corpora/capi/cases/serialize_pstream_enclos_unhashed.R`: an
  unhashed environment (`new.env(hash = FALSE)`) whose enclosure a stream's
  hook restores: the look-ahead cannot see its shape and takes it as hashed;
  robigo raises "robigo: an unhashed environment whose enclosure a stream's
  hook restores is not implemented yet".

## Notes

- Probing package daemons (mirai's ephemeral daemon runs `Rscript -e`
  without `--vanilla`) needs an isolated `HOME`: a user `~/.Renviron` that
  points at a library built by another R loads foreign shared objects
  (seen as a crash in `R_init_cli`).
