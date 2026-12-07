# Wave 5C-6c: Strict-Superset Ratchet Burndown (`gnur-examples`, `gnur-tests`, `gnur-demos`, `r-intro`)

Date: 2026-12-06
Scope: 70 strict-superset ratchet gaps (`passing/` minus `passing-rt/`) across `gnur-examples` (`base`, `datasets`, `tools`, `utils`, `methods`: 56), `gnur-tests` (7), `gnur-demos` (6), and `r-intro` (1).

## Summary

- **Closed & ratcheted**: **20 / 70** cases (+17 `gnur-examples`, +3 `gnur-tests`), **0 regressions**.
- **Remaining documented gaps**: **50 / 70** cases, broken down by root cause below (none are regressions; 49 are parallel-wave packages, `rt-home` packaging/doc/help artifacts, host/environment differences, or parallel-wave graphics/grDevices work; 1 is context `srcref` attachment in `sys.call`).

## Runtime Fixes & Newly Ratcheted Cases (+20)

| Fix | Files | GNU R 4.6.2 Spec | Cases Fixed |
|---|---|---|---|
| Already passing (missing `.pass` markers; `showConnections` requires non-tty stdin) | — | — | `base/make.unique`, `base/showConnections`, `base/trace`, `utils/nsl` |
| Read `POSIXlt` components via `Vector::get` instead of `.as_slice()` so unexpanded ALTREP (`CompactIntseq`) does not panic | `crates/robigo-rtbuiltins/src/datetime.rs` | `datetime.c:do_asPOSIXct`, `do_balancePOSIXlt` | `base/ifelse`, `base/seq.Date`, `base/seq.POSIXt` (also unblocked `gnur-tests/reg-plot` past its panic) |
| Initialize `R_MissingArg` base symvalue to `R_MissingArg` so `get(E$m)` signals `getMissingError` | `crates/robigo-rtcore/src/env/mod.rs` | `names.c:mkSymMarker` (`SET_SYMVALUE(ans, ans)`) | `base/get` |
| Report enclosing call in `do_args` `findFun` errors (`None` instead of `.Internal` call) | `crates/robigo-rt/src/builtin.rs` | `builtin.c:do_args` (`findFun(s, rho)`) | `base/args` |
| Port `EncodeReal2` for `deparse(..., control = "S_compatible")` on `REALSXP` | `crates/robigo-rt/src/deparse.rs` | `deparse.c:1771-1774`, `printutils.c:EncodeReal2` | `base/dput` |
| Preserve non-names attributes (`class = "formula"`, `.Environment`) when converting `VECSXP` back to `LANGSXP` in subassignment | `crates/robigo-rtbuiltins/src/subassign.rs` | `coerce.c:VectorToPairList` (`copyMostAttrib`) | `datasets/anscombe` |
| Write REPL prompts and non-interactive echoed input to console stdout directly, bypassing `sink()` | `crates/robigo-rt/src/repl.rs` | `unix/sys-std.c:Rstd_ReadConsole` | `base/sink` |
| Implement top-level task callbacks (`R_addTaskCallback`, `R_getTaskCallbackNames`, `R_removeTaskCallback`, `Rf_callToplevelHandlers`) | `crates/robigo-rt/src/task_callbacks.rs`, `crates/robigo-rt/src/base.rs`, `crates/robigo-rtapi/src/rdynload.rs` | `main.c:Rf_addTaskCallback`, `Rf_removeTaskCallback*`, `R_getTaskCallbackNames`, `Rf_callToplevelHandlers`, `R_taskCallbackRoutine` | `base/taskCallback`, `base/taskCallbackManager`, `base/taskCallbackNames` |
| Unwrap S4 `OBJSXP` via `R_getS4DataSlot(x, ANYSXP)` in `[[` | `crates/robigo-rtbuiltins/src/subset.rs` | `subset.c:do_subset2_dflt` | `methods/refClass` |
| Preserve S4 class and S4 bit in `rep`, `rep.int`, `rep_len` (`_S4_rep_keepClass`) | `crates/robigo-rtbuiltins/src/seq.rs` | `seq.c:do_rep`, `do_rep_int`, `do_rep_len` (`#define _S4_rep_keepClass`) | `methods/cbind2` |
| Dispatch `as.vector(y, "any")` for `OBJSXP` RHS in `SubassignTypeFix` | `crates/robigo-rtbuiltins/src/subassign.rs` | `subassign.c:dispatch_asvector`, `SubassignTypeFix` | `gnur-tests/classes-methods` |
| Support `what = complex()` in `scan()` (`strtoc`) | `crates/robigo-rt/src/connections/scan.rs` | `scan.c:strtoc`, `extractItem(CPLXSXP)` | `gnur-tests/reg-IO2` |
| Implement legacy TCP socket routines (`Rsockopen`, `Rsocklisten`, `Rsockconnect`, `Rsockclose`, `Rsockread`, `Rsockwrite`) | `crates/robigo-rtapi/src/internet.rs` | `main/internet.c:Rsock*` | `gnur-tests/sockets` |

## Remaining Documented Gaps (50 Cases)

### 1. Missing Base Packages Owned by Parallel Waves (12 cases)
- **`splines` (6)**: `gnur-examples/base/Last.value`, `base/autoload`, `base/dcf`, `base/detach`, `base/prmatrix`, `base/zpackages`
  - Repro: `library("splines")` -> `Error in library("splines") : 'splines' is not a valid installed package`.
- **`stats4` (3)**: `gnur-examples/methods/RClassUtils`, `methods/showMethods`, `gnur-tests/reg-S4`
  - Repro: `require("stats4")` -> `'stats4' is not a valid installed package`.
- **`grid` (2)**: `gnur-examples/tools/buildVignettes`, `gnur-demos/grDevices/colors`
  - Repro: `require("grid")` -> `'grid' is not a valid installed package`.
- **`parallel` (1)**: `gnur-examples/utils/Question`
  - Repro: `package?parallel` -> `no documentation of type 'package' and topic 'parallel'`.

### 2. Missing `rt-home` Docs, Compiled Help Databases, Share Files, and `bin/pager` (18 cases)
`scripts/rt-home.sh` builds a minimal `R_HOME` from R 4.6.2 sources without `make install`'s `doc/`, `share/dictionaries/`, `bin/pager`, `CITATION`, or compiled `help/*.rdb` databases:
- Missing `doc/*`: `base/regmatches` (`doc/NEWS.2`), `base/strsplit` (`doc/AUTHORS`), `base/strwrap` (`doc/THANKS`), `base/file.show` (`doc/COPYRIGHTS` + `bin/pager`), `utils/news` (`doc/NEWS.rds`).
- Missing `bin/pager`: `utils/write.table` (`file.show(tf)` invokes `$R_HOME/bin/pager`).
- Missing `CITATION` / `share/dictionaries`: `utils/citation` (`base` has no `CITATION`), `utils/aspell` (`share/dictionaries/*.rds`).
- Missing compiled help / Rd / demo indices: `tools/checkRd` (`Rd_db("tools")`), `tools/md5sum` & `tools/sha256sum` (`tools::md5sum` on `R.home()` files not installed in `rt-home`), `tools/toHTML` (`demo(package = "base")` HTML table), `tools/undoc` (no installed Rd aliases), `utils/example`, `utils/ls_str` (`example(glm)`), `gnur-tests/reg-plot-latin1` (`example(text)`), `gnur-demos/graphics/image` (`example(filled.contour)`), `gnur-demos/stats/smooth` (`example(smooth, package = "stats")`).

### 3. Host / `R_HOME` Path / Environment / Library Version Diffs (16 cases)
Recordings were captured in the Debian GNU R 4.6.2 Docker image (`R.home() == "/usr/lib/R"`, fixed hostname, Debian `PATH`, libcurl 8.14.1, glibc Unicode 15.1):
- `R.home()` path printed verbatim (10): `base/Platform`, `base/Rhome`, `base/as.environment`, `base/getCallingDLL`, `base/getLoadedDLLs`, `base/library.dynam`, `base/search`, `base/srcfile` (also file mtime), `base/system.file`, `r-intro/appendix-a-sample-session`.
- Host / tool / library versions (4): `base/Sys.info` (nodename/release), `base/Sys.which` (installed host binaries), `base/libcurlVersion` (8.23.0 vs 8.14.1), `utils/charClass` (glibc `iswprint` Unicode version: 297,267 vs 292,464 printable code points out of 2,097,151).
- Unnormalized temp path / timing (2): `utils/promptPackage` (temp filename differs), `gnur-tests/reg-packages` (elapsed time and temp filename differ).

### 4. Graphics / `grDevices` Owned by Parallel Waves (3 cases)
- `gnur-tests/reg-plot`: After fixing the `datetime.rs` ALTREP panic, reaches `plotNchk(y74[1:8])` -> `Error in plotNchk(y74[1:8]) : xp[1] <= ry[1] is not TRUE` (log-axis `plot.window` / `R_pretty` small-range handling).
- `gnur-demos/graphics/Hershey`, `gnur-demos/graphics/Japanese`: `Warning in text.default(...): font family 'Hershey ' not found in PostScript font database`.

### 5. Context `srcref` Attachment in `sys.call` (1 case)
- `gnur-demos/base/error.catching`: Output matches except `str()` shows no `attr(*, "srcref")` on `message(...)` condition calls because `robigo-rt` contexts do not yet track `cptr->srcref` (`context.c:getCallWithSrcref`, noted in `crates/robigo-rtbuiltins/src/context.rs:26`).
  - Repro: `f <- function() { e <- tryCatch(message("hi"), message = identity); attributes(e$call) }; f()` -> `NULL` (GNU R returns `list(srcref = ...)` when `keep.source = TRUE`).
