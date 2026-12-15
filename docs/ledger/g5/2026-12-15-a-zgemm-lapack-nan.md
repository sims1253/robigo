# G5 track A: zgemm NaN payloads, Fortran LAPACK NaN audit, and gating `rt-aarch64` CI (2026-12-15)

Tracks `#1253` and `#1192` (G5 track A, aarch64).

## 1. `zgemm` NaN payloads (`#1253`)

`robigo_numerics::blas::zgemm` now runs the bare complex matmul loops first and,
whenever any output element is NaN, replays the affected output with per-lane
x86 SSE NaN rules (`robigo_numerics::sse::Fp`) matching the exact instruction
order of Debian trixie `libblas3` 3.12.1-6 (`zgemm_` NN, TN, and NT loops).

Verified bit-for-bit against GNU R 4.6.2 (`robigo-oracle:4.6.2`) in
`tests/rt/arith/matprod-zgemm-nan.R` on both x86-64 and `ubuntu-24.04-arm`.

## 2. Fortran BLAS/LAPACK (`La_*`) NaN audit (`#1253`)

All 20 `La_*` entry points in `crates/robigo-rtbuiltins/src/lapack.rs` were
audited on mixed `NA_real_` (payload 1954) and `NaN` inputs against GNU R 4.6.2:

- **Rejected before LAPACK (R / C guard)**: `eigen` (`La_rs`, `La_rs_cmplx`,
  `La_rg`, `La_rg_cmplx`), `La.svd` (`La_svd`, `La_svd_cmplx`), and `chol`
  (`La_chol`) reject non-finite inputs before calling Fortran LAPACK.
- **Passed to Fortran LAPACK (`liblapack.so.3` / `libblas.so.3`)**:
  `La_solve`, `La_solve_cmplx`, `La_chol2inv`, `La_qr`, `La_qr_cmplx`,
  `La_dlange`, `La_zlange`, `La_dgecon`, `La_zgecon`, `La_dtrcon`,
  `La_dtrcon3`, `La_ztrcon`, `La_ztrcon3`, and `det`.
  - Under `ROBIGO_LAPACK=$(scripts/lapack-build.sh)` (reference LAPACK 3.12.1
    with `-ffp-contract=off -fno-tree-loop-vectorize`), all real routines
    (`solve`, `chol2inv`, `qr(..., LAPACK=TRUE)`, `det`, `norm`, `rcond`) and
    `solve(Z)` match GNU R 4.6.2 on x86-64, while `qr(Z, LAPACK=TRUE)` on mixed
    `NA`+`NaN` already differs across `gfortran` versions even on x86-64
    (Arch `gfortran 15`: `NA+NAi` vs Debian trixie `gfortran 14`: `NaN+NAi`),
    and system OpenBLAS differs on `solve(A, B)` as well.
  - Because `La_*` delegates directly to Fortran reference LAPACK rather than
    Rust arithmetic, exact mixed-NaN payload selection inside Fortran LAPACK
    follows the compiled library's target FP/compiler lowering. All finite
    LAPACK conformance cases, all 48,232 `builtin-diff` cases, and all 7
    corpora pass with zero regressions on `ubuntu-24.04-arm`.

## 3. Full `ubuntu-24.04-arm` verification and gating `rt-aarch64` CI

`platforms.yml` (`suite=full`, `runner=ubuntu-24.04-arm`, run `49416927375`)
against the rebased Track A3 + `#1253` + `ROBIGO_LAPACK` tree:

| suite | result on `ubuntu-24.04-arm` | regressions |
|---|---|---|
| quick crate tests | 980 / 980 | 0 |
| workspace tests | 1,149 / 1,149 | 0 |
| `tests/rt` + ratcheted `tests/r` (default, no-tcache, crosscheck, no-freeze, jit-witness, no-inplace, materialize, gctorture, gc-move, quarantine, small-vec, retry-torture, poison-dead, `--no-default-features`) | 1,560 / 1,575 (15 unratcheted known gaps) | 0 |
| `builtin-diff` (100 rows) | 48,232 cases | 0 |
| `corpora` (`gnur-tests`, `gnur-examples`, `gnur-demos`, `r-intro`, `cran-purer`, `capi`, `fastr`) | 32,656 pass (31,365/31,373 fastr) | 0 |
| `corpora-vm` (`--no-default-features`, all 7 corpora) | 32,656 pass (31,365/31,373 fastr) | 0 |

The single failure in run `49416927375` was `scripts/builtin-diff.py`'s
`cmd_plant` matcher, which compared full nested `render.R` paths (`value[1]`,
`env$a1$value`, `conds[[1]][[2]]`) against top-level field names (`value`,
`env`, `conds`); fixed by extracting the root field name in `cmd_plant`.

`.github/workflows/ci.yml` now includes the gating `rt-arm` (`rt-aarch64`) job
running on `ubuntu-24.04-arm` with `ROBIGO_LAPACK=$(scripts/lapack-build.sh)`
and wired into `Check` (`scripts/ci-check.py`).
