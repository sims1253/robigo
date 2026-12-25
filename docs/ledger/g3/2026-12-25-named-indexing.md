# Named indexing, 2026-12-25

The supplied release binary was built at `0478928973918f9f4e396aab69a0be708826d97f`
(SHA-256 `d38a2a1d36b9e6318b714f7c32d3a9b81b51722373901b64520de9a9c8559a45`).
The candidate was built at the same commit with this change in the working tree
(`scripts/build.sh`, SHA-256 `6a0bc618a6d04d7313b889e7feafa5a92e2805fa6328c9cee9bd852c91506d88`).
Each binary used its own `scripts/rt-home-db.sh --robigo-rt BIN` tree.
The oracle was `/usr/bin/Rscript` 4.6.2.

Run `R_DEFAULT_PACKAGES=NULL BIN --vanilla benchmarks/named-indexing.R` twice
per binary. The table gives median CPU milliseconds (user plus system)
across ten samples, dropping the first iteration in each process. The host
was shared. The timer resolves milliseconds, so ratios for 1–2 ms samples
are approximate. An initial elapsed-time run using explicit replacement
calls also reproduced the five-vector cliff. The recorded benchmark uses
ordinary assignment expressions and measures CPU time to limit scheduling noise.

| Workload | Before (ms) | After (ms) | GNU R 4.6.2 (ms) | Speedup |
| --- | ---: | ---: | ---: | ---: |
| Character matrix get | 572.5 | 1.5 | 2 | 381.7× |
| Character matrix set | 570 | 1 | 2 | 570.0× |
| Rotate across 4 vectors | 2 | 2 | 112 | 1.0× |
| Rotate across 5 vectors | 153.5 | 2 | 110 | 76.8× |
| Rotate across 12 vectors | 117 | 3 | 109.5 | 39.0× |
| List `$` | 125.5 | 1 | 238 | 125.5× |
| Data frame `$` | 131.5 | 5.5 | 241 | 23.9× |
| List `$<-` replace | 162.5 | 5 | 64 | 32.5× |
| List `$<-` append | 112 | 72 | 100 | 1.6× |
| Named `[<-` append | 262.5 | 19 | 269 | 13.8× |

The two-hit policy previously evicted every index before its second probe
when cycling over five vectors. Sixteen LRU slots handle the measured rotation.
A cycle larger than the cache can still thrash. Twelve 5,000-name tables
use 768 KiB of index buckets. In three fresh processes running only the
12-vector rotation, median peak RSS (Linux `ru_maxrss`) was 22,256 KiB
before and 22,532 KiB after. Across the two full benchmark processes, peak
RSS ranged from 111,360 to 117,108 KiB before and 120,168 to 124,288 KiB
after. Those figures include the matrix, temporary vectors and GC timing.

The matrix fast path hashes once per dimension. For mixed encodings the
existing `match` implementation handles GNU R's column-wide bytes rule.
The previous per-element scan returned the first Latin-1 name for a UTF-8
query even with bytes in that column. The encoding case records the difference.

GNU R 4.6.2's `subassign.c:R_subassign3_dflt` allocates a fresh list and
names on append, even when `EnlargeVector` would have reused capacity.
Keeping that choice preserves `tracemem` and aliases. The index follows
the copied prefix and `set_name_elt` inserts the new key. Repeated list
appends still copy a quadratic number of elements. Named vector growth
via `[<-` reuses spare capacity and updates the index until reallocation.

## Callgrind follow-up on PR #1385

The original PR (`8dc21f49c`) crossed the 0.5% instruction threshold on
two rows. The comparison below uses the same base as above and a release
build of `8dc21f49c` with the follow-up edits in the working tree
(SHA-256 `5c268c3716ffbe59bded8d710063ab59497719fe3d5e3d9b5c1b956ac8060eca`).
Each binary used its own boot database. Counts vary slightly from CI.

| Row | Base | Original PR | Follow-up | Change vs base |
| --- | ---: | ---: | ---: | ---: |
| `superassign`, instructions per iteration | 4,590.7 | 4,631.7 | 4,404.8 | −4.05% |
| `reversecomplement_naive`, instructions | 3,350,627,908 | 3,368,031,454 | 3,354,311,713 | +0.11% |

Use `scripts/idiom-vs-r.py --rows benchmarks/rt/calls-rows.toml --filter '^superassign$' --no-r --robigo BIN --robigo-env ROBIGO_RT_BOOT=rdb --robigo-env ROBIGO_RT_CHECKOUT=HOME_DIR`
and `ROBIGO_RT_CHECKOUT=HOME_DIR scripts/perf.py run --metric instr --filter 'reversecomplement_naive$' --runtime robigo --robigo BIN`.
The first row collected zero times at both 4,000 and 8,000 iterations.
The second produced GNU R's output and exit status.

The two-element list in `superassign` paid for a cache call just to reject
its length. Inlining that guard, borrowing the input text and returning on
an interned exact match avoid that work. In reverse-complement the new
out-of-line slot helper accounted for about 24 million instructions.
Inlining the hit path and moving admission and eviction out of line saved
13.7 million instructions overall. Slots remain in a vector whose length
is the active count.

A back-to-back rerun of `benchmarks/named-indexing.R` (median of five CPU
times after warmup, ms) gave 557 → 2 for matrix reads, 558 → 2 for writes,
151 → 2 and 122 → 3 for five and twelve vectors, 120 → 1 for list reads,
120 → 5 for data frame reads, 148 → 5 for list replacement and 231 → 21
for named vector growth. Four-vector rotation stayed at 3 ms. List append
measured 115 ms on both builds in this run and still copies each prefix.
