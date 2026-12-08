# Working on robigo

robigo is a reimplementation of the R language runtime in Rust. Its goal is to
behave exactly like GNU R 4.6.2: same printed output, same error and
warning messages, same semantics, and to be the fastest R there is. Read
this before changing code, then:

- `docs/architecture.md`: the target architecture and crate boundaries.
- `docs/g3.md`: the G3 runtime architecture (heap, VM, JIT, C API, verification).
- `docs/verification.md`: every check (tests, corpora, benchmarks, CI).
- `docs/workstreams.md`: the tracks agents work on and the protocol for
  parallel work (worktrees, ownership, ratchets, ledgers).
- `docs/design.md`: history and rationale.

Rules of thumb: anything that can be verified is solved, so measure before
and after every change. Effort and churn are never arguments; if a design
is faster for more work, it wins.

## Layout

- `crates/robigo-syntax` — lexer and parser. Produces R-shaped syntax trees.
  Checked against GNU R's `parse()` (`tests/parse`, `scripts/oracle-parse.R`).
- `crates/robigo-numerics` — GNU R's nmath (special functions, d/p/q/r,
  RNG), x87 long double, `%%`/`%/%`. Plain `f64` functions, no R objects.
- `crates/robigo-text` — collation, Unicode, and text helpers.
- `crates/robigo-heap` — G3 header'd SEXP heap, moving/generational GC, symbol
  arena, and boot-heap freeze.
- `crates/robigo-rtcore` — isolate (`OwnedIsolate`, `Cx`, scopes/roots), object
  API, and C API core.
- `crates/robigo-rtbuiltins` — `.Primitive`/`.Internal` builtin kernels.
- `crates/robigo-rt` — evaluator, bytecode VM, Tier 1 Cranelift JIT, compiler,
  serializer, connections, and S3/S4 dispatch.
- `crates/robigo-rtapi` — GNU R 4.6.2 C API (`libR`), `robigo-rt` binary, and
  CLI driver.
- `crates/robigo-cli` — the `robigo` binary (thin wrapper over `robigo-rtapi`)
  and CLI/conformance integration tests.
- `tests/r/**/*.R` and `tests/rt/**/*.R` — conformance scripts with GNU R's
  recorded output (`R-4.6.2/`).
- `tests/corpora/` — large test corpora (FastR's snippets, GNU R's own tests
  and help-page examples) with GNU R's recorded output; `scripts/corpus.py`.
- `benchmarks/` — benchmark suites; `scripts/perf.py`.

## The porting contract

1. **GNU R's C sources are the spec.** `scripts/r-src.sh` fetches and prints
   the path to GNU R 4.6.2's sources (`~/.cache/robigo-research/rsrc/R-4.6.2`).
   Port the C function; do not reimplement from memory. "Improvements" are
   bugs. Mark non-obvious ports with `// R: file.c:function`.
2. **Base R's R code runs on top of us.** Base and the standard packages boot
   from GNU R 4.6.2's lazy-load databases built by `scripts/rt-home-db.sh`.
   Implement the `.Primitive`/`.Internal`, not an R-level replacement. Check
   `src/main/names.c` for each function's `eval` column `XYZ`: `Y=1` means
   `.Internal` (otherwise `.Primitive`), `Z=1` means arguments are evaluated
   (builtin; `Z=0`: special), and `X` is result visibility (`0` visible,
   `1` invisible, `2` set by the function).
3. **Messages are verbatim.** Copy error and warning texts exactly and report
   them against the right call (`errorcall`/`warningcall` vs `error`/`warning`).
4. **Internal generics dispatch.** Primitives that are internal generics in
   R (`DispatchOrEval`, `DispatchGroup`) must dispatch when the object has a
   class.
5. **Copy-on-modify and GC rooting.** Respect `NAMED`/`MAYBE_SHARED` before
   in-place mutation. Keep every live `Sexp` rooted across safepoints; no safe
   public function of the runtime crates may take a raw `Sexp`
   (`scripts/check-sexp-safety.py`).
6. **No placeholders that guess.** If something is not implemented, raise an
   error that says so (e.g. `"robigo: '<feature>' is not implemented yet"`)
   rather than returning a plausible value.
7. **`unsafe` is a last resort** (`docs/architecture.md`, "Unsafe code"). Use
   `std` or a safe wrapper first. If it must stay, give the block a
   `// SAFETY:` comment with the reason and name the module or statement with
   `#[allow(unsafe_code)]`. A function whose caller has to uphold anything is
   an `unsafe fn` with a `# Safety` section.

## Testing

See `docs/verification.md` for everything; in short:

- `scripts/build.sh` builds the release `robigo` binary into `.robigo/bin/robigo`
  (worktrees share cargo's target directory; this keeps yours separate).
  `scripts/build.sh --quick` rebuilds in seconds for iterating; its binary is
  about 30% slower, so never measure with it.
- `cargo test` runs unit tests, the parser oracle and the conformance suite;
  add `--profile quick` for a binary close to `release` speed.
- `robigo` (and `robigo-rt`) boots base GNU R's way, from base's database tree,
  which its binary writes: `scripts/rt-home-db.sh --robigo-rt BIN` (into
  `.robigo/rt-home-db`; without it a start exits 2 naming this command).
  A fresh checkout needs nothing more before `cargo test`: the tests that spawn
  `robigo` / `robigo-rt` make the two trees for the binary they test
  (`crates/robigo-rtapi/tests/common/db_tree.rs`, about 25 s the first time
  and again whenever that binary changes, then a stamp check). They need GNU R
  4.6.2's sources (`scripts/r-src.sh` fetches them).
- `scripts/corpus.py run fastr --filter 'TestBuiltin_paste'` runs a slice of
  a corpus; `scripts/corpus.py show fastr ID` diffs one case.
- `scripts/perf.py run --metric instr --filter shootout/` measures
  instruction counts against GNU R.
- Conformance scripts: `tests/r/<area>/<name>.R` and `tests/rt/<area>/<name>.R`.
  Record GNU R 4.6.2's output with `scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh FILE.R`
  (build the oracle image first with `scripts/build-oracle.sh --image 4.6.2` if missing).
- Run a subset: `ROBIGO_CONF_FILTER=tests/r/strings ROBIGO_CONF_DIFF=1 cargo test
  -p robigo-cli --test conformance -- --nocapture`.
- Ratchets (`tests/r/passing-rt/`, `tests/rt/passing-rt/`,
  `tests/corpora/*/passing-rt/`, `tests/parse/passing/<corpus>/`) are one empty
  marker file per case, `<case>.pass`, so adding cases never conflicts. Never
  remove markers (including historical `passing/` markers) to make a test pass;
  `ROBIGO_CONF_UPDATE=1`, `scripts/corpus.py run ... --update` and
  `scripts/parse-corpus.py check ... --update` create them.
- PRs do not edit README.md's marker counts (`scripts/readme-claims.py` treats
  them as floors); the nightly bot's marker PR and
  `scripts/readme-claims.py --update` bring them up to date.
- Keep test scripts small and focused: Rscript stops at the first error,
  so one unimplemented function hides everything after it.

## Machine

Machines differ (`nproc`), so check yours. Other agents build at the same
time on a shared target directory (`~/.cache/cargo-target`, set by the
checkouts' parent `.cargo/config.toml`): one build at a time
(`scripts/build.sh` takes a lock), build only the crates you need
(`cargo test -p robigo-numerics`), run corpora with `--filter`, and leave
the full runs to CI. `cargo fmt` before committing. **Before pushing:
`scripts/lint-job.sh`**, which is CI's whole `lint` job: fmt, `scripts/lint.sh`
(clippy), and the script suites the job runs. `scripts/lint.sh` alone does not
run those suites, so it is not a green lint job. `git config core.hooksPath
.githooks` makes the push run it. Lints that a C port should ignore are
allowed in `Cargo.toml`.
