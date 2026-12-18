# robigo: distribution (binaries, crates.io, releases)

How robigo ships, per platform, and how to use it from another project.
The README shows the short form; this file is the complete reference.
The work that remains is G6 (standalone distribution, packaging and
embedding), listed under each heading and collected at the end.

## Status

Experimental, version `0.0.1`. There are no stable versioned releases
yet. robigo is the G3 runtime since the M7 flip (`c4940e5be`), gated on GNU
R 4.6.2. What exists:

- **A standalone `robigo`.** It runs without GNU R installed. Base and the
  standard packages boot GNU R's way from robigo's own `R_HOME` tree,
  which holds the lazy-load databases of all 13 base packages (`base`,
  `tools`, `compiler`, `datasets`, `utils`, `grDevices`, `graphics`,
  `grid`, `stats`, `methods`, `splines`, `stats4`, `parallel`), built by
  `scripts/rt-home-db.sh` from GNU R 4.6.2's sources. All 9 native base
  packages (`tools`, `utils`, `methods`, `graphics`, `grDevices`, `grid`,
  `splines`, `parallel`, `stats`) are compiled into the binary
  (`BUILTIN_PKGS`, `crates/robigo-rtapi/src/pkgs/mod.rs`), so no base-package
  `.so`s are built or loaded — the only optional GNU R C `.so` is
  `grDevices/libs/cairo.so`, which `scripts/rt-home.sh` compiles from GNU R's
  `cairoBM.c` and `rbitmap.c` when system Cairo/Pango headers are installed
  (M8, `docs/ledger/g3/2026-12-07-m8-exit.md`).
- **Nightly binaries** (rolling `nightly` GitHub release, built daily
  from `main` when it moved), packaged with that tree. Note: since the M7
  flip, `nightly.yml`'s `profile` job fails on `aarch64` Linux (`fail-fast:
  true`), skipping `build` and `release` for all targets (including `x86_64`)
  until `nightly.yml` drops ARM or the ARM port lands; see Platforms below.
- **crates.io** for the four self-contained crates below the runtime,
  `robigo-syntax`, `robigo-numerics`, `robigo-collate-data` and
  `robigo-text` (`.github/workflows/publish.yml`; none is published yet,
  see crates.io status).
- Everything else (the runtime crates, the CLI) via the nightly binary or
  a git dependency.

## Platforms

| target | nightly runner | status |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | supported; the only target CI tests |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | does not build since the flip |
| `aarch64-apple-darwin` | `macos-15` | does not build since the flip |
| `x86_64-apple-darwin` | `macos-15-intel` | does not build since the flip |
| Windows | — | not supported |

G3's runtime refuses to compile anywhere but x86-64 Linux with glibc,
on purpose:

- `robigo-rtapi`'s machine entries (`crates/robigo-rtapi/src/entry.rs`),
  the naked stubs through which every C API export that may collect is
  entered, exist for the x86-64 SysV calling convention only
  (`compile_error!` on any other `target_arch`). Each other architecture
  needs its own stub.
- `robigo-rtcore`'s C library layer (`crates/robigo-rtcore/src/clib.rs`)
  relies on glibc (its environment writer's soundness rests on glibc's
  `getenv`; `bindtextdomain`, `__ctype_get_mb_cur_max`) and refuses any
  other target (`compile_error!`).

`.github/workflows/nightly.yml` still lists all four targets, and its
required `profile` job runs both `x86_64` and `aarch64` Linux with
`fail-fast: true`. Because `aarch64` fails in `profile`, `build` (which
`needs: [check, profile]`) is skipped for every target — including `x86_64` —
and `release` uploads nothing until `nightly.yml` drops the unsupported
targets or the ports land. The rolling `nightly` release therefore still
holds the last pre-flip build; build from source for G3.
`.github/workflows/platforms.yml` (on demand) tests the leaf crates there
(default `robigo-numerics robigo-syntax`).

**Native packages.** On Linux the `robigo` executable itself exports
GNU R's C API to the shared objects it `dlopen`s (`-rdynamic`, with
`crates/robigo-rtapi/rtapi-exports.ver` hiding Rust's mangled symbols:
1,293 exports, M8 ledger); there is no `libR.so`. Packages are compiled
from source against robigo's headers (source compatibility, not binary
compatibility with GNU R's builds: `docs/design.md` §5.6). macOS links
with `-export_dynamic` in `build.rs`, but has never loaded a package.

## Install

### Nightly binary

> **Post-flip note:** Until `.github/workflows/nightly.yml` removes `aarch64`
> from its required `profile` job (or the ARM port lands), post-flip nightly
> builds skip `build` and `release`, so the rolling `nightly` tag still holds
> the last pre-flip binary. Use **From source** below for the G3 runtime.

Once `nightly.yml` publishes G3 builds again, download `robigo-<target>.tar.gz`
from the [rolling nightly release](https://github.com/sims1253/robigo/releases/tag/nightly),
which also has `SHA256SUMS.txt`:

```sh
curl -LO https://github.com/sims1253/robigo/releases/download/nightly/robigo-x86_64-unknown-linux-gnu.tar.gz
tar xzf robigo-x86_64-unknown-linux-gnu.tar.gz
./robigo-x86_64-unknown-linux-gnu/bin/robigo --version
```

The tarball is an install prefix:

| path | what |
|---|---|
| `bin/robigo` | the binary |
| `lib/robigo/` | its `R_HOME`: `.robigo/rt-home-db` as `scripts/rt-home-db.sh` writes it (the 13 packages' databases, `etc/`, `share/`, `include/`, `etc/Makeconf`, and `bin/R`/`bin/Rscript` wrappers that run `bin/robigo`) |
| `lib/robigo-cache/` | the translation cache: base's and the compiler's closures already translated by this binary (`.rtc`), beside the tree so the `.rdb` files stay GNU R's bytes |
| `README.md`, `LICENSE` | |

The binary finds `<prefix>/lib/robigo` from its own path
(`default_r_home` in `crates/robigo-rtapi/src/cli.rs`), so the directory
can live anywhere; keep `bin/` and `lib/` together. An `R_HOME` in the
environment, GNU R's say, is ignored with GNU R's own warning
(`WARNING: ignoring environment value of R_HOME`). The nightly smoke-tests
each tarball with `env -u R_HOME bin/robigo --vanilla -e 'cat(1+1, "\n")'`.

`robigo --version` reports the build id, e.g. `robigo 0.0.1
(nightly-2026-12-08-abc1234)`: `ROBIGO_RELEASE` at build time, else
`dev-<sha>` (`crates/robigo-cli/build.rs`). Through the tree's `bin/R`
(the R front end) it prints GNU R 4.6.2's banner, as `R --version` does.

### From source

Prerequisites: x86-64 Linux with glibc, Rust 1.100.0 (see
`rust-toolchain.toml`), a C compiler, and GNU R 4.6.2's sources,
which `scripts/r-src.sh` fetches and checks against
`scripts/r-tarballs.sha256` (into `~/.cache/robigo-research/rsrc/`). On
Debian the release binary links the system's `libpcre2-8` and `liblzma`
(`pkg-config`, `libpcre2-dev`, `liblzma-dev`); zlib and bzip2 are built in.

```sh
scripts/build.sh                                       # -> .robigo/bin/robigo
scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo   # -> .robigo/rt-home-db, .robigo/rt-home-db-cache
.robigo/bin/robigo -e 'cat(1+1, "\n")'
```

A binary built in a checkout finds that checkout's `.robigo/rt-home-db`
(the checkout's path is compiled in; `ROBIGO_RT_CHECKOUT` names another),
and a start without the tree exits 2 naming the command above. To install
elsewhere, lay it out as the nightly does: `bin/robigo`, the tree as
`lib/robigo`, its cache as `lib/robigo-cache`. The tree records the binary
that built it, so rebuild it after rebuilding the binary.

To install into `~/.cargo/bin`, run `cargo install` from a local checkout
(`cargo install --git` ignores the checkout's `.cargo/config.toml`, which sets
`ROBIGO_WORKTREE` required by `crates/robigo-heap/build.rs`), then build the
`R_HOME` tree and sibling cache at `~/.cargo/lib/robigo`:

```sh
cargo install --locked --path crates/robigo-cli
scripts/rt-home-db.sh --robigo-rt "$HOME/.cargo/bin/robigo" "$HOME/.cargo/lib/robigo"
```

### Installing packages

`robigo CMD INSTALL` (and `install.packages()` for source packages)
compiles a package against the tree's own `include/` and `etc/Makeconf`
through its `bin/R` wrapper, with the system's C toolchain; no GNU R is
involved. CI's `cran` job installs `fastmap` and `digest` this way and runs
their tests (`docs/verification.md`, CRAN packages with compiled code). The
wrapper handles `CMD INSTALL`, `CMD SHLIB` and `CMD config` only, and
`etc/Makeconf` is a fixed Debian/gcc configuration with `-lblas`
(`scripts/rt-home.sh`). Binary packages built for GNU R do not load.

## Use in your project

### Parse R (`robigo-syntax`, on crates.io)

```sh
cargo add robigo-syntax
```

```rust
let arena = robigo_syntax::Arena::new();
match robigo_syntax::parse_program(&arena, "1 + 1") {
    Ok(exprs) => println!("{} top-level expressions", exprs.len()),
    Err(e) => eprintln!("parse error: {}", e.message),
}
```

### Numerics (`robigo-numerics`, on crates.io)

```sh
cargo add robigo-numerics
```

```rust
// dnorm(0): same bits as GNU R's nmath.
let d = robigo_numerics::norm::dnorm(0.0, 0.0, 1.0, false);
```

### Run R

**As a process (supported).** Run the installed binary as you would
`Rscript` or `R -f`: `robigo --vanilla SCRIPT.R`, `robigo -e EXPR`,
`robigo --quiet --no-save -f FILE` (a transcript, as `R -f` writes it), or
R code on standard input. It is the interface every test of robigo uses.

```rust
let out = std::process::Command::new("robigo")
    .args(["--vanilla", "-e", "x <- 1 + 1; print(x)"])
    .output()?;
assert_eq!(out.stdout, b"[1] 2\n");
```

**In process (no stable API yet: G6).** The runtime crates are
`publish = false` and their entry points are internal: a git dependency on
`robigo-rtapi` builds, but nothing below is stable, and every step has
preconditions the binary meets by being the process's only isolate,
started on its main thread before any other thread exists. The binary's
whole start is one `unsafe fn`, `robigo_rtapi::cli::run_main(CliMeta)`,
which never returns (`crates/robigo-cli/src/main.rs`). The sequence it and
the in-process test sessions follow (`Session::start` in
`crates/robigo-rtapi/tests/common/mod.rs` is the shortest complete copy):

1. `robigo_rtapi::boot::prepare_env(home, environ)` (`unsafe`: it writes
   the process environment) with a made tree as `home`: `R_HOME` and its
   directories, then the Renviron files.
2. `robigo_rtcore::OwnedIsolate::new()`, then
   `iso.grant_env_writes(unsafe { robigo_rtcore::clib::EnvWrites::assume() })`
   (the caller vouches for every other thread), and `let cx = iso.cx()`.
3. The settings `Rf_initialize_R` makes: the locale
   (`robigo_rtcore::clib::env_locale()`, `cx.set_locale`,
   `cx.set_locale_names`), `cx.set_no_echo`, `cx.set_quiet`,
   `robigo_rtbuiltins::sysutils::seed_rand()` and `init_temp_dir(cx, true)`.
4. `robigo_rt::install(cx)` (the evaluator, its builtins and the JIT),
   `robigo_rtbuiltins::sysutils::set_interactive(cx, false)`, then
   `robigo_rtapi::install(cx)` (the C API).
5. `robigo_rtapi::boot::start(cx, home, robigo_rtapi::boot::Opts { .. })`:
   base from its database, the profiles, `.First`; `Started::Ready` means R
   is up.
6. Per expression: `robigo_rt::lower::parse(cx, src, out)` and
   `robigo_rt::eval(cx, expr, env, out)` inside `cx.toplevel(...)`, in a
   `cx.scope` that roots what they make (the tests' `run_in`).

Making this an API is G6's: one safe entry that owns those preconditions
(below).

### crates.io status

The publishable set is every workspace member whose manifest does not say
`publish = false`; there is no other list. `scripts/publish-crates.py
list` prints it in dependency order, `publish.yml` publishes it, and CI's
lint job checks it on every push (`scripts/publish-crates.py check`, run by
`scripts/lint-job.sh`): one `cargo package` over the set, which packs each
crate and builds the `.crate` out of the tree, against crates.io and the
set's other packages. A dependency on a `publish = false` member is refused
by name before anything builds (#1252's `robigo-inputs` would have been);
a dependency without a version, a file the package leaves out, or a
`build.rs` or `include!` that reads outside its crate fails the build. A
new workspace crate is in the set until its manifest says otherwise.

| crate | crates.io | why not yet |
|---|---|---|
| `robigo-syntax` | in the set | |
| `robigo-numerics` | in the set | |
| `robigo-collate-data` | in the set | ICU 76.1's root collation as ICU4X baked data (`scripts/collate-data.sh`): 1.6 MB of source, a 420 KiB `.crate` (crates.io takes up to 10 MB) |
| `robigo-text` | in the set | after `robigo-numerics` and `robigo-collate-data` |
| `robigo-heap`, `robigo-heap-derive` | no (`publish = false`) | the G3 heap; no API promised outside the workspace |
| `robigo-rtcore` | no (`publish = false`) | depends on `robigo-heap` |
| `robigo-rtbuiltins` | no (`publish = false`) | depends on `robigo-rtcore`, `robigo-text` |
| `robigo-rt` | no (`publish = false`) | the evaluator, VM and JIT |
| `robigo-rtapi` | no (`publish = false`) | the C API and front end |
| `robigo-cli` | no (`publish = false`) | the `robigo` binary |
| `robigo-conformance` | no (`publish = false`) | the test runner |

The workspace's `[workspace.dependencies]` give the set's members a
`version` beside their `path` (cargo packs the version and drops the path);
keep it equal to `[workspace.package] version`, which the gate checks by
resolving them.

What a runtime crate's package would read at build time is in the crate
now, with one exception (#1270):

- `robigo-rt/build.rs` compiles libdeflate from the crate's own
  `vendor/libdeflate` (`scripts/vendor-libdeflate.sh` refreshes it).
- `robigo-rtapi/build.rs` finds `Defn.h` and `robigo_capi.h` through
  `robigo-rtcore`'s `links` metadata (`DEP_ROBIGO_RTCORE_INCLUDE`), as it
  finds `robigo_layout.h` through `robigo-heap`'s, and makes its libR stubs
  from the crate's own `libr-4.6.tsv` (`scripts/capi-census.py libr`).
- `robigo-cli/build.rs` links with `robigo-rtapi`'s `rtapi-exports.ver`
  and `rtapi-cold-text.ld` through `robigo-rtapi`'s `links` metadata
  (`DEP_ROBIGO_RTAPI_EXPORTS_VER`, `DEP_ROBIGO_RTAPI_COLD_TEXT_LD`).
- The exception, `robigo-heap/build.rs`, refuses to run unless
  `ROBIGO_WORKTREE` names the checkout it builds (`../..` of the crate,
  set by the checkout's `.cargo/config.toml`). The check is what keeps
  checkouts that share a target directory from linking each other's heap
  (`docs/ledger/g3/2026-11-23-shared-target-builds.md`), and a package
  unpacked from a registry has no checkout: a dependent's build fails
  there, as `cargo install --git` does today. Publishing the heap needs the
  check to tell the two apart (for example: enforce it only when `../..`
  is a robigo checkout, a workspace whose members include the crate) and
  a case in the gate that builds the packed heap.

What publishing the runtime needs besides: versions on its path
dependencies, an API above `robigo-numerics` worth promising (Run R, In
process, above), and the platform limits lifted (Platforms). Two reads
outside the crate remain and do not block a package: the
`#[cfg(test)]` tests that read the checkout (`robigo-rt`'s `purity.rs`,
`base.rs`, `dispatch_log.rs`) and the build commit that `robigo-rtapi`'s
and `robigo-cli`'s `build.rs` read from `../../.git`, which is `unknown`
outside a checkout.

## Releases (maintainers)

- **Nightly** (`.github/workflows/nightly.yml`): daily at 02:00 UTC and
  on manual dispatch (`force` rebuilds an unchanged `main`, `dry_run`
  builds without publishing). A `check` job compares `main` against the
  `nightly` tag and skips the run when they match. The same run also runs
  the long rt modes (`rt-full-move`, `rt-boot-move`, `rt-freeze-check`).
  Linux targets build with PGO (`profile` job, then `scripts/pgo-build.sh
  use`), the others with `cargo build --release --locked -p robigo-cli`,
  all with `ROBIGO_RELEASE` set to `nightly-YYYY-MM-DD-<sha>`. Each
  platform then fetches GNU R 4.6.2's sources (`scripts/r-src.sh`), builds
  the tree with the built binary (`scripts/rt-home-db.sh --robigo-rt`),
  stages `bin/robigo`, `lib/robigo`, `lib/robigo-cache`, `README.md` and
  `LICENSE`, smoke-tests the staged binary with `R_HOME` unset, and
  uploads the tarball. The `release` job tags `nightly-YYYY-MM-DD`,
  force-moves the rolling `nightly` tag, and recreates the rolling
  prerelease with the tarballs plus `SHA256SUMS.txt`. Its release notes
  still describe the old runtime (the vendored base library, GNU R 4.5);
  fix them with G6's first change there.
- **crates.io** (`.github/workflows/publish.yml`): on tags `crates-v*`
  or manual dispatch (dry run by default). Publishes the set above
  (`scripts/publish-crates.py publish`: one `cargo publish` over it, which
  goes in dependency order and waits for each crate to reach the index
  before its dependents). Needs a `CARGO_REGISTRY_TOKEN` repository secret
  with publish rights.
- **Versioned releases**: tag the commit, update `[workspace.package]
  version`, and create the GitHub release from the nightly tarballs of
  that commit (re-run nightly with `force`, or build the same matrix
  by hand). Keep the release a prerelease while the version is `0.x`.

## What remains (G6)

1. **Packages from the tarball alone.** The tarball's `lib/robigo` already
   carries `include/`, `etc/Makeconf` and the `bin/R`/`bin/Rscript`
   wrappers, but no job installs a package from an unpacked tarball, and
   the prefix has no top-level `bin/R` or `bin/Rscript` for tools that look
   for them on `PATH`. G6 adds both, makes `etc/Makeconf` describe the
   build machine instead of a fixed Debian/gcc setup (compilers, BLAS and
   LAPACK flags), extends the wrapper beyond `INSTALL`/`SHLIB`/`config`
   where `install.packages()` needs it, and smoke-tests
   `install.packages()` of a compiled CRAN package in the nightly with no
   GNU R on the machine. G4's source-built package library (the paused
   package suite, `docs/verification.md`, Top CRAN packages) is the larger
   test of the same path.
2. **Other platforms.** The aarch64 port of the runtime itself (machine
   entries for `entry.rs`, the conformance suite passing on
   `ubuntu-24.04-arm`) is G5's (`docs/briefs/g5-portability.md`). G6
   builds on it: a `clib` for macOS's libc, and then macOS package loading: the
   C API exported to `dlopen`ed bundles (`-exported_symbols_list` in place
   of Linux's version script, or a `libR.dylib` that packages link
   against, as GNU R's do with `-undefined dynamic_lookup` or
   `-lR`). Windows needs a port of the `std::os::unix` paths (`robigo
   CMD`, fifos, `mmap`), a C API entry for its calling convention and a
   DLL export story.
3. **Embedding.** `reticulate`, `rpy2` and other hosts load `libR.so` and
   call `Rf_initEmbeddedR`; robigo has no `libR.so`, since the C API lives
   in the executable. G3's post-flip shape measurement (M8 ledger, "Post-Flip
   `libR.so` Shape Re-Measurement": 1,293 exports against GNU R's 1,253,
   `.rela.dyn` 53× smaller, cold code in `.text.cold`) is the baseline a
   `libR.so` build must hold. G6 decides between a `cdylib` of
   `robigo-rtapi` with GNU R's embedding entry points, built beside the
   executable, and a safe Rust entry (the sequence under Run R, behind one
   function that owns its preconditions).
4. **Start time across runs.** `docs/code-cache.md` (#377) measured what a
   cache could skip. Startup, scripts and package loads compile no native
   code, so no native-code cache is built now; the design and its revisit
   triggers are there. The repeated work is lazy-load unserialize (23% of
   startup, 47% of `library(glue)`) and byte-code translation that
   `lib/robigo-cache` does not cover (parallel, splines, stats4 and
   installed packages): a namespace snapshot and a `.rtc` written by
   `robigo CMD INSTALL`.
5. **crates.io.** Publish the set (the first `crates-v*` tag). Decide
   which G3 crates have a public API, make `robigo-heap`'s checkout check
   tell a registry build from a checkout's (crates.io status), then lift
   `publish = false` in dependency order (`robigo-heap-derive`,
   `robigo-heap`, `robigo-rtcore`, `robigo-rtbuiltins`, `robigo-rt`,
   `robigo-rtapi`, `robigo-cli`): the gate and `publish.yml` follow the
   manifests.
6. **Start image.** A snapshot of the whole session at the end of a
   deterministic start, mapped at a fixed address and keyed by the
   start's recorded inputs. It removes an estimated 90–98% of a start's
   instructions; the lazy-load fetch alone is 23–39%
   (`docs/namespace-snapshot.md`, #1210).
