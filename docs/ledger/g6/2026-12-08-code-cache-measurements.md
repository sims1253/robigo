# G6 #377: what a cross-run code cache could save (measurements)

Settles the "measure first" half of #377 for the G3 runtime. The design and
the decision are in `docs/code-cache.md`. The earlier pass on the old
runtime (`docs/ledger/spare-cores.md`, Q2, main 2a5ff0b3) does not carry
over: that JIT, its thresholds and the boot path are gone.

## Machine, build, commit

- **Commit:** main a1652ca9b (this branch's base).
- **Binary:** `scripts/build.sh` (release profile, never `--quick`), tree
  from `scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo`, with the
  `.rtc` translation cache beside it (`.robigo/rt-home-db-cache`: base,
  compiler, graphics, grDevices, grid, methods, stats, tools, utils).
- **Machine:** a Colab VM: Intel Xeon @ 2.20 GHz, 12 vCPUs, 52 GB, Ubuntu
  24.04 (glibc 2.39), valgrind 3.22.0, Rust 1.100.0. It ran natively, not
  in the trixie chroot. Nothing here is compared with CI's numbers, and
  glibc's CPU dispatch moves libc's share a little, so compare only within
  these tables.
- **Instructions:** exact callgrind counts. They do not depend on load, so
  the census ran 10 jobs at a time.
- **Wall times:** taken with the machine otherwise idle. Per-program runs
  are the median of 5 sequential runs; the anchors are hyperfine with 30
  runs and 3 warm-ups. Spread is in the tables.
- **Environment:** that of `scripts/perf.py` (`LANGUAGE=en`,
  `LC_ALL=C.UTF-8`, `TZ=UTC`, no user profile or environ,
  `R_DEFAULT_PACKAGES=utils,stats`).

## Method

1. **Census** (`scripts/code-cache-census.py`, committed). One callgrind
   run per workload, with the JIT's own counts
   (`ROBIGO_JIT_OPT=report`, `ROBIGO_JIT_STATS=1`,
   `ROBIGO_TRANSLATION_CACHE_STATS=1`). It records the inclusive
   instructions of each kind of compile work a cache could skip:
   - `native`: Cranelift Tier 1. `compile_loop`, `compile_closure`,
     `compile_ast_apply_closure` and `Engine::new`, less
     `compile_pure_callee`, which the first two call.
   - `rjit`: GNU R JIT compiles routed to cmp.R.
   - `ircomp`: robigo-rt's IR compiler.
   - `transl`: BCODESXP to IR, which includes `.rtc` hits.

   The workloads:
   - startup (`-e 1`) and five more `library()` starts;
   - four short scripts typical of `Rscript` use (`data/code-cache/rscript-*.R`);
   - all 93 programs of `benchmarks/` (both suites of `benchmarks.toml`);
   - two installed CRAN packages, loaded and used. R6 2.6.1 is pure R and
     glue 1.8.0 has C code. Both were installed with
     `robigo CMD INSTALL --library=…`, which byte-compiles them;
     `data/code-cache/pkg-*.R`. magrittr 2.0.4 failed to install and is not
     used.

   The same census with `ROBIGO_JIT_OPT=eager` (threshold 0) on the 36
   programs that compile, plus startup and the scripts.
2. **Split** of the census's callgrind files with `callgrind_annotate
   --inclusive=yes` into:
   - fresh translation: `Comp::translate`;
   - `.rtc` hit materialization: `tcache::decode_resolve_body`;
   - lazy-load fetch and unserialize: `serialize::do_lazyload_dbfetch`;
   - Cranelift codegen: `JITModule::define_function_with_control_plane`;
   - loop analysis: `analyze_loop`.

   (`data/code-cache/split.json`.)
3. **Probe** (throwaway, not committed). A patch to `native_jit` logs one
   line per Cranelift compile when `G6_JIT_LOG=1`, after
   `finalize_definitions`. Each line has:
   - code bytes (`compiled_code().code_buffer()`);
   - relocations by kind and target (helper / JIT function / libcall);
   - wall ns of the whole compile, of `define_function` and of
     `finalize_definitions`.

   The probe also times the load a cache would do instead, as a mean over
   200 rounds:
   - mmap an anonymous RW region;
   - copy the bytes;
   - patch every relocation with an absolute value;
   - mprotect RX, then munmap.

   It also times SipHash over the bytes, a stand-in for an integrity hash.
   It ran on the 36 programs that compile, 5 times each. Each run was
   repeated without the log and with `ROBIGO_JIT=0`.
   (`data/code-cache/probe-lines.txt.gz`, `probe-per-program.json`.)
   The patch has a new `native_jit/g6probe.rs` (90 lines) and a timer
   around the three `define_function` sites.
4. **Cranelift settings** (throwaway): the same probe binary with
   `opt_level` and `regalloc_algorithm` read from the environment. It ran
   on the 17 programs whose compiles take ≥ 2 ms, 5 wall runs each and one
   callgrind run per setting. Every setting gave the same output as the
   default (`data/code-cache/cranelift-settings.json`). The log's own
   overhead is in every column of that table alike: it is about 8 ms and
   about 57M instructions on nbody, from the 200-round load loop. Compare
   that table's columns with each other only.

## Results

### Startup, short scripts, package loads: nothing native to cache

| workload | wall (hyperfine, 30 runs) | instr | native compiles | native instr |
|---|---:|---:|---:|---:|
| `-e 1` (utils, stats) | 79.1 ± 1.4 ms | 220.7M | 0 | 0 |
| `-e 'library(R6)'` | 85.6 ± 1.5 ms | 238.1M | 0 | 0 |
| `-e 'library(glue)'` | 157.6 ± 1.1 ms | 530.4M | 0 | 0 |
| `-e 'library(stats4)'` | 216.2 ± 2.5 ms | 723.8M | 0 | 0 |
| `rscript-data.R` | 119.8 ± 1.0 ms | 371.8M | 0 | 0 |
| `rscript-sim.R`, `-text`, `-apply` | — | 558.2M, 484.3M, 2,377.9M | 0 | 0 |
| `pkg-r6.R`, `pkg-glue.R` | — | 366.0M, 2,810.6M | 0 | 0 |
| `library(compiler/tools/parallel/splines)` | — | 227–298M | 0 | 0 |

Other facts:
- **No native compile during startup.** The JIT engine is not even
  created then (`Engine::new` never runs), so a native cache saves
  exactly 0 on startup.
- **`rscript-sim.R`'s loop is rejected.** Its body calls `runif`, so it
  also compiles nothing.
- **cmp.R ran no compiles anywhere** (`rjit` = 0 in every run).
- **IR compiles cost 2.2–12.3M per run** (0.4–1.0%).

Where the repeated per-run work goes instead (callgrind, inclusive):

| workload | lazy-load fetch + unserialize | fresh BC translation | `.rtc` hit materialization |
|---|---:|---:|---:|
| `-e 1` | 51.2M (23.2%) | 0.64M (0.29%) | 5.54M |
| `library(R6)` | 53.5M (22.5%) | 1.70M (0.71%) | 5.97M |
| `library(glue)` | 250.1M (47.2%) | 5.90M (1.11%) | 6.25M |
| `library(stats4)` | 342.5M (47.3%) | 28.58M (3.95%) | 6.14M |
| `rscript-data.R` | 84.4M (22.7%) | 17.99M (4.84%) | 9.16M |
| `pkg-r6.R` | 59.2M (16.2%) | 3.67M (1.00%) | 6.00M |
| `pkg-glue.R` | 256.9M (9.1%) | 9.05M (0.32%) | 6.77M |
| benchmark `s4-portfolio` | 287.7M (39.9%) | 53.44M (7.42%) | 6.13M |
| benchmark `s4-generic` | 277.8M (32.4%) | 41.82M (4.88%) | 6.12M |

- **The existing `.rtc` cache already took the translations it covers.**
  The startup makes 857 hits and translates only 0.64M fresh.
- **Fresh translation is what `.rtc` does not cover:**
  - stats4, parallel and splines are in the tree but have no `.rtc`;
  - installed packages have none (`R CMD INSTALL` writes none);
  - byte code made at run time (methods' generics in the S4 benchmarks;
    promise codes with new frame shapes).
- **Suite-wide**, a free fresh translation would give a geomean of 1.009×
  on the 93 benchmarks. The maximum is s4-portfolio, at 7.4%.

### The 93 benchmarks: native compile share

- **How many compile:** 36 of the 93 compile native code, 74 compiles in
  all (779M instructions).
- **Share of the run:**

  | native compile share | programs |
  |---|---:|
  | > 1% | 19 |
  | > 5% | 8 |
  | > 10% | 6 |

- **Suite-wide bound:** if every native compile were free, the geomean
  would be 1.020×. That is the upper bound for a perfect native-code
  cache on this suite, cold first runs not counted.

| program | loops/closures | instr | native compile instr | share | codegen (`define_function`) | code bytes | compile ms (median of 5; min–max) | run ms (median of 5) | run ms with `ROBIGO_JIT=0` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| robigo/nbody | 6/0 | 541.6M | 223.23M | 41.22% | 184.5M | 83,228 | 37.72 (37.45–38.15) | 127.7 | 2,447.4 |
| robigo/fannkuch | 4/0 | 387.6M | 75.22M | 19.41% | 67.2M | 25,704 | 15.16 (14.93–15.74) | 105.7 | 845.0 |
| robigo/mandelbrot | 3/0 | 295.8M | 44.54M | 15.06% | 35.8M | 15,664 | 9.08 (8.83–9.35) | 88.9 | 276.7 |
| rbench/shootout/spectralnorm_naive | 4/2 | 316.0M | 41.85M | 13.25% | 36.9M | 16,816 | 14.20 (14.07–14.56) | 96.4 | 349.4 |
| robigo/spectralnorm | 4/1 | 336.8M | 39.98M | 11.87% | 34.7M | 16,048 | 11.83 (11.67–11.86) | 94.2 | 407.2 |
| rbench/shootout/nbody_naive | 5/0 | 1,175.0M | 118.27M | 10.07% | 100.0M | 44,477 | 21.57 (20.81–23.41) | 219.3 | 294.5 |
| rbench/shootout/fannkuchredux_naive | 4/0 | 548.2M | 50.86M | 9.28% | 45.4M | 19,240 | 10.41 (10.35–10.79) | 130.3 | 147.8 |
| rbench/real/convolution | 2/0 | 363.8M | 21.55M | 5.92% | 19.1M | 8,023 | 4.62 (4.60–4.65) | 94.4 | 1,321.0 |
| rbench/simple/matrixFor | 2/0 | 288.4M | 13.77M | 4.78% | — | 5,356 | 3.30 (3.24–3.30) | 93.3 | 188.6 |
| rbench/shootout/pidigits | 3/0 | 477.9M | 17.41M | 3.64% | — | 7,056 | 4.45 (4.26–4.64) | 139.3 | 135.0 |
| rbench/simple/bytecodes | 1/0 | 246.3M | 8.68M | 3.52% | — | 2,832 | 1.71 | 81.8 | 138.7 |
| rbench/shootout/spectralnorm | 2/1 | 315.4M | 9.83M | 3.12% | — | 3,920 | 5.57 | 95.2 | 371.5 |
| robigo/na-entry-alternation | 1/0 | 348.8M | 9.69M | 2.78% | — | 3,630 | 2.38 | 95.1 | 437.3 |
| rbench/awf/Mandelbrot | 1/0 | 244.0M | 4.99M | 2.05% | — | 1,552 | 1.29 | 81.4 | 81.8 |
| rbench/simple/profiler-shared | 1/3 | 359.9M | 6.36M | 1.77% | — | 1,929 | 14.09 | 96.1 | 1,119.0 |
| rbench/shootout/fannkuchredux | 1/0 | 821.8M | 13.88M | 1.69% | — | 5,384 | 3.07 | 179.3 | 176.2 |
| rbench/real/convolution_slow | 1/0 | 574.2M | 8.45M | 1.47% | — | 3,376 | 2.08 | 138.1 | 944.5 |
| rbench/shootout/spectralnorm_alt_3 | 2/0 | 1,562.5M | 20.28M | 1.30% | — | 7,680 | 4.48 | 258.5 | 251.5 |
| rbench/shootout/fastaredux | 1/0 | 545.5M | 7.00M | 1.28% | — | 2,584 | 1.82 | 136.3 | 137.2 |
| 17 more (simple/*, lapply, fib, apply, fasta*) | 1–2 | — | 0.24–7.0M | 0.09–0.98% | — | 80–2,682 | 0.35–1.78 | — | — |

The full rows are in `data/code-cache/census-all.json` and
`probe-per-program.json`.

**Per compile** (370 compiles logged, 74 distinct × 5 runs):

| | min | median | mean | max |
|---|---:|---:|---:|---:|
| code bytes | 80 | 2,280 | 3,929 | 32,968 |
| relocations | 0 | 2 | 3 | 8 |
| whole compile (wall) | 0.34 ms | 1.74 ms | 2.52 ms | 14.84 ms |
| `define_function` (Cranelift codegen) | 0.28 ms | 1.20 ms | 1.93 ms | 12.58 ms |
| `finalize_definitions` | 6.0 µs | 8.5 µs | 8.7 µs | 22.8 µs |
| simulated load (mmap+copy+patch+mprotect+munmap) | 7.9 µs | 9.7 µs | 10.7 µs | 23.6 µs |
| SipHash of the bytes | 0.03 µs | 0.67 µs | 1.15 µs | 9.4 µs |

- **Compile against load:** a compile costs about 640 ns per byte of
  output, the load about 2.7 ns. Median for median, the load is about
  180× cheaper than the compile.
- **Analysis is not the cost.** On nbody, `analyze_loop` is 1.44M of the
  223M, CLIF building about 37M, and codegen (`define_function`) 184.5M
  (83%). Inside codegen, `regalloc2` is 115.8M.

### Relocations: what the code embeds

All 940 relocations of the 370 compiles are of two kinds:

| kind | count | target |
|---|---:|---|
| `Abs8` | 865 | the 8 runtime helpers (`robigo_jit_poll_check`, `r_pow`, `myfmod`, `myfloor`, `math1`, `logbase`, `list_set_scalar`, `list_get_scalar`), declared `Linkage::Import`, so not colocated and called through an absolute 64-bit address |
| `X86CallPCRel4` | 75 | another function of the same `JITModule`: a loop calling a compiled pure callee, a closure calling itself or a sub-callee (`Linkage::Local`, colocated) |

The code embeds nothing else:
- 0 libcalls: SSE4.1 rounding was available, so Cranelift called no libm.
- 0 data objects.
- 0 heap addresses. Every R value is reached through the call's
  arguments: `JitCtx`, the scalar and vector descriptor arrays, and the
  register spill area.
- Numeric constants are immediates or in the function's own constant
  pool, which is addressed PC-relative inside its buffer and has no
  relocation.

The compiled entry's *metadata* does hold run-specific `Sexp`s: symbols in
`VarSpec`, `CalleeGuard` and `FreeScalarGuard`, and guard lists. The
analysis (`analyze_loop`/`analyze_closure`) rebuilds all of it, at 1.44M
of nbody's 223M.

### Tier-up timing (`ROBIGO_JIT_OPT=eager`)

Threshold 0 and a back-edge check at every iteration changed the totals
(eager − default) as follows:
- **Gains:**
  - nbody_naive: 1,175.0M → 643.6M (−45%);
  - profiler-rsa: −26%;
  - profiler-shared: −9%;
  - fasta_naive: −5%;
  - convolution_slow: −4%.
- **Losses:**
  - fannkuch: 387.6M → 2,943.1M (7.6×; per-entry overhead, as in
    `spare-cores.md`);
  - listFor: 2.7×;
  - listWhile: 3.3×;
  - pidigits: +4%, with 8 compiles instead of 3.
- **Scripts and startup:** unchanged.

Earlier tier-up is worth up to 45% on some programs. That is a question
of thresholds and of compiling ahead (#376), not of a cache. A cache only
makes a compile that is decided anyway cost less.

### What a background compiler (#375) would hide: estimated

A compile on another thread does not stall the evaluator. The hot loop
then runs in the VM until the code is installed, so the critical path
shortens only by compile time × (native speed / VM speed) of the code
running meanwhile.
- **How r is estimated:** r = (run − startup − compile) / (run with
  `ROBIGO_JIT=0` − startup), whole run, startup 79.1 ms. This is an
  estimate. It treats each program as one hot loop.
- **When r ≈ 1** the native code is no faster than the VM. #375 then hides
  the whole compile, and so would not compiling at all.

| program | run ms | compile ms | `ROBIGO_JIT=0` ms | r (est.) | #375 hides ≈ (est.) | perfect cache saves ≈ compile − load | % of run |
|---|---:|---:|---:|---:|---:|---:|---:|
| robigo/nbody | 127.7 | 37.72 | 2,447.4 | 0.005 | 0.17 ms | 37.57 ms | 29.4% |
| rbench/shootout/nbody_naive | 219.3 | 21.57 | 294.5 | 0.55 | 11.9 ms | 21.45 ms | 9.8% |
| robigo/fannkuch | 105.7 | 15.16 | 845.0 | 0.015 | 0.23 ms | 15.08 ms | 14.3% |
| rbench/shootout/spectralnorm_naive | 96.4 | 14.20 | 349.4 | 0.012 | 0.16 ms | 14.09 ms | 14.6% |
| rbench/simple/profiler-shared | 96.1 | 14.09 | 1,119.0 | 0.003 | 0.04 ms | 14.02 ms | 14.6% |
| robigo/spectralnorm | 94.2 | 11.83 | 407.2 | 0.010 | 0.12 ms | 11.73 ms | 12.5% |
| rbench/shootout/fannkuchredux_naive | 130.3 | 10.41 | 147.8 | 0.59 | 6.2 ms | 10.34 ms | 7.9% |
| robigo/mandelbrot | 88.9 | 9.08 | 276.7 | 0.004 | 0.03 ms | 9.02 ms | 10.1% |
| rbench/shootout/spectralnorm | 95.2 | 5.57 | 371.5 | 0.036 | 0.20 ms | 5.52 ms | 5.8% |
| rbench/real/convolution | 94.4 | 4.62 | 1,321.0 | 0.009 | 0.04 ms | 4.58 ms | 4.9% |

Where compile time matters (native ≫ VM), #375 hides almost none of it.
A cache, or a faster codegen, is the only thing that removes it.

### Faster Cranelift settings instead of a cache

Medians of 5, from the probe binary (log overhead in every column alike).
Cells are compile ms / run ms / instructions:

| program | default: compile ms / run ms / instr | single_pass | opt_level=none | both |
|---|---|---|---|---|
| robigo/fannkuch | 15.45 / 119.7 / 404.7M | 9.10 / 123.0 / 431.8M | 12.54 / 119.9 / 417.4M | 6.73 / 125.3 / 454.8M |
| robigo/mandelbrot | 9.01 / 98.7 / 305.8M | 5.86 / 98.6 / 312.3M | 7.55 / 96.4 / 301.7M | 4.51 / 99.9 / 323.4M |
| robigo/na-entry-alternation | 2.36 / 97.4 / 350.7M | 1.49 / 102.0 / 383.9M | 1.81 / 99.3 / 370.1M | 1.09 / 104.4 / 416.6M |
| robigo/nbody | 37.46 / 150.3 / 598.4M | 22.63 / 154.2 / 609.0M | 32.29 / 150.4 / 605.6M | 17.74 / 156.6 / 638.6M |
| robigo/spectralnorm | 11.94 / 108.4 / 345.5M | 8.17 / 112.3 / 369.6M | 10.03 / 108.0 / 338.7M | 7.02 / 115.2 / 372.9M |
| rbench/shootout/fannkuchredux | 3.12 / 187.6 / 824.6M | 1.86 / 186.6 / 820.2M | 2.58 / 185.9 / 822.2M | 1.35 / 183.8 / 818.0M |
| rbench/shootout/fannkuchredux_naive | 10.79 / 141.8 / 558.4M | 6.15 / 140.1 / 552.3M | 8.75 / 139.7 / 551.2M | 4.28 / 138.8 / 545.5M |
| rbench/shootout/nbody_naive | 20.97 / 236.7 / 1203.9M | 12.77 / 234.4 / 1183.3M | 17.23 / 232.5 / 1185.7M | 9.69 / 232.3 / 1170.7M |
| rbench/shootout/pidigits | 4.55 / 148.3 / 481.9M | 3.04 / 148.3 / 477.8M | 3.74 / 146.8 / 479.7M | 2.25 / 145.8 / 474.9M |
| rbench/shootout/spectralnorm | 5.60 / 102.7 / 317.6M | 4.76 / 103.4 / 328.3M | 4.88 / 102.7 / 316.9M | 4.03 / 105.2 / 330.1M |
| rbench/shootout/spectralnorm_alt_3 | 4.54 / 258.5 / 1566.6M | 2.77 / 257.2 / 1563.0M | 3.54 / 255.7 / 1561.9M | 2.02 / 256.7 / 1557.7M |
| rbench/shootout/spectralnorm_naive | 14.14 / 111.9 / 325.1M | 10.83 / 113.1 / 327.8M | 12.27 / 108.1 / 319.6M | 9.12 / 112.6 / 330.6M |
| rbench/simple/matrixFor | 3.37 / 101.9 / 291.3M | 2.07 / 105.6 / 303.8M | 2.68 / 103.2 / 292.6M | 1.48 / 105.7 / 302.2M |
| rbench/simple/profiler-rsa | 2.17 / 172.8 / 706.3M | 1.57 / 171.5 / 705.0M | 1.75 / 172.7 / 705.0M | 1.21 / 173.7 / 703.8M |
| rbench/simple/profiler-shared | 14.72 / 107.6 / 361.2M | 13.68 / 112.6 / 394.1M | 13.71 / 107.6 / 370.7M | 12.90 / 114.1 / 411.8M |
| rbench/real/convolution | 4.68 / 101.8 / 368.0M | 2.76 / 107.6 / 413.7M | 3.72 / 101.6 / 365.2M | 2.00 / 110.1 / 416.9M |
| rbench/real/convolution_slow | 2.13 / 141.5 / 576.1M | 1.36 / 147.4 / 617.6M | 1.65 / 142.1 / 586.7M | 1.00 / 148.9 / 639.5M |

- **Compile time:** `single_pass` cuts it by 7–43%, and both settings
  together by 12–60%.
- **Code quality:** the generated code is worse. The totals grow by up to
  +12% under `single_pass` (convolution) and +19% under both
  (na-entry-alternation; convolution +13%, profiler-shared +14%,
  convolution_slow +11%, nbody +7%).
- **Wall time:** it does not improve on the programs with the most
  compile. nbody runs 150.3 ms by default against 156.6 ms with both.
- **Verdict:** a cheaper codegen does not replace a cache. A cache keeps
  the optimized code and drops the compile.

## Measured and estimated

- **Measured:**
  - every instruction count;
  - per-compile bytes, relocations and wall times;
  - the load microbenchmark (in-process: anonymous memory, no file I/O,
    no key computation);
  - the hyperfine anchors;
  - the eager and Cranelift-setting runs.
- **Estimated:**
  - #375's hidden share: the r model above;
  - a real cache hit's cost: analysis (measured 1.44M of 223M on nbody)
    + key hash + a file read + `define_function_bytes` + finalize, taken
    as about 1% of the compile;
  - instructions converted to ms for the translation rows (none quoted).
- **Not measured:**
  - a package test suite under testthat: none was installed, and package
    loads and use were measured instead;
  - wall times on 2 cores and on ≥ 8 idle cores;
  - the cost of writing cache entries.

## Reproduce

```sh
scripts/build.sh && scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo
scripts/perf.py fetch
D=docs/ledger/g6/data/code-cache
scripts/code-cache-census.py --jobs 10 \
  --expr 1 --expr 'library(compiler)' --expr 'library(tools)' --expr 'library(parallel)' \
  --expr 'library(splines)' --expr 'library(stats4)' \
  --script $D/rscript-data.R --script $D/rscript-sim.R --script $D/rscript-text.R --script $D/rscript-apply.R \
  --keep /tmp/cg --out /tmp/census-all.json
ROBIGO_JIT_OPT=eager scripts/code-cache-census.py --filter '<the 36 programs>' --out /tmp/census-eager.json
robigo CMD INSTALL --library=/tmp/lib R6_2.6.1.tar.gz glue_1.8.0.tar.gz     # from CRAN
R_LIBS=/tmp/lib scripts/code-cache-census.py --no-suites --script $D/pkg-r6.R --script $D/pkg-glue.R \
  --expr 'library(R6)' --expr 'library(glue)'
# the split: callgrind_annotate --inclusive=yes --threshold=100 --auto=no /tmp/cg/X.cg, the symbols above
# the probe: a throwaway patch, described under Method, 3.
```
