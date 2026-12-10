# 2026-12-08: data.table 1.18.6.1's own suite in the CRAN gate (track R2)

data.table 1.18.6.1 installed with `robigo CMD INSTALL` from source and run
with its own harness, `test.data.table(script=)`, on the seven scripts its
`tests/*.R` run under `R CMD check` (`runner=datatable`,
`tests/cran/datatable.R`). It is compared per script and per failing test
number with GNU R 4.6.2's recording (13,883 passed, 0 failed). It is gated at
what passes: `tests/cran/known.tsv` lists the remaining differences, each
under its cause and owner, and the gate fails on a new difference or on a
listed one that went away.

## Metric

| step | tests robigo passes / GNU R | failing tests | froll.Rraw run |
|---|---|---|---|
| Rcpp PR head + temporary `Rf_match` | not counted: `enc2utf8` overflows the value stack | n/a | n/a |
| `enc2utf8`/`enc2native` root one string at a time | 13,843 / 13,883 | 15 | 1,298 / 1,323 |
| `scan()` of a raw `what` | 13,851 / 13,883 | 7 | 1,298 / 1,323 |

Measured with `scripts/cran-gate.py run data.table --diff` (quick build, CPUs
18-23).

## Fixed here

1. **`enc2utf8`/`enc2native` overflowed the value stack** on a vector of more
   than 2^20 strings that change, because every translated string was
   captured in one scope. Each one is now rooted in its own scope while it is
   stored. Case: `tests/rt/strings/enc2-many.R` (`volume`: 1.1M latin1
   strings).
2. **`scan()` with a raw `what`** said it was not implemented. It is now
   ported from scan.c (`strtoraw`, `extractItem(RAWSXP)`): white space, then
   two hex digits; the value is `00` when a hex digit is missing (so `"1"`
   reads as `00`, as in GNU R), and so is an NA string or an empty item.
   Anything left after the bytes read that is not blank gives "scan()
   expected 'a raw', got '...'". 8 tests:
   1743.11, 1743.192 to 1743.196, 1743.28 and 1743.29. Case:
   `tests/rt/connections/scan-raw.R`.

## Remaining, with owners (`tests/cran/known.tsv`)

| cause | tests | owner |
|---|---|---|
| No `SHLIB_OPENMP_*` flags in the tree's Makeconf, so data.table builds without OpenMP and skips the tests that need it | froll.Rraw: 25 tests not run; `getDTthreads()` 1, GNU R 2 | R2, OpenMP PR (next) |
| `unzip()` not implemented (dounzip.c) | 2229.1, 2229.3, 2229.6 | R2, unzip PR (after OpenMP) |
| An RHS that GNU R counts as shared is not duplicated ("RHS for item 1 has been duplicated" missing) | 754.08, 754.1 | R2, after P's audit of NAMED on the in-place write paths |
| R-level logical results are not the shared `R_TrueValue`, so the setattr warning is missing | 1617 | P, a PR after #1191 |
| Deferred-string ALTREP missing in `.Internal(inspect())` | 754.07 | R3 (ALTREP) |

The temporary `Rf_match` that lets data.table install is track A's and is
not part of this PR.
