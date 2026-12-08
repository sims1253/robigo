# 2026-12-08: the CRAN gate records with GNU R 4.6.2 (track R2, PR 1)

`tests/cran/expected.json` was recorded with GNU R 4.5.0 (Debian's
`r-base-core`, `robigo-oracle:4.5.0`) and `scripts/cran-gate.py` defaulted
to that image. robigo targets 4.6.2, so the gate now records in
`robigo-oracle:4.6.2` (GNU R built from source).

## Metric

Packages in the gate whose GNU R recording is 4.6.2's: 0/2 before, 2/2
after. Counts, `record` in `robigo-oracle:4.6.2` (image `4525b7d5db2e`):

| package | 4.5.0 recording | 4.6.2 recording |
|---|---|---|
| fastmap 1.2.0 | 341 passed, 0 failed | 341 passed, 0 failed |
| digest 0.6.39 | 325 passed, 0 failed | 325 passed, 0 failed |

Both packages compiled in the 4.6.2 image (`Built: R 4.6.2;
x86_64-pc-linux-gnu`), so the image can compile C and C++ packages
(`CXX = g++ -std=gnu++20`).

## Changes kept

- Default `ROBIGO_ORACLE_IMAGE` is `robigo-oracle:4.6.2`.
- Each recording stores `oracle` (`R.version.string` from the image);
  `scripts/test-cran-gate.py` fails when a gated package lacks a 4.6.2
  recording.
- GNU R's library is per image (`lib-oracle/IMAGE/`): a 4.5.0 build in a
  shared cache is never reused by a 4.6.2 record.
- The oracle containers run as the caller's uid (no root-owned files in
  the cache) and take `ROBIGO_ORACLE_CPUSET` for `--cpuset-cpus`.
- `scripts/test-cran-gate.py`'s `alive()` treated only a missing
  `/proc/PID/stat` as dead; reading it after the task exits raises ESRCH
  (`ProcessLookupError`), which failed the suite about 1 run in 8 locally.
  Both count as dead now (15/15 runs pass).
