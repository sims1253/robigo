# 2026-12-06 — Wave 6B: Builtin Performance Burn-Down

## Context

Following the M6 audit (Wave 6A), `robigo-rt` trailed old `robigo` on builtin-dominated benchmarks (`sortorder`, `vecarith`, `vecops`, `apply`, `strings`, plus `rbench` regex/lapply workloads). This ledger records the targeted builtin and call-dispatch optimizations on branch `perf/m6-wave6b-builtins` (base `d39ae7924`), measured on Linux x86-64 (24 cores) with `--release` (`robigo-rt --vanilla --slave`).

## Summary of Changes

1. **`sortorder` (`crates/robigo-rtbuiltins/src/sort/radix.rs`, `sort.rs`)**:
   - Replaced `Vec<i64>`/`Vec<bool>` + `slice::sort_by` in `.Internal(radixsort)` with O(n) sorted/strictly-reversed shortcuts, `u32` index permutation, counting sort (`icount`) for narrow ranges, 11-bit LSD radix sort on packed `(key, pos)` words for <=32-bit ranges, MSD radix sort with 32-element insertion-sort cutoff for 64-bit ranges, `Char` pointer-hashed string ranking (`csort_pre`), and `stackgrps` elision on the final column when `!retgrp`.
   - Added fast `i32`/`f64` paths in `.Internal(sort)` (`sort_i32_slice`, `sort_f64_slice`) with sorted/reversed shortcuts, counting/LSD radix sort for integers, and `total_cmp` when no NaN or `-0.0` is present (falling back to Shell sort otherwise to preserve exact `-0.0`/`0.0` and NaN order).
2. **`vecarith` & `vecops` (`crates/robigo-rtcore/src/edit.rs`, `crates/robigo-rtbuiltins/src/{arith.rs,kernel/arith.rs,math.rs,relop.rs,summary.rs,seq.rs}`)**:
   - Added safe `Cx::with_reused` and `Cx::with_reused_pair` helpers in `robigo-rtcore` honoring `REFCNT == 0` (`!maybe_referenced()`), `!no_inplace()` (`ROBIGO_NO_INPLACE=1`), `!rtrace()` (`tracemem`), non-ALTREP, and disjointness (`dst != other`).
   - Specialized `kernel::arith::real_binary` and `real_binary_inplace` by operator (`+`, `-`, `*`, `/`) with branchless SIMD-friendly loops and `#[cold] #[inline(never)]` NaN repair preserving exact SSE destination payload semantics (`nan::add/sub/mul/div`), plus zero-repair fast paths for finite (and non-zero for `*`/`/`) scalar operands.
   - Wired in-place reuse into `arith.rs` (`r_binary`, `r_unary` negation), `math.rs` (`math1`, `do_abs`); eliminated `reals()` `.to_vec()` copy in `math1`; monomorphized hot `do_math1` kernels; replaced `rsqrt`'s 12-iteration loop with `f64::sqrt`.
   - Lifted `RelOp` dispatch outside `zip2` in `relop.rs` (`relop_real_vec`, `relop_int_vec`).
   - Switched `summary.rs::rsum` (`!na.rm`) to `LDouble::ZERO.sum_from(xs)` (keeping the x87 accumulator in `st(0)`).
   - Added division-free `lx == 1` and `each == 1` slice-copy fast paths in `seq.rs::rep4` (used by `ifelse`).
3. **`apply` / `lapply` / `vapply` (`crates/robigo-rt/src/{args.rs,apply.rs}`, `crates/robigo-rtbuiltins/src/apply.rs`)**:
   - Added positional-only fast path in `args::match_args` when all actuals are untagged, fit within formals, and no `...` precedes them.
   - Added direct element extraction in `apply::force_x_i` for plain unclassed vectors (`INTSXP`, `REALSXP`, `LGLSXP`, `RAWSXP`, `VECSXP`, `STRSXP`, including compact integer sequences), bypassing `do_subset2_dflt`.
   - Added direct scalar store fast path in `do_vapply` when `common_len == 1` and `!val.is_altrep()`.
4. **`strings` / `regex` (`crates/robigo-rtbuiltins/src/grep/{mod.rs,grep.rs,sub.rs,regexpr.rs}`)**:
   - Promoted non-empty literal POSIX ERE patterns (no ERE metacharacters) in byte-mode case-sensitive `grep`/`grepl`, `sub`/`gsub` (when replacement has no `\`), and `regexpr`/`gregexpr` to fixed substring search.
   - Added a 32-entry per-isolate PCRE2 compiled-regex cache (`Cx::ext::<PcreCache>`, zero `static mut` / `thread_local!`).
   - Eliminated per-call `Vec<Char>` copies in `grep`/`sub`/`regexpr` and made `tre_sub`/`perl_sub` output buffers lazy-allocated on first match.

## Measurements (Before vs After)

### Callgrind Instruction Counts (`Ir`)

| Benchmark | Before `Ir` | After `Ir` | Ratio | Change | Output (matches GNU R 4.6.2) |
|---|---:|---:|---:|---:|---|
| `startup` (`--vanilla -e 1`, warm db) | 683,993,287 | 682,317,714 | 0.998× | -0.25% | `[1] 1` |
| `benchmarks/suite/sortorder.R` | 3,830,835,803 | 1,395,735,269 | 0.364× | -63.6% | `3163280` |
| `benchmarks/suite/vecarith.R` | 10,825,971,379 | 5,127,649,877 | 0.474× | -52.6% | `6982974846.144921` |
| `benchmarks/suite/vecops.R` | 8,013,178,304 | 3,294,038,603 | 0.411× | -58.9% | `358912371714.186829` |
| `benchmarks/suite/apply.R` | 2,767,341,751 | 2,434,762,510 | 0.880× | -12.0% | `2666984541997.0` |
| `benchmarks/suite/strings.R` | 2,016,693,965 | 1,864,795,786 | 0.925× | -7.5% | `201021770` |

### Wall Time (median of 3 runs)

| Benchmark | Before (s) | After (s) | Speedup |
|---|---:|---:|---:|
| `sortorder.R` | 0.6337 | 0.2544 | 2.49× |
| `vecarith.R` | 2.8538 | 0.9476 | 3.01× |
| `vecops.R` | 1.9430 | 0.5924 | 3.28× |
| `apply.R` | 0.6843 | 0.3780 | 1.81× |
| `strings.R` | 0.4188 | 0.2965 | 1.41× |

## Verification

- `cargo test --release -p robigo-rtbuiltins`: all unit, hooks, isolates, match_args, and oracle tests pass.
- `rt_conformance` against GNU R 4.6.2: `sort` (19/19), `arith`, `apply`, `strings`, `unique`, `subset` (57/57), `grep`, `math`, `relop`, `summary`, `tracemem` all pass.
- Mode checks: `ROBIGO_NO_INPLACE=1` (`tests/rt/arith`), `ROBIGO_MATERIALIZE=1` (`tests/rt/sort`, 14/14), and `ROBIGO_GCTORTURE=1` sanity suite all pass.
- `scripts/lint-job.sh`: green.
