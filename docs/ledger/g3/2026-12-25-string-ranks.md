# Character ordering and name repair

The baseline compared strings repeatedly in Shell sort. The new implementation sorts distinct CHARSXPs once, using nine primary weights after any shared ASCII prefix for ICU root. Stable counting places missing values and expands ranks. Distinct strings that collate equally still use GNU R's Shell permutation in value sorts. Numeric ordering reuses the radix keys without rounding. Name repair indexes original and generated CHARSXPs in one allocation attempt and formats only duplicate suffixes.

Run `LC_ALL=C.UTF-8 BIN --vanilla benchmarks/char-sort.R` with the baseline release, the patched release and `/usr/bin/Rscript` in sequence. Both release builds used base commit `0478928973918f9f4e396aab69a0be708826d97f`. The patched binary included this change before commit. The SHA-256 prefixes from `scripts/rt-builder.sh` were `d38a2a1d36b9e631` and `ac871c5c730aae07`.

The script uses 200,000 rows, 1,000 repeated labels or a shuffled unique set, and 500,000 names for `make.unique` (all unique or 1,000 labels repeated 500 times). Input generation and explicit GC precede each timed call.

Each cell gives median CPU seconds over three calls, with median elapsed seconds in parentheses. Ratios use CPU time. Concurrent builds affected both scheduling and CPU speed. Treat the ratios as estimates, especially for short calls.

| Operation | Before | After | GNU R 4.6.2 | Before / after | GNU R / after |
|---|---:|---:|---:|---:|---:|
| `order(s_rep)` | 0.718 (0.720) | 0.005 (0.008) | 1.644 (1.965) | 143.6× | 328.80× |
| `sort(s_rep)` | 1.761 (2.012) | 0.018 (0.017) | 0.919 (0.982) | 97.8× | 51.06× |
| `order(s_uniq)` | 3.442 (4.384) | 0.038 (0.037) | 1.747 (1.785) | 90.6× | 45.97× |
| `sort(s_uniq)` | 2.771 (2.805) | 0.055 (0.055) | 2.318 (3.879) | 50.4× | 42.15× |
| `factor(s_uniq)` | 2.101 (2.123) | 0.205 (0.317) | 1.931 (2.002) | 10.2× | 9.42× |
| `rank(s_rep)` | 2.139 (3.571) | 0.018 (0.035) | 1.710 (2.293) | 118.8× | 95.00× |
| `rank(x_dbl)` | 0.095 (0.096) | 0.019 (0.022) | 0.118 (0.255) | 5.0× | 6.21× |
| `s_rep < s_uniq` | 0.075 (0.110) | 0.015 (0.023) | 0.047 (0.092) | 5.0× | 3.13× |
| `make.unique(u)` | 0.424 (0.743) | 0.041 (0.056) | 0.051 (0.074) | 10.3× | 1.24× |
| `make.unique(d)` | 0.731 (0.868) | 0.283 (0.299) | 0.267 (0.359) | 2.6× | 0.94× |

The duplicate-heavy case still pays for interning new strings. GNU R was slightly faster on that row. The largest gain was ordering repeated strings, where only 1,000 representatives need sorting.

The ICU 76.1 oracle and the direct ICU4X ASCII comparisons passed. The host's GNU R 4.6.2 uses ICU 78.3. On the host, both binaries fail FastR case `builtins/TestBuiltin_order/add626733541c799` at `Sys.setlocale` because `en_US.utf8` is installed. With `LOCPATH` pointing to an empty directory to reproduce the oracle's missing locale, all 304 filtered cases pass.
