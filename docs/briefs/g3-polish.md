## Your track: `g3-polish` (robigo-rt correctness and hardening)

G3 shipped (`docs/ledger/g3/2026-12-07-m8-exit.md`): `robigo` runs on the G3 runtime, the M8 ratchet audit passed with 0 gaps on `tests/r`, `fastr`, and `gnur-demos` (equal counts on `gnur-demos`, plus documented non-regression diffs on `gnur-tests`, `r-intro`, `gnur-examples`, and 4.5.0-only `capi` cases), and the benchmark suite is 2.65× faster than GNU R 4.6.2. About 25 correctness and hardening bugs stayed open. Your job is to close them one PR at a time, each with a test that pins it.

Start from the open issues (`gh issue list --state open --search "rt:"` and `"robigo-rt"`), grouped:

- **Hostile input must not abort.** #976 (the translator and verifier trust hand-made byte code), #1117 (`length<-` and negative subscripts on huge lengths), #1123 (`x[[2^63]] <- v` on a language object), #1124 (`enlarge_vector` allocating under `&Cx`, panics under gctorture). GNU R errors where robigo aborts: port the check, return the same error. Reproduce with `scripts/rt-fail-alloc.py`, `scripts/rt-stress.sh`, `scripts/fuzz.py` and `tests/bc-mutate/` (hand-made byte code belongs there, never in `tests/rt`).
- **Semantics against GNU R.** #1114 (16 differences found by the C1 reviews), #1118, #1119, #1107, #1136.
- **Connections and the front end.** #1084, #1087, #1090–#1094: `parse(con)`, text-mode `unserialize(con)`, `readBin` on an unopened `gzfile`, `-e`/`-f` handling. GNU R: `src/main/connections.c`, `serialize.c`, `src/unix/system.c`, `src/main/main.c`. (#1086, `SIGINT` during start, belongs to `g7-repl-debug`.)
- **C boundary.** The M8 ledger's §3: `Rf_allocVector(REALSXP, 1)` costs 328 Ir against GNU R's 107, ALTREP `INTEGER_ELT` on `1:1e6` 342 against 65. Measure with the ledger's method (`(Ir(2N) - Ir(N)) / N` under callgrind, the same C source built against each runtime's `include/`), then give each a fast path that keeps the GC and ALTREP contracts.

For each bug:

1. Write the smallest `tests/rt/<area>/<name>.R` that shows it, record GNU R 4.6.2's output (`scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh FILE.R`), and watch it fail.
2. Find the GNU R C code that defines the behaviour and port it (`// R: file.c:function`).
3. Run the case under every mode `scripts/rt-ci.py` runs (JIT on and off, moving GC, gctorture, debug assertions) and ratchet it (`ROBIGO_CONF_UPDATE=1`).
4. Close the issue from the PR.

You own the files each fix needs in `crates/robigo-rt`, `crates/robigo-rtbuiltins` and `crates/robigo-rtapi`, plus `tests/rt/`, `tests/bc-mutate/` and `fuzz/`. The shared files in `docs/workstreams.md` rule 6 (the VM, the collector, the isolate, the registry) take minimal changes, called out in the PR. Metric: open G3 bugs closed with a ratcheted test, no regression in `perf-rt`, and the C-boundary Ir/op of the two named operations.
