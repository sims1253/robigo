# M6 Wave 6C-2: `R_DEFAULT_PACKAGES=utils,stats` Startup Floor Burn-Down

Date: 2026-12-06
Branch: `perf/m6-wave6c2-startup`
Base commit: `232716ae2` (`main`)
Environment: `LC_ALL=C.UTF-8`, `TZ=UTC`, `.robigo/rt-home-db` (`ROBIGO_RT_BOOT=rdb`), AMD Ryzen 9 5900X 12-Core Linux x86_64, GNU R 4.6.1 host `/usr/bin/R` for local callgrind/wall comparisons.

## 1. Summary

We profiled `R_DEFAULT_PACKAGES=utils,stats robigo-rt --vanilla -e 1` (baseline **273.30M Ir**, +192.41M over `R_DEFAULT_PACKAGES=NULL`'s **80.89M Ir**) with `valgrind --tool=callgrind` and burned down **-52.65M instructions (-19.3%)** on `utils,stats` startup and **-16.59M instructions (-20.5%)** on `NULL` startup with **zero `perf-rt` regressions** (max guard delta `+0.10%`, all 3 RSS bars improved).

`robigo-rt` now beats GNU R on **both instructions and wall time** for both `NULL` and `utils,stats`:

| Configuration | Before `robigo-rt` (Ir) | After `robigo-rt` (Ir) | Delta | GNU R (Ir) | `rt / gnur` (Ir) | After `robigo-rt` (ms) | GNU R (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `R_DEFAULT_PACKAGES=NULL` | 80,893,357 | **64,308,382** | **-16,584,975 (-20.5%)** | 86,905,737 | **0.740x** | **19.3** | 28.5 |
| `R_DEFAULT_PACKAGES=utils` | 156,302,637 | **123,111,974** | **-33,190,663 (-21.2%)** | — | — | — | — |
| `R_DEFAULT_PACKAGES=utils,stats` | 273,300,298 | **220,652,761** | **-52,647,537 (-19.3%)** | 255,454,600 | **0.864x** | **66.9** | 77.4 |

### Impact on Fast JIT Benchmarks (`benchmarks/suite/`, `R_DEFAULT_PACKAGES=utils,stats`)

| Benchmark | Before `robigo-rt` (Ir) | After `robigo-rt` (Ir) | Delta | Old `robigo` (Ir) | GNU R (Ir) |
|---|---:|---:|---:|---:|---:|
| `benchmarks/suite/fib.R` | 290,867,472 | **235,638,631** | **-55.2M (-19.0%)** | 360,214,341 | 1,003,230,828 |
| `benchmarks/suite/mandelbrot.R` | 348,002,889 | **292,723,830** | **-55.3M (-15.9%)** | 231,507,329 | 951,174,204 |
| `benchmarks/suite/spectralnorm.R` | 389,017,995 | **333,799,353** | **-55.2M (-14.2%)** | 249,756,147 | 2,444,823,545 |

## 2. Callgrind Root-Cause Breakdown (`utils,stats`)

Baseline phase breakdown (`R_DEFAULT_PACKAGES=NULL` + incremental loads):

- Base boot (`-e 1`, `NULL`): **80.89M Ir**
- `loadNamespace("utils")`: **138.03M** (+57.1M)
- `library("utils")`: **157.67M** (+19.6M attach)
- `loadNamespace("grDevices")`: **104.05M** (+23.1M)
- `loadNamespace("graphics")`: **122.02M** (+41.1M, includes `grDevices`)
- `loadNamespace("stats")`: **248.44M** (+167.5M, includes `utils`, `grDevices`, `graphics`, `stats`)
- `library("stats")`: **269.99M** (+21.5M attach)

Lazy-load databases (`utils.rdb`, `grDevices.rdb`, `graphics.rdb`, `stats.rdb`), `Meta/nsInfo.rds`, `Meta/package.rds`, and translation caches (`.rtc`) were all present and active (`translation cache: hit 858, no stub 70, no entry 0`). The overhead came from the runtime's hot paths during deserialization, translation-cache loading, lazy-binding installation, S3/namespace table subsetting, string concatenation, and routine registration:

| Subsystem / Entrypoint | Baseline (Ir) | After (Ir) | Delta | Notes |
|---|---:|---:|---:|---|
| `serialize::do_lazyload_dbfetch` (229x) | 69,577,561 | **49,676,781** | **-19.90M (-28.6%)** | Inline XDR `InStream::integer`/`fill`, zero-alloc `CHARSXP`, iterative `read_bc_lang` CDR spine |
| `serialize::do_unserialize_from_conn` (24x) | 19,843,604 | **11,261,912** | **-8.58M (-43.2%)** | `GzReader` inflated-block borrowing + exact rewind (`fill_slow` 276,565x → 55x) |
| `compile::translate_code` (928x; 858 hits) | 19,609,184 | **11,056,257** | **-8.55M (-43.6%)** | Zero-copy streaming `tcache` decode + zero-alloc `keyed_checksum` |
| `bind::do_c` (890x) | 7,058,445 | **2,310,877** | **-4.75M (-67.3%)** | `STRSXP`-only bulk copy via `FreshVec<Char>::copy_from` (eliminated 57,706 `string_elt` calls) |
| `subset::do_subset_dflt` (1,948x) | 11,706,394 | **7,167,251** | **-4.54M (-38.8%)** | Direct `drop` + `names` in `matrix_subset` (skips `new_dim` + `set_attrib(dim/dimnames)` + `drop_dims`) |
| `rdynload::do_get_registered_routines` (4x) | 5,149,413 | ~2.2M | **~-3.0M** | Hoisted immutable `STRSXP` constants and shared `DLLInfoReference` out of per-routine loop (keeping fresh `DLLHandle` per routine) |
| `saveload::do_makelazy` (7x; 3,405 bindings) | 10,725,799 | ~8.5M | **~-2.2M** | Shallow `LANGSXP` spine clone + ASCII `install_tr_char` fast path (preserving GNU R incremental hash growth) |
| `sym::for_each_installed` (`ipnsort`, 3x) | 2,105,801 | **1,422,194** | **-0.68M (-32.5%)** | Packed single `u64` sort key |
| `robigo-heap::Core::alloc_vector` | 4,552,422 (`_slow`) | fast path | **~-1.5M** | Small `STRSXP`/`VECSXP` (`n <= 256`) handled directly without `alloc_vector_slow` |

## 3. Changes Made

1. **`crates/robigo-rt/src/serialize/stream.rs`, `read.rs`, `mod.rs`, `connections.rs`:**
   - Split `InStream::fill` into `#[inline(always)]` buffer check + `#[cold] fn fill_slow`; added `#[inline(always)]` `Format::Xdr` fast path in `InStream::integer` and `Reader::int`.
   - Added `connections::read_raw_buffered` / `unread_gz` to borrow already-inflated bytes from `GzReader::obuf[opos..oend - 1]` (guaranteed error/warning-free short of block stop) during binary `unserializeFromConn` (`readRDS`) and rewind any unconsumed suffix on exit or before R hooks, preserving exact byte position for multi-object connections.
   - Added zero-alloc `InStream::string_cow` and hoisted `!hasattr` `CHARSXP` reads before `cx.scope` in `Reader::read_other`, eliminating ~17,000 `Vec<u8>` allocations/frees and scopes.
   - Added `NILVALUE_SXP` and packed `REFSXP` fast paths in `Reader::read_item` and converted `Reader::read_bc_lang` to walk CDR spines iteratively in a single `cx.scope`.
2. **`crates/robigo-rt/src/tcache.rs`, `tcache/format.rs`, `compile.rs`:**
   - Replaced `keyed_checksum`'s `Vec::with_capacity(20 + data.len())` allocation with an identical zero-allocation streaming hash.
   - Added zero-copy streaming `decode_resolve_root` / `decode_resolve_body` / `decode_resolve_kref` for `!verify_enabled()`, resolving directly from the mmap'd `.rtc` bytes into `Built` without allocating intermediate `Entry` / `Vec<KRef>` / `Vec<Step>` trees (keeping `Entry` decoding for `ROBIGO_TRANSLATION_CACHE=verify` and `fuzz_decode`).
3. **`crates/robigo-rt/src/serialize/saveload.rs`, `crates/robigo-rtbuiltins/src/text.rs`:**
   - Added `plain_sym_call_len` shallow `LANGSXP` spine cloning in `do_makelazy` (preserving `eval` and GNU R's incremental environment hash growth).
   - Added ASCII / `Cow::Borrowed` zero-alloc fast path in `install_tr_char`.
4. **`crates/robigo-rtcore/src/fresh.rs`, `crates/robigo-rtbuiltins/src/bind.rs`:**
   - Added `FreshVec<Char>::copy_from` bulk copy and used it in `bind::string_answer` when `d.flags == 128` (all-`STRSXP` leaves).
5. **`crates/robigo-rtbuiltins/src/subset.rs`:**
   - Handled non-empty `drop && (nrs == 1 || ncs == 1)` directly in `matrix_subset` (computing `names` directly from `dimnames` when present) instead of setting `dim`, setting `dimnames`, and immediately removing them in `drop_dims`.
6. **`crates/robigo-rtapi/src/rdynload.rs`, `crates/robigo-rtcore/src/sym.rs`, `crates/robigo-heap/src/gc.rs`:**
   - Hoisted immutable `STRSXP` constants, tags, and the shared `DLLInfoReference` out of the per-routine loop in `rdynload::routine_list` (keeping a fresh `DLLHandle` per routine).
   - Packed `(hash % HSIZE, !id)` into a single `u64` sort key in `sym::for_each_installed`.
   - Added small `STRSXP`/`VECSXP` (`n <= 256`) fast path in `robigo-heap::Core::alloc_vector` after the unchanged atomic-vector fast path.

## 4. Remaining Floor (~220.7M vs ~190M goal)

After these wins, `robigo-rt` is **34.8M Ir faster than GNU R (255.5M)** on `utils,stats` and **22.6M Ir faster than GNU R (86.9M)** on `NULL`. The remaining ~30M gap to old `robigo`'s ~190M is structural to running full GNU R 4.6.2 `base::loadNamespace` / `registerS3methods` / `attachNamespace` across 4 real lazy-load packages (`utils`, `grDevices`, `graphics`, `stats` with 1,940 lazy bindings and 658 S3 methods):

- `vm::run` + `args::prepare` + `new_closure_frame` + `cleanup_envir` + `force_arg` + `eval_in` (~32M self across ~14.3k bytecode frames)
- `libdeflate` + `zlib_rs` decompression (~12.1M)
- `robigo_rtcore::env::loc_in_frame` (~6.8M self across 60k lookups in large base closure frames)
- `alloc_node` + `alloc_vector` + `mk_char` + `install_named` (~17.5M self)

Further reductions below 200M belong in M7 (e.g., bytecode/VM frame overhead, `links::walk`, or pre-baked namespace metadata).

## 5. Verification

- `scripts/perf.py rt-bars --boot rdb`: **0 failures**; every row within `[-2.00%, +0.10%]` of baseline (`< 0.5%` threshold):
  - `plain`: `1,880.7 -> 1,880.7` (+0.00%)
  - `defaults`: `1,963.6 -> 1,963.7` (+0.005%)
  - `named`: `1,826.9 -> 1,826.9` (+0.00%)
  - `env-fn`: `1,922.4 -> 1,922.4` (+0.00%)
  - `superassign`: `4,594.9 -> 4,585.7` (-0.20%)
  - `s3`: `16,447.1 -> 16,402.2` (-0.27%)
  - `binarytrees`: `3,378,946.5 -> 3,369,771.4` (-0.27%)
  - `d0-attributes`: `2,221.0 -> 2,176.7` (-2.00%)
  - `grow-dbl`: `5,428.7 -> 5,428.7` (+0.00%)
  - `scalars`: `5,876.5 -> 5,882.5` (+0.10%)
  - Peak RSS: `binarytrees.R` `31,756 -> 31,752 KiB`, `listgrow.R` `54,088 -> 53,952 KiB`, `churn.R` `89,360 -> 89,200 KiB` (all 3 improved).
- `cargo test --release -p robigo-rtapi --test boot_db`: **19 passed, 0 failed**.
- `cargo test --release -p robigo-rtapi --test lazyload`: **1 passed, 0 failed**.
- `ROBIGO_CONF_FILTER=tests/r/packages cargo test --release -p robigo-rtapi --test conformance rt_conformance`: **passed**.
- `cargo test --release -p robigo-rt --lib tcache::` & `serialize::`: **10 passed, 0 failed**.
- `ROBIGO_GC_MOVE=young:16` & `ROBIGO_GCTORTURE=100` with `R_DEFAULT_PACKAGES=utils,stats`: **passed**.
- `ROBIGO_TRANSLATION_CACHE=verify` with `R_DEFAULT_PACKAGES=utils,stats`: **2,080 verified, 0 differing, 0 refused**.
