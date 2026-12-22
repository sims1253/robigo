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
- **Nightly binaries** for Linux (`x86_64`, `aarch64`), macOS
  (`aarch64`, `x86_64`), and Windows (`x86_64`, `.zip`, `#1323`) on the
  rolling `nightly` GitHub release (built daily from `main` when it
  moved): an install prefix with that tree and `bin/R`/`bin/Rscript`
  (or `.exe` on Windows) front ends, from which `install.packages()` and
  `R CMD INSTALL` build source packages with compiled code on a machine
  with a C/C++ toolchain and no GNU R. Each nightly tests exactly that
  before it publishes (`scripts/dist-test.py` on Unix,
  `scripts/windows-dist-test.py` on Windows; Installing packages below).
  Linux nightlies include `grDevices/libs/cairo.so` (the nightly
  installs Cairo and Pango to build it); `png()` and `svg()` need
  libcairo and libpango on the machine that runs them, and without them
  warn "failed to load cairo DLL".
- **Windows x86-64 release archive (`#1320`, `#1323`)**: Win64 SEH naked
  stubs, `bin/R.dll`, `lib/libR.dll.a`, thin
  `bin/{robigo,R,Rscript}.exe` launchers,
  `lib/robigo/bin/{R,Rterm,Rscript,Rcmd}.exe` shims, `R_HOME` tree,
  `etc/Makeconf`, and `include/` packed into relocatable
  `robigo-x86_64-pc-windows-gnu.zip` (`scripts/windows-dist.sh
  --archive`), verified clean-machine (embedded C host + `R CMD INSTALL`
  + `install.packages()` of compiled C packages without GNU R) by
  `scripts/windows-dist-test.py` in `platforms.yml` and published in
  `nightly.yml`.
- **Embedding (`libR`, `#1232`, `#1310`, `#1316`, `#1322`, `#1324`)**:
  `robigo-libr` builds `libR.so`/`libR.dylib` as a Cargo `cdylib`
  alongside `robigo-session`, including `R_ReplDLLinit`/`R_ReplDLLdo1`,
  `R_SetParams` sizing, top-level jump recovery, and exact generated
  export allowlists (`#1316`). Unix release tarballs stage
  `lib/robigo/lib/libR.so` (Linux) and `lib/robigo/lib/libR.dylib`
  (macOS, with `@rpath/libR.dylib` install name, zero Homebrew runtime
  linkage, and a thin `@rpath/libR.dylib` `bin/robigo` launcher so
  `bin/robigo` and `-lR` packages share one runtime under Mach-O
  two-level namespaces). `etc/Makeconf` sets
  `LIBR = -L"$(R_HOME)/lib" -lR` when `libR` is staged, `R CMD config
  --ldflags` / `--cppflags` emit working embedding flags, and
  `scripts/dist-test.py` compiles and runs a real embedded C host
  against the unpacked tarball.
- **Start-time caches (`#1307`, `#1321`, `#1325`)**: bytecode
  translation caches (`.rtc`) cover every database of the `R_HOME` tree
  and installed packages at their lazy-load step (`#1307`), and Start
  Images Stages 1–4 (`#1321`) capture and map full default starts from
  the tree cache; cold-miss instruction and wall-time verification is
  recorded in `docs/ledger/g6/2026-12-22-start-image-cold-miss.md`
  (`#1325`).
- **crates.io** for the four self-contained crates below the runtime,
  `robigo-syntax`, `robigo-numerics`, `robigo-collate-data` and
  `robigo-text` (`.github/workflows/publish.yml`; gated out-of-tree on
  every push by `#1304`; `crates-v0.0.1` release acceptance in `#1325`).
- Everything else (the runtime crates, the CLI) via the nightly binary or
  a git dependency.

## Platforms

| target | nightly runner | status |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | supported; CI tests everything here |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | supported; CI's `rt-aarch64` runs the crates' tests, the conformance suite and corpora ratchets (G5 track A) |
| `aarch64-apple-darwin` | `macos-15` | supported; standalone tarball + compiled CRAN package smoke test (`platforms.yml` `macos-dist`, nightly) |
| `x86_64-apple-darwin` | `macos-15-intel` | supported; standalone tarball + compiled CRAN package smoke test (`platforms.yml` `macos-dist`, nightly) |
| `x86_64-pc-windows-gnu` | `windows-latest` | supported (`#1320`, `#1323`): relocatable `.zip` archive (`R.dll`, `libR.dll.a`, thin launchers, `R_HOME` tree) + clean-machine compiled package install & embedded C host verified in `platforms.yml` and nightly |

G3's runtime supports Linux (glibc) and macOS (Darwin) on x86-64 and
aarch64, plus Windows (`x86_64-pc-windows-gnu`, `#1320`) and WASI for
the core crates:

- `robigo-rtapi`'s machine entries (`crates/robigo-rtapi/src/entry.rs`),
  the naked stubs through which every C API export that may collect is
  entered, exist for x86-64 SysV, Win64 SEH (`x86_64-pc-windows-gnu`,
  `#1320`), and AAPCS64 (Linux and Apple) calling conventions
  (`compile_error!` on any other target).
- `robigo-rtcore`'s C library layer (`crates/robigo-rtcore/src/clib.rs`)
  supports `linux_glibc`, `apple_darwin` (macOS: `querylocale`,
  `localeconv_l`, `__mb_cur_max_l`, `pselect`, `__error`, `libiconv`,
  `Accelerate` / bundled `libRlapack.dylib`), `windows` (`#1320`), and
  `wasm_wasi`, and refuses unported targets (`compile_error!`).

`.github/workflows/nightly.yml` builds the two Linux targets (with PGO),
the two macOS targets (statically linking PCRE2 and liblzma so the macOS
tarball has zero Homebrew runtime dependencies), and the Windows x86-64
archive (`robigo-x86_64-pc-windows-gnu.zip`).
`.github/workflows/platforms.yml` runs crate tests, the `macos-dist`
standalone tarball + compiled CRAN package + embedded C host smoke test
on `macos-15` and `macos-15-intel`, and the `windows-dist` relocatable
`.zip` archive + clean-machine compiled package + embedded C host smoke
test (`scripts/windows-dist-test.py`) on `windows-latest`.

**Native packages.** On Linux the `robigo` executable itself carries
`SONAME libR.so` and exports GNU R's C API (`-rdynamic`, with
`crates/robigo-rtapi/rtapi-exports.ver` hiding Rust's mangled symbols),
and Unix release tarballs also stage `lib/robigo/lib/libR.so` (`#1324`)
for embedding hosts and `-lR` linkage. On macOS the tarball stages
`lib/robigo/lib/libR.dylib` (exporting the exact C API allowlist via
`-Wl,-exported_symbols_list`, verified by `scripts/check-exports.py`,
with `install_name` `@rpath/libR.dylib`) and links `bin/robigo` as a
thin launcher against `@rpath/libR.dylib` (`-Wl,-rpath,@executable_path/../lib/robigo/lib`)
so `bin/robigo`, `bin/R`, `bin/Rscript`, and native packages linked with
`-lR` share one runtime instance. On Windows, `bin/R.dll` exports the
Win64 C API with import library `lib/libR.dll.a` (mirrored at
`lib/robigo/lib/libR.dll.a`), and thin `.exe` launchers load `R.dll`.
Packages are compiled from source against robigo's headers (source
compatibility, not binary compatibility with GNU R's builds:
`docs/design.md` §5.6).

## Install

### Nightly binary

Download `robigo-x86_64-unknown-linux-gnu.tar.gz` (or, on aarch64,
`robigo-aarch64-unknown-linux-gnu.tar.gz`) from the
[rolling nightly release](https://github.com/sims1253/robigo/releases/tag/nightly),
which also has `SHA256SUMS.txt`:

```sh
curl -LO https://github.com/sims1253/robigo/releases/download/nightly/robigo-x86_64-unknown-linux-gnu.tar.gz
tar xzf robigo-x86_64-unknown-linux-gnu.tar.gz
./robigo-x86_64-unknown-linux-gnu/bin/robigo --version
export PATH="$PWD/robigo-x86_64-unknown-linux-gnu/bin:$PATH"   # R and Rscript
```

It needs Linux on x86-64 (or aarch64) with glibc 2.39 or newer (the build runner's,
Ubuntu 24.04), `liblzma` and `libpcre2-8` (zlib and bzip2 are built in).
`lib/robigo/lib/` carries GNU R's bundled `libRlapack.so` and `libRblas.so`
(built from GNU R's `src/modules/lapack` and `src/extra/blas` with no runtime
dependency on `libgfortran`), which robigo falls back to when no system
`liblapack.so.3` is installed (or when named by `ROBIGO_LAPACK`). Cairo and
Pango are optional for `png()`/`svg()` (without them those warn "failed to
load cairo DLL"), and, to install packages with compiled code, `make` and a C
and C++ compiler (below). The tarball is an install prefix, made by
`scripts/dist.sh BIN OUT.tar.gz`:

| path | what |
|---|---|
| `bin/robigo` | the binary |
| `bin/R`, `bin/Rscript` | links to `robigo`: run by those names it is the R and Rscript front end (`crates/robigo-rtapi/src/cli.rs`), for tools that look for them on `PATH` |
| `lib/robigo/` | its `R_HOME`: `.robigo/rt-home-db` as `scripts/rt-home-db.sh` writes it: the 13 packages' databases, `etc/` (`Renviron` with robigo's own `R_LIBS_USER` `~/R/robigo-%p-library/%v` and `R_LIBS_SITE` `/usr/local/lib/robigo/site-library:%S`, `Makeconf`, `ldpaths`), `lib/` (`libR.so`/`libR.dylib`, `libRblas.{so,dylib}`, `libRlapack.{so,dylib}`), `share/`, `include/` (GNU R's C API headers with robigo's `Rinternals.h`, `Rconfig.h`, `Rversion.h` and `robigo_capi.h` over them; GNU R's own again in `include/gnur`), `library/grDevices/libs/cairo.so` (Linux), and `bin/` with GNU R's own `R CMD` tools (`Rcmd`, `INSTALL`, `config`, ...) |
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
`scripts/rhome/configure.py` with `scripts/rhome/Makeconf.vars` (plus
`Makeconf.darwin.vars` on macOS and `Makeconf-windows.vars` +
`Makeconf-windows.tail.mk` on Windows): configure's values for the
platform (those configure sets by the CPU, `-fpic` or `-fPIC` and
`SAFE_FFLAGS`, from `Makeconf.<host_cpu>.vars` for the machine that
builds the tree, which is the archive's target), with two differences.
`LIBR` expands to `-L"$(R_HOME)/lib" -lR` whenever
`$(R_HOME)/lib/libR.{so,dylib}` (or `libR.dll.a` on Windows) is staged
(as in every release archive), so `R CMD config --ldflags` and
`--cppflags` print working embedding flags (`-L.../lib -lR`,
`-I.../include`); in a dev tree built without `libR`, `LIBR` stays empty
and `R CMD config --ldflags` reports "R was not built as a library". The
toolchain is not fixed when the archive is built (on the nightly's
runner) but found on the machine that builds the package: each such
variable is `$(call robigo_probe,VAR)`, which runs
`R_HOME/bin/robigo-probe VAR` once per `make`, only for the variables
that `make` expands. The probe ports configure's tests, their programs
and their predicates as configure has them (`m4/R.m4`'s `R_C23`,
`R_C17`, `R_C90`, `R_C99`, `R_STDCXX` and `R_GCC4_VISIBILITY`;
`m4/cxx.m4`'s C++ test bodies, whose features are
`R_HOME/share/robigo/cxx-features.cc`; `m4/openmp.m4`'s `R_OPENMP`):

| variables | on the installing machine |
|---|---|
| `CC`, `CC17`, `CC23`, `CC90`, `CC99` | `$CC`, else the first of `gcc`, `cc`, `clang`; `CC` is the C23 compiler when there is one (as configure, with `-std=gnu23` or `-std=gnu2x` if needed) |
| `CXX`, `CXX17` … `CXX26` and their `STD` | `$CXX`, else `g++`, `c++`, `clang++`, with the standards it compiles and the switch configure finds for each (`-std=gnu++NN`, then the older spelling, then `-std=c++NN`); C++23 and C++26 by `__cplusplus` above the previous standard's (GCC 12–13 say 202100L for C++23), and each only when the one before it works; `CXX` is C++20's, else C++17's |
| `FC`, `FLIBS` | `$FC`, else `gfortran`, `flang-new`, `flang`, `f95`; `FLIBS` probed via autoconf's `AC_FC_LIBRARY_LDFLAGS` / `R_PROG_FC_FLIBS` (works for `gfortran`, `flang`, `ifx`, etc.), empty without a Fortran compiler |
| `BLAS_LIBS`, `LAPACK_LIBS` | `pkg-config --libs blas` / `lapack`, else `-lblas` / `-llapack` (GNU R's external-BLAS setting: robigo has no `libRblas`) |
| `SHLIB_OPENMP_*FLAGS` | none in `etc/Makeconf` for now, so packages build serial: robigo's C API constants cannot be read from an OpenMP worker thread (#1306). The probe has configure's test for when they can: none if the compiler links an OpenMP program as it is, else the first of configure's flags that does (`-fopenmp` for GCC and Clang); Fortran's only when C has OpenMP; C++'s for `CXX` with its standard |
| `C_VISIBILITY`, `CXX_VISIBILITY`, `F_VISIBILITY` | `-fvisibility=hidden` when the C compiler has visibility attributes and the compiler accepts the flag |

A tool that is missing is still named (`gfortran`, `-lblas`), so only a
package that needs it fails, with the compiler's or the linker's own
error; `FLIBS` is empty without Fortran so that a C package that lists
`$(FLIBS)` still links. Compilers named in the environment (`CC`, `CXX`,
`FC`) are used, as configure uses them (their `-std=` dropped; the probe
is handed the environment's values, which GNU make would otherwise export
as Makeconf's own, as when INSTALL runs a configure script); flags and
everything else are overridden as in GNU R: `R_HOME/etc/Makevars.site`
(`R_MAKEVARS_SITE`) for the install, `~/.R/Makevars` (`R_MAKEVARS_USER`)
per user. `R CMD config VAR` prints what a package build would use.

**Tests.** `scripts/dist-test.py TARBALL` unpacks the Unix tarball into
a new directory and, with an environment of its own (no `R_HOME`, a new
`HOME`, and a `PATH` without any GNU R), checks the front ends (`R RHOME`,
`Rscript -e`, `R CMD config` with `--ldflags`/`--cppflags`), compiles
and runs an embedded C host against the staged `libR.{so,dylib}`
(verifying standalone evaluation and loading a freshly `R CMD INSTALL`'d
native package), runs `R CMD INSTALL` of digest (C),
`install.packages("cachem")` from a CRAN-like repository of pinned
tarballs (installing dependencies fastmap (C++) and rlang (C)),
`library()` and a call into each package's native code, and `R CMD
REMOVE`; then checks the prefix through a symbolic link and read-only
(`R CMD INSTALL` of digest into a new library), and under a directory
with a space (R and Rscript run and load digest; each make tool and
`install.packages()` stop with robigo's error). On Windows,
`scripts/windows-dist-test.py ARCHIVE.zip` unpacks
`robigo-x86_64-pc-windows-gnu.zip` into a clean directory with GNU R
stripped from `PATH` and verifies front ends (including `lib/robigo/bin`
shims), bundled LAPACK, `R CMD config --cppflags`/`--ldflags`, an
embedded C host linked against `R.dll`/`libR.dll.a`, compiled C package
installation (`R CMD INSTALL` and `install.packages(..., type="source",
repos=NULL)`), Win64 C API / SEH `longjmp`, and `R CMD REMOVE`. The
nightly runs these tests on every archive before publishing; CI's `cran`
job and `platforms.yml`'s `macos-dist` / `windows-dist` run them on
pull requests. `scripts/test-dist.py` (in the lint job) tests the
configure step, the probe on fake toolchains, `etc/Makeconf` under
`make`, and archive-layout validation. CI's `cran` job also installs
`fastmap` and `digest` and runs their tests (`docs/verification.md`,
CRAN packages with compiled code); G4's package suite installs 221
packages the same way (Top CRAN packages).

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

**In process, from C or another language (`libR.so` / `libR.dylib` / `R.dll`).**
Release archives ship `lib/robigo/lib/libR.so` (Linux),
`lib/robigo/lib/libR.dylib` (macOS), and `bin/R.dll` +
`lib/libR.dll.a` (Windows), and `scripts/libr.sh` /
`scripts/windows-dist.sh` build them locally from source: the runtime
and the C API of the executable, the same exports under the exact
generated allowlists and section order, plus GNU R's embedding API
(`Rembedded.h`, `Rinterface.h`), ported from `unix/Rembedded.c`,
`unix/system.c` and `unix/sys-std.c` (`crates/robigo-libr`). A program
starts R as it starts GNU R:

```c
#include <Rinternals.h>
#include <Rembedded.h>

int main(void)
{
    char *argv[] = {"R", "--silent", "--no-save"};
    int err;
    Rf_initEmbeddedR(3, argv);  /* R_HOME names the tree */
    SEXP call = PROTECT(lang2(install("sqrt"), ScalarReal(2)));
    SEXP v = R_tryEval(call, R_GlobalEnv, &err);
    if (!err) Rf_PrintValue(v);
    UNPROTECT(1);
    Rf_endEmbeddedR(0);
    return 0;
}
```

Build it with the tree's `R CMD config` flags:
`cc $(R CMD config --cppflags) prog.c $(R CMD config --ldflags)` (on
Linux/macOS, add `-Wl,-rpath,$(R RHOME)/lib` if `libR` is not on the
system loader path).
`Rf_initialize_R` takes GNU R's options (`--vanilla`, `--no-save`,
`--silent`, `--no-environ`, ...) and refuses the ones robigo does not
implement by name; between it and `setup_Rmainloop` the program may set
the `Rinterface.h` globals and callbacks (`R_Outputfile`, `R_Consolefile`,
`ptr_R_WriteConsole`, `ptr_R_WriteConsoleEx`, `ptr_R_ShowMessage`,
`R_SignalHandlers`, `R_CStackStart`, `R_CStackLimit`), as rpy2 does. The C
stack globals are the runtime's own process words (the executable's too):
`Rf_initialize_R` sets them as GNU R's does, the program's values take
effect before the start evaluates anything (base, the profiles, `.First`),
and from then on the session holds them, so the program reads the limit
`setup_Rmainloop` left. The session is the process's R: a SIGINT and
`R_interrupts_pending`/`R_interrupts_suspended` are its own
(`ProcessRuntime::claim`), as in the executable. `R_Interactive` is read and written where GNU R reads
it, so a later write changes `interactive()`. The callbacks are called
where GNU R calls them: `ptr_R_ShowMessage` (`R_ShowMessage`),
`ptr_R_ResetConsole`, `ptr_R_FlushConsole` and `ptr_R_ClearerrConsole`
(an error's jump to the top level, `flush.console()`, the exports),
`ptr_R_Busy` (the console loop and `browser()`), `ptr_R_ProcessEvents` and
`R_PolledEvents` (each user-interrupt poll, `process.events()`),
`ptr_R_CleanUp` (`quit()`, a halted start), `ptr_R_Suicide`
(`R_Suicide`); `ptr_R_ReadConsole` through `R_ReadConsole`. Where R code
calls them, each runs in a bounded host transition of its own
(`Cx::transition_host`), so a callback may call back into R through the C
API, and an R error it raises lands at the call, as GNU R's would. `R_DefParams` and
`R_SetParams` take GNU R's `Rstart` (sizes other than the defaults are
refused: robigo's heap reads `R_VSIZE`/`R_NSIZE`/`R_MAX_VSIZE` from the
environment). The event loop of `R_ext/eventloop.h` (`addInputHandler`,
`R_checkActivity`, `R_runHandlers`, `R_PolledEvents`) is GNU R's
`sys-std.c`, and `R_getEmbeddingDllInfo()` registers the program's own
`.Call` routines under `PACKAGE = "(embedding)"`. `R_GlobalEnv` and the
other `SEXP` globals of GNU R's `Rinternals.h` are data symbols, for
programs that read them with `dlsym`; code built against robigo's headers
reads them through `robigo_cg` instead. The session lives on the thread
that started it, until the process ends: `Rf_endEmbeddedR` runs R's exit
work (finalizers, devices, the temporary directory) and no R call may
follow it. An R error outside `R_tryEval` (or `R_ToplevelExec`) has no
handler to return to in the program, and robigo recovers via top-level
jump recovery (`#1310`). `R_ReplDLLinit` and `R_ReplDLLdo1` (`#1310`)
support step-by-step host-driven REPL loops alongside `robigo-libr`'s
Cargo `cdylib` build (`#1322`). Not implemented, and an error that says
so: `file.show()` with a `ptr_R_ShowFiles` and `edit()` with a
`ptr_R_EditFile`, and the options `--verbose`, `--encoding`,
`--min-*size`, `--max-ppsize`, `--max-connections`, `-f`, `-e`,
`--file`. `tests/embedding` holds the proof (`docs/verification.md`,
Embedding).

A package's `.so` binds the C API wherever the program put it. Under a
program linked with `-lR`, or one that loaded `libR.so` with
`RTLD_GLOBAL`, it binds to the library's exports. A program that loads
`libR.so` with `RTLD_LOCAL` (Python's extension modules, so rpy2) leaves
the C API out of the global scope, so a package must name the library
itself: built with `LIBR = -L"$(R_HOME)/lib" -lR`, as GNU R's install with
`--enable-R-shlib` does, its `DT_NEEDED libR.so` is resolved to the loaded
library. The robigo executable carries `SONAME libR.so`, so the same
package loads in it with no second runtime: the loader takes the
executable for `libR.so`.

**In process, from Rust (no stable API yet: G6).** The runtime crates are
`publish = false` and their entry points are internal: a git dependency on
`robigo-rtapi` builds, but nothing below is stable. Every front end starts
R through one function, `robigo_rtapi::boot::begin(Setup)` (`unsafe`: the
process environment is the isolate's, and it owns its thread), which
makes the isolate and runs the settings `Rf_initialize_R` leaves and
`setup_Rmainloop`'s start; the binary's `robigo_rtapi::cli::run_main`, the
in-process test sessions (`Session::start` in
`crates/robigo-rtapi/tests/common/mod.rs`) and `libR.so`'s
`setup_Rmainloop` all call it:

1. `robigo_rtapi::boot::prepare_env(home, environ)` (`unsafe`: it writes
   the process environment) with a made tree as `home`: `R_HOME` and its
   directories, then the Renviron files.
2. `robigo_rtapi::boot::begin(Setup { home, quiet, interactive, console,
   .. })`: `Ok(Begun { iso, started: Started::Ready })` means R is up.
3. Per expression: `robigo_rt::lower::parse(cx, src, out)` and
   `robigo_rt::eval(cx, expr, env, out)` inside `cx.toplevel(...)`, in a
   `cx.scope` that roots what they make (the tests' `run_in`).

Making this an API is G6's: a safe owner of `begin`'s preconditions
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
| `robigo-stdpkgs` | no (`publish = false`) | pure-Rust standard packages |
| `robigo-session` | no (`publish = false`) | typed session config, hook assembly and front-end lifecycle |
| `robigo-rtapi` | no (`publish = false`) | the C API and front end |
| `robigo-libr` | no (`publish = false`) | `libR.so` / `libR.dylib` (`cdylib`) embedding library |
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
  Five targets:
  - Linux (`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`):
    `profile` trains a PGO profile in trixie's container
    (`scripts/pgo-build.sh profile`), and `build`, on `ubuntu-24.04` or
    `ubuntu-24.04-arm`, builds `robigo` with it (`scripts/pgo-build.sh
    use`, `ROBIGO_RELEASE=nightly-YYYY-MM-DD-<sha>`) plus `robigo-libr`
    (`libR.so`), packs the tarball with `scripts/dist.sh`, and tests it
    with `scripts/dist-test.py`.
  - macOS (`aarch64-apple-darwin` on `macos-15` and `x86_64-apple-darwin`
    on `macos-15-intel`): `build-macos` builds `robigo` and `robigo-libr`
    (`libR.dylib`) statically linked against PCRE2 and liblzma, packs the
    tarball with `scripts/dist.sh` (verifying zero Homebrew linkage and
    `@rpath/libR.dylib`), and tests it with `scripts/dist-test.py`.
  - Windows (`x86_64-pc-windows-gnu` on `windows-latest`):
    `build-windows` builds and packs `robigo-x86_64-pc-windows-gnu.zip`
    with `scripts/windows-dist.sh --archive` and verifies it clean-machine
    with `scripts/windows-dist-test.py`.
  The `release` job tags `nightly-YYYY-MM-DD`, force-moves the rolling
  `nightly` tag, and recreates the rolling prerelease with all built
  archives plus `SHA256SUMS.txt`.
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

## G6 completion and post-G6 work

All G6 (`G6-distribution`, Milestone 4) release-acceptance items have
landed on `main`:

- **Standalone Unix tarballs with `libR` and package installs**
  (`#1251`, `#1311`, `#1319`, `#1324`): Linux (`x86_64`, `aarch64`) and
  macOS (`aarch64`, `x86_64`) nightlies ship standalone prefixes with
  `bin/R`/`bin/Rscript`, `R CMD` tools, staged
  `lib/robigo/lib/libR.{so,dylib}` (with working `Makeconf` `LIBR` and
  `R CMD config --ldflags`/`--cppflags`), bundled LAPACK/BLAS,
  `grDevices/libs/cairo.so` (Linux), and robigo's own
  `R_LIBS_USER`/`R_LIBS_SITE`, verified end-to-end (including an
  embedded C host and compiled CRAN packages) by `scripts/dist-test.py`.
  (`R CMD LINK` and `javareconf` remain explicitly not implemented.)
- **Windows x86-64 relocatable release archive and nightly publication**
  (`#1320`, `#1323`): Win64 SEH naked stubs, `bin/R.dll`,
  `lib/libR.dll.a`, thin `bin/{robigo,R,Rscript}.exe` launchers,
  `lib/robigo/bin/{R,Rterm,Rscript,Rcmd}.exe` shims, `R_HOME` tree,
  `etc/Makeconf`, and `include/` packed into
  `robigo-x86_64-pc-windows-gnu.zip`, verified clean-machine (embedded C
  host + `R CMD INSTALL` + `install.packages()`) by
  `scripts/windows-dist-test.py` in `platforms.yml` and published in
  `nightly.yml`.
- **Embedding (`#1232`, `#1310`, `#1316`, `#1322`, `#1324`)**:
  `robigo-libr` builds `libR.so`/`libR.dylib` as a Cargo `cdylib` over
  `robigo-session`, with `R_ReplDLLinit`/`R_ReplDLLdo1`, `R_SetParams`
  sizing, top-level jump recovery, and exact symbol export allowlists.
- **Start-time caches (`#1307`, `#1321`, `#1325`)**: bytecode
  translation caches (`.rtc`) cover every database of the tree and
  installed packages (`#1307`), Start Images Stages 1–4 (`#1321`)
  capture and map full default starts from the tree cache, and the
  cold-miss verification pass (`#1325`,
  `docs/ledger/g6/2026-12-22-start-image-cold-miss.md`) confirmed all
  three canonical starts meet the `<= +0.5%` Callgrind instruction gate
  (`NULL` `+0.473%` 15-shift mean). (`#377` cross-run native-code cache
  remains declined per `docs/code-cache.md`.)
- **crates.io publish (`#1304`, `#1325`)**: `robigo-collate-data`,
  `robigo-numerics`, `robigo-syntax`, and `robigo-text` gated
  out-of-tree on every push (`scripts/publish-crates.py check`) and
  published via `.github/workflows/publish.yml` (`crates-v0.0.1`).

**Post-G6 work:** lifting `publish = false` on the runtime crates
(`robigo-heap` through `robigo-cli`) remains separate post-G6 work once
their Rust embedding API stabilizes and `robigo-heap/build.rs`'s
checkout check distinguishes registry builds.
