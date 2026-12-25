# Native loops and scalar builtin calls, 2026-12-25

The baseline JIT rejected the named sum at the accumulator, the helper
loop at the call and all three outer loops at the builtin scan. A single
builtin parser now serves both loop passes. Scalar code generation is
shared with inlined helpers and apply, including its expression compiler.

GNU R 4.6.2 keeps the name of the first addend in `s <- s + v[i]`.
The VM has already established that name at the back edge. The native
path only takes a straight-line real sum when it can prove every
remaining index is in bounds. A fresh copy of the accumulator keeps its
name on writeback. Other named single-bracket reads still use the VM.
Double brackets, in-bounds scalar writes and scalar matrix indexing do
not need to propagate a name.

## Measurements

Median CPU milliseconds per call across three batches of eight calls after one warm-up, with `R_DEFAULT_PACKAGES=NULL` and `--vanilla`. Both release binaries are based on `047892897`. The vector and matrix cases have 200,000 elements. The nested loops run 30,000 outer iterations with ten inner iterations each. Times on this shared Linux host varied with load. Speedups compare the two robigo builds.

| Workload | Before (ms) | After (ms) | GNU R 4.6.2 (ms) | Speedup |
|---|---:|---:|---:|---:|
| Plain `v[i]` sum | 0.875 | 0.875 | 8.625 | 1.0× |
| Named `v[i]` sum | 184.875 | 0.875 | 90.875 | 211.3× |
| Named `v[[i]]` sum | 58 | 0.875 | 13.125 | 66.3× |
| Named `v[i] <- 5` | 120.875 | 1.125 | 10.75 | 107.4× |
| Matrix with dimnames, `m[i, 1]` | 107.5 | 0.875 | 150.125 | 122.9× |
| `vapply` with `function(x) abs(x)` | 237.375 | 4.125 | 157.125 | 57.5× |
| `lapply` with the same helper | 271.375 | 16.25 | 312 | 16.7× |
| `loop_call(f_abs, x)` | 196.875 | 0.875 | 96.125 | 225.0× |
| Inner `seq_along(x)` | 41.25 | 1.625 | 12.75 | 25.4× |
| Inner `seq.int(k)` | 47.125 | 1.625 | 19 | 29.0× |
| Inner `1:as.integer(k)` | 49.625 | 1.625 | 15.75 | 30.5× |

With `ROBIGO_JIT_OPT=report`, the repeated workload entered native loops
225 times and native closures 9,959,805 times with no deopts or bails.
The focused Callgrind comparison covered `robigo/apply`, `robigo/closures`,
`robigo/fib` and `robigo/na-entry-alternation`. All four stayed within
the 0.5% regression limit. In the two startup checks, instructions rose
0.009% with JIT and 0.028% without. Median peak RSS increased by 256 KiB
and 284 KiB respectively across three runs. Both stayed within the 5%
startup RSS limit.

## Reproduction

Run the following script with each binary. The last three columns check
the first value, result length and names length.

```r
sum_v <- function(v) {s <- 0; for(i in seq_along(v)) s <- s + v[i]; s}
sum2 <- function(v) {s <- 0; for(i in seq_along(v)) s <- s + v[[i]]; s}
write_v <- function(v) {for(i in seq_along(v)) v[i] <- 5; v}
sum_m <- function(m,n) {s <- 0; for(i in 1:n) s <- s + m[i,1]; s}
f_abs <- function(x) abs(x)
loop_call <- function(f,x) {s <- 0; for(i in 1:length(x)) s <- s + f(x[i]); s}
along <- function(x,n,k) {s <- 0; for (i in 1:n) for (j in seq_along(x)) s <- s+j; s}
seqint <- function(x,n,k) {s <- 0; for (i in 1:n) for (j in seq.int(k)) s <- s+j; s}
asint <- function(x,n,k) {s <- 0; for (i in 1:n) for (j in 1:as.integer(k)) s <- s+j; s}
a <- rep(-2,200000); v <- a; names(v) <- rep("a",length(v)); m <- matrix(a,ncol=1,dimnames=list(names(v),"b")); x <- rep(2,10)
bench <- function(name, f) {
 y <- f()
 times <- numeric(3)
 for (r in 1:3) {
   t <- proc.time()
   for (k in 1:8) y <- f()
   dt <- proc.time() - t
   times[r] <- (dt[1]+dt[2]) * 1000 / 8
 }
 t <- sort(times)[2]
 cat(name,t,y[[1]],length(y),length(names(y)),"\n")
}
bench("plain",function() sum_v(a))
bench("named",function() sum_v(v))
bench("double",function() sum2(v))
bench("write",function() write_v(v))
bench("matrix",function() sum_m(m,length(a)))
bench("vapply",function() vapply(a,f_abs,0.0))
bench("lapply",function() lapply(a,f_abs))
bench("call",function() loop_call(f_abs,a))
bench("along",function() along(x,30000,10))
bench("seqint",function() seqint(x,30000,10))
bench("asint",function() asint(x,30000,10.5))
```
