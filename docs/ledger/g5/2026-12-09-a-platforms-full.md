# G5 track A, A1: one dispatch measures everything; the aarch64 baseline (2026-12-09)

Goal (#1192, track A; brief item 1): one `platforms.yml` dispatch on a
runner runs every check x86_64's CI runs, to its end, and says per step
what passed. The first such run is aarch64 Linux's baseline.

## What was there

`platforms.yml` ran `cargo test` of chosen crates and a `tests/r` slice
on a chosen runner. `scripts/rt-ci.py` stopped at its first failed step,
so on a new platform one early failure hid every later step.

## What this adds

1. `rt-ci.py --keep-going`: every step runs, the run fails if any did, and
   a step whose program is missing (a build that failed earlier) fails
   without ending the run.
2. `platforms.yml -f suite=full` (job `full`, Debian trixie container, as
   CI): `rt-ci.py --keep-going`, its `debug-assertions` and
   `release-crate-tests` shards, the workspace's tests, and the corpora
   (default and `--tier vm`), with the conformance diffs on. Each part's
   log goes to the artifact `platform-report-<runner>`.
3. `scripts/platform-report.py`: the artifact's `report.md` (per step:
   conformance pass, regressed ratcheted cases, failing known gaps, crate
   tests, corpora), `report.json`, and every failing case's diff in
   `diffs/<step>/`. Unratcheted cases that fail (known gaps, which fail on
   x86_64 too and fail no step) are listed apart from regressions: the
   first version mixed them and made 13 x86_64 gaps look like an aarch64
   cause.

## The aarch64 baseline

Run [48174458902](https://github.com/sims1253/robigo/actions/runs/48174458902)
(`ubuntu-24.04-arm`, head 2c3065941: this branch plus #1237, without which
aarch64 neither compiles nor links). Every step ran.

| | aarch64 | x86_64 |
|---|---|---|
| conformance, every rdb-boot mode | 1516/1543 | 1530/1543 |
| regressed ratcheted cases | 14 | 0 |
| known gaps (unratcheted, failing) | 13 | 13 |
| crate-test steps | 1 failure each (~205 tests) | 0 |
| workspace tests | 6 failed / 1077 | 0 |
| builtin-diff | 6 new mismatches | 0 |
| corpus regressions | gnur-examples 4, cran-purer 1, fastr 7 (same under `--tier vm`) | 0 |

Passing on aarch64 as on x86_64: rt-stress, overshoot, fail-alloc,
tcache-mutate, bc-mutate, cmp-dispatch, jit-sweep, the rdb boot's tests,
POISON_DEAD's 243 tests, eval-depth-limit, the JIT slice under
`ROBIGO_RT_COMPILER=always` (its 3 failures are known gaps).

Causes, ranked by what they break, and the foreman's rulings:

1. **System LAPACK with FMA contraction.** `robigo-rtcore/src/lapack.rs`
   loads the system's `liblapack.so.3`; aarch64's gfortran fuses multiply
   and add by default. 8 cases (`tests/r/linalg` battery, chol,
   dgecon-dlange, eigen, qr-coef-cmplx, svd-direct, svd;
   `tests/rt/linalg/lapack-cmplx`) and 6 corpus cases (base `eigen`,
   `kappa`, `svd`; fastr `La` x2, `qr`): last bits, eigenvector signs,
   `3e-20` where x86_64 has 0. Ruling: build reference LAPACK 3.12.1 and
   its BLAS ourselves with `-ffp-contract=off`, loaded on aarch64; x86_64
   proven byte-identical with it before any default changes (G6).
2. **The default NaN's sign.** An invalid operation gives `fff8…` on x86
   and `7ff8…` on aarch64. `arithmetic_matches_gnu_r` and
   `every_case_survives_collections_at_its_calls_out` (22 of 2,942 oracle
   cases, `/` and `^`), `tests/rt/arith/na-nan-order` (`%/%`),
   `tests/rt/inline/typed`, builtin-diff's 6 (complex `%*%`), probably
   fastr `TestSimpleArithmetic`. Ruling: repair in the existing non-x86
   paths, the JIT's native arithmetic included, at no cost on x86_64.
3. **`char` signedness in ported C.** R's hashes take `char` as signed:
   `ls()` of an unsorted environment comes out in another order
   (`listing_order_and_profiles_are_gnu_rs`); `localeconv()` prints
   `CHAR_MAX` 255 for 127 (`tests/rt/platform/time-locale`, base
   `Sys.localeconv`, withr `with_locale`). Ruling: `i8` at the ports.
4. **Unwinding through the C shim.** `a_foreign_exception_stops_at_the_c_shim`
   (`robigo-heap`) reads a garbage result where x86_64 reads
   `_URC_END_OF_STACK`: the one failure of every crate-test step. The
   aarch64 shim compiles without `.eh_frame` and its call is right, so it
   needs a probe on the runner.
5. **Platform identity.** `tests/rt/builtins/version-paths` prints
   `aarch64-unknown-linux-gnu` / `aarch64`. Ruling: the honest value; the
   case gets an architecture `.requires`.
6. **Fixed already:** `capabilities("long.double")` (`caps-esoft`), TRUE
   on every target since the format is the x87's everywhere; and
   `tests/r/vec/sum-prod.R` (`sum(c(NaN, NA))`), the software long double's
   loops taking a signaling NaN as `fadd m64` does (A2).
7. To look at once 1-3 are fixed: fastr `colMeans`, `rowMeans`, `rowSums`.
