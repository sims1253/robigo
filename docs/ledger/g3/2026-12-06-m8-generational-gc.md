# 2026-12-06: M8 generational collection decided (adopt sticky-mark-bits generational GC)

Milestone M8 (`docs/g3.md` §13 "large live heap" & §14.2) requires:

1. **Large live heap bar**: 4 GB live with steady short-lived allocation; GC time and total time ≤ GNU R 4.6.2's; p99 and max pause reported (decides M8's generational collection).
2. **Scalar-heavy row (X3 reopening condition)**: a large live heap made mostly of length-1 vectors (`docs/ledger/g3/2026-12-02-x3-decision.md`).

## Decision

1. **Adopt sticky-mark-bits generational collection** in `crates/robigo-heap/` (default on; `ROBIGO_GC_GEN=0` disables it for A/B measurement).
2. **Do not reopen X3 (`h32`/`n48` stands)**: generational GC already puts `robigo-rt` (`h32`/`n48`) 1.30× ahead of GNU R 4.6.2 in total wall time and 1.57× ahead in GC time on the 50M-scalar row, and `h24-n48`'s regression on `henv` (+1.3% to +2.3%) and `plist` (+0.5% to +2.4%, GC time +5.7% to +7.1%) violates X3's second reopening condition.

## Hardware and binaries

- **Machine**: AMD Ryzen 9 5900X (12 cores / 24 threads), 47 GiB RAM, Linux x86_64.
- **Rival**: GNU R 4.6.2 (`~/.cache/robigo-research/R-4.6.2/bin/Rscript`, `R_DEFAULT_PACKAGES=NULL`, `LC_ALL=C`).
- **`robigo-rt` before**: release build of `robigo-rt` from branch base (`232716ae2`), full-heap mark-sweep collector.
- **`robigo-rt` after**: release build of `robigo-rt` on `feat/m8-wave8e-generational-gc`, sticky-mark-bits generational collector.

## Benchmarks and commands

Two reproducible workloads were added under `benchmarks/gc/`:

- `benchmarks/gc/large-live-heap.R`: builds a >4 GB live mixed session heap (350 × 1M double vectors = 2.8 GB, a 20M-element list of length-1 integers, 2M unique cached strings, and a 100k-binding hashed environment — **4,254 MiB live on `robigo-rt`**, **4,296 MiB on GNU R** after `gc()`), then executes 600 iterations of steady short-lived allocation (~8 MB vector + 2,000-element list per iteration, ~4.8 GB churn) with `gcinfo(TRUE)` enabled so every steady-phase collection (including sub-ms ones) is counted alongside `gc.time()[3]` deltas.
- `benchmarks/gc/scalar-heavy-heap.R`: builds a ~3.4 GB scalar-heavy live heap of 50M length-1 integers in a list (**3,437 MiB live** on both runtimes after `gc()`), then executes 600 iterations of steady short-lived allocation (~4.8 GB churn) with `gcinfo(TRUE)` enabled.

Exact commands:

```bash
# Interleaved GNU R 4.6.2 vs robigo-rt (after), 3 runs each:
python3 benchmarks/gc/run.py --robigo .robigo/bin/robigo-rt-gen --runs 3

# Baseline robigo-rt (before), 3 runs:
python3 benchmarks/gc/run.py --robigo .robigo/bin/robigo-rt-base --no-r --runs 3
```

## Results (3-run medians)

### Row 1: >4 GB live mixed heap (`benchmarks/gc/large-live-heap.R`)

| Runtime | Live after `gc()` (MiB) | Total wall (s) | Steady wall (s) | GC time (s) | GC events | p50 pause (ms) | p99 pause (ms) | max pause (ms) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| GNU R 4.6.2 | 4,296 | 9.89 | 1.98 | 0.094 | 2 | 47.0 | 48.0 | 48.0 | 6,190 |
| `robigo-rt` before (full mark-sweep) | 4,254 | 9.77 | 4.68 | 1.038 | 4 | 207.0 | 413.0 | 413.0 | 6,209 |
| **`robigo-rt` after (generational)** | **4,254** | **8.62** *(8.62 / 9.36 / 7.97; faster than GNU R in 3/3 interleaved pairs)* | 3.89 | **0.016** | 4 | **4.0** | **5.0** | **5.0** | **6,195** |

Deltas vs baseline and GNU R on Row 1:
- **Total wall time**: `9.77 s → 8.62 s` (**1.13× faster** than baseline; **1.15× faster** than GNU R's `9.89 s`, winning 3/3 interleaved pairs).
- **GC time**: `1.038 s → 0.016 s` (**64.9× faster** than baseline; **5.9× faster** than GNU R's `0.094 s`).
- **p50 pause**: `207.0 ms → 4.0 ms` (**51.8× lower** than baseline; **11.8× lower** than GNU R's `47.0 ms`).
- **p99 / max pause**: `413.0 ms → 5.0 ms` (**82.6× lower** than baseline; **9.6× lower** than GNU R's `48.0 ms`).
- **Peak RSS**: `6,195 MiB` vs GNU R `6,190 MiB` (+0.08%).

### Row 2: Scalar-heavy live heap (`benchmarks/gc/scalar-heavy-heap.R`)

| Runtime | Live after `gc()` (MiB) | Total wall (s) | Steady wall (s) | GC time (s) | GC events | p50 pause (ms) | p99 pause (ms) | max pause (ms) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| GNU R 4.6.2 | 3,437 | 10.42 | 1.37 | 0.044 | 12 | 1.0 | 35.0 | 35.0 | 3,510 |
| `robigo-rt` before (full mark-sweep) | 3,437 | 30.34 | 25.87 | 15.941 | 20 | 726.0 | 1,311.0 | 1,311.0 | 3,587 |
| **`robigo-rt` after (generational)** | **3,437** | **7.99** | 2.90 | **0.028** | 20 | **1.0** | **2.0** | **2.0** | **3,589** |

Deltas vs baseline and GNU R on Row 2:
- **Total wall time**: `30.34 s → 7.99 s` (**3.80× faster** than baseline; **1.30× faster** than GNU R's `10.42 s`, winning 3/3 interleaved pairs).
- **GC time**: `15.941 s → 0.028 s` (**569× faster** than baseline; **1.57× faster** than GNU R's `0.044 s`).
- **p50 pause**: `726.0 ms → 1.0 ms` (**726× lower** than baseline; tied with GNU R's `1.0 ms`).
- **p99 / max pause**: `1,311.0 ms → 2.0 ms` (**655× lower** than baseline; **17.5× lower** than GNU R's `35.0 ms`).
- **Peak RSS**: `3,589 MiB` vs GNU R `3,510 MiB` (+2.2%).

## Design summary (`crates/robigo-heap/` & `crates/robigo-rtapi/src/api.c`)

1. **Sticky mark bits** (`docs/core.md` §11 item 1): surviving mortal objects keep their bit in `Block::marks` (or `mark_epoch >= full_epoch` on large chunks) across collections and have `flags::BARRIER` armed on promotion (checking `p.flags() & flags::BARRIER == 0` first to preserve fork copy-on-write pages).
2. **Zero-overhead store fast path**: `Sexp::store` and `Sexp::store_uncounted` already checked `self.flags() & (flags::BARRIER | flags::FROZEN) != 0`; `barrier_slow` routes mortal old objects into `Remembered.4` (`old_dirty`), which minor collections trace as roots and then re-arm.
3. **Ruby RGenGC write-barrier-unprotected old vectors** (`docs/core.md` §11 item 2): `api.c` `DATAPTR` calls `robigo_rtapi_remember` when a writable payload pointer is handed out for a non-immortal `STRSXP`/`VECSXP`/`EXPRSXP` with `BARRIER` set; `Core::remember` logs it into `unprotected_old`, which every minor collection rescans and every major collection rebuilds.
4. **O(young) minor sweep & young CHARSXP pruning**: `Heap::alloc_small` (cold path only; `alloc_fast` unchanged) records blocks receiving allocations in `Heap::young_blocks`, and `try_alloc_large` records new large chunks in `Heap::young_large`. `sweep_minor` visits only those blocks (skipping all old objects via `starts[w] & !marks[w]`) and `prune_chars_minor` removes only dead young strings via `CharTable::remove` (Knuth Algorithm R backward-shift deletion).
5. **2-GC tenuring for large chunks + headroom-scaled large-chunk cache**: young large chunks stay in `young_large` until surviving 2 minor GCs (preventing premature promotion of transient large temporaries held across a single safepoint), and dead young large chunks up to 32 MiB (total capped by `min(vheap_free * 8, 512 MiB)`) are cached across minor GCs to eliminate `mmap`/`munmap` page-fault churn, and flushed back to the OS on every major GC and `Heap::drop`.
6. **GNU R escalation & compatibility**: explicit `gc()`, `ROBIGO_GC_MOVE`, `ROBIGO_GC_FREEZE_CHECK`, boot freeze, and `frozen_pass` with real work run major collections; benign `PATH_WRITTEN` notes with an unchanged search path are cleared in O(search path) without forcing a major collection; minor collections escalate immediately or schedule `next_major` using GNU R's `R_MinFreeFrac` and `MINOR_MAX = 100` (`memory.c:RunGenCollect`).

## Zero `perf-rt` regression verification

### Startup (`scripts/rt-startup.py --starts rdb-jit --runs 3`)

| Build | Instructions | Malloc peak | Peak anon | Peak RSS |
|---|---:|---:|---:|---:|
| `robigo-rt` before | 80,825,625 | 9,830,799 B | 7,021 KiB | 18,660 KiB |
| `robigo-rt` after | 80,873,969 (+0.06%) | 9,832,055 B (+0.01%) | 7,053 KiB (+0.46%) | 19,240 KiB |

All startup metrics are well within the `m1-bars.toml` gates (+0.5% instructions, +1% / 64 KiB anon).

### Peak RSS (`scripts/rss.py --runs 3`)

| Workload | `robigo-rt` after (KiB) | GNU R 4.6.2 cap (KiB) | Status |
|---|---:|---:|---|
| `benchmarks/suite/binarytrees.R` | 31,768 | 42,320 | 25% below cap |
| `benchmarks/rt/mem/listgrow.R` | 54,096 | 54,360 | below cap |
| `benchmarks/rt/mem/churn.R` | 89,396 | 123,648 | 28% below cap |
| `benchmarks/rt/mem/scalars.R` | 81,808 | — | steady |
| `benchmarks/rt/mem/henv.R` | 73,624 | — | steady |
| `benchmarks/rt/mem/plist.R` | 66,316 | — | steady |

### Callgrind rows (`scripts/idiom-vs-r.py --rows benchmarks/rt/calls-rows.toml`)

All 14 measured bar/layout rows (`plain`, `defaults`, `named`, `env-fn`, `superassign`, `s3`, `fib`, `binarytrees`, `e7-paste`, `e7-match`, `e7-unique`, `scalars`, `plist`, `henv`) ran with `0→0` collections (`plain` 1,881, `defaults` 1,964, `named` 1,827, `env-fn` 1,922, `superassign` 4,571, `s3` 16,447, `fib` 509,346, `binarytrees` 3,378,958, `scalars` 5,876, `plist` 66,869, `henv` 10,501).

## X3 reopening analysis

Under `docs/ledger/g3/2026-12-02-x3-decision.md`, X3 is reopened only if **both** hold:
1. A 24-byte header's RSS gain shows as a wall gain beyond the 2% tie on both machines on the scalar-heavy row; and
2. `henv` and `plist` are no worse.

On `scalar-heavy-heap.R`, generational GC already eliminates the full-heap mark-sweep bottleneck (GC time drops 569× to 28 ms; total wall time is 7.99 s vs GNU R's 10.42 s). Meanwhile, `h24-n48`'s structural regressions on `henv` (+1.3% to +2.3%) and `plist` (+0.5% to +2.4%, GC time +5.7% to +7.1%) are independent of generational collection and remain unresolved. Condition (2) is not met, so **X3 stays closed and `h32`/`n48` stands**.

## Verification

- `cargo test --release -p robigo-heap`: 93 unit + 111 integration (including 4 new generational GC tests) + 17 other/doctests passed.
- `cargo test --release -p robigo-rtcore`: all tests passed.
- `cargo test --release -p robigo-rtapi --test alloc`: passed.
- `ROBIGO_GC_MOVE=young:16 ROBIGO_TORTURE_AFTER_START=1` on `benchmarks/suite/binarytrees.R`: passed.
- `ROBIGO_GCTORTURE=100 ROBIGO_TORTURE_AFTER_START=1` on `benchmarks/rt/mem/plist.R`: passed.
- `cargo fmt --check` and `scripts/lint-job.sh`: passed.
