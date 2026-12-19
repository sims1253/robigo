# G6 A: packages from the release tarball, and the nightly publishing again

Track A of `g6-distribution` (#285 item 1). Branch `feat/g6-tarball-install`,
base `main` at a1652ca9b.

## Goal

A fresh x86-64 Linux machine with a C/C++ toolchain and no GNU R unpacks
the release tarball anywhere, and `install.packages()` / `R CMD INSTALL`
of source CRAN packages with compiled code work. The nightly publishes
that tarball again (since the M7 flip it published nothing).

## What changed

- **One staging module.** `scripts/dist.sh [--tree DIR] BIN OUT.tar.gz`
  stages the prefix (`bin/robigo`, `bin/R` and `bin/Rscript` as links to
  it, `lib/robigo`, `lib/robigo-cache`, README, LICENSE), smoke-tests it
  with an empty environment and packs it. The nightly and CI's `cran` job
  call it; `--tree` takes a tree already built by BIN (checked by its
  stamp), so the `cran` job builds nothing again.
- **The front end is the binary, the tools are GNU R's.** `cli.rs` picks
  its front end by the name it runs as: `R` and now `Rscript` too, so the
  prefix's front ends are links, and the binary finds `lib/robigo` from
  its own (resolved) path: relocatable without a script. Run as `R` it does
  what GNU R's `R` script does itself (`r_sh_args`: `RHOME`,
  `--print-home`, `CMD` where the script's loop meets them; the options
  before `CMD` set the tool's environment, `r_cmd`), and its `--help` is
  the script's usage. `CMD` runs R_HOME's `bin/Rcmd` after `etc/ldpaths`,
  as the script does. R_HOME's `bin/` holds GNU R 4.6.2's own scripts,
  installed as `src/scripts/Makefile.in` installs them: `Rcmd`,
  `INSTALL`, `REMOVE`, `SHLIB`, `config`, `build`, `check`, `BATCH`,
  `COMPILE`, `Rdconv`, `Rd2pdf`, `Rdiff`, `Rprof`, `Stangle`, `Sweave`,
  `rtags`, `mkinstalldirs`. The port is the scripts themselves: nothing of
  `R CMD` is reimplemented. `LINK` and `javareconf` are robigo stubs that
  say they are not implemented. The old heredoc wrapper (INSTALL, SHLIB,
  config only, with its own `config`) is gone; `R_HOME/bin/R` and
  `bin/Rscript` are now one launcher template (`scripts/rhome/launcher.in`).
- **Makeconf describes the installing machine.** `etc/Makeconf` is GNU R's
  `etc/Makeconf.in` run through `scripts/rhome/configure.py` (a
  config.status: every `@VAR@` from `scripts/rhome/Makeconf.vars`, a
  missing or unused value an error) instead of a hand-written file. The
  toolchain's variables are `$(call robigo_probe,VAR)`: `make` runs
  `R_HOME/bin/robigo-probe VAR` once per make, only for the variables it
  expands, and the probe ports configure's tests (C23/C17/C90/C99, C++17
  to C++26, OpenMP, FLIBS; BLAS and LAPACK from pkg-config, else
  `-lblas`/`-llapack`). `CC`, `CXX`, `FC` in the environment are used as
  configure uses them; `etc/Makevars.site` and `~/.R/Makevars` override as
  in GNU R. A missing tool is still named, so only a package that needs it
  fails, with the compiler's own error; `FLIBS` is empty without Fortran.
  `LIBR` stays empty (no libR): `R CMD config --ldflags` says GNU R's "R
  was not built as a library".
- **Tests.** `scripts/dist-test.py TARBALL` (docs/verification.md, The
  release tarball) and `scripts/test-dist.py` (lint job).
- **CI.** The nightly builds x86-64 and aarch64 Linux (`profile` and
  `build`, neither failing fast; aarch64 since the rebase onto #1302,
  G5's aarch64 port, with configure's per-CPU Makeconf values in
  `scripts/rhome/Makeconf.<host_cpu>.vars`), runs
  `scripts/dist.sh` and `scripts/dist-test.py` on the tarball before
  uploading it; its release notes describe the G3 tarball. The `cran` job
  runs dist.sh + dist-test.py on the PR's binary and tree.
  `scripts/pkglib.py` hashes `scripts/rhome` into robigo's library key.
- Stale text fixed: `publish.yml`'s header, `scripts/pgo-build.sh`'s
  header (no GNU R library is needed to train), the README's Install,
  `docs/distribution.md` (status, platforms, layout, Installing packages,
  releases, what remains).

## Measurements

All on a Colab VM (Ubuntu 24.04, 2 cores, gcc 13, GNU R 4.6.2 also
installed, which the test keeps off PATH), binary `cargo build --release
-p robigo-cli` at this branch.

- **`scripts/dist.sh`** (tree built from scratch by `rt-home-db.sh`, smoke
  tests, pack): 4 min 54 s. **`scripts/dist-test.py`**: 53 s, all 15
  checks pass: PATH's `R`/`Rscript` are the prefix's; `R RHOME`;
  `Rscript -e` (`R.home()` = `R_HOME` = the unpacked `lib/robigo`);
  `R CMD config CC` (`gcc -std=gnu2x`: gcc 13 has no `gnu23`, configure's
  C23 test takes `gnu2x`), `CXX` (`g++ -std=gnu++20`), `--ldflags` and
  `--cppflags` ("R was not built as a library", status 0, as GNU R built
  without `--enable-R-shlib`), `BLAS_LIBS` (`-L…/openblas-pthread -lblas`
  from pkg-config), `NOSUCH` (config's own error); `R CMD LINK` (says not
  implemented); `R CMD INSTALL digest` (C) and `digest::digest("a")`;
  `install.packages("cachem")` from a local repository, which installs
  `rlang` (C) and `fastmap` (C++) first, then `library()` of each and calls
  into all three `.so`s, `Built: R 4.6.2;`; `R CMD REMOVE`.
- **A fresh machine.** The same tarball and test in a Debian trixie
  minbase chroot with gcc 14, g++, make and python3 only: no R, no
  gfortran, no pkg-config, no BLAS, no Cairo; `env -i PATH=/usr/bin:/bin`.
  All 15 checks pass (`BLAS_LIBS` falls back to `-lblas`; no package
  of the test links it).
- **The first run failed** three checks, which the fix in this branch
  addresses: install.R `setwd()`s into `R_HOME/bin/exec` to glob
  sub-architectures, and the old wrapper's empty `bin/exec` had not been
  carried over; and install.R warned "R include directory is empty"
  because the tree's `include/` had no `R.h` (GNU R's headers were only
  under `include/gnur/`, a warning the `cran` job has always printed).
  `include/` is now GNU R's header set with robigo's over it.
- **Cairo.** A tree built with libcairo2-dev and libpango1.0-dev (plus
  png, jpeg and tiff) has `grDevices/libs/cairo.so`. That tarball in the
  trixie chroot, which has no libcairo (nor libpng): robigo starts;
  `capabilities()` says `cairo`, `png`, `jpeg` and `tiff` are TRUE (GNU R's
  are compile-time constants, `HAVE_WORKING_CAIRO`); `bitmapType` is
  `"cairo"`; `cairoVersion()` is `""` with the warning "unable to load
  shared object '…/cairo.so': libpng16.so.16: cannot open shared object
  file"; `png(f, type = "cairo")`, `png(f)` and `svg()` each warn "failed
  to load cairo DLL", return NULL and open no device (`dev.cur()` is the
  null device), and the session goes on to exit 0. That is GNU R's
  `devCairo.c` (`Load_Rcairo_Dll` caches the failure: one load warning,
  then "failed to load cairo DLL" per call). On the VM with libcairo,
  `png(type = "cairo"); plot(1); dev.off()` writes a PNG. So the nightly
  ships `cairo.so`: its `build` job installs the Cairo/Pango/png/jpeg/tiff
  dev packages, and a step fails the build if the tarball lacks it.
- **The nightly's dry run** of 91b7186c5 (run 48220691967): `build`
  passed, with dist-test's 15 checks and the `cairo.so` step.

## Review: prefixes with spaces, and the probe against configure

**R1: a prefix with a space. Decision (b): R runs there, installing
stops at once.** Measured on the VM with 91b7186c5's tarball and all of
dist-test.py:

- Unpacked under `/root/with space/` (HOME, TMPDIR and the libraries
  there too): 11 of 15 checks fail. `Rscript` itself stops with "Fatal
  error: 'R_TempDir' contains space", which is GNU R's (`InitTempDir`:
  GNU R refuses such a TMPDIR as well). One check failed only because the
  test split `command -v`'s output on blanks.
- The prefix alone under a space (HOME and TMPDIR without): `R`,
  `Rscript`, `library(stats)` and `R CMD Rdconv` work. `R CMD config CC`
  prints `make: /root/sp: No such file or directory` five times, then
  `config: 274: .: cannot open /root/sp`. `R CMD INSTALL digest` and
  `R CMD SHLIB` fail in make itself: `etc/Makeconf:21: ace/…/share/make/vars.mk:
  No such file or directory`. Line 21 is GNU R's `include
  $(R_SHARE_DIR)/make/vars.mk`, and GNU make splits an `include` (and a
  target) at blanks with no quoting that helps. So quoting the installed
  copies of `config`, `INSTALL` or `SHLIB` cannot fix it: every
  `Makeconf` and `share/make/*.mk` would have to change, and GNU R's own
  configure refuses such a prefix. Option (a) is out.
- So `R CMD INSTALL`, `SHLIB`, `COMPILE`, `config`, `check` and `build`
  stop before running anything when R_HOME has a blank, with one line:
  `robigo: R_HOME '<path>' contains spaces; 'R CMD INSTALL' and installing
  packages need a prefix without them`, status 1 (`MAKE_TOOLS` and
  `needs_make_without_spaces` in `crates/robigo-rtapi/src/cli.rs`, its
  unit test). `install.packages()` runs `R CMD INSTALL` once per package,
  so it prints that line for each one, then its usual warning ("had
  non-zero exit status"). It runs no make, and nothing is installed. Tools that
  need no make (`REMOVE`, `Rdconv`, `Rd2pdf`, `Rprof`, `Rdiff`,
  `Stangle`, `Sweave`, `BATCH`) still run. docs/distribution.md (Install)
  and the nightly's release notes state the limit.
- A symlinked prefix (`--work` through a link): all 15 checks pass. A
  read-only prefix (`chmod -R a-w`, as a non-root user): R, Rscript,
  `R CMD config` and `R CMD INSTALL` of digest into a library elsewhere
  pass. Nothing writes into R_HOME.
- dist-test.py now checks all three (its section 5): the prefix unpacked
  again behind a link, read-only (skipped as root, whom permissions do not
  stop), and under `with space/` (R RHOME, Rscript, loading the digest
  installed by the first prefix, the six tools' exact error,
  `install.packages()` stops without running make). On the VM at this
  head: 31 checks as root (read-only skipped), 33 as user `tester`, all
  pass. In the Debian trixie minbase chroot (gcc 14, g++, make, python3;
  `/proc` bind-mounted, as Colab's container cannot mount a new one):
  31 as root, 33 as uid 1500, all pass.

**R2: the C++23 test, and the rest of the probe against configure.**
GNU R's `m4/cxx.m4` accepts C++23 for any `__cplusplus` above 202002L
and C++26 above 202302L. GCC 12-13 say 202100L under `-std=gnu++23`. The
probe asked for 202302L. On the VM (gcc 13.3, g++-12 12.4, clang 18.1),
`R CMD config CXX23` from 91b7186c5's tarball: g++ and g++-12 empty,
clang++ `clang++`. At this head: `g++`/`-std=gnu++23`, `g++-12`/`-std=gnu++23`,
`clang++`/`-std=gnu++23` (and `CXX26` `clang++ -std=gnu++26`), as GNU R
4.6.2 configured on the same VM (`CXX23=x86_64-linux-gnu-g++`,
`CXX23STD=-std=gnu++23`, `CXX26` empty). Each probe compared with its
source, and what changed:

| what | configure (R 4.6.2) | the probe before | now |
|---|---|---|---|
| C++17/20 `__cplusplus` | ≥ 201703L and < 202002L; ≥ 202002L and < 202302L | ≥ only, no upper bound | configure's |
| C++23/26 `__cplusplus` | > 202002L; > 202302L | ≥ 202302L; ≥ 202400L | configure's |
| C++ test program | the version test, then cxx.m4's C++11, 14 and 17 feature bodies, compiled (`AC_COMPILE_IFELSE`) | the version test only, linked and run | configure's text (`scripts/rhome/cxx-features.cc`, installed as `share/robigo/cxx-features.cc`), compiled with `-c`; test-dist.py compares it with `configure`'s conftest byte for byte |
| C++ switches | `-std=gnu++NN`, `-std=gnu++ALT` (1z, 2a, 2b, 2), then `-std=c++`, `+std=c++`, `-std:c++` for each, then none (the switch then is the last tried) | `-std=gnu++NN` only, written into Makeconf | configure's order; `CXXnnSTD` is probed (`$(call robigo_probe,CXX23STD)`) |
| C++ cascade | `CXX20` defaults to `CXX17`, 23 to 20, 26 to 23: no C++17, no C++20 | each standard alone | configure's |
| C17 | the version test plus the rmumps `bool` enum and survival's K&R `addup` | the version test and `e()` only (looser) | configure's program |
| C23, C90, C99 | `R_C23`, `R_C90`, `R_C99` | the same | unchanged |
| CC/CXX as given | `CC_SUB` drops the first `-std=` (`sed 's/-std=[^ ]*//'`; for C++ ` *-std=`); without C23, `CC` is as given | every `-std=` and its blanks; without C23 the stripped one | configure's |
| OpenMP | no flag first ("none needed"), then `-xopenmp -fiopenmp -fopenmp -qopenmp -openmp -mp -omp -qsmp=omp -homp -fopenmp=libomp -Popenmp --openmp`; autoconf 2.72's programs; Fortran's only if C has one; C++'s with `CXX CXXSTD` | `-fopenmp` only; C++ with `-std=gnu++20/17` | configure's (the tests run in the probe's own directory: `-openmp` writes `penmp`) |
| `C/CXX/F_VISIBILITY` | `R_GCC4_VISIBILITY`: `-fvisibility=hidden` if the C compiler hides a symbol in `-S` output and the compiler accepts the flag; not icc/icpc/ifort | fixed `-fvisibility=hidden` | probed |
| `-fpic`/`-fPIC` | `-fPIC` for GCC on aarch64, alpha, sparc, ppc64, s390, else `-fpic` | `-fpic` (Makeconf.vars) | configure's, by `uname -m` where the tree is built (`Makeconf.<host_cpu>.vars`): `-fpic` on x86-64, `-fPIC` on aarch64; `SAFE_FFLAGS`' SSE2 flags on x86-64 only (rebase onto #1302) |
| FLIBS | `AC_F77_LIBRARY_LDFLAGS` | gfortran's `-lgfortran -lm [-lquadmath]` | unchanged (VM: same as GNU R's `-lgfortran -lm -lquadmath`); other compilers are the follow-up below |
| BLAS/LAPACK | `--with-blas`: `$BLAS_LIBS`, then openblas, blis, atlas, `-lblas`… (default: R's own Rblas) | pkg-config's `blas`/`lapack`, else `-lblas`/`-llapack` | unchanged: robigo ships no Rblas, so this is robigo's choice and docs/distribution.md says so |

On the VM, robigo's values now equal GNU R's Makeconf there for `CC`,
`CC17`, `CC23`, `CC90`, `CC99`, `CXX`, `CXX17STD`, `CXX20STD`, `CXX23`,
`CXX23STD`, `CXX26`, `SHLIB_OPENMP_CFLAGS`/`CXXFLAGS`/`FFLAGS`
(`-fopenmp`), `C/CXX/F_VISIBILITY`, `CPICFLAGS`, `CXXPICFLAGS`, `FLIBS`
(GNU R's compiler is named `x86_64-linux-gnu-gcc`). Cost: `R CMD config
CXX23` takes 0.23 s against 0.06 s for the old `CXX20` (three compiles of
the feature program). test-dist.py fakes C++ compilers that report a
chosen `__cplusplus` per switch (202100L, 202101L, 202302L for C++23;
202400L for C++26; C++20's value is not C++23, nor a C++20 compiler
C++17's; the `2b` and `c++17` spellings; only the default). It fails
on the old predicate.

## Review: the front-end script's argument loop

A review compared `R`'s argument handling (crates/robigo-rtapi/src/cli.rs,
`r_sh_args`) with GNU R's script (`src/scripts/R.sh.in`, the argument loop,
lines 131-253). The changes:

- **Options that take a value.** `-g|--gui`, `-d|--debugger`, `--arch`,
  `-e` and `-f` take the next word when `echo ${2} | ${SED} 's/^-.*//'`
  leaves something, else `error` (R.sh.in:145-211). Before this, only
  `--arch` was refused, so `R -d --vanilla CMD config CC` ran CMD, and
  `r_cmd`'s own loop skipped `--vanilla` as `-d`'s value. Now one function,
  `r_sh_args`, classifies the words and collects what the options export,
  and `r_cmd` applies that. robigo's own front end (not the script) uses
  the same loop for its start-up options before its FILE, `-e` or `-f`,
  errors included; its `-e` and `-f` stay `run`'s.
- **`--arch`** is checked in the loop for sessions too, by concatenation
  (`test -d ${R_HOME}/etc${R_ARCH}`, R.sh.in:173-192): `--arch=/tmp` is
  refused, and `--arch=` is `R_ARCH=/`. R does not get the option, and the
  session gets the exported R_ARCH (R.sh.in:253). robigo has one
  architecture: a sub-architecture whose `etc/NAME` exists only sets R_ARCH.
- **`SED`** is an inherited SED, else `sed` on PATH (configure's `/bin/sed`
  is not on every machine, e.g. NixOS). It is exported for sessions as well
  as for `CMD`, as the script does.
- **scripts/dist.sh**: `--tree DIR/` loses its trailing slashes; a failed
  `tar` leaves no `OUT.tmp`; a failing smoke test prints the command, its
  exit status and its stderr (tests in scripts/test-dist.py, `DistShTest`).

The same command lines on a Colab VM (Ubuntu 24.04), against GNU R 4.6.2's
`R` and the tarball's `bin/R`. Every line has the same output and exit
status, except the last two, where configure's values differ:

```
$ R -d --vanilla CMD config CC        ERROR: option '-d' requires an argument          [exit 1]
$ R -d                                ERROR: option '-d' requires an argument          [exit 1]
$ R --debugger                        ERROR: option '--debugger' requires an argument  [exit 1]
$ R -g                                ERROR: option '-g' requires an argument          [exit 1]
$ R --gui -x                          ERROR: option '--gui' requires an argument       [exit 1]
$ R -e                                ERROR: option '-e' requires a non-empty argument [exit 1]
$ R -e -1                             ERROR: option '-e' requires a non-empty argument [exit 1]
$ R -f                                ERROR: option '-f' requires a filename argument  [exit 1]
$ R -f --vanilla CMD config CC        ERROR: option '-f' requires a filename argument  [exit 1]
$ R --arch                            ERROR: option '--arch' requires an argument      [exit 1]
$ R --arch foo -e 1                   ERROR: sub-architecture 'foo' is not installed   [exit 1]
$ R --arch=foo -e 1                   ERROR: sub-architecture 'foo' is not installed   [exit 1]
$ R --arch=/tmp -e 1                  ERROR: sub-architecture '/tmp' is not installed  [exit 1]
$ R --arch= --vanilla -s -e "cat(Sys.getenv('R_ARCH'), '\n')"     "/ "             [exit 0]
$ R -g Tk --vanilla CMD config CC     GNU R: x86_64-linux-gnu-gcc -std=gnu2x; robigo: gcc -std=gnu2x
$ R --vanilla -s -e "cat(Sys.getenv(c('SED', 'R_ARCH')), '\n')"  GNU R: "/bin/sed  "; robigo: "sed  "
```

The robigo front end: `robigo -d --vanilla CMD config CC` and
`robigo --arch foo -e 1` give the script's errors (exit 1). `robigo -e`
gives `run`'s "-e not followed by an expression" (exit 2), as before.

Still different: the script runs R under `-d NAME`'s debugger. robigo
passes `-d NAME` on to the binary, which warns that it does not know the
option. Also, `-h`/`--help` and `--version` are read before the loop
(`opts_end_index`), so `R -d --help` prints the usage where GNU R gives
`-d`'s error.

## Left out, and follow-ups

- **`R_LIBS_USER` and `R_LIBS_SITE` are GNU R's.** The tree's
  `etc/Renviron` is GNU R's, so `R_LIBS_USER` is
  `~/R/x86_64-pc-linux-gnu-library/4.6` and `R_LIBS_SITE` includes
  `/usr/local/lib/R/site-library`: on a machine that also has GNU R 4.6,
  `install.packages()` writes to, and `library()` loads from, GNU R's
  libraries. Packages built against GNU R's libR then load into robigo.
  Proposed issue: "dist: keep robigo's user and site libraries apart from
  GNU R's", body: robigo's tree uses GNU R's `etc/Renviron`, so
  `R_LIBS_USER`/`R_LIBS_SITE` point at GNU R 4.6's libraries; a package
  built by GNU R (linked to libR, compiled against its headers) is then
  found and loaded by robigo. Decide a robigo path (e.g.
  `~/R/robigo-x86_64-linux-gnu-library/4.6`) in `scripts/rt-home.sh`'s
  Renviron, and test with dist-test.py on a machine with GNU R.
- **LAPACK is the system's.** robigo dlopens `liblapack.so.3` (robigo-rtcore's
  `lapack.rs`); GNU R ships its own `libRlapack`. The nightly's first dry run
  failed building grDevices' database ("LAPACK routines cannot be loaded",
  its `solve()`) on a runner without liblapack3; the CI image has it, so the
  `cran` job never saw this. The build job now installs it, and the docs name
  it as a runtime requirement. Issue: "dist: ship LAPACK in the tarball, or
  fall back to a bundled one", body: a machine without liblapack3 runs robigo
  until R code calls LAPACK (`solve()`, `qr()`, `eigen()`), which then fails
  with "LAPACK routines cannot be loaded"; GNU R bundles Rlapack. Build
  `libRlapack.so` from GNU R's `src/modules/lapack` into `lib/robigo/lib/` (the
  name lapack.rs already tries third) and test in dist-test.py's chroot.
- **`R CMD BATCH`** fails explicitly (robigo has no `--save`/`--restore`
  workspace saving). Issue: "rt: --save and --restore (R CMD BATCH)".
- **`R CMD LINK`, `R CMD javareconf`**: not implemented (LINK needs libR
  and libtool, javareconf a Java story); out of scope with libR.
- **Configure's other inputs.** The probe takes `CC`, `CXX` and `FC` from
  the environment, as configure does; configure's `CXX17STD` (etc.),
  `CFLAGS` and `CXXFLAGS` from the environment are not read (Makevars
  set them). The C++ tests compile without configure's `CXXFLAGS`
  (`-g -O2 -fpic`).
- **Fortran from other compilers.** `robigo-probe`'s FLIBS asks the
  Fortran compiler for gfortran's libraries; flang or ifx need configure's
  full `AC_F77_LIBRARY_LDFLAGS` port. Issue: "dist: FLIBS for non-gfortran
  compilers in robigo-probe".
- **Not exercised by the test:** `R CMD build`, `check`, `Rdconv`,
  `Rd2pdf`, `Stangle`, `Sweave` run GNU R's own scripts unchanged, but
  dist-test.py does not run them; `R CMD check` of a package is the next
  check worth adding (issue: "dist: R CMD check in dist-test.py").
- **aarch64's tarball is tested only by the nightly.** CI's `cran` job
  runs dist-test.py on x86-64; the aarch64 leg of the nightly's `build`
  runs it on `ubuntu-24.04-arm`. The tree's Renviron still names
  `R_PLATFORM` `x86_64-pc-linux-gnu` on both (`scripts/rt-home.sh`, as on
  main), so `R_LIBS_USER` on aarch64 has GNU R's x86-64 name; it goes with
  #1249's own user library.
- **No OpenMP in `etc/Makeconf` (#1306).** With the probe's
  `SHLIB_OPENMP_CFLAGS = -fopenmp`, data.table built with OpenMP and its
  test run died with SIGSEGV in CI's `cran` job (run 50417410181). Reproduced
  in CI's `packages` image with `ROBIGO_NATIVE_TRACE`: the fault is at
  address 0x38 in a libgomp worker thread, at data.table's `forder.c:309`
  (`s==NA_STRING` in `range_str`'s `omp parallel for`). `NA_STRING` is
  `robigo_cg->R_NaString`, the eighth field of the C API's per-isolate
  block, reached through a thread-local that is NULL on a libgomp thread.
  The three `SHLIB_OPENMP_*` are empty, as main's Makeconf had them (none),
  so packages build serial; the probe's port of `R_OPENMP` stays for when
  #1306 is fixed.
- **The probe gets the environment's compilers (s2).** CI's
  `package-gate` had s2 fail (and so sf, 20 ggplot2 blocks and jsonlite's
  toJSON-sf). R CMD INSTALL runs a package's configure with `CXX='g++
  -std=gnu++20'` and the rest of `R CMD config`'s values in the environment
  (tools' install.R). GNU make 4.4 exports a variable that came from the
  environment with the makefile's value, to `$(shell)` too, so the probe
  saw Makeconf's own `CXX` (made of `CXX20`, the probe's answer) and not the
  compiler it was given: `R CMD config CXX17` was empty there, s2's
  `build_absl.sh` exported `CXX=" "`, and cmake stopped with "Could not find
  compiler set in environment variable CXX". `Makeconf.head.mk` takes the
  environment's `CC`, `CXX` and `FC` before Makeconf defines its own and puts
  them on each probe's command line. Reproduced and checked in CI's
  `packages` image (`CXX17 plain=[g++] withenv=[]` before).
