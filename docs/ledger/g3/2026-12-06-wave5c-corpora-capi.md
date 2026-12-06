# 2026-12-06: Wave 5C-3 — Non-fastr corpora, `capi` 4.6.2 audit, and CRAN `package-gate` on `robigo-rt`

## Summary

With all 6 GNU R 4.6.2 default packages (`datasets`, `utils`, `grDevices`, `graphics`, `stats`, `methods`) landed on `main` (`ab9846483`), this wave swept and burned down the 6 non-fastr corpora and proved CRAN `package-gate` (`fastmap 1.2.0` and `digest 0.6.39`) from source on `robigo-rt`.

| Suite | Old runtime (`passing/`) | `robigo-rt` before | `robigo-rt` after | Delta |
| --- | ---: | ---: | ---: | ---: |
| `gnur-examples` | 1,116 | 256 | 954 | +698 |
| `gnur-tests` | 39 | 10 | 33 | +23 |
| `gnur-demos` | 16 | 0 | 10 | +10 |
| `r-intro` | 9 | 0 | 10 | +10 (exceeds old runtime) |
| `cran-purer` | 37 | 0 | 37 | +37 (matches old runtime) |
| `capi` (4.6.2-recordable: 44) | 80 (4.5.0) | 39 | 41 | +2 |
| CRAN `package-gate` (`fastmap`, `digest`) | 2/2 | 0/2 | 2/2 (341/0, 325/0) | +2/2 |

Total new `.pass` markers ratcheted under `passing-rt/`: **+780**.

## `capi` 4.6.2 Audit (44 recordable / 40 R-4.5-only)

Every one of the 40 unrecorded `capi` cases maps to one of the 34 `is_r45_only` C support files in `tests/corpora/capi/build.sh`. Compiling all 34 against GNU R 4.6.2 (`R CMD SHLIB`) confirmed **0/34 compile** under 4.6.2 headers due to removed non-API entry points:

- `Rf_allocVector3`: `alloc.c`
- `Rf_allocSExp`: `closure.c`, `cpromise.c`, `cpromise_altrep.c`
- `ATTRIB`: `altrep_lazy_string.c`, `attributes.c`, `proxy_attr_write.c`, `proxy_statics.c`
- `OBJECT`: `attr_sync.c`
- `PRVALUE`: `const_args.c`, `default_args.c`
- `Rf_findVarInFrame`: `c_env_bindings.c`, `dots.c`, `dots_write.c`, `lookup_identity.c`, `lookup_loop.c`, `lookup_poke.c`, `lookup_static.c`, `mask_cached_ptr.c`, `objects.c`, `promise.c`, `statics.c`, `symbol_globals.c`, `zerocopy.c`
- `Rf_findVar`: `envir.c`, `identity_vm.c`, `missing_marker.c`
- `R_nchar`: `encodings.c`, `strings.c`
- `IS_S4_OBJECT` / `SET_S4_OBJECT`: `s4bit.c`, `envattr_eval.c`
- `SET_TYPEOF`: `pairlist.c`
- `SETLENGTH`: `twin_raw_writes.c`
- `LENGTH_EX`: `vectors.c`

Of the 44 valid 4.6.2 cases, **41/44 now pass** (`check_class` and `interrupts` fixed in this wave). The 3 remaining 4.6.2 cases are:

1. `extptr`: `tests/corpora/capi/support/extptr.c` calls `UNPROTECT(7)` after 6 `PROTECT`s. GNU R's internal `R_PPStackTop == 8` at `.Call` turns this into `Warning: stack imbalance in '.Call', 8 then 7`, whereas `robigo-rt` starts `.Call` at 0 and raises `unprotect(): only 6 protected items` (covered with `UNPROTECT(6)` in `tests/rt/capi/extptr.R`; see `docs/ledger/g3/2026-11-14-a1-capi-cases.md`).
2. `altrep`, `altrep_pkg`: blocked on package ALTREP printing and `for`-loop iteration over ALTREP sequences (`crates/robigo-rtapi/tests/capi.rs::printing_a_package_altrep_vector_is_not_implemented_yet` explicitly guards the current refusal pending M5 ALTREP completion).

## Remaining Non-Fastr Corpus Gaps

- **Non-default base packages not yet built in `scripts/rt-home-db.sh`**: `grid` (60 `gnur-examples` + `gnur-demos/grDevices/colors`), `splines` (13 `gnur-examples`), `parallel` (10 `gnur-examples`), `stats4` (2 `gnur-examples` + `gnur-tests/reg-S4`) — 87 cases total.
- **Help databases not installed in `scripts/rt-home-db.sh`**: `gnur-demos/graphics/image`, `gnur-demos/stats/smooth`, `gnur-tests/reg-plot-latin1` (`no help found for ...`).
- **Debug/trace primitives (owned by PR #1145)**: `cran-purer` (1 remaining case: `.Internal debug`), `gnur-tests/reg-S4` (`.Internal traceOnOff`), `gnur-examples` (3 `.primTrace` cases).
- **Other tracked gaps**: `deparse` of S4 objects (`gnur-tests/classes-methods`), `Rsockconnect` (`gnur-tests/sockets`), `scan()` of complex `what` (`gnur-tests/reg-IO2`), `srcref` on condition calls (`gnur-demos/base/error.catching`).
