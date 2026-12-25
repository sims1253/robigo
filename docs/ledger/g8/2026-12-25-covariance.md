# Covariance reductions (2026-12-25)

The baseline is the supplied release build of `0478928973918f9f4e396aab69a0be708826d97f`.
The candidate is that commit plus the uncommitted changes to
`crates/robigo-stdpkgs/src/stats/cov.rs` in this PR, built by
`scripts/build.sh` and `scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo`.
The oracle is `/usr/bin/Rscript` 4.6.2 on the same Ryzen 5 PRO 5650U.

## Measurement

I used one copy of the input bytes for every runtime. Generate them in GNU R
with `set.seed(42); writeBin(rnorm(6500000), "full.bin")`. Run the following
with `--vanilla` under GNU R and both binaries with `ROBIGO_THREADS=1` and
`ROBIGO_NUMERIC=exact` or `fast`. Medians are process CPU seconds for three
calls, excluding input creation and GC. Concurrent builds on the shared
machine made elapsed times noisy.

```r
input <- file("full.bin", "rb")
v <- readBin(input, double(), 5e6)
X <- matrix(readBin(input, double(), 1e6), 5000L)
Y <- matrix(readBin(input, double(), 5e5), 5000L)
close(input)
timed <- function(label, expr) {
    gc()
    t <- proc.time()
    ans <- force(expr)
    elapsed <- proc.time() - t
    cat(label, elapsed[1] + elapsed[2], elapsed[3], ans[1], "\n")
}
for (i in 1:3) {
    timed("var", var(v))
    timed("sd", sd(v))
    timed("cov", cov(X))
    timed("cor", cor(X))
    timed("xy", cov(X, Y))
}
```

| Call | GNU R | Exact before | Exact after | Gain | Fast before | Fast after | Gain |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| var(v) | 0.041 | 1.004 | 0.040 | 25.1× | 0.070 | 0.013 | 5.4× |
| sd(v) | 0.041 | 0.982 | 0.040 | 24.6× | 0.069 | 0.015 | 4.6× |
| cov(X) | 0.282 | 10.549 | 0.252 | 41.9× | 0.129 | 0.031 | 4.2× |
| cor(X) | 0.281 | 10.580 | 0.252 | 42.0× | 0.129 | 0.034 | 3.8× |
| cov(X, Y) | 0.287 | 10.476 | 0.256 | 40.9× | 0.128 | 0.045 | 2.8× |

The corresponding exact elapsed medians were 1.181 → 0.041, 1.133 → 0.041,
12.770 → 0.273, 12.782 → 0.298 and 12.588 → 0.345 seconds. A separate
run saving each result with `writeBin(as.double(ans), output)` matched all
300,006 GNU R doubles in exact mode. The largest absolute difference in
fast mode was 1.56e-15 or less. Generating inputs separately with
`rnorm` gave small differences even on the baseline, hence the shared file.

## Alternatives and checks

- The release disassembly of `Column::covariance<LDouble>` shows the
  square and cross-product loops keep the sum on the x87 stack until
  the final store. The Kendall sign sums still use scalar arithmetic.
- With `ROBIGO_THREADS=4`, exact elapsed medians for the three matrix
  calls fell from 265/270/283 ms to 75/76/87 ms in the output-saving
  run. Both policies returned identical bytes at one and four threads.
- For a fast-mode comparison I timed
  `crossprod(X - rep(colMeans(X), each = nrow(X))) / (nrow(X) - 1)`
  on a 5000 × 200 matrix. Five calls gave median elapsed times of 19 ms
  versus 45 ms for `cov(X)` at one thread and 17 ms for both at four.
  This uses an extra centered matrix, changes rounding by up to 6.44e-15
  and needs a finite-input check. I kept the slice kernels here. A
  separate BLAS path would need measurements across shapes to choose
  when to allocate that matrix.
- 1,176 differential cases compared hexadecimal output, raw doubles,
  errors and warnings across all five use modes and all three methods.
  Exact matched GNU R including the order-sensitive zero-SD warning
  for a missing column followed by a constant column. Fast retained the
  baseline's binary64 range limits at 1e-300 and 1e308. The 1e-150,
  1e150 and 1e9-offset cases preserved result classes and warnings.
