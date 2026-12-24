# robigo: workstreams

robigo is built by many agents in parallel, each hill-climbing one part
against a metric. This file defines the parts (tracks), what each owns,
how it is measured, and the protocol every agent follows. Read
`AGENTS.md`, `docs/architecture.md`, `docs/g3.md` and
`docs/verification.md` first.

G3 is done (`docs/ledger/g3/2026-12-07-m8-exit.md`, `main` at
`c4940e5be`): the `robigo` binary runs on the G3 runtime and matches GNU R
4.6.2. The old runtime (`robigo-runtime`, `robigo-core`, `robigo-capi`,
`rlib/`) is deleted. The tracks below are G3's polish and the G4–G8
goalposts (`docs/design.md` §5.6).

Ledgers, closed tracks' briefs, council transcripts and one-off scripts from
before 2026-12-24 were removed from the tree. Paths that code and docs still
cite (`docs/ledger/…`, `docs/briefs/…`, `docs/*-council.md`, `experiments/…`,
`scripts/code-cache-census.py`) are in git history: `git show 0bdfb148a:PATH`.

## Protocol

1. **Start** from `main` in your own worktree, on a branch
   `track/<track>-<topic>`. Read your track below and its ledger
   (`docs/ledger/<track>.md`; create it if missing).
2. **Measure first.** Record your metric before changing anything, on the
   binary `scripts/build.sh` built in your worktree
   (`.robigo/bin/robigo`, base databases from `scripts/rt-home-db.sh`).
3. **Loop:** pick the most valuable failing case or slowest benchmark in
   your scope; find the GNU R 4.6.2 C code that defines it
   (`scripts/r-src.sh`); change; build (`scripts/build.sh`); verify. Keep
   the change only if your metric improves and nothing regresses: every
   ratchet holds, `cargo test` of the crates you touched passes,
   `scripts/perf.py compare` shows no slowdown above 0.5% where you
   touched hot code, and `perf-rt` (`scripts/perf.py rt-bars`) holds
   its limits. Otherwise revert.
4. **Log** every experiment in your ledger, kept or not: what, why, the
   measured result. Rejected ideas are results too.
5. **Ship** small: one topic per pull request, commits that explain why,
   the metric before and after in the description. Run `cargo fmt` and,
   before every push, `scripts/lint-job.sh` (CI's whole `lint` job;
   `scripts/lint.sh` alone is not). CI must be green. Merge conflicts are
   yours to resolve by rebasing.
   - **Stacked pull requests** (a base other than `main`) run only select,
     lint and rt, and their `Check` fails on purpose. Retarget to `main` as
     soon as the base merges, or earlier: a retarget starts no run, so push,
     or close and reopen the pull request, after it for the full run.
6. **Stay in scope.** Edit only paths your track owns. Shared files take
   minimal changes, called out in the PR:
   - `Cargo.toml`, `AGENTS.md`, `docs/architecture.md`, `docs/g3.md`,
     `.github/workflows/ci.yml`;
   - the collector, `crates/robigo-heap/src/gc/` and `gc.rs`, and the
     heap layout, `crates/robigo-heap/src/layout/`;
   - `crates/robigo-rtcore/src/{context,isolate}.rs` and `env/`;
   - `crates/robigo-rt/src/{vm,compile,eval,apply}.rs` and `ir.rs`
     (a new `vm::run` arm is Call-shaped and out of line; check its
     codegen with callgrind before the full `perf-rt`);
   - `crates/robigo-rtbuiltins/src/registry.rs` (the `names.c` table);
   - `crates/robigo-rtapi/src/{entry.rs,api.c,pkgs/mod.rs}`.
7. **Never** remove ratchet markers (including the historical 4.5.0
   `passing/` markers), weaken a test or the oracle, or hand-edit
   recorded GNU R output (re-record with `scripts/corpus.py record` /
   `scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh`).
8. **Track every gap you find.** Something robigo does not support or
   gets wrong (a missing internal or C API entry point, a wrong message
   or output, a crash) that you do not fix in this pull request becomes
   a small, focused conformance script `tests/rt/<area>/<name>.R` (or
   `tests/r/<area>/<name>.R`, or a capi corpus case) with GNU R 4.6.2's
   output recorded by `scripts/regen-expected.sh` under the 4.6.2
   oracle, and no `passing-rt/` marker until it passes. CI runs it
   without failing on it, and the progress page
   (https://sims1253.github.io/robigo/) lists it under the open gaps.
   It must behave the same under every verification mode CI runs
   (`scripts/rt-ci.py`: the VM with and without the JIT, moving GC,
   gctorture, debug assertions; `docs/g3.md` §16). A slow path gets a
   benchmark. A CRAN package that does not work is reduced to such a
   case: `tests/cran/packages.tsv` is a gate and lists only packages that
   match GNU R. A failing block of the package suite is not a gap by
   itself, the cause behind it is, once someone works on it. Log each
   gap in your ledger with the test's path.
9. **The machine is shared.** One build at a time (`scripts/build.sh`
   waits for the lock on the shared cargo target directory,
   `~/.cache/cargo-target`); build only the crates you need. Run corpora
   with `--filter`; CI runs them whole. Leave no background processes
   behind. See "Machines and builds" below.
10. **Report** at the end: PR links, metric before and after, what is
   still open.

### Evidence and design

Four rules keep the loop above honest. They are adapted from blaze's
agent rules (indexable-inc/blaze, `AGENTS.md` rules 22, 23, 61 and 66).

- **Claims come from evidence.** State as fact only what a tool call in
  this session showed: a command's output, a test's result, the code you
  read. Anything else is said as a guess ("not measured", "my guess,
  unverified:") and followed by the check that would settle it, before
  the next claim builds on it. A number has its command and its tree; a
  "works" has its command and exit status.
- **Name the exact tree.** A measurement, bisect or ledger number names
  the commit it ran on, and says so when the tree had uncommitted
  changes (`git rev-parse HEAD`, `git status --short`). Measure the
  binary `scripts/build.sh` built in that worktree, `.robigo/bin/robigo`,
  not a `robigo` found on `PATH`.
- **Test a cause by removing it.** "This change caused the regression",
  "this copy makes the loop slow": remove the cause and watch the effect
  go, rather than checking that the premises hold. Pin a cause that
  matters with a test named for the property.
- **Second fix, stop climbing.** The loop above is a hill climb, and a
  run of correct local fixes can stay inside a wrong design. When one
  symptom (a copy, a slow path, a wrong attribute) needs a second fix in
  the same area, stop patching: write the end state from what the code
  must do and how GNU R and the fastest other systems do it (read their
  source, name the file), have it reviewed by an agent outside the work,
  and rebuild that part, deleting what it replaces. A fast path bolted
  onto a slow default is the sign.

## The workspace

Sixteen crates (`Cargo.toml`); `docs/architecture.md` and `docs/g3.md` §14.1
give the boundaries.

| crate | holds |
|---|---|
| `robigo-syntax` | lexer and parser |
| `robigo-numerics` | nmath, RNG, x87 long double, `NumericPolicy` |
| `robigo-text` | collation, Unicode, text helpers |
| `robigo-collate-data` | generated collation tables |
| `robigo-inputs` | single gateway for startup external reads and `ROBIGO_START_INPUTS` recording |
| `robigo-heap` | SEXP heap, generational moving GC, symbol arena, boot-heap freeze and start-image loader |
| `robigo-heap-derive` | derive macros for heap types and persistence |
| `robigo-rtcore` | isolate, `Cx`, roots, environments and slot frames, contexts, C API core |
| `robigo-rtbuiltins` | `.Primitive`/`.Internal` kernels and the `names.c` registry |
| `robigo-stdpkgs` | pure-Rust standard packages |
| `robigo-rt` | evaluator, compiler, bytecode VM, Tier 1 Cranelift JIT, serializer, connections, S3/S4 |
| `robigo-session` | typed session configuration, hook assembly, and front-end lifecycle |
| `robigo-rtapi` | the GNU R 4.6.2 C API, base-package natives (`pkgs/`), the `robigo-rt` binary and CLI driver |
| `robigo-libr` | `libR.so` / `libR.dylib` (`cdylib`) embedding library |
| `robigo-cli` | the `robigo` binary and the CLI/conformance integration tests |
| `robigo-conformance` | the conformance test runner (dev-dependency) |

### Ratchets

- `passing-rt/` is the active ratchet against GNU R 4.6.2:
  `tests/r/passing-rt/`, `tests/rt/passing-rt/`,
  `tests/corpora/*/passing-rt/`. `ROBIGO_CONF_UPDATE=1` and
  `scripts/corpus.py run ... --update` add markers;
  `scripts/ratchet.py check` validates them.
- `passing/` (the old runtime against 4.5.0) is historical. Keep its
  markers; add none.
- `tests/parse/passing/<corpus>/` is the parser's ratchet.
- Packages: `tests/cran/packages.tsv` is the per-PR source-install gate
  (`scripts/cran-gate.py`); `tests/packages/` holds the package-suite
  selection, pins and recordings (`scripts/package-suite.py`), run against
  GNU R 4.6.2 on libraries built from source (`scripts/pkglib.py`). Its
  active ratchets are `passing-rt/` and `smoke/passing-rt/`; the 4.5.0
  `passing/`, `smoke/passing/` and `own-passing/` markers are history.

### Machines and builds

- Check `nproc` and free memory before parallel work. Cap cargo with
  `-j6` when several agents build on one box; gates take 6 CPUs
  (`PYTHON_CPU_COUNT=6`, `taskset -c 0-5`).
- `scripts/build.sh` holds a lock on the shared target directory. Never
  build another worktree into it while someone's gate runs there; a gate
  that must not be disturbed uses a private `CARGO_TARGET_DIR`.
- **Offloaded builds.** When local builds would contend on the shared
  target directory, run parallel builds, fuzz campaigns or long CRAN
  package-suite runs on a remote worker (a Colab runtime through the
  `colab` CLI, or another machine) with its own target directory. Bring
  back verdicts (pass/fail, diffs, findings), not numbers to compare:
  instruction counts, wall times and RSS come from one consistent machine
  per comparison, never a mix of Colab and local hardware. CI's
  `perf-rt` stays the judge for the perf gate.

## Tracks

Status: **open** (start now), **later** (after the named prerequisite),
**closed** (done). Each track's ledger is `docs/ledger/<track>.md`; its
starter brief, if any, is in `docs/briefs/`.

| track | status | brief |
|---|---|---|
| `g3-polish` | closed | — |
| `g4-packages` | closed | — |
| `g5-portability` | open (WASI `#1326`–`#1328`, ARM 7-corpus `#1329`) | `docs/briefs/g5-portability.md` |
| `g6-distribution` | closed | — |
| `g7-repl-debug` | closed | — |
| `g8-opt-tier` | closed | — |

### g3-polish: robigo-rt correctness and hardening — closed

- **Done:** G3's remaining correctness, hardening, and C-boundary
  follow-ups (including `Rf_allocVector` scalar fast path and ALTREP
  `INTEGER_ELT` on compact sequences, `#1212`) are closed. Remaining
  interactive quit-recovery work is tracked under G7 (`#1331`).

### g4-packages: real packages from source — closed

- **Done:** flagship CRAN packages build from source against robigo's
  `R_HOME` and pass their test suites on GNU R 4.6.2; `package-gate`,
  the nightly `packages.yml` suite (including the own group and load
  sweep), and the source-built library store (`scripts/pkglib.py`) are
  active with ratcheted markers in `tests/packages/`.

### g5-portability: numeric policy and platforms — open

- **Done:** opt-in `NumericPolicy` (`Exact`/`Fast`) and the fast-mode
  tolerance suite (`#1300`), bit-identical software 80-bit long double
  (`#1256`), gating `rt-aarch64` CI (`#1302`), and WASI groundwork
  (`jit` feature `#1228`, `robigo-rtcore` 32-bit `Ref`/`Loc` on wasm32
  `#1250`, typed `Cx::call_c` `#1257`, `OsPal` and 32-bit `RconnC`
  `#1301`).
- **Remaining:**
  - `#1326` (wasm32 1/3): WASI OS facilities and VM-only build through
    `rtbuiltins`, `rt`, `stdpkgs`, `session`, and `inputs`.
  - `#1327` (wasm32 2/3): WASI native boundary (32-bit `CSexp`,
    exact-signature dispatch, `entry.rs`) and executable boot.
  - `#1328` (wasm32 3/3): Wasmtime conformance CI lane.
  - `#1329` (aarch64): recurring full 7-corpus ARM CI coverage policy.
- **Owns:** `crates/robigo-numerics/`, WASI/platform plumbing across the
  runtime crates (shared files per rule 6), and
  `.github/workflows/platforms.yml`.
- **Metric:** `passing-rt/` cases green on `aarch64` and `wasm32`;
  recurring full 7-corpus coverage on `aarch64`; exact mode
  bit-identical across platforms.

### g6-distribution: robigo without GNU R — closed

- **Done:** standalone Linux x86-64/aarch64 (`#1251`, `#1311`) and macOS
  arm64/x86-64 (`#1319`) tarballs with staged
  `lib/robigo/lib/libR.{so,dylib}`, working `Makeconf` `LIBR`, and
  `R CMD config --ldflags`/`--cppflags` (`#1324`); Windows x86-64
  relocatable `.zip` archive (`R.dll`, `libR.dll.a`, thin launchers,
  clean-machine compiled package install, and nightly publication,
  `#1320`, `#1323`); `robigo-libr` Cargo `cdylib`, `robigo-session`, and
  `R_ReplDLL*` (`#1232`, `#1310`, `#1316`, `#1322`); translation caches
  across all databases and installed packages (`#1307`); Start Images
  Stages 1–4 (`#1321`) with cold-miss release acceptance (`#1325`,
  `docs/ledger/g6/2026-12-22-start-image-cold-miss.md`); and crates.io
  packaging gate + `crates-v0.0.1` release acceptance (`#1304`, `#1325`).
- **Post-G6 follow-up:** publishing the runtime crates once their Rust
  embedding API stabilizes (`docs/distribution.md`).

### g7-repl-debug: interactive R — closed

- **Done:** Milestone 5 (`G7-repl-debug`, exit ledger
  `docs/ledger/g7/2026-12-23-m5-exit.md`) landed all seven issues on
  `main`:
  - `#1276` (`#1347`): transactional `IsolateHealth` panic checkpoints
    (`robigo-rtcore`, `robigo-rt`) and C-boundary `catch_unwind`
    containment (`robigo-rtapi`, `robigo-libr`).
  - `#1331` (`#1349`): `quit()` / `.Last()` / save-image error recovery
    back to the interactive main loop, plus `R_ReplDLL*` parity.
  - `#1330` (`#1352`): shared logical `FrameState` PC-mapping metadata
    for native Tier 1 JIT frames (`sys.calls()`, `traceback()`,
    profiling, and G8 deopt).
  - `#5` (`#1356`): opt-in per-closure promise and frame event profiler
    (`ROBIGO_FRAME_PROFILE=<path>`), zero-overhead when off, blocking
    Start Image snapshots via `PersistExt`.
  - `#1193` (`#1357`): interactive REPL with Unix raw-mode line editing
    and persistent history (`~/.Rhistory` / `R_HISTFILE` /
    `R_HISTSIZE`), `savehistory()`/`loadhistory()`/`history()`, early
    `SIGINT` handling, panic-to-R-error recovery, and PTY end-to-end
    harness.
  - `#138` (`#1355`): `Rprof()` (timer-signal / safepoint-polled CPU and
    elapsed sampling, `summaryRprof()`-compatible format) and
    `Rprofmem()` (thresholded allocation profiler via
    `Core::retrigger()`), spawning zero background threads.
  - `#148` (`#1354`): single-target debugger and Debug Adapter Protocol
    (DAP) server (`--dap`, `--dap=HOST:PORT`) with non-patching
    breakpoints on immutable `Code` blobs, reserved `robigoTarget`
    headers (`#147`), non-forcing promise inspection, stepping, and
    `evaluate`.
- **Follow-ups:** multi-target/concurrent debugging stays under `#147` /
  `#149`; the `#5` base-function frame-profile report and follow-up
  items are recorded in `docs/ledger/g7/2026-12-23-m5-exit.md`.

### g8-opt-tier: the optimizing tier — closed

- **Done:** Milestone 6 (`G8-opt-tier`, exit ledger
  `docs/ledger/g8/2026-12-23-m6-exit.md`) landed all tracked issues on
  `main`:
  - `#1333` (`#1337`) and `#1334` (`#1338`): `scripts/fuzz-eval.py`
    `ROBIGO_JIT_OPT` matrix port and `match.arg`/`stopifnot`/`seq` idiom
    rows with C floors in `benchmarks/idioms.toml`.
  - `#1209` (`#1362`): permanent JIT compile counters (`code_bytes`,
    `live_bytes`, per-phase `compile_ns`) and categorized rejection
    telemetry in `ROBIGO_JIT_OPT=report`.
  - `#512` and `#515` (`#1363`): 256-bit AVX2 elementwise vector kernels
    and bit-identical Exact-mode x87 reduction unrolling / matrix row
    cache-tiling.
  - `#1332` (`#1364`): safepoint epoch-based executable-code retirement
    and bounded JIT memory budget.
  - `#1277` (`#1366`): verified effectful optimizing SSA IR
    (`opt_ir.rs`) and multi-frame OSR deoptimization (`deopt.rs`)
    building on `#1330`'s shared `FrameState` metadata.
  - `#1299` (`#1367`): speculative whole-closure optimizing tier
    (`opt_tier.rs`) with contextual dispatch (Ř's approach) and
    `match.arg`/`stopifnot`/`seq` base intrinsics (`0.12×`, `0.10×`,
    `0.03×` GNU R 4.6.2 instructions).
  - `#486` (`#1368`): complex scalars, bitwise ops, and `ForSeqLength`
    in native loops (`mandelbrot_naive_ascii -59.9%`).
  - `#380` (`#1369`): single-expression guarded vector fusion without
    temporaries (`fusion.rs`, `robigo/vecarith -10.8%`, `robigo/nbody
    -25.0%`).
  - `#1223` (`#1365`): reproducible `g6probe` phase/fetch
    instrumentation and base-namespace `exists`/`get`/`get0`/`assign` +
    `methods.rs` fast paths (`knucleotide -23.6%`, every `library()`
    startup workload `0.747×`–`0.868×` GNU R instructions).
- **`ry` decision (`#286`):** `ROBIGO_JIT_OPT=report` across all 29
  `benchmarks/suite/*.R` benchmarks recorded `type_infer = 0`; `#286`'s
  reopen condition in `docs/ry-integration.md` is not met.
- **Outcome:** 90-benchmark CI `perf` instruction geomean improved from
  `0.4713×` (`a01a9c95a`, 86/90 faster) to `0.4345×` (`dd09c85b2`, 88/90
  faster than GNU R 4.6.2); see `docs/ledger/g8/2026-12-23-m6-exit.md`.
