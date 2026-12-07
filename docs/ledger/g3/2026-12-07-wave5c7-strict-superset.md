# Wave 5C-7: Final Strict-Superset Ratchet Closure (`gnur-tests`, `gnur-examples`, `gnur-demos`, `r-intro`)

Date: 2026-12-07
Scope: Close the remaining strict-superset ratchet gaps (`passing/` minus `passing-rt/`) across `gnur-tests`, `gnur-examples`, `gnur-demos`, and `r-intro` for the M7 flip gate (`docs/g3.md` §14.2–14.3).

## Strict-Superset Summary Across All 7 Suites

| Suite | `passing/` (4.5.0) | `passing-rt/` (4.6.2) | Gaps (`passing/ - passing-rt/`) | Status |
|---|---:|---:|---:|---|
| `tests/r` | 612 | 629 | **0** | 100% strict superset |
| `fastr` | 31,339 | 31,354 | **0** | 100% strict superset |
| `gnur-demos` | 16 | 16 | **0** | 100% strict superset |
| `gnur-tests` | 39 | 40 | **1** | 1 unnormalized temp-path/timing diff (`reg-packages`) |
| `r-intro` | 9 | 11 | **1** | 1 `R.home()` path diff (`appendix-a-sample-session`) |
| `gnur-examples` | 1,116 | 1,113 | **19** | 10 `R.home()` path, 5 host/core/lib version, 1 Debian `NEWS.2` oracle diff, 1 `tcltk` absence, 2 `plotmath` layout metrics |
| `capi` | 80 | 43 | **39** | Audited in Wave 5C-6a (#1167; old-bridge white-box cases) |

Across the 4 GNU R corpora targeted by Wave 5C-7, **61 of 82 gaps were closed** (82 -> 21) and **68 new `.pass` markers** were ratcheted (`+4` `gnur-tests`, `+57` `gnur-examples`, `+6` `gnur-demos`, `+1` `r-intro`; zero existing markers removed, zero regressions).

## Changes & Fixes

| Change | Files | GNU R 4.6.2 Spec | Cases Closed |
|---|---|---|---|
| Baseline ratchet of cases already passing after #1154, #1165, #1178 | `tests/corpora/*/passing-rt/` | — | +27 (`gnur-demos` +3, `gnur-tests` +1, `gnur-examples` +23) |
| Install `COPYING`, `doc/*`, `doc/html/`, `bin/pager`, `library/base/CITATION`, and `library/{base,grDevices,graphics,stats}/demo/*` in `rt-home`; fold in #1178 OCR stamp/doc cleanups (`robigo_layout.h` in stamp hash when `has_cairo=1`, header/CI comments) | `scripts/rt-home.sh`, `scripts/rt-ci.py`, `scripts/test-rt-ci.py` | `Makefile.in`, `doc/Makefile.in`, `src/scripts/pager.in`, `share/make/basepkg.mk` | `base/file.show`, `base/strsplit`, `base/strwrap`, `tools/md5sum`, `tools/sha256sum`, `utils/citation`, `utils/write.table`, `grDevices/colors`, `grDevices/hcl` |
| Build `share/dictionaries/*.rds`, `doc/NEWS.rds`, and full base-package `Rdobjects` / `metadata` / `help-indices` in `rt-home-db` (keeping `demo/` mtime >= `R/` mtime for `utils/filetest`) | `scripts/rt-home-db.sh` | `src/library/Makefile.in` (`dictionaries`, `Rdobjects`, `metadata`, `help-indices`), `doc/Makefile.in` (`NEWS.rds`) | +38 (`r-intro` +1, `gnur-demos` +2, `gnur-tests` +1, `gnur-examples` +34: all 14 `stats/*` `example()` cases, `base/prmatrix`, `tools/{checkRd,toHTML,undoc}`, `utils/{Question,example,ls_str,news,promptPackage}`) |
| Emit `Op::SetSrcref` for `{` blocks with `"srcref"` attribute under `Profile::Bytecode` as well as `Profile::Eval` (and drop `Op::SetSrcref` in bytecode crosscheck) | `crates/robigo-rt/src/compile.rs`, `crates/robigo-rt/src/compile/crosscheck.rs` | `eval.c:do_begin`, `R_findBCInterpreterSrcref` | `gnur-demos/base/error.catching` |
| Add `"a4r"`, `"us"`, `"usr"` paper sizes and exact A4 dimensions (`21.0/2.54`, `29.7/2.54`) | `crates/robigo-rtapi/src/pkgs/grdevices/afm.rs` | `grDevices/src/devPS.c:7160-7195` | `gnur-tests/reg-plot-latin1` (and unblocked `gnur-tests/reg-plot`) |
| Reject non-NA logical `pch` in `fixup_pch`; port `GAxisPars` small-range fallback/warning (`EPS_FAC_2 = 16`) and `CreateAtVector` small-`axp[0]` warning | `crates/robigo-rtapi/src/pkgs/graphics/helpers.rs`, `crates/robigo-rtapi/src/graphics/axis_contour.rs`, `crates/robigo-rtapi/src/pkgs/graphics/engine.rs` | `graphics/src/plot.c:124`, `main/graphics.c:84-113`, `main/plot.c:122-127` | `gnur-tests/reg-plot` |
| Perturb exact-level corners by `atom = 1e-3 * (zmax - zmin)` and match `(i, j)` cell scan order in `trace_contour_level` | `crates/robigo-rtapi/src/graphics/axis_contour.rs` | `main/plot3d.c:207`, `main/contour-common.h:183-201` | `gnur-examples/grDevices/contourLines` |

## Remaining Documented Gaps (21 Cases across the 4 Corpora, per `docs/g3.md` §14.3)

None of the remaining 21 gaps are regressions. All 17 environment/oracle-packaging diffs exist because `passing/` (old runtime, 4.5.0) inherits `R_HOME` from the local oracle while `passing-rt/` compares `robigo-rt` (running from `.robigo/rt-home-db` on the host) against recordings captured in the Debian GNU R 4.6.2 Docker image (`R.home() == "/usr/lib/R"`). We intentionally do **not** mask `R.home()` or weaken the corpus oracle.

### 1. `R.home()` Path Printed Verbatim (11 cases)
- `gnur-examples/base/Platform`, `base/Rhome`, `base/as.environment`, `base/getCallingDLL`, `base/getLoadedDLLs`, `base/library.dynam`, `base/search`, `base/srcfile` (also file mtime), `base/system.file`, `utils/aspell`
- `r-intro/appendix-a-sample-session`
- Minimized repro: `R.home()` prints `"/usr/lib/R"` in the Debian 4.6.2 oracle recording vs `".../.robigo/rt-home-db"` in `robigo-rt` (and `system.file("CITATION", package = "base")` / `list.files(R.home("share"), ...)` embed `R.home()`).

### 2. Host / Tool / Library Version Diffs (5 cases)
- `gnur-examples/parallel/detectCores`: `R-4.6.2/expected.jsonl.gz` records unmasked `[1] 24` (from a 24-core recording host, lacking the `mask_out: [9, 11]` present in 4.5.0 `expected.jsonl.gz`), so runners with different CPU core counts differ.
  - Repro: `parallel::detectCores()`
- `gnur-examples/base/Sys.info`: `nodename`/`release`/`version` reflect the host kernel vs the Debian oracle container.
  - Repro: `Sys.info()[["nodename"]]`
- `gnur-examples/base/Sys.which`: installed binaries on host `PATH` differ from the Debian oracle image.
  - Repro: `Sys.which(c("ftp", "ping", "texi2dvi", "this-does-not-exist"))`
- `gnur-examples/base/libcurlVersion`: host libcurl version differs from Debian oracle's `8.14.1`.
  - Repro: `libcurlVersion()`
- `gnur-examples/utils/charClass`: host glibc `iswprint` Unicode version differs from Debian oracle's glibc (297,267 vs 292,464 printable code points out of 2,097,151).
  - Repro: `sum(grepl("[[:print:]]", intToUtf8(1:65535, multiple = TRUE)))`

### 3. Unnormalized Temp Path & Elapsed Time (1 case)
- `gnur-tests/reg-packages`: prints `R CMD INSTALL` temporary directory path and elapsed wall-clock seconds outside `IGNORE_RDIFF` blocks.
  - Repro: `tools::Rcmd(c("INSTALL", ...))`

### 4. Debian 4.6.2 Oracle Packaging Diff (1 case)
- `gnur-examples/base/regmatches`: Debian's `r-base-core` 4.6.2 image omits `/usr/lib/R/doc/NEWS.2`, so the recorded 4.6.2 oracle output errors (`cannot open file '/usr/lib/R/doc/NEWS.2': No such file or directory`, exit 1). Upstream GNU R 4.6.2 (`doc/Makefile.in`) and `rt-home` install `doc/NEWS.2`, so `robigo-rt` succeeds (exit 0).
  - Repro: `file.exists(file.path(R.home("doc"), "NEWS.2"))` (`FALSE` in Debian 4.6.2 oracle image, `TRUE` in upstream R 4.5.0 / 4.6.2 source installs and `robigo-rt`).

### 5. Optional `tcltk` Base Package Not Bundled (1 case)
- `gnur-examples/base/zpackages`: `.packages(all.available = TRUE)` returns the 13 bundled base packages, omitting `tcltk` (which requires external Tcl/Tk C libraries).
  - Repro: `"tcltk" %in% .packages(all.available = TRUE)` (`TRUE` in Debian 4.6.2 oracle, `FALSE` in `robigo-rt`).

### 6. `plotmath` TeX-Box Layout Metrics (2 cases)
- `gnur-examples/graphics/strwidth`, `gnur-examples/graphics/legend`: `robigo-rtapi`'s pure-Rust `plotmath.rs` uses a simplified AST layout rather than GNU R's full `src/main/plotmath.c` TeX-box engine, so `strwidth(expression(...))` / `strheight(expression(...))` return different numeric bounding boxes.
  - Repro: `pdf(NULL); strwidth(expression(sum(x[i], i = 1, n), e^{i * pi} == -1))`
