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
- **Nightly binaries** for x86-64 Linux (rolling `nightly` GitHub release,
  built daily from `main` when it moved): an install prefix with that tree
  and `bin/R`/`bin/Rscript` front ends, from which `install.packages()` and
  `R CMD INSTALL` build source packages with compiled code on a machine
  with a C/C++ toolchain and no GNU R. Each nightly tests exactly that
  before it publishes (`scripts/dist-test.py`; Installing packages below).
  Its tree has `grDevices/libs/cairo.so` (the nightly installs Cairo and
  Pango to build it); `png()` and `svg()` need libcairo and libpango on the
  machine that runs them, and without them warn "failed to load cairo DLL".
- **crates.io** for the two self-contained leaf crates, `robigo-syntax`
  and `robigo-numerics` (`.github/workflows/publish.yml`).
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

`.github/workflows/nightly.yml` builds `x86_64-unknown-linux-gnu` only
(its `profile` and `build` matrices); the other targets return with G5's
ports. (From the M7 flip until G6's tarball change the nightly published
nothing: `profile` failed on `aarch64` and, with `fail-fast`, skipped
`build` and `release` for every target.)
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

Download `robigo-x86_64-unknown-linux-gnu.tar.gz` from the
[rolling nightly release](https://github.com/sims1253/robigo/releases/tag/nightly),
which also has `SHA256SUMS.txt`:

```sh
curl -LO https://github.com/sims1253/robigo/releases/download/nightly/robigo-x86_64-unknown-linux-gnu.tar.gz
tar xzf robigo-x86_64-unknown-linux-gnu.tar.gz
./robigo-x86_64-unknown-linux-gnu/bin/robigo --version
export PATH="$PWD/robigo-x86_64-unknown-linux-gnu/bin:$PATH"   # R and Rscript
```

It needs x86-64 Linux with glibc 2.39 or newer (the build runner's,
Ubuntu 24.04), `liblzma` and `libpcre2-8` (zlib and bzip2 are built in),
the system LAPACK (`liblapack.so.3`, which robigo loads when R code first
needs it, as `solve()` does; without it that call fails with "LAPACK
routines cannot be loaded"), Cairo and Pango for `png()`/`svg()` (without
them those warn "failed to load cairo DLL"), and, to install packages with
compiled code, `make` and a C and C++ compiler (below). The tarball is an install prefix, made by
`scripts/dist.sh BIN OUT.tar.gz`:

| path | what |
|---|---|
| `bin/robigo` | the binary |
| `bin/R`, `bin/Rscript` | links to `robigo`: run by those names it is the R and Rscript front end (`crates/robigo-rtapi/src/cli.rs`), for tools that look for them on `PATH` |
| `lib/robigo/` | its `R_HOME`: `.robigo/rt-home-db` as `scripts/rt-home-db.sh` writes it: the 13 packages' databases, `etc/` (`Renviron`, `Makeconf`, `ldpaths`), `share/`, `include/` (GNU R's C API headers with robigo's `Rinternals.h`, `Rconfig.h`, `Rversion.h` and `robigo_capi.h` over them; GNU R's own again in `include/gnur`), `library/grDevices/libs/cairo.so`, and `bin/` with GNU R's own `R CMD` tools (`Rcmd`, `INSTALL`, `config`, ...) |
| `lib/robigo-cache/` | the translation cache: base's and the compiler's closures already translated by this binary (`.rtc`), beside the tree so the `.rdb` files stay GNU R's bytes |
| `README.md`, `LICENSE` | |

The binary finds `<prefix>/lib/robigo` from its own path
(`default_r_home` in `crates/robigo-rtapi/src/cli.rs`; through a link, the
link's target), so the directory can live anywhere, also behind a
symbolic link or read-only; keep `bin/` and `lib/` together. One limit:
installing packages needs a prefix whose path has no spaces (or other
blanks). R and Rscript run under such a prefix, and load packages
installed elsewhere, but GNU make cannot `include` or build a path with a
space, and R_HOME's `etc/Makeconf` and GNU R's `INSTALL`, `SHLIB` and
`config` pass `$(R_HOME)` through make (GNU R's own configure refuses such
a prefix). So there `R CMD INSTALL`, `SHLIB`, `COMPILE`, `config`, `check`
and `build`, and with them `install.packages()` of a source package, stop
at once with `robigo: R_HOME '<path>' contains spaces; 'R CMD INSTALL' and
installing packages need a prefix without them` (`MAKE_TOOLS` in
`crates/robigo-rtapi/src/cli.rs`). GNU R also refuses a temporary
directory (`TMPDIR`) with a space: "Fatal error: 'R_TempDir' contains
space". An `R_HOME` in the environment, GNU R's say, is ignored with GNU
R's own warning (`WARNING: ignoring environment value of R_HOME`).
`scripts/dist.sh` smoke-tests the staged prefix with an empty environment;
`scripts/dist-test.py` tests the tarball (Installing packages).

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

`install.packages()` of source packages, `R CMD INSTALL`, `robigo CMD
INSTALL` (the same) and `R CMD SHLIB` compile against the tree's own
`include/` with the installing machine's toolchain; no GNU R is involved.
Binary packages built for GNU R do not load (robigo is source compatible,
not binary compatible: `docs/design.md` §5.6).

**`R CMD`.** The front end is the binary: run as `R` (or `robigo`), it
does what GNU R's `R` script does with `RHOME`, `--print-home` and `CMD`
(`r_sh_args`, `r_cmd` in `cli.rs`; the options before `CMD` set the tool's
environment as the script sets it). `CMD` runs R_HOME's `bin/Rcmd` after
`etc/ldpaths`, and `Rcmd` runs the tool: R_HOME's `bin/` holds GNU R
4.6.2's own scripts, installed as its `src/scripts/Makefile.in` installs
them (`scripts/rt-home.sh`): `INSTALL`, `REMOVE`, `SHLIB`, `config`, `build`,
`check`, `BATCH`, `COMPILE`, `Rdconv` (`Rd2txt`), `Rd2pdf`, `Rdiff`,
`Rprof`, `Stangle`, `Sweave`, `rtags`, `mkinstalldirs`. Each is GNU R's
R code in `tools` or `utils` behind the same command line, so what works
is what the runtime runs of that R code; anything else `R CMD` runs as a
program, as GNU R's `Rcmd` does. `LINK` (GNU libtool and a `libR` to link
a front end against) and `javareconf` (Java) say they are not implemented.
`R_HOME/bin/R` and `bin/Rscript` are small launchers of the binary (for
the tools' recursive calls).

**`etc/Makeconf`** is GNU R 4.6.2's `etc/Makeconf.in`, configured by
`scripts/rhome/configure.py` with `scripts/rhome/Makeconf.vars`: configure's
values on x86-64 Linux with gcc, with two differences. `LIBR` is empty
(robigo has no `libR`; the C API is the executable's), so `R CMD config
--ldflags` and `--cppflags` say "R was not built as a library", as for a
GNU R built without `--enable-R-shlib`. The toolchain is not fixed when the
tarball is built (on the nightly's runner) but found on the machine that
builds the package: each such variable is `$(call robigo_probe,VAR)`,
which runs `R_HOME/bin/robigo-probe VAR` once per `make`, only for the
variables that `make` expands. The probe ports configure's tests, their
programs and their predicates as configure has them (`m4/R.m4`'s `R_C23`,
`R_C17`, `R_C90`, `R_C99`, `R_STDCXX` and `R_GCC4_VISIBILITY`;
`m4/cxx.m4`'s C++ test bodies, whose features are
`R_HOME/share/robigo/cxx-features.cc`; `m4/openmp.m4`'s `R_OPENMP`):

| variables | on the installing machine |
|---|---|
| `CC`, `CC17`, `CC23`, `CC90`, `CC99` | `$CC`, else the first of `gcc`, `cc`, `clang`; `CC` is the C23 compiler when there is one (as configure, with `-std=gnu23` or `-std=gnu2x` if needed) |
| `CXX`, `CXX17` … `CXX26` and their `STD` | `$CXX`, else `g++`, `c++`, `clang++`, with the standards it compiles and the switch configure finds for each (`-std=gnu++NN`, then the older spelling, then `-std=c++NN`); C++23 and C++26 by `__cplusplus` above the previous standard's (GCC 12–13 say 202100L for C++23), and each only when the one before it works; `CXX` is C++20's, else C++17's |
| `FC`, `FLIBS` | `$FC`, else `gfortran`, `flang-new`, `flang`, `f95`; `FLIBS` gfortran's run time (`-lgfortran -lm`, `-lquadmath` if present), empty without a Fortran compiler |
| `BLAS_LIBS`, `LAPACK_LIBS` | `pkg-config --libs blas` / `lapack`, else `-lblas` / `-llapack` (GNU R's external-BLAS setting: robigo has no `libRblas`) |
| `SHLIB_OPENMP_*FLAGS` | none if the compiler links an OpenMP program as it is, else the first of configure's flags that does (`-fopenmp` for GCC and Clang); Fortran's only when C has OpenMP; C++'s for `CXX` with its standard |
| `C_VISIBILITY`, `CXX_VISIBILITY`, `F_VISIBILITY` | `-fvisibility=hidden` when the C compiler has visibility attributes and the compiler accepts the flag |

A tool that is missing is still named (`gfortran`, `-lblas`), so only a
package that needs it fails, with the compiler's or the linker's own
error; `FLIBS` is empty without Fortran so that a C package that lists
`$(FLIBS)` still links. Compilers named in the environment (`CC`, `CXX`,
`FC`) are used, as configure uses them (their `-std=` dropped); flags and
everything else are overridden as in GNU R: `R_HOME/etc/Makevars.site`
(`R_MAKEVARS_SITE`) for the install, `~/.R/Makevars` (`R_MAKEVARS_USER`)
per user. `R CMD config VAR` prints what a package build would use.

**Tests.** `scripts/dist-test.py TARBALL` unpacks the tarball into a new
directory and, with an environment of its own (no `R_HOME`, a new `HOME`,
and a `PATH` without any GNU R), checks the front ends (`R RHOME`,
`Rscript -e`, `R CMD config` with `--ldflags`/`--cppflags`), `R CMD
INSTALL` of digest (C), `install.packages("cachem")` from a CRAN-like
repository of pinned tarballs, which installs its dependencies fastmap
(C++) and rlang (C) first, `library()` and a call into each package's
native code, and `R CMD REMOVE`; then the prefix through a symbolic link
and read-only (`R CMD INSTALL` of digest into a new library), and under a
directory with a space (R and Rscript run and load digest; each make tool
and `install.packages()` stop with robigo's error). The nightly runs it on every tarball
before publishing; CI's `cran` job runs it on a tarball of the pull
request's binary and tree. `scripts/test-dist.py` (in the lint job) tests
the configure step, the probe on fake toolchains and `etc/Makeconf` under
`make`. CI's `cran` job also installs `fastmap` and `digest` and runs
their tests (`docs/verification.md`, CRAN packages with compiled code);
G4's package suite installs 221 packages the same way (Top CRAN packages).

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

| crate | crates.io | why not yet |
|---|---|---|
| `robigo-syntax` | yes | |
| `robigo-numerics` | yes | |
| `robigo-text` | no | depends on `robigo-collate-data` (`publish = false`: ICU's root collation as ICU4X baked data, generated by `scripts/collate-data.sh`) |
| `robigo-heap`, `robigo-heap-derive` | no (`publish = false`) | the G3 heap; no API promised outside the workspace |
| `robigo-rtcore` | no (`publish = false`) | depends on `robigo-heap` |
| `robigo-rtbuiltins` | no (`publish = false`) | depends on `robigo-rtcore`, `robigo-text` |
| `robigo-rt` | no (`publish = false`) | the evaluator, VM and JIT |
| `robigo-rtapi` | no (`publish = false`) | the C API and front end |
| `robigo-cli` | no (`publish = false`) | the `robigo` binary |
| `robigo-conformance`, `robigo-collate-data` | no (`publish = false`) | test runner; build-time data |

Three G3 crates still read outside their own crate directory at build time:
`robigo-rt/build.rs` compiles `../../vendor/libdeflate`, `robigo-rtapi/build.rs`
compiles against `../robigo-rtcore/include`, and `robigo-cli/build.rs` links
with `../robigo-rtapi/rtapi-exports.ver` and `../robigo-rtapi/rtapi-cold-text.ld`.
Publishing them to crates.io requires vending or exposing those inputs via
crate dependencies, in addition to stabilizing the API above `robigo-numerics`
and lifting the platform limits above.

## Releases (maintainers)

- **Nightly** (`.github/workflows/nightly.yml`): daily at 02:00 UTC and
  on manual dispatch (`force` rebuilds an unchanged `main`, `dry_run`
  builds without publishing). A `check` job compares `main` against the
  `nightly` tag and skips the run when they match. The same run also runs
  the long rt modes (`rt-full-move`, `rt-boot-move`, `rt-freeze-check`).
  One target, `x86_64-unknown-linux-gnu`: the `profile` job trains a PGO
  profile in trixie's container (`scripts/pgo-build.sh profile`), and
  `build`, on the `ubuntu-24.04` runner, builds with it (`scripts/pgo-build.sh
  use`, `ROBIGO_RELEASE` set to `nightly-YYYY-MM-DD-<sha>`), fetches GNU R
  4.6.2's sources (`scripts/r-src.sh`), makes the tarball with
  `scripts/dist.sh` (the tree built by the binary, `scripts/rt-home-db.sh
  --robigo-rt`; the staged prefix smoke-tested) and tests it with
  `scripts/dist-test.py` before uploading it. The `release` job tags
  `nightly-YYYY-MM-DD`, force-moves the rolling `nightly` tag, and
  recreates the rolling prerelease with the tarball plus `SHA256SUMS.txt`.
- **crates.io** (`.github/workflows/publish.yml`): on tags `crates-v*`
  or manual dispatch (dry run by default). Publishes `robigo-syntax` and
  `robigo-numerics`. Needs a `CARGO_REGISTRY_TOKEN` repository secret with
  publish rights.
- **Versioned releases**: tag the commit, update `[workspace.package]
  version`, and create the GitHub release from the nightly tarballs of
  that commit (re-run nightly with `force`, or build the same matrix
  by hand). Keep the release a prerelease while the version is `0.x`.

## What remains (G6)

1. **Packages from the tarball alone** (done: `docs/ledger/g6/2026-12-08-tarball-install.md`).
   Left from it: `R CMD LINK` and `javareconf` (not implemented, with an
   error saying so) and `R CMD BATCH` (robigo has no `--save`). The
   nightly's tarball ships `grDevices/libs/cairo.so`: on a machine without
   libcairo robigo still starts and `png()` warns "failed to load cairo
   DLL" without opening a device, as GNU R does (the ledger's measurement).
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
5. **crates.io.** Decide which G3 crates have a public API, publish
   `robigo-collate-data` so `robigo-text` can follow, then lift
   `publish = false` in dependency order (`robigo-heap-derive`,
   `robigo-heap`, `robigo-rtcore`, `robigo-rtbuiltins`, `robigo-rt`,
   `robigo-rtapi`, `robigo-cli`) and extend `publish.yml`'s list.
6. **Start image.** A snapshot of the whole session at the end of a
   deterministic start, mapped at a fixed address and keyed by the
   start's recorded inputs. It removes an estimated 90–98% of a start's
   instructions; the lazy-load fetch alone is 23–39%
   (`docs/namespace-snapshot.md`, #1210).
