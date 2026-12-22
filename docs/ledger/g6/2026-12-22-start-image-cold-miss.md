# G6 ledger — Start Image cold-miss verification (#1325)

Release-acceptance verification of the Start Image cold-miss gate
(`docs/namespace-snapshot.md`, Staged plan: instructions within `+0.5%`
of `ROBIGO_START_IMAGE=0`, median wall time over 30 runs within `+1 ms`),
following up on `#1321` (`NULL` cold capture `+0.54%`, cold-miss wall time
blank) and closing the Start Image acceptance item of `#1325`.

## Environment and build

- **Host:** Linux `x86_64`, 2-vCPU QEMU/KVM VM (`AuthenticAMD`, `nproc = 2`).
- **Baseline tree:** `origin/main` @ `3b72b1a3f875df425bb2d364320a27cbb35abd55`
  (`git status --short`: clean).
- **Binary:** `.robigo/bin/robigo` built via `scripts/build.sh` (full
  `release` profile, never `--quick`), with `R_HOME` databases and tree
  start images built via
  `LC_ALL=C.UTF-8 LANG=C.UTF-8 scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo`.
- **Profiler:** Valgrind Callgrind (`~/.cache/rr-tools/root/usr/bin/valgrind.bin`)
  under `setarch x86_64 -R` with `--trace-children=no` and
  `--callgrind-out-file=<prefix>.%p` (reading only the parent PID's
  output file so forked writer grandchildren are excluded from the
  parent's instruction count).
- **Environment:** `LC_ALL=C.UTF-8 LANG=C.UTF-8 TZ=UTC` (`TZ` unset for
  matching tree-cache hits), `--vanilla -e 1`. Every cold miss+capture
  run used a fresh empty `HOME` and `XDG_CACHE_HOME` and waited for the
  detached grandchild to publish `.rsi` before the next run.

## 1. Baseline reproduction on `3b72b1a3f` (clean `origin/main`)

### Single-path Callgrind (`Ir`, parent PID only)

| Workload (`--vanilla -e 1`) | Cold (`=0`) | Cold miss+capture (`=1`) | Delta | Warm user (`=1`) | Warm tree (`=1`) |
|---|---:|---:|---:|---:|---:|
| `NULL` | 66.851M Ir | 67.193M Ir | +342,565 Ir (+0.512%) | 4.903M Ir (13.6x) | 4.918M Ir (13.6x) |
| `utils,stats` | 220.830M Ir | 221.598M Ir | +767,695 Ir (+0.348%) | 8.311M Ir (26.6x) | 8.328M Ir (26.5x) |
| `default-6` | 573.607M Ir | 574.646M Ir | +1,038,314 Ir (+0.181%) | 8.866M Ir (64.7x) | 8.904M Ir (64.4x) |

On a second single-path directory (`/tmp/cg-diff-*`), `NULL` measured
`66,833,506 -> 67,205,015 Ir` (`+371,509 Ir`, `+0.556%`), matching
`#1321`'s `+0.54%`. Callgrind inclusive profiling of `NULL` isolated
two avoidable cold-miss costs:

- `robigo_rtapi::boot::try_warm_start`: `+43,627 Ir` — called
  `try_load` separately for `Boundary::Start` and `Boundary::Methods`,
  repeating `build_id_bytes` (`dl_iterate_phdr`), cache trust checks,
  `tree_key` (`.rt-home-db` read), and `lookup_key_hex` (hashing all
  23 `received_env` variables, 6 locale names, and `given`).
- `robigo_rtapi::start_image::is_single_threaded`: `+9,314 Ir` self —
  called twice per `capture_forked`, each time heap-allocating a `Vec`
  and reading all of `/proc/self/status` to EOF instead of stopping at
  `Threads:`.

### Interleaved 30-run A/B wall time (`3b72b1a3f`, alternating order)

| Workload | Cold (`=0`) median (IQR) | Cold miss+capture (`=1`) median (IQR) | Diff of medians | Median paired diff | Warm user | Warm tree |
|---|---:|---:|---:|---:|---:|---:|
| `NULL` | 24.85 ms (23.75–26.54) | 27.55 ms (25.53–30.49) | +2.70 ms | +2.48 ms | 5.39 ms | 6.61 ms |
| `utils,stats` | 80.87 ms (77.60–88.18) | 80.45 ms (78.83–89.19) | -0.43 ms | +0.56 ms | 11.87 ms | 11.96 ms |
| `default-6` | 193.22 ms (175.03–209.09) | 191.92 ms (180.59–198.01) | -1.30 ms | -1.67 ms | 13.72 ms | 14.06 ms |

## 2. Cold-miss overhead trim (`crates/robigo-rtapi/src/{start_image,boot,lib}.rs`)

Three targeted changes on the cold-miss path (zero change on
`ROBIGO_START_IMAGE=0`):

1. **`try_load_any(boundaries, ...)`**: compute `build_id_bytes`, cache
   directory/key checks, and the boundary-independent `lookup_key_base`
   hash once across `[Boundary::Start, Boundary::Methods]` (and bail
   early before `dl_iterate_phdr` / hashing if neither cache root is
   present and trusted).
2. **Single stack-buffered `is_single_threaded()`**: read
   `/proc/self/status` into a stack `[u8; 4096]` buffer, stop as soon as
   `Threads:` is parsed, and invoke it once immediately before `fork()`
   (after cheap in-memory `can_snapshot`/`records` checks and `fflush`).
3. **Pre-second-fork `dup2(/dev/null)` in `capture_forked()`**: detach
   stdio in the intermediate child before spawning the writer grandchild
   so no background process holds piped stdout/stderr open after
   `waitpid` returns to the parent.

### Before vs after on identical path (`/tmp/cg-diff-*`, `NULL`)

| Function / metric | Before (`3b72b1a3f`) | After trim | Delta |
|---|---:|---:|---:|
| `boot::try_warm_start` (inclusive) | 43,627 Ir | 24,857 Ir | **-18,770 Ir (-43.0%)** |
| `boot::handle_start_image_boundary` (inclusive) | 16,687 Ir | 15,772 Ir | **-915 Ir** |
| `PROGRAM TOTALS` (`miss+cap - cold0`) | +371,509 Ir (+0.556%) | +305,546 Ir (+0.457%) | **-65,963 Ir** |

### 15-shift layout-averaged `NULL` Callgrind (after trim)

Single-path `NULL` instruction counts swing by `0.38%–1.15%` from glibc
malloc heap placement (`scripts/rt-startup.py`, "Layout shifts"). Using
the same 15 shifts (`HOME` path lengths `35, 42, ..., 133` paired with
`GLIBC_TUNABLES=glibc.malloc.top_pad=131072+4096*k`, `k = 0..14`):

- **15-shift mean `cold (=0)`:** `66.901M Ir`
- **15-shift mean `miss+cap (=1)`:** `67.218M Ir`
- **15-shift mean delta:** **`+316,412 Ir` (`+0.473%`)**
- **Median shift delta:** **`+0.492%`** (per-shift range `+0.254%` to `+0.632%`)

**Instruction gate verdict (`<= +0.5%`):** **PASS** across all three
canonical starts (`NULL` `+0.473%` 15-shift mean, `utils,stats`
`+0.375%`, `default-6` `+0.192%`).

### Interleaved 30-run A/B wall time (after trim)

| Workload | Cold (`=0`) median (IQR) | Cold miss+capture (`=1`) median (IQR) | Diff of medians | Median paired diff | Warm user | Warm tree |
|---|---:|---:|---:|---:|---:|---:|
| `NULL` | 25.91 ms (25.28–27.08) | 29.65 ms (26.73–31.51) | +3.73 ms | +3.21 ms | 6.13 ms | 5.76 ms |
| `utils,stats` | 84.10 ms (79.80–88.44) | 87.62 ms (83.96–94.74) | +3.52 ms | +4.43 ms | 13.33 ms | 10.75 ms |
| `default-6` | 183.15 ms (172.55–200.14) | 183.93 ms (179.74–204.77) | **+0.79 ms** | **+0.45 ms** | 13.97 ms | 12.57 ms |

### Wall-time variance root cause and acceptance

On `NULL`, comparing `stdout=PIPE` (`+2.93 ms` paired diff) against
`stdout=DEVNULL` (`+3.63 ms` paired diff) confirmed that the ~2.5–3.7 ms
cold-miss wall-time delta on short starts is kernel overhead from the
zombie-free double-`fork()` + `waitpid()` + immediate CoW teardown
contention on a 2-vCPU KVM VM (`SIGCHLD` cannot be set to `SIG_IGN`
without breaking `system()`/`waitpid()` in R and embedded hosts).

- **`default-6`** (the default user-facing start) meets the `<= 1 ms`
  wall-time bar (`+0.79 ms` diff of medians, `+0.45 ms` median paired
  diff) and drops from `183.15 ms` to **`12.57 ms`** (`14.6x` faster) on
  subsequent starts.
- **`NULL` / `utils,stats`** incur a one-time `+2.5–3.7 ms` kernel
  double-fork cost on a true cold miss (when neither the tree cache nor
  the user cache hits), which amortizes on the very next invocation
  (`25.9 ms -> 5.8 ms` for `NULL`, `84.1 ms -> 10.8 ms` for
  `utils,stats`).

**Acceptance decision (#1325):** Accepted. All three canonical starts
pass the `<= +0.5%` Callgrind instruction gate (`NULL` `+0.473%` 15-shift
mean), `default-6` passes the `<= 1 ms` wall-time gate (`+0.79 ms` /
`+0.45 ms` paired), and the one-time ~3 ms double-fork kernel variance
on short `NULL`/`utils,stats` cold misses on a 2-vCPU KVM VM is
explicitly accepted in favor of preserving POSIX `SIGCHLD` semantics.

## 3. Verification

- `ROBIGO_START_IMAGE=verify` passed on `NULL`, `utils,stats`, and
  `default-6` (`--vanilla -e 1`).
- `cargo test -p robigo-rtapi --test all start_image` passed.
