# 2026-12-08: the numeric policy, wired (track N, PRs N1 and N2)

`robigo_numerics::policy` (`NumericPolicy::{Exact, Fast}`, the
`Accumulator` kernels over `LDouble` and 4-lane `f64`) existed, and nothing
outside `robigo-numerics` used it. Now the isolate holds the policy and every
`LDOUBLE` reduction of base and stats follows it. Exact, the default, runs
the same long-double code as before.

## Selection

- `ROBIGO_NUMERIC=exact|fast`. Unset or empty means exact.
- `--numeric=exact|fast` among the leading options of `robigo`/`robigo-rt`,
  in every front end (robigo, `R`, `Rscript`). The option is removed from
  argv, so `commandArgs()` does not show it. It is applied after the
  Renviron files: a Renviron can set `ROBIGO_NUMERIC`, and the option wins
  over it. The option's value is exported as `ROBIGO_NUMERIC`, so child
  processes (`system2`, `parallel`) inherit it.
- An unknown value exits 2 at start-up with
  `robigo-rt: --numeric="Fast" is neither "exact" nor "fast"` (or the same
  text with `ROBIGO_NUMERIC=`).
- Start-up only: `Cx::set_numeric_policy` panics once any code object
  exists. R code has no switch. The reason is that cmp.R folds `sum`/`prod`
  of constants into byte code, an R object that closures and users hold
  (`compiler::cmpfun`), so a mid-session switch cannot be made sound. The
  cache tests switch with `Cx::switch_numeric_policy_for_tests`, which is
  doc-hidden.
- Each kernel reads `Cx::numeric_policy()` once at its entry and then runs
  a loop monomorphized over the `Accumulator`. There is no check per element.

## Sites

The inventory comes from GNU R 4.6.2's sources (`grep LDOUBLE`, plus the
order-dependent double reductions that base and stats reach).

| GNU R | robigo | policy |
|---|---|---|
| summary.c `rsum`, `risum`, `csum` | rtbuiltins `summary.rs` same names | routed |
| summary.c `rprod`, `iprod`, `cprod` | `summary.rs` same names | routed |
| summary.c `logical_mean`, `integer_mean`, `real_mean`, `complex_mean` | `summary.rs` `mean_with_policy` (real: `policy::mean_with`) | routed |
| summary.c `isum` (`LONG_INT`) | `summary.rs:isum` | exact-only: integer arithmetic, associative, no long double |
| cum.c `cumsum`, `cumprod` (`LDOUBLE`) | `cum.rs` same names | routed (the scan stays sequential) |
| cum.c `icumsum`, `ccumsum`, `ccumprod` | `cum.rs` | exact-only: double or integer prefix scans, sequential under either policy |
| array.c `do_colsum` (`LDOUBLE` sums, the `rans` buffer) | `array.rs:colsums` | routed |
| array.c `internal_matprod`, `internal_crossprod`, `internal_tcrossprod`, complex forms (`MATPROD_INTERNAL`) | `array.rs:internal_real`, `internal_complex` | routed |
| array.c `simple_*` (the non-finite fallback, `double` sum) | `array.rs:simple`, `csimple` | exact-only: already double, a rare path |
| array.c default/`blas` (`dgemm`, `dgemv`, `dsyrk`, `zgemm`) | robigo-numerics `blas.rs` (reference BLAS) | same under both; the seam for G8's SIMD gemm (#512, #515), `MatprodMode`'s doc says so |
| stats cov.c `MEAN`, `COV_ini`, `cov_complete1/2`, `cov_na_1/2`, `cov_pairwise` | rtapi `pkgs/stats/cov.rs` | routed |
| stats distance.c, filter.c, ksmooth.c | rtapi stats | exact-only: plain double; short inner sums or recurrences |
| arithmetic.c `myfmod` (`%%`) | robigo-numerics `arith.rs` | exact-only: element-wise, not a reduction |
| format.c `scientific`, `private_nearbyintl` | robigo-text `num.rs` | exact-only: printing; fast must not change printed output |
| util.c `R_strtod5` | robigo-text `strtod.rs` | exact-only: parsing |
| nmath `pnbeta`, `pnchisq`, `pnt`, `ptukey`, `phyper`, `pgamma`, `dnbeta`, `dnchisq`, `rmultinom` | robigo-numerics, rtapi `nmath.rs`, `stats/random.rs` | exact-only: scalar series, not reductions over user data |
| machine.c/platform.c (`.Machine` long double), `readBin`/`writeBin` size 16 | rt `platform.rs`, `connections/binary.rs` | exact-only: not computation |

## Compiled code

- Byte-code JIT cache (`jitcache.rs`): exact's hash is GNU R's, and fast's
  is salted. `lookup` compares the whole hash, so identical bodies compiled
  under the two policies never share an entry. This matters because cmp.R
  folds `sum(c(1e16, 1, -1e16))`: 1 under exact, 0 under fast.
- Native JIT: `LoopKey`, `ClosureKey` and `loop_sites` carry the policy.
  Today's Cranelift code inlines no reduction (sum, cumsum and `%*%` are
  builtin calls), so the key only keeps the two policies apart.
- The translation cache (`tcache`) holds translations of GNU R's byte
  code, which fold nothing, so it does not depend on the policy.
- Tests: `the_jit_cache_keys_on_the_numeric_policy` (tests/jit.rs) and
  `compiled_code_keys_on_the_numeric_policy` (tests/native_jit.rs). Each
  fails when the salt or the key's policy is removed (checked by mutation on
  this branch).

## Metric

MEASUREMENT

## Experiments

- Kept: real `mean` goes through `policy::mean_with` (the x87 loops
  `sum_from`/`sum_dev` keep the sum on the FPU stack) and no longer stores
  an 80-bit value per element. The results are bit-identical, because x87
  register accumulation at extended precision gives the same value as a
  tbyte store and reload.
- Not kept: changing the policy at run time from R. The reason is under
  Selection above.
