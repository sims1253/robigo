<img src="assets/icon.svg" width="64" height="64" alt="">

# robigo

An experimental runtime for the R language, written in Rust. (*Rōbīgō* is
Latin for rust.)

robigo aims to run unmodified R code with GNU R's exact behaviour — same
printed output, same messages — and then to make it fast: a bytecode VM,
a Tier 1 Cranelift JIT, a speculative optimizing tier, and guarded vector
fusion (see [docs/ry-integration.md](docs/ry-integration.md) for why
static type hints from [ry](https://github.com/sims1253/ry) are not used
today). See [docs/design.md](docs/design.md)
for the research behind it, the architecture and the roadmap, and
[AGENTS.md](AGENTS.md) for the porting contract.

Status: the G3 runtime rewrite is complete (targeting **GNU R 4.6.2**; see
[the M8 exit record](https://github.com/sims1253/robigo/blob/0bdfb148a/docs/ledger/g3/2026-12-07-m8-exit.md)).
The parser matches GNU R's on R's own library sources. robigo implements **751
of GNU R 4.6.2's 773** `.Primitive`/`.Internal` `names.c` entries (`0` kind
mismatches) and boots all 13 base packages from `.robigo/rt-home-db` with no
GNU R installation needed at runtime. All 9 native base packages (`tools`,
`utils`, `methods` including S4, `graphics`, `grDevices`, `grid`, `splines`,
`parallel`, and `stats` including all 15 Fortran files) are pure Rust — zero
GNU R base-package `.so`s are built or loaded (the only optional GNU R C `.so`
is `grDevices/libs/cairo.so`, compiled from GNU R's `cairoBM.c` and `rbitmap.c`
when system Cairo/Pango headers are present).

Native CRAN packages are supported via a source-compatible GNU R 4.6.2 C API
(`robigo CMD INSTALL`, `dyn.load`, ALTREP): `fastmap`, `digest` and `Rcpp`
(its full tinytest suite) match GNU R's test results in CI on every PR,
`data.table`'s `test.data.table()` scripts are gated at what passes
(13,851 of GNU R's 13,883 tests), `glue` and `rlang` are verified from
source, and nightly CRAN package suites run against GNU R 4.6.2.

Conformance & performance: **44,342** validated ratchet markers (`629`
`tests/r`, `930` `tests/rt`, `31,354` `fastr`, `1,113` `gnur-examples`
including `48/50` `methods`, `41` `gnur-tests`, `55` `capi`, `2,798` CRAN
package test blocks and smoke scripts), **93/93**
benchmarks faster than GNU R 4.6.2 (**2.65×** geometric mean), and startup at
**−21.9%** instructions and **−13.0%** peak RSS. Execution runs on a single
bytecode VM (`Eval` and `Bc` profiles matching GNU R's compiler), a Tier 1
Cranelift JIT for hot loops and closures, and a speculative optimizing tier
with guarded vector fusion; `ROBIGO_JIT=0` disables native code
and `ROBIGO_REF_EVAL=1` selects the naive AST reference evaluator for
differential checks.

## Progress

[![speed vs GNU R](https://img.shields.io/endpoint?url=https%3A%2F%2Fsims1253.github.io%2Frobigo%2Fbadges%2Fspeed.json)](https://sims1253.github.io/robigo/)
[![builtins](https://img.shields.io/endpoint?url=https%3A%2F%2Fsims1253.github.io%2Frobigo%2Fbadges%2Fbuiltins.json)](https://sims1253.github.io/robigo/)
[![GNU R's regression tests](https://img.shields.io/endpoint?url=https%3A%2F%2Fsims1253.github.io%2Frobigo%2Fbadges%2Fcorpus-gnur-tests.json)](https://sims1253.github.io/robigo/)
[![help-page examples](https://img.shields.io/endpoint?url=https%3A%2F%2Fsims1253.github.io%2Frobigo%2Fbadges%2Fcorpus-gnur-examples.json)](https://sims1253.github.io/robigo/)
[![FastR test snippets](https://img.shields.io/endpoint?url=https%3A%2F%2Fsims1253.github.io%2Frobigo%2Fbadges%2Fcorpus-fastr.json)](https://sims1253.github.io/robigo/)

Measured by CI on every merge to `main` (see
[docs/verification.md](docs/verification.md)); every benchmark and corpus
over time is on the [progress page](https://sims1253.github.io/robigo/).
The charts plot one continuous series across the G3 flip (pre-flip runs
against GNU R 4.5.0, post-flip against GNU R 4.6.2).

<a href="https://sims1253.github.io/robigo/"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://sims1253.github.io/robigo/speed-dark.svg">
  <img alt="Speed of robigo relative to GNU R over time" src="https://sims1253.github.io/robigo/speed.svg">
</picture></a>

<a href="https://sims1253.github.io/robigo/"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://sims1253.github.io/robigo/compat-dark.svg">
  <img alt="Share of each test corpus that matches GNU R over time" src="https://sims1253.github.io/robigo/compat.svg">
</picture></a>

## Install

On Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows
(`x86_64`), download the [rolling nightly
release](https://github.com/sims1253/robigo/releases/tag/nightly) (with
`SHA256SUMS.txt`) and unpack it anywhere: `bin/robigo`, `bin/R` and
`bin/Rscript` (or `.exe` on Windows) need no GNU R, and `install.packages()`
builds source packages with the machine's C/C++ toolchain. Or build from
source (Rust 1.100+, a C compiler, `libpcre2-dev`, `liblzma-dev`). To install
into `~/.cargo/bin`, run from a local checkout (then build its `R_HOME` tree
under `~/.cargo/lib/robigo`; see [docs/distribution.md](docs/distribution.md)):

```sh
cargo install --locked --path crates/robigo-cli
scripts/rt-home-db.sh --robigo-rt "$HOME/.cargo/bin/robigo" "$HOME/.cargo/lib/robigo"
```

Platforms, checksums, and standalone packaging are in
[docs/distribution.md](docs/distribution.md).

## Try it

```sh
scripts/build.sh
scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo
.robigo/bin/robigo -e 'f <- function(n) if (n < 2) n else f(n - 1) + f(n - 2); f(20)'
.robigo/bin/robigo script.R        # like Rscript script.R
.robigo/bin/robigo                 # REPL
.robigo/bin/robigo parse file.R    # parse tree in the oracle dump format
```

(The workspace may build into `~/.cache/cargo-target` if your cargo config
sets a shared target directory.)

## Use in your project

Parse with `robigo-syntax` and compute with `robigo-numerics` from
crates.io:

```sh
cargo add robigo-syntax robigo-numerics
```

```rust
let arena = robigo_syntax::Arena::new();
let exprs = robigo_syntax::parse_program(&arena, "1 + 1").unwrap();
```

Details — library entry points, the crates.io table, and how releases
are cut — are in [docs/distribution.md](docs/distribution.md).

## How correctness is checked

GNU R 4.6.2 is the oracle:

- `tests/parse/` — parse trees compared with GNU R's `parse()`. Regenerate
  with `scripts/regen-parse.sh`; run the big corpus (R's own sources) with
  `ROBIGO_PARSE_CORPUS=... ROBIGO_PARSE_DUMPS=... cargo test -p robigo-syntax -- --ignored`.
- `tests/r/` and `tests/rt/` — conformance scripts; stdout/stderr/exit status
  recorded from `Rscript` with `scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh FILE.R`.
  `tests/r/passing-rt/` and `tests/rt/passing-rt/` are ratchets (one marker
  file per script) of scripts that must keep passing.

```sh
cargo test                                             # everything
ROBIGO_CONF_FILTER=tests/r/basics ROBIGO_CONF_DIFF=1 \
  cargo test -p robigo-cli --test conformance -- --nocapture
```

## Layout

- `crates/robigo-syntax` — lexer and parser
- `crates/robigo-numerics` — nmath and long double arithmetic
- `crates/robigo-text` — collation, Unicode, and text helpers
- `crates/robigo-heap` — G3 SEXP heap and moving/generational GC
- `crates/robigo-rtcore` — isolate, scopes/roots, object API, and C API core
- `crates/robigo-rtbuiltins` — `.Primitive`/`.Internal` builtin kernels
- `crates/robigo-rt` — evaluator, bytecode VM, Cranelift JIT, compiler, and serializer
- `crates/robigo-rtapi` — GNU R 4.6.2 C API (`libR`), `robigo-rt` binary, and CLI driver
- `crates/robigo-cli` — the `robigo` binary and conformance runner
- `docs/` — design notes (`distribution.md` for installs and releases)

## License

GPL-2.0-or-later, like GNU R, whose sources robigo ports and vendors.
The reference BLAS routines ported in `crates/robigo-numerics/src/blas.rs`
are LAPACK's, under its modified BSD licence (`LICENSE-LAPACK`).
