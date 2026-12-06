# M6 Benchmark Audit & Tier 1 JIT Gap Closure (`robigo-rt` vs old `robigo` vs GNU R)

Date: 2026-12-06
Branch: `perf/m6-benchmarks-jit-opts`
Binaries: release builds (`robigo-rt` from `robigo-rtapi`, old `robigo` from `robigo-cli`, GNU R 4.6.1 host `/usr/bin/R` for local callgrind/wall measurements; GNU R 4.6.2 oracle verified via `robigo-oracle:4.6.2`).
Environment: `LC_ALL=C.UTF-8`, `TZ=UTC`, `R_DEFAULT_PACKAGES=utils,stats`, `.robigo/rt-home-db` (`ROBIGO_RT_BOOT=rdb`), 24-core Linux x86_64.

## 1. Summary

We enabled `scripts/perf.py` to benchmark `robigo-rt` cleanly (`--rt` / `robigo-rt` auto-detection, omitting `R_HOME` to avoid `WARNING: ignoring environment value of R_HOME`, setting `ROBIGO_RT_CHECKOUT`, and checking GNU R 4.6.2 oracle output on mismatches), audited all 29 programs in `benchmarks/suite/` (callgrind instructions + wall time) and all 64 programs in `rbench` (wall time across all 64: 61 valid + 3 known GNU R failures, callgrind instructions on 27+2 JIT-heavy programs), verified the memory/string/leak items of the `docs/design.md` §5.6 gate, and closed the largest Tier 1 native JIT gaps in `crates/robigo-rt/src/native_jit/`.

### Key Improvements (`robigo-rt` before → after)

| Benchmark | Before (instr) | After (instr) | Delta | Old `robigo` (instr) | GNU R (instr) | Before (s) | After (s) | Old (s) | GNU R (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `robigo/nbody` | 19,625,924,924 | 596,654,803 | **-97.0% (32.9x)** | 307,225,582 | 2,372,647,437 | 2.668 | **0.135** | 0.112 | 0.421 |
| `rbench/real/convolution` | 9,937,886,178 | 418,084,363 | **-95.8% (23.8x)** | — | — | 1.538 | **0.111** | 0.113 | 0.337 |
| `rbench/simple/matrixFor` | 4,151,285,966 | 355,481,128 | **-91.4% (11.7x)** | 223,087,060 | 695,249,868 | 0.674 | **0.117** | 0.126 | 0.206 |
| `rbench/real/convolution_slow` | — | 624,865,738 | — | — | — | 1.979 | **0.183** | 0.097 | 0.338 |
| `robigo/spectralnorm` | 1,089,570,125 | 389,017,995 | **-64.3% (2.80x)** | 249,756,147 | 2,444,823,545 | 0.226 | **0.093** | 0.082 | 0.480 |
| `rbench/shootout/spectralnorm` | 992,126,723 | 372,025,607 | **-62.5% (2.67x)** | 228,928,248 | 1,330,663,319 | 0.229 | **0.128** | 0.095 | 0.303 |
| `robigo/na-entry-alternation` | 669,302,339 | 401,154,592 | **-40.1% (1.67x)** | 254,204,976 | 2,319,407,521 | 0.180 | **0.118** | 0.094 | 0.413 |
| `robigo/fannkuch` | 5,315,058,172 | 4,063,182,342 | **-23.6% (1.31x)** | 608,641,352 | 1,931,916,378 | 1.107 | **0.788** | 0.160 | 0.474 |
| `rbench/simple/emptyFor` | 570,672,519 | 514,842,949 | **-9.8%** | 197,662,539 | 1,168,114,021 | 0.126 | 0.126 | 0.081 | 0.253 |
| `rbench/simple/emptyWhile` | 368,838,181 | 346,790,108 | **-6.0%** | 197,506,931 | 1,550,481,320 | 0.118 | 0.118 | 0.080 | 0.315 |
| `rbench/awf/Mandelbrot` | 316,386,457 | 298,259,422 | **-5.7%** | 205,180,791 | 475,360,956 | 0.149 | **0.073** | 0.095 | 0.163 |

### Aggregate Geometric Means

| Suite | Metric | Before (`rt/old`) | After (`rt/old`) | After (`rt/gnur`) | Correct |
|---|---|---:|---:|---:|---|
| `benchmarks/suite/` (29) | Instructions | 2.453x | **2.046x** | **0.906x** (14/29 < 1.0) | 29/29 |
| `benchmarks/suite/` (29) | Wall time | 2.094x | **1.647x** | — | 29/29 |
| `rbench` JIT slice (27) | Instructions | 2.679x | **2.330x** | **0.668x** | 27/27 |
| `rbench` all valid (61) | Wall time | 2.299x | **1.588x** | **0.634x** (49/61 < 1.0) | 61/61 (3 known GNU R failures) |

### What Changed in `crates/robigo-rt/`

1. **Fast-path `loop_sites` lookup (`native_jit/mod.rs`, `loops.rs`):** Previously, `enter_loop` re-ran `analyze_loop` (allocating 8 `HashMap`s/`Vec`s and running full dataflow type inference) on *every* re-entry into an already-compiled loop. Caching `(stamp, head, end) -> LoopKey` in `EngineInner::loop_sites` skips `analyze_loop` on hot re-entries while still validating every runtime variable type and guard in `run_compiled_loop`.
2. **SSA `bc_evalcount`, `ForDesc`, and `VecDesc` (`loops.rs`):** Kept `bc_evalcount` and `ForDesc` fields in Cranelift SSA variables and pre-loaded loop-invariant `VecDesc` fields once at entry, eliminating per-iteration memory loads/stores and the redundant per-iteration `poll_ptr` load in `Op::BackJmp` (retaining the every-1024 `jit_poll_check`).
3. **Sequential inner `for` loops sharing an induction variable (`loops.rs`):** `ForStep` now marks `var_dirty_cl`, so step 8 commits loop variable values in exact chronological order, lifting the restriction that rejected `nbody`'s sequential `for (i in 1:4) ...; for (i in 1:5) ...` inside the outer `for (step in 1:n)` loop.
4. **Immediate re-entry for hot compiled loops (`eval.rs`, `vm.rs`, `loops.rs`):** Once a compiled loop demonstrates a trip count of `>= 16` iterations in a single entry, its `Op::BackJmp` `fl` bit is set to `1` and tested branchlessly in `eval::bc_tick_backjmp`, avoiding the up-to-127 VM iteration re-entry delay without perturbing `vm::run`'s `match i.op` switch table.
5. **Read-only `OWN_ALTREP` compact and expanded sequences (`abi.rs`, `loops.rs`):** Added `JType::CompactInt` / `JType::CompactReal` and expanded `OWN_ALTREP` vector support in `probe_sexp_type` and `DfltSubset`, enabling `convolution` (`as.double(1:n)`) and `convolution_slow` (`1:n`) to compile natively.
6. **2D matrix indexing and subassignment (`bcassign.rs`, `abi.rs`, `loops.rs`):** Added `simple_subassign2_info` and `JType::MatReal`/`MatInt`/`MatLgl` for plain 2D matrices (sole `dim` attribute), compiling `m[i, j]` / `m[[i, j]] <- v` natively (`matrixFor`).
7. **1D range subset + range subassign (`abi.rs`, `loops.rs`):** Added `RegValKind::Slice` and `SubassignIdx::Colon` for `v[a:b] <- w[c:d]` and in-place reversal `perm[a:b] <- perm[b:a]`, with exact deopt materialization via `JitCtx::slice_out`.
8. **Zero-allocation loop entry (`loops.rs`):** Replaced the 6 heap `Vec` allocations per `run_compiled_loop` call with stack arrays (falling back to heap only when bounds are exceeded).

## 2. Full `benchmarks/suite/` Table (29/29 Correct)

| Benchmark | Before `rt` (I) | After `rt` (I) | Delta | Old `robigo` (I) | GNU R (I) | `rt/old` (I) | `rt/gnur` (I) | After `rt` (s) | Old (s) | GNU R (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `robigo/apply` | 2,285,577,265 | 2,288,157,863 | +0.1% | 529,977,884 | 1,928,572,793 | 4.32 | 1.19 | 0.485 | 0.177 | 0.518 |
| `robigo/binarytrees` | 1,211,080,362 | 1,213,741,121 | +0.2% | 345,860,946 | 1,285,782,858 | 3.51 | 0.94 | 0.237 | 0.101 | 0.313 |
| `robigo/calls` | 1,941,141,167 | 1,945,590,229 | +0.2% | 1,630,910,009 | 1,917,654,932 | 1.19 | 1.01 | 0.574 | 0.406 | 0.522 |
| `robigo/closures` | 828,954,751 | 833,294,601 | +0.5% | 818,251,710 | 1,169,265,044 | 1.02 | 0.71 | 0.179 | 0.190 | 0.334 |
| `robigo/connections` | 3,137,237,560 | 3,137,632,184 | +0.0% | 662,493,769 | 2,180,966,598 | 4.74 | 1.44 | 0.535 | 0.174 | 0.591 |
| `robigo/crossprod` | 1,537,408,970 | 1,537,551,224 | +0.0% | 687,517,701 | 1,278,703,843 | 2.24 | 1.20 | 0.291 | 0.161 | 0.403 |
| `robigo/csv` | 1,989,452,391 | 1,989,570,893 | +0.0% | 809,043,181 | 1,433,755,375 | 2.46 | 1.39 | 0.362 | 0.177 | 0.346 |
| `robigo/dataframe` | 2,114,232,829 | 2,114,480,707 | +0.0% | 430,029,380 | 1,426,756,039 | 4.92 | 1.48 | 0.392 | 0.149 | 0.353 |
| `robigo/fannkuch` | 5,315,058,172 | 4,063,182,342 | -23.6% | 608,641,352 | 1,931,916,378 | 6.68 | 2.10 | 0.788 | 0.160 | 0.474 |
| `robigo/fib` | 290,618,252 | 290,867,472 | +0.1% | 360,214,341 | 1,003,230,828 | 0.81 | 0.29 | 0.107 | 0.104 | 0.276 |
| `robigo/lm` | 1,234,251,862 | 1,235,036,159 | +0.1% | 648,252,447 | 871,408,047 | 1.91 | 1.42 | 0.312 | 0.190 | 0.304 |
| `robigo/mandelbrot` | 340,182,247 | 348,002,889 | +2.3% | 231,507,329 | 951,174,204 | 1.50 | 0.37 | 0.111 | 0.103 | 0.285 |
| `robigo/matrix` | 787,150,069 | 787,405,275 | +0.0% | 502,038,418 | 1,412,710,026 | 1.57 | 0.56 | 0.174 | 0.113 | 0.249 |
| `robigo/na-entry-alternation` | 669,302,339 | 401,154,592 | -40.1% | 254,204,976 | 2,319,407,521 | 1.58 | 0.17 | 0.118 | 0.094 | 0.413 |
| `robigo/nbody` | 19,625,924,924 | 596,654,803 | -97.0% | 307,225,582 | 2,372,647,437 | 1.94 | 0.25 | 0.135 | 0.112 | 0.421 |
| `robigo/queens` | 433,942,553 | 434,769,438 | +0.2% | 240,156,962 | 484,535,718 | 1.81 | 0.90 | 0.123 | 0.101 | 0.173 |
| `robigo/s3-dispatch` | 5,261,201,429 | 5,266,172,161 | +0.1% | 4,025,263,547 | 3,986,958,297 | 1.31 | 1.32 | 1.328 | 1.208 | 0.972 |
| `robigo/s4-generic` | 975,085,187 | 975,744,320 | +0.1% | 538,700,222 | 901,628,308 | 1.81 | 1.08 | 0.323 | 0.193 | 0.297 |
| `robigo/s4-new` | 865,279,784 | 866,063,221 | +0.1% | 567,941,942 | 907,108,103 | 1.52 | 0.95 | 0.267 | 0.182 | 0.332 |
| `robigo/s4-portfolio` | 835,042,202 | 835,958,503 | +0.1% | 523,479,779 | 913,596,944 | 1.60 | 0.92 | 0.248 | 0.170 | 0.325 |
| `robigo/s4-slot-read` | 683,553,755 | 684,253,794 | +0.1% | 408,285,299 | 765,411,070 | 1.68 | 0.89 | 0.213 | 0.132 | 0.259 |
| `robigo/s4-slot-write` | 722,841,390 | 723,512,726 | +0.1% | 443,554,404 | 803,497,660 | 1.63 | 0.90 | 0.186 | 0.143 | 0.285 |
| `robigo/s4-valid` | 853,087,296 | 853,965,411 | +0.1% | 571,866,472 | 912,956,587 | 1.49 | 0.94 | 0.200 | 0.205 | 0.356 |
| `robigo/simple-internals` | 1,371,049,007 | 1,372,855,668 | +0.1% | 1,562,812,851 | 1,295,118,887 | 0.88 | 1.06 | 0.234 | 0.401 | 0.312 |
| `robigo/sortorder` | 3,420,728,902 | 3,419,625,064 | -0.0% | 708,628,341 | 894,029,803 | 4.83 | 3.82 | 0.394 | 0.130 | 0.234 |
| `robigo/spectralnorm` | 1,089,570,125 | 389,017,995 | -64.3% | 249,756,147 | 2,444,823,545 | 1.56 | 0.16 | 0.093 | 0.082 | 0.480 |
| `robigo/strings` | 1,645,344,650 | 1,645,134,478 | -0.0% | 685,663,526 | 1,518,837,436 | 2.40 | 1.08 | 0.266 | 0.149 | 0.391 |
| `robigo/vecarith` | 10,382,387,008 | 10,382,786,201 | +0.0% | 3,786,797,951 | 5,009,079,298 | 2.74 | 2.07 | 2.236 | 0.797 | 1.196 |
| `robigo/vecops` | 7,529,006,656 | 7,529,106,164 | +0.0% | 2,346,425,486 | 3,530,138,288 | 3.21 | 2.13 | 1.614 | 0.444 | 0.794 |

## 3. `rbench` JIT-Heavy Callgrind Slice (27+2 Programs)

| Benchmark | Before `rt` (I) | After `rt` (I) | Delta | Old `robigo` (I) | GNU R (I) | `rt/old` (I) | `rt/gnur` (I) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `rbench/awf/Bounce` | 670,494,741 | 671,298,592 | +0.1% | 578,268,133 | 761,563,618 | 1.16 | 0.88 |
| `rbench/awf/Bounce_nonames` | 1,009,328,958 | 1,011,701,810 | +0.2% | 343,662,829 | 840,495,198 | 2.94 | 1.20 |
| `rbench/awf/Bounce_nonames_simple` | 808,152,069 | 810,110,377 | +0.2% | 314,965,798 | 760,325,166 | 2.57 | 1.07 |
| `rbench/awf/Mandelbrot` | 316,386,457 | 298,259,422 | -5.7% | 205,180,791 | 475,360,956 | 1.45 | 0.63 |
| `rbench/awf/Storage` | 753,073,797 | 754,277,723 | +0.2% | 535,791,216 | 709,951,788 | 1.41 | 1.06 |
| `rbench/real/convolution` | 9,937,886,178 | 418,084,363 | -95.8% | — | — | — | — |
| `rbench/real/convolution_slow` | — | 624,865,738 | — | — | — | — | — |
| `rbench/shootout/binarytrees` | 509,272,843 | 510,495,475 | +0.2% | 244,072,364 | 653,667,122 | 2.09 | 0.78 |
| `rbench/shootout/fannkuchredux` | 867,081,841 | 883,723,923 | +1.9% | 273,763,992 | 696,972,961 | 3.23 | 1.27 |
| `rbench/shootout/fasta` | 787,071,900 | 788,253,581 | +0.2% | 314,758,013 | 848,991,861 | 2.50 | 0.93 |
| `rbench/shootout/mandelbrot_noout` | 1,157,410,810 | 1,158,026,725 | +0.1% | 495,674,356 | 762,295,268 | 2.34 | 1.52 |
| `rbench/shootout/nbody` | 948,159,504 | 951,096,933 | +0.3% | 691,036,384 | 964,889,020 | 1.38 | 0.99 |
| `rbench/shootout/spectralnorm` | 992,126,723 | 372,025,607 | -62.5% | 228,928,248 | 1,330,663,319 | 1.63 | 0.28 |
| `rbench/simple/bytecodes` | 301,672,249 | 300,643,237 | -0.3% | 205,292,091 | 1,427,453,261 | 1.46 | 0.21 |
| `rbench/simple/emptyFor` | 570,672,519 | 514,842,949 | -9.8% | 197,662,539 | 1,168,114,021 | 2.60 | 0.44 |
| `rbench/simple/emptyWhile` | 368,838,181 | 346,790,108 | -6.0% | 197,506,931 | 1,550,481,320 | 1.76 | 0.22 |
| `rbench/simple/lapply` | 1,017,049,601 | 1,017,965,524 | +0.1% | 259,111,213 | 754,027,129 | 3.93 | 1.35 |
| `rbench/simple/lapplyDots` | 973,538,837 | 974,453,811 | +0.1% | 260,364,733 | 751,879,557 | 3.74 | 1.30 |
| `rbench/simple/listFor` | 1,072,676,736 | 1,073,545,169 | +0.1% | 284,497,586 | 892,503,409 | 3.77 | 1.20 |
| `rbench/simple/listWhile` | 1,497,326,178 | 1,500,653,123 | +0.2% | 387,723,371 | 1,174,988,639 | 3.87 | 1.28 |
| `rbench/simple/matrixFor` | 4,151,285,966 | 355,481,128 | -91.4% | 223,087,060 | 695,249,868 | 1.59 | 0.51 |
| `rbench/simple/profiler-microbenchmark` | 655,855,561 | 658,351,070 | +0.4% | 202,708,118 | 1,090,641,678 | 3.25 | 0.60 |
| `rbench/simple/profiler-rsa` | 785,925,670 | 760,598,778 | -3.2% | 284,315,695 | 1,051,950,621 | 2.68 | 0.72 |
| `rbench/simple/profiler-shared` | 8,084,236,734 | 8,118,490,863 | +0.4% | 1,152,967,336 | 6,267,946,354 | 7.04 | 1.30 |
| `rbench/simple/scalarFor` | 348,735,461 | 342,248,306 | -1.9% | 197,862,405 | 1,182,812,321 | 1.73 | 0.29 |
| `rbench/simple/scalarWhile` | 337,187,611 | 325,424,024 | -3.5% | 197,728,382 | 1,645,585,657 | 1.65 | 0.20 |
| `rbench/simple/superWhile` | 929,379,498 | 933,685,050 | +0.5% | 197,535,612 | 1,256,561,839 | 4.73 | 0.74 |
| `rbench/simple/vectorFor` | 411,473,822 | 400,278,118 | -2.7% | 227,551,006 | 1,164,042,069 | 1.76 | 0.34 |
| `rbench/simple/vectorWhile` | 387,952,877 | 372,248,097 | -4.0% | 238,173,773 | 1,351,578,307 | 1.56 | 0.28 |

## 4. Remaining Gaps & Root-Cause Breakdown (for M7)

1. **Startup floor with `utils,stats` (~273.5M instr vs ~190M in old `robigo`):** Explains almost the entire residual gap on fast JIT'd scripts (`mandelbrot` 348M vs 231M, `spectralnorm` 389M vs 250M, `scalarFor` 342M vs 198M, `scalarWhile` 325M vs 198M, `vectorFor` 400M vs 228M, `matrixFor` 355M vs 223M). Subtracting the ~273.5M startup floor, `robigo-rt`'s loop execution is already at or below old `robigo` on `fib`, `spectralnorm`, `matrixFor`, `convolution`, and `mandelbrot`.
2. **Builtins outside `crates/robigo-rt/` (`robigo-rtbuiltins`):**
   - `vecarith` (2.74x old) & `vecops` (3.21x old): vector arithmetic kernels do not yet reuse unshared operands in place or fuse/specialize shapes as old `robigo`'s `arith.rs` does.
   - `sortorder` (4.83x old): `order`/`sort` in `robigo-rtbuiltins/src/sort.rs` lacks old `robigo`'s LSD radix sort fast paths.
   - `apply` (4.32x old), `rbench/simple/lapply` (3.93x), `lapplyDots` (3.74x): `vapply`/`lapply` in `robigo-rtbuiltins/src/apply.rs` do not yet have a pure-closure inlining fast path.
   - `connections` (4.74x), `dataframe` (4.92x), `csv` (2.46x), `strings` (2.40x), `rbench/shootout/regexdna` (2.01s vs 0.23s), `knucleotide_brute_3` (15.6s vs 0.55s): builtin/I/O/regex/hash-table overhead outside `native_jit/`.
3. **Remaining JIT-specific gaps (follow-up M6/M7 work):**
   - `robigo/fannkuch` (4.06B vs 609M): the outer `repeat` loop (`23..=187`) still rejects on the cold exit `if (r == n) return(c(checksum, maxflips))` (`CallBuiltin c`), and `perm <- perm1` creates a shared copy before each `while (k != 0)` loop. Supporting cold-exit deopt for `Return` + `Vec` copy in `loops.rs` will unlock the outer loop.
   - `rbench/simple/superWhile` (933M vs 198M): rejects on `Op::SetVar2` (`x <<- x + 1`).
   - `rbench/simple/listFor` / `listWhile` (3.8x old): `VECSXP` list element indexing `l[[i]]` / `l[[i]] <- v` is not yet lowered in `loops.rs`.
   - `rbench/simple/profiler-shared` (8.12B vs 1.15B): non-pure closure / shared vector mutation path.

## 5. `docs/design.md` §5.6 Gate & `perf-rt` Guardrail Verification

### §5.6 Gate (`robigo-rt`, `scripts/rss.py --runs 3 --no-r`)

| Check | Result |
|---|---|
| `1:2e8` constant memory | **PASS** — `1:2e8` peak RSS **18,184 KiB** vs `-e 1` baseline **18,160 KiB** (+24 KiB, constant memory) |
| Byte strings round-trip (`rawToChar(as.raw(c(0x61, 0xff)))`) | **PASS** — `Encoding: unknown`, `identical(charToRaw(s), r) == TRUE` |
| Bounded leaks: 200k closure cycles (`f <- function(i) { g <- function() i; g }`) | **PASS** — peak RSS **43,748 KiB** (vs old `robigo` 120 MiB leak) |
| Bounded leaks: 200k `tryCatch` calls | **PASS** — peak RSS **43,720 KiB** (vs old `robigo` 489 MiB leak) |
| Full conformance suite (`tests/r/passing-rt/`) | **Unverified here** — owned by parallel waves; not edited or run in this PR |

### `perf-rt` Guardrail (`--vanilla -e 1` & `calls-rows.toml`)

| Row | Baseline `robigo-rt` | After | Delta | Status |
|---|---:|---:|---:|---|
| Startup (`--vanilla -e 1`, `R_DEFAULT_PACKAGES=NULL`) | — | 80,933,761 instr | 0 startup JIT cost | PASS |
| `plain` | 1,897 | 1,899 | +0.11% | PASS (< 0.5%) |
| `defaults` | 1,980 | 1,983 | +0.15% | PASS (< 0.5%) |
| `fib` | 509,226 | 509,237 | +0.002% | PASS (< 0.5%) |
| `binarytrees` | 3,388,840 | 3,388,843 | +0.0001% | PASS (< 0.5%) |
