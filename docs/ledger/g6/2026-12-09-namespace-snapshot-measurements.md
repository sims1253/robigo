## 2026-12-09: where startup's and `library()`'s lazy-load work goes (#1210)

- why: #1210 asks whether a persisted heap image of loaded namespaces
  would remove the lazy-load fetch and unserialize cost, how much it
  would save end to end, and what the design should be. The decision is
  in `docs/namespace-snapshot.md`. This entry has the method and every
  number behind it.
- result:
  - A start image of the whole session is the design. Per-record
    namespace images are rejected for now: at best they save 20–32% of a
    start and 7% of a `library()` after the default start, where the start
    image saves an estimated 90–98% of the start.
  - Measured: the fetch is 23–47% of the starts and loads below, and the
    rest is R-level namespace setup.

### Machine, build, method

- **Commit:** main a1652ca9b.
- **Build:** release (`scripts/build.sh` into a private
  `CARGO_TARGET_DIR`). Tree from `scripts/rt-home-db.sh --robigo-rt`.
- **Machine:** one Google Colab L4 runtime (Ubuntu, overlayfs root).
  Every comparison below is within that one VM.
- **Packages:** R6, glue and rlang were installed into `/root/lib` with
  `robigo CMD INSTALL` from CRAN source, under `LC_ALL=C.UTF-8`.
- **Instructions:** valgrind 3.x callgrind, through
  `scripts/lazyload-census.py` (added with this entry). The environment
  is `scripts/perf.py`'s (`run_env`: `--vanilla`, `LANGUAGE=en`,
  `LC_ALL=C.UTF-8`, `TZ=UTC`, profiles off). `R_DEFAULT_PACKAGES` is
  `utils,stats` (`--expr`), `NULL` (`--null-expr`), or unset, which is GNU
  R's six (`--default-expr`).
  - **Whole-process run:** the total, and inclusive costs of fixed entry
    points (`callgrind_annotate --inclusive=yes`; the maximum over a
    symbol's lines; recursion levels `'N` are not folded).
  - **Fetch-only run:** `--toggle-collect=robigo_rt::serialize::do_lazyload_dbfetch`.
    Self costs are summed per function into buckets (inflate,
    `charsxp_intern`, `symbol_install`, `tcache_key`, alloc, bytecode,
    reader, `libc_mem`, gc, eval, other). The bucket total equals the
    whole-process inclusive cost of the fetch: 51.23M at `-e 1` in both.
- **The probe:** a throwaway patch, not committed, so the numbers it gives
  are reproducible only by re-applying it.
  - `crates/robigo-rt/src/g6probe.rs`, hooked into `args.rs` (closure
    application) and `do_lazyload_dbfetch`, adds three switches.
  - `G6_MARK=a,b,...` routes the outermost call of each named R closure
    (by call head, `::` and `:::` included) through its own
    `#[inline(never)]` Rust function `mark_NN`. Each has a distinct
    `black_box(NN)` body, so the linker's identical-code folding cannot
    merge them. Its inclusive callgrind cost is the phase's cost.
  - `G6_FETCH_LOG=FILE` writes one line per fetch:
    - package file, offset;
    - stored and inflated length;
    - nanoseconds per stage (read, inflate, unserialize, force);
    - result type;
    - the `.rtc` flag;
    - the active phases.
  - `G6_WALK=1` adds a census of the objects each fetch made:
    - objects and heap bytes by type;
    - pointer words by target: internal, back reference, symbol, immortal,
      environment;
    - distinct symbols, CHARSXP bytes.
  - Overhead: +0.06% instructions with no marks, up to +1% with 30 marks.
    The tables quote the totals of unpatched runs, and of patched runs
    only for the phases and the cross-tabulation.
- **Phase × fetch cross-tabulation:** a callgrind run of the probe with
  marks and the fetch toggle together gives the fetch's instructions
  inside each phase.
- **snapload:** `data/namespace-snapshot/snapload.c` is a C lower bound of
  loading a heap image.
  - **Generation:** it makes an image with the census's counts: objects,
    pointer words by kind, distinct CHARSXPs and symbols.
  - **Load:** it maps the image (`MAP_PRIVATE`, relocated in place:
    copy-on-write) or `pread`s it into anonymous memory. It interns each
    CHARSXP into a pre-filled hash table, resolves each symbol, and
    rewrites every word through a 4-byte-entry relocation table.
  - **Fixed mode:** maps and touches the pages only, for an image mapped
    at its link address.
  - **Measurement:** instructions with `--toggle-collect=load_image`, and
    wall time as the minimum of 20 loads.
- **Wall time and RSS:**
  - wall time: `hyperfine -N --warmup 3 --runs 30`;
  - peak RSS and minor faults: `/usr/bin/time -f '%M %R'`, median of 5.
  - `scripts/rss.py` refuses the VM's overlayfs root, so it was not used.
- **GNU R:** the VM's Debian GNU R is 4.6.1, under callgrind, same
  environment, `$(R RHOME)/bin/exec/R --vanilla --no-echo -e ...`. Its
  multithreaded OpenBLAS makes its wall times incomparable, so only its
  instructions are quoted.

### Totals and the fetch's share (callgrind, unpatched)

| workload | instructions | fetch inclusive | share | `makeLazy` | `.rtc` hits | fresh translation | `stage0` (base) |
|---|---:|---:|---:|---:|---:|---:|---:|
| NULL, `-e 1` | 66.4M | 25.7M | 38.7% | 3.1M | 2.2M | 4.6M | 37.2M |
| utils + stats, `-e 1` | 221.6M | 51.2M | 23.1% | 8.2M | 5.5M | 11.4M | 37.2M |
| default six, `-e 1` | 578.5M | 211.9M | 36.6% | 11.4M | 5.8M | 13.2M | 37.2M |
| NULL, `library(methods)` | 244.0M | 111.8M | 45.8% | 5.0M | 3.3M | 7.6M | 37.2M |
| utils + stats, `library(stats4)` | 724.8M | 342.6M | 47.3% | 10.8M | 6.1M | 42.6M | 37.2M |
| utils + stats, `library(R6)` | 238.2M | 53.5M | 22.5% | 8.3M | 6.0M | 13.3M | 37.3M |
| utils + stats, `library(glue)` | 531.6M | 250.4M | 47.1% | 10.9M | 6.2M | 18.6M | 37.2M |
| utils + stats, `library(rlang)` | 713.0M | 264.3M | 37.1% | 14.2M | 6.4M | 27.7M | 37.2M |
| default six, `library(stats4)` | 805.8M | 309.6M | 38.4% | 11.5M | 6.2M | 42.9M | 37.2M |
| default six, `library(R6)` | 598.7M | 215.0M | 35.9% | 11.5M | 6.2M | 15.1M | 37.3M |
| default six, `library(glue)` | 832.7M | 247.4M | 29.7% | 11.5M | 6.3M | 22.2M | 37.4M |
| default six, `library(rlang)` | 1,020.3M | 260.9M | 25.6% | 14.9M | 6.4M | 31.3M | 37.4M |

Marginal cost of a `library()` in a default session:

| package | instructions | fetch | fetch share | largest phases |
|---|---:|---:|---:|---|
| R6 | +20.2M | +3.1M | 15% | `registerS3methods`, `checkConflicts` |
| glue | +254.2M | +35.5M | 14% | `cacheMetaData` 229.2M |
| rlang | +441.8M | +49.0M | 11% | `cacheMetaData` 275.7M, `.onLoad` (`runHook` +46.6M), `assignNativeRoutines` +21.5M |

### Inside the fetch (fetch-only callgrind)

Rows are in millions of instructions.

| bucket | NULL `-e 1` | `-e 1` | default | NULL `library(methods)` | `library(stats4)` | `library(glue)` | `library(rlang)` | default + `library(rlang)` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| inflate (libdeflate, tables, adler32) | 5.2 | 10.4 | 26.7 | 15.2 | 38.0 | 25.5 | 28.2 | 34.3 |
| reader | 6.9 | 13.1 | 66.8 | 30.3 | 91.8 | 67.0 | 70.0 | 75.0 |
| byte code | 5.2 | 11.1 | 33.6 | 13.3 | 41.9 | 34.7 | 36.6 | 38.1 |
| allocation | 2.5 | 4.8 | 21.4 | 9.6 | 28.6 | 21.5 | 22.4 | 24.6 |
| CHARSXP interning | 1.7 | 3.2 | 15.8 | 7.3 | 21.3 | 15.6 | 16.5 | 18.1 |
| symbol install | 0.6 | 1.3 | 2.7 | 1.9 | 4.3 | 2.7 | 3.1 | 5.3 |
| libc memory | 1.9 | 3.9 | 11.1 | 6.8 | 30.4 | 24.1 | 26.0 | 14.7 |
| `.rtc` key | 0.7 | 1.3 | 1.5 | 1.1 | 1.5 | 1.5 | 1.5 | 1.6 |
| eval (R code in the fetch) | 0.2 | 0.5 | 11.0 | 9.1 | 20.3 | 10.1 | 11.0 | 17.3 |
| other (mostly the envhook's and promises' R code) | 0.8 | 1.5 | 21.1 | 17.1 | 35.5 | 19.1 | 21.7 | 31.6 |
| gc | 0.0 | 0.0 | 0.2 | 0.2 | 28.9 | 28.5 | 27.4 | 0.3 |
| **total** | 25.7 | 51.2 | 211.9 | 111.8 | 342.6 | 250.4 | 264.3 | 260.9 |

Every `.rdb` in the tree and the three packages is zlib-compressed. There
is no LZMA or bzip2 record.

### Phases (probe, `G6_MARK`), with the fetch inside each

| workload | phase | inclusive | fetch inside |
|---|---|---:|---:|
| `-e 1` | `.First.sys` | 175.9M | 41.2M |
| | `registerS3methods` | 40.4M | 1.6M |
| | `namespaceImport` | 33.8M | 5.2M |
| | `assignNativeRoutines` | 32.8M | 0.3M |
| | `runHook` | 27.2M | 15.3M |
| | `readRDS` | 13.5M | 0.1M |
| | `lazyLoadDBexec` | 12.9M | 0 |
| | `attachNamespace` | 7.4M | 0.6M |
| default | `.First.sys` | 338.2M | 99.5M |
| | `.OptRequireMethods` | 197.0M | 103.6M |
| | `registerS3methods` | 175.2M | 83.8M |
| | `runHook` | 106.1M | 93.5M |
| | `lazyLoadDBexec` | 55.1M | 0 |
| | `assignNativeRoutines` | 35.3M | 0.3M |
| | `attachNamespace` | 19.7M | 0.9M |
| | `readRDS` | 18.5M | 0.1M |
| `library(stats4)` | `cacheMetaData` | 325.5M | 213.7M |
| | `runHook` | 105.3M | 92.9M |
| `library(rlang)` | `runHook` | 235.1M | 109.8M |
| | `cacheMetaData` | 170.1M | 117.0M |
| | `assignNativeRoutines` | 56.7M | 0.3M |
| NULL `library(methods)` | `runHook` | 79.3M | 78.2M |

- Phases nest: `.First.sys` contains the rest at `-e 1`.
- `lazyLoadDBexec` makes promises and reads the `.rdx` map. It never
  fetches.
- With the default packages, methods' `.onLoad` (`runHook`) forces
  methods' tables, so its fetches are most of `runHook`'s cost.

### Laziness: records and bytes fetched (probe, `G6_FETCH_LOG` + `G6_WALK`)

| workload | records fetched | stored bytes read (kB) | inflated | objects made | heap bytes | pointer words |
|---|---:|---:|---:|---:|---:|---:|
| NULL `-e 1` | 136 | 124 | 0.69 MB | 26.1k | 1.48 MB | 109k |
| `-e 1` | 244 | 263 | 1.42 MB | 52.2k | 3.00 MB | 222k |
| default | 686 | 623 | 5.31 MB | 221.0k | 12.11 MB | 925k |
| NULL `library(methods)` | 433 | 357 | 2.20 MB | 92.9k | 5.08 MB | 390k |
| `library(stats4)` | 961 | 903 | 6.88 MB | 271.8k | 14.86 MB | 1.14M |
| `library(glue)` | 559 | 623 | 5.43 MB | 219.5k | 12.07 MB | 923k |
| `library(rlang)` | 655 | 681 | 5.68 MB | 220.6k | 12.16 MB | 931k |

The share of each package's database fetched (records fetched of records
in the `.rdx`; KiB read of the `.rdb`'s KiB):

| workload | base | methods | stats | utils | own |
|---|---|---|---|---|---|
| `-e 1` | 209 / 1,189; 218 / 1,085 | — | 3 / 999; 1 / 1,777 | 16 / 579; 22 / 1,000 | — |
| default | 214; 226 | 283 / 1,240; 314 / 1,304 | 120; 23 | 32; 25 | — |
| `library(stats4)` | 233; 237 | 592; 494 | 13; 3 | 16; 22 | stats4 91 / 98; 111 / 117 |
| `library(glue)` | 225; 238 | 291; 327 | 3; 1 | 16; 22 | glue 8 / 63; 6 / 39 |
| `library(rlang)` | 240; 245 | 291; 327 | 5; 1 | 19; 29 | rlang 84 / 1,318; 47 / 671 |
| default + `library(rlang)` | 244; 247 | 460; 380 | 120; 23 | 35; 32 | rlang 89 / 1,318; 49 / 671 |

Pointer words of the fetched objects, by target (all workloads within
±1.5 points):
- 58–59% immortal (the shared constants);
- 13% symbols;
- 24% new objects of the same record;
- 3–5% back references;
- 0.2–0.4% environments.

There are 4.2 words per object and 960–1,260 fetch instructions per
object.

Objects by type at the default start, in heap bytes:

| type | heap bytes |
|---|---:|
| pairlist | 4.94 MB |
| integer | 1.86 MB |
| character | 1.78 MB |
| call | 1.55 MB |
| list | 0.92 MB |
| byte code | 0.41 MB |
| logical | 0.28 MB |
| closure | 0.15 MB |

### Lower bound of an image load (snapload)

| image of | file | pointer words | instructions, relocating | fixed address | wall, copy-on-write map | wall, `pread` |
|---|---:|---:|---:|---:|---:|---:|
| `-e 1`'s fetches | 5.0 MB | 222k | 5.34M | ~3–15k | 2.90 ms | 4.56 ms |
| NULL `library(methods)`'s | — | 390k | 9.64M | ~3–15k | 5.30 ms | 8.10 ms |
| the default start's | 20.6 MB | 925k | 22.4M | ~3–15k | 12.94 ms | 20.28 ms |
| `library(stats4)`'s | 25.4 MB | 1.14M | 27.9M | ~3–15k | 16.12 ms | 24.11 ms |

- 24.4 instructions per pointer word, interning included.
- The wall times are mostly page faults: 3.8–6.0k minor faults per load.
  Faults are expensive on this VM: 9.4k of them are a large part of the
  default start's 26.7 ms of system time.

### Wall time and RSS (same VM)

| run | wall, mean ± σ (30 runs) | range | peak RSS | minor faults |
|---|---:|---:|---:|---:|
| NULL `-e 1` | 24.6 ± 0.5 ms | 23.8–25.6 | 18.2 MB | 2,042 |
| `-e 1` | 76.2 ± 0.8 ms | 74.5–78.2 | 32.5 MB | 5,467 |
| default `-e 1` | 162.2 ± 4.5 ms | 158.3–183.8 | 46.1 MB | 9,385 |
| `library(stats4)` | 206.6 ± 2.1 ms | 204.1–215.0 | 51.3 MB | 10,590 |
| `library(glue)` | 152.0 ± 1.6 ms | 149.2–155.6 | 49.6 MB | 9,731 |
| `library(R6)` | 82.9 ± 1.1 ms | 81.3–85.2 | 33.5 MB | 5,668 |
| `library(rlang)` | 193.0 ± 2.5 ms | 189.8–200.6 | 53.1 MB | 10,377 |
| NULL `library(methods)` | 64.7 ± 0.8 ms | 63.2–67.1 | 27.8 MB | 4,248 |
| `robigo --version` | 1.3 ms | — | — | — |

- `library()` runs use the utils + stats start.
- 0.28–0.37 ms per million instructions.

Boot heap at the end of the start (`ROBIGO_GC_STATS`, frozen at exit):

| start | frozen objects | frozen bytes | peak in use |
|---|---:|---:|---:|
| NULL | 42,504 | 2.6 MB | — |
| utils + stats | 97,028 | 6.1 MB | — |
| default six | 276,320 | 15.9 MB | 22.8 MB |

### GNU R 4.6.1, same VM (instructions only)

| workload | total | `R_Unserialize` inclusive | robigo total | robigo fetch |
|---|---:|---:|---:|---:|
| NULL `-e 1` | 111.8M | 46.9M | 66.4M | 25.7M |
| `-e 1` | 296.5M | 106.5M | 221.6M | 51.2M |
| default `-e 1` | 718.1M | 385.6M | 578.5M | 211.9M |
| `library(stats4)` | 971.4M | 577.2M | 724.8M | 342.6M |
| NULL `library(methods)` | 310.1M | — | 244.0M | 111.8M |

### Estimates (not measured)

- **Per-record images:** the saving is the fetch, less:
  - eval, other and gc inside it, which an image would not remove;
  - 24.4 instructions per pointer word, the snapload rate;
  - 1,000 instructions per fetch for the lookup and replay of hooks.

  | workload | saving | share of its instructions |
  |---|---:|---:|
  | NULL | 21.9M | 33.0% |
  | `-e 1` | 43.5M | 19.6% |
  | default | 156.4M | 27.0% |
  | `library(stats4)` | 229.1M | 31.6% |
  | `library(glue)` | 169.6M | 31.9% |
  | `library(rlang)` | 180.9M | 25.4% |
  | default + `library(glue)` | 175.5M | 21.1% |
  | default + `library(rlang)` | 185.6M | 18.2% |

  In a default session, the marginal saving is +19.1M of +254.2M (7.5%)
  for glue and +29.2M of +441.8M (6.6%) for rlang.
- **A start image:** the start's total, less:
  - the floor: 3.2M instructions of front end and exit at the NULL start
    (`boot_start` is 63.2M of 66.4M); `robigo --version` is 0.95M
    instructions and 1.3 ms;
  - a fixed-address load: kilo-instructions plus the page faults of the
    pages a run touches.

  That is 90% or more of every start, and 162 ms to an estimated
  5–20 ms for the default start.
  - When the image has to be relocated, the load is 22.4M instructions
    and about 13 ms at the default start's size.
  - The faults a real run takes, and the share of the image's pages that
    stay shared, are not measured. Stage 3 of the plan measures them.

### Reproduce

```sh
scripts/build.sh                         # release, never --quick
scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo-rt
scripts/lazyload-census.py --keep /tmp/llc \
  --null-expr 1 --null-expr 'library(methods)' \
  --expr 1 --expr 'library(stats4)' --expr 'library(R6)' \
  --expr 'library(glue)' --expr 'library(rlang)' \
  --default-expr 1 --default-expr 'library(stats4)' --default-expr 'library(R6)' \
  --default-expr 'library(glue)' --default-expr 'library(rlang)' \
  --out census.json
# with the probe patch applied and rebuilt (see "The probe"):
scripts/lazyload-census.py --keep /tmp/llc-probe --phases \
  loadNamespace,registerS3methods,runHook,cacheMetaData,assignNativeRoutines,lazyLoadDBexec,readRDS,attachNamespace,namespaceImport,.First.sys,.OptRequireMethods \
  --fetch-log --expr 1 --default-expr 1 ...
gcc -O2 -o snapload docs/ledger/g6/data/namespace-snapshot/snapload.c   # see snapload-gnur.txt for the gen lines
```

R6, glue and rlang need `R_LIBS` pointing at a library where
`robigo CMD INSTALL` put them.

Data:
- `data/namespace-snapshot/census.json`: per workload, the totals,
  buckets, inclusive costs, phases, and per-package and per-type
  censuses; the phase × fetch table.
- `rdx.tsv`: records and `.rdb` sizes per package.
- `wall.txt`: hyperfine and `time` output, snapload wall times.
- `snapload-gnur.txt`: snapload instructions, GNU R, boot-heap sizes.
- `snapload.c`.
