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

Twelve crates (`Cargo.toml`); `docs/architecture.md` and `docs/g3.md` §14.1
give the boundaries.

| crate | holds |
|---|---|
| `robigo-syntax` | lexer and parser |
| `robigo-numerics` | nmath, RNG, x87 long double, `NumericPolicy` |
| `robigo-text` | collation, Unicode, text helpers |
| `robigo-collate-data` | generated collation tables |
| `robigo-heap` | SEXP heap, generational moving GC, symbol arena, boot-heap freeze |
| `robigo-heap-derive` | derive macros for heap types |
| `robigo-rtcore` | isolate, `Cx`, roots, environments and slot frames, contexts, C API core |
| `robigo-rtbuiltins` | `.Primitive`/`.Internal` kernels and the `names.c` registry |
| `robigo-rt` | evaluator, compiler, bytecode VM, Tier 1 Cranelift JIT, serializer, connections, S3/S4 |
| `robigo-rtapi` | the GNU R 4.6.2 C API, base-package natives (`pkgs/`), the `robigo-rt` binary and CLI driver |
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

Status: **open** (start now), **later** (after the named prerequisite).
Each track's ledger is `docs/ledger/<track>.md`; its starter brief, if
any, is in `docs/briefs/`.

| track | status | brief |
|---|---|---|
| `g3-polish` | open | `docs/briefs/g3-polish.md` |
| `g4-packages` | open | `docs/briefs/g4-packages.md` |
| `g5-portability` | open | `docs/briefs/g5-portability.md` |
| `g6-distribution` | open (track A, packages from the tarball: done) | — |
| `g7-repl-debug` | open | — |
| `g8-opt-tier` | open | `docs/briefs/g8-perf.md` |

### g3-polish: robigo-rt correctness and hardening — open

- **Goal:** close G3's remaining correctness and hardening bugs (about 25
  open issues, among them #976, #1084–#1094, #1114, #1117, #1123, #1124):
  crashes and aborts on hostile input (stack depth, OOM, malformed
  bytecode or RDS), wrong messages, edge cases of the evaluator and
  builtins; and the C-boundary follow-ups the M8 exit ledger names:
  `Rf_allocVector` scalar fast path (3.06× GNU R's instructions) and
  ALTREP `INTEGER_ELT` on compact sequences (5.26×).
- **Owns:** the files each fix needs in `robigo-rt`, `robigo-rtbuiltins`
  and `robigo-rtapi` (one issue per PR; shared files per rule 6);
  `tests/rt/`, `tests/bc-mutate/`, the fuzz targets in `fuzz/`.
- **Metric:** open G3 bugs closed, each with a `tests/rt` case or fuzz
  regression ratcheted; C-boundary Ir/op from the M8 ledger's method
  (`(Ir(2N) - Ir(N)) / N`).

### g4-packages: real packages from source — open

- **Goal:** the most used CRAN packages install from source against
  robigo's `R_HOME` and pass their own tests as under GNU R 4.6.2.
  (1) The package suite runs against 4.6.2 again (`package-gate` in
  `ci.yml`, the scheduled `packages.yml`) on source-built libraries
  (`scripts/pkglib.py`); the nightly's `packages-install` artifact ranks
  the causes of what robigo cannot install or load.
  (2) Gate `Rcpp`, `rlang`, `vctrs`, `data.table`, then `dplyr` and
  `testthat`. (3) The parallelism packages `nanonext`, `mirai`, `mori`
  and `future`: ALTREP serialization and a fork-safe GC.
- **Owns:** `tests/packages/`, `tests/cran/`, `scripts/package-suite.py`,
  `scripts/pkglib.py`, `scripts/cran-gate.py`, `.github/workflows/packages.yml`, the package
  jobs of `ci.yml`, the package section of `scripts/history.py`; C API
  gaps in `robigo-rtapi` (minimal, called out).
- **Metric:** packages in the `tests/cran` gate; the share of scored test
  blocks matching GNU R (`scripts/package-suite.py run`); packages that
  install from source and load. Work the cause list from the top: one
  runtime fix tends to move many blocks.

### g5-portability: numeric policy and platforms — open

- **Goal:** (1) Wire `NumericPolicy` (`Exact`/`Fast`,
  `crates/robigo-numerics/src/policy.rs`) into `robigo-rt`'s reductions
  and long-double sites, put the policy in the JIT cache keys, and add a
  fast-mode tolerance suite. (2) `aarch64` and `wasm32` (JIT off) pass
  the conformance suite byte for byte in CI, exact mode independent of
  x87 through the software long double.
- **Owns:** `crates/robigo-numerics/`, the policy plumbing in
  `robigo-rt` (`jitcache.rs`, the reduction call sites, minimal),
  `.github/workflows/platforms.yml` (on-demand today; G5 makes
  `aarch64` and `wasm32` gating lanes).
- **Metric:** `passing-rt/` cases green on each platform; fast-mode
  tolerance suite green; exact mode bit-identical across platforms.

### g6-distribution: robigo without GNU R — open

- **Goal:** G3 already removed the base `.so`s, boots from a frozen heap,
  loads `methods` and ships a nightly tarball. Done (track A,
  `docs/ledger/g6/2026-12-08-tarball-install.md`): the x86-64 nightly
  publishes again, its tarball has `bin/R`/`bin/Rscript`, GNU R's `R CMD`
  tools and a Makeconf that finds the installing machine's toolchain, and
  `install.packages()` builds from source with no GNU R (tested before
  each publish, `scripts/dist-test.py`). Next: native package loading on
  macOS and Windows; `libR.so` for embedding; crates.io releases. The
  cross-run code cache (#377) is decided: no native-code cache now
  (`docs/code-cache.md`, with its revisit triggers). G6's start-time work
  is a namespace snapshot for startup and `library()` (lazy-load
  unserialize is 23–47% of those runs) and the translation cache for
  every database and for installed packages.
- **Owns:** `.github/workflows/{nightly,publish}.yml`, the install
  layout in `robigo-rtapi` and `robigo-cli`, `scripts/dist.sh`,
  `scripts/dist-test.py`, `scripts/rhome/`, `docs/distribution.md`.
- **Metric:** a fresh machine without GNU R installs and loads the G4
  gate packages from the release tarball; start and `library()`
  instructions (`scripts/rt-startup.py`, `scripts/code-cache-census.py`).
- **Start image:** the decision on #1210 (`docs/namespace-snapshot.md`):
  snapshot the whole session after a deterministic start; no per-package
  namespace images for now.

### g7-repl-debug: interactive R — open

- **Goal:** an interactive session that survives errors and Ctrl-C: line
  editing and history, early `SIGINT` handling (#1086), Rust panics
  turned into R errors at `catch_unwind` boundaries; `Rprof`/`Rprofmem`
  (#138); a debugger with DAP (#147–#149).
- **Owns:** `crates/robigo-rt/src/{repl,debug}.rs`,
  `crates/robigo-rtapi/src/cli.rs`, `crates/robigo-cli/src/`.
- **Metric:** scripted interactive transcripts matching GNU R (prompts,
  interrupts, `browser()`); `Rprof` output readable by `summaryRprof`.

### g8-opt-tier: the optimizing tier — open

- **Goal:** beyond Tier 1: a speculative whole-closure optimizing JIT
  with contextual dispatch (Ř's approach: specialize on argument types,
  deoptimize to the VM); Spare Cores (#373: background JIT #375,
  `robigo-kernels` #378, vector fusion #380, parallel GC mark #381);
  `ry` facts as guarded hints only where the JIT's rejection data shows
  they pay (`docs/ry-integration.md`); vector kernels with AVX2 and the
  x87 paths (#512, #515).
- **Owns:** `crates/robigo-rt/src/native_jit/`, `jit.rs`, `jitcache.rs`,
  new crates for the tier and kernels; parallel marking in
  `crates/robigo-heap/src/gc/` (shared, called out).
- **Metric:** `scripts/perf.py` instruction geomean robigo/GNU R and wall
  time; `fib`, `binarytrees`, `match.arg`, `stopifnot`, `seq` at or
  below GNU R's instructions; no `perf-rt` regression.
