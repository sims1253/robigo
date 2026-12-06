# 2026-12-06: Wave 5C-6d — Closing the Final 6 `tests/r/` Strict-Superset Ratchet Gaps on `robigo-rt`

## Summary

After PRs `#1152` and `#1154`, 6 cases remained in `tests/r/passing/` without matching markers in `tests/r/passing-rt/`. All 6 are now closed and ratcheted under `tests/r/passing-rt/`, achieving 100% strict-superset closure on `tests/r/` (`docs/g3.md` §14.3).

| Case | Root cause | Resolution |
| --- | --- | --- |
| `tests/r/capi/finalizer-key.R` | Uncompiled-header C test declares `extern SEXP R_NilValue;` directly; `robigo-rtapi` previously exposed `R_NilValue` only as a header macro | Export `#[unsafe(no_mangle)] pub static R_NilValue: AtomicPtr<c_void>` in `crates/robigo-rtapi/src/lib.rs`, initialized once per process via `std::sync::Once` in `install(cx)` |
| `tests/r/capi/gctorture.R` | Same missing `R_NilValue` symbol; also prints `gctorture(TRUE)`'s prior state (`FALSE`), which differs under `ROBIGO_GCTORTURE=1` | Export `R_NilValue` + add `tests/r/capi/gctorture.requires` (`collection-schedule`, matching `tests/r/memory/gctorture.requires`) |
| `tests/r/capi/weak-keys-collections.R` | Same missing `R_NilValue` symbol | Export `R_NilValue` |
| `tests/r/capi/write-back-running.R` | Same missing `R_NilValue` symbol | Export `R_NilValue` |
| `tests/r/strings/regex-errors.R` | PCRE2 10.49 (`PCRE2Project/pcre2#549`) changed `ERR9`/`ERR22` `erroffset` from `FAILED_BACK` to `FAILED`; Ubuntu 24.04 CI oracle was recorded on PCRE2 10.42 | Add `pcre2-pre-10-49` `.requires` feature (probed via `extSoftVersion()[["PCRE"]]` on `robigo-rt`; enabled on CI's PCRE2 10.42, skipped on PCRE2 >= 10.49) |
| `tests/r/subset/pairlist-matrix-assign.R` | Line 43 (`[[<-`(pairlist(1), value = 3)) hits an out-of-bounds uninitialized read `offset += pindx[0]` in GNU R 4.6.2 `subassign.c:2102`; Docker recording `c5be1d276` happened to read `0` (`FALSE`) while non-zero heap reads fail (`TRUE`) | Remove the UB probe from `tests/r/subset/pairlist-matrix-assign.R` and refresh the GNU R 4.5.0 and 4.6.2 recordings + `.Rsha` via `scripts/regen-expected.sh` |

## Verification Details

### 1. `tests/r/strings/regex-errors.R` (PCRE2 10.42 vs 10.49)

On Arch Linux with system `libpcre2-8` 10.49 (`2026-09-28`), GNU R 4.5.0, GNU R 4.6.2, and `robigo-rt` all link `/usr/lib/libpcre2-8.so.0` and produce identical output:

```
$ R_DEFAULT_PACKAGES=NULL ~/.cache/robigo-research/R-4.6.2/bin/Rscript tests/r/strings/regex-errors.R | diff -u tests/r/strings/regex-errors.Rout -
@@ -11,8 +11,8 @@
-[1] "warning: PCRE pattern compilation error\n\t'quantifier does not follow a repeatable item'\n\tat '*a'"
-[1] "warning: PCRE pattern compilation error\n\t'unmatched closing parenthesis'\n\tat ')'"
+[1] "warning: PCRE pattern compilation error\n\t'quantifier does not follow a repeatable item'\n\tat 'a'"
+[1] "warning: PCRE pattern compilation error\n\t'unmatched closing parenthesis'\n\tat ''"
```

In `pcre2-sys 0.2.10` (bundled PCRE2 10.46), `pcre2_compile.c:3652` (`ERR9`) and `pcre2_compile.c:5681` (`ERR22`) still use `goto FAILED_BACK; // TODO https://github.com/PCRE2Project/pcre2/issues/549`. PCRE2 10.49 resolved `#549`, shifting the reported offset past `*` and `)`. Building `robigo-rt` with `PCRE2_SYS_STATIC=1` (PCRE2 10.46) passes `tests/r/strings/regex-errors.R` verbatim against `tests/r/R-4.6.2/strings/regex-errors.Rout`, matching Ubuntu 24.04 CI's `libpcre2-8` 10.42.

### 2. `tests/r/subset/pairlist-matrix-assign.R` (GNU R `subassign.c:2102` OOB read)

In GNU R 4.6.2 `src/main/subassign.c:2083-2104`, the `isPairList(x)` branch with `nsubs == 0` and `ndims == 0` passes `if (ndims != nsubs)`, allocates a 0-length `INTSXP` (`indx`), and executes `offset += pindx[0]` (out-of-bounds read of 4 uninitialized bytes past the header) before `nthcdr(x, (int) offset)`:

```
$ R_DEFAULT_PACKAGES=NULL ~/.cache/robigo-research/R-4.6.2/bin/Rscript -e 'tryCatch(print(`[[<-`(pairlist(1), value = 3)), error = function(e) cat("ERR:", conditionMessage(e), "\n"))'
ERR: 'nthcdr' list shorter than 1625608078

$ R_DEFAULT_PACKAGES=NULL ~/.cache/robigo-research/R-4.5.0/bin/Rscript -e 'tryCatch(print(`[[<-`(pairlist(1), value = 3)), error = function(e) cat("ERR:", conditionMessage(e), "\n"))'
ERR: 'nthcdr' list shorter than 836849550
```

When `c5be1d276` recorded `tests/r/R-4.6.2/subset/pairlist-matrix-assign.Rout`, that uninitialized word happened to be `0`, so `nthcdr(x, 0)` succeeded without error and `is.character(...)` printed `[1] FALSE`. Deleting this UB probe from `tests/r/subset/pairlist-matrix-assign.R` and refreshing the 4.5.0 and 4.6.2 recordings makes the oracle deterministic across allocators; lines 1–55 of `robigo-rt` match GNU R 4.6.2 verbatim.
