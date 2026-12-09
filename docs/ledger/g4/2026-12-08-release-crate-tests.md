# 2026-12-08: one integration test binary per rt crate (rt-release-crate-tests)

Track C (`g4-packages`, #1190). Branch `ci/g4-release-crate-tests`, base
`main` at a1652ca9b.

## Why

`rt-release-crate-tests` (`scripts/rt-ci.py --shard release-crate-tests`,
main's push runs and manual dispatches only) was cancelled at its 34-minute
timeout on every main run from 2026-12-07 on (13 runs from 37633c9f9 to
a1652ca9b). `Check` needs it, so main had no green run after 163b5bd61
(run 47724312340), and `packages.yml` builds main's newest green commit.
The last green run took 33m47s of its 34 minutes.

## Where the time went (measured, a1652ca9b)

It was slow, not stuck. The job spent its time in `cargo test --release
--locked -p <rt crates> --no-run`:

| run | test binaries | the build | the shard |
|---|---:|---:|---:|
| 45104024474 (2026-11-23, 02578c37a era) | 66 | 13m08s | 14.03 min |
| 47724312340 (2026-12-07, 163b5bd61, last green) | 87 | 30m16s | 32.96 min |
| 48147967499 (2026-12-08, a1652ca9b) | — | cancelled at 32 min | — |

The same build locally, cold target, `taskset -c 20-23`, `-j4` (the runner
has 4 CPUs), box load 10-19 of 24 CPUs, cgroup `memory.peak`:
**40m13s, 90 executables, 6.8 GB peak** (no memory problem on a 16 GB
runner). `--timings`, 9,605 unit-seconds in all, about 3.9 in parallel:

| units | unit-seconds |
|---|---:|
| 134 dependencies (all done at 89 s) | 162 |
| robigo-rt's 22 integration test binaries (each up to 230 s) | 3,975 |
| robigo-rtapi's 29 integration test binaries (each up to 316 s) | 3,342 |
| lib test binaries: rtapi 321, rt 306, rtbuiltins 121 | 748 |
| the robigo-rt binary, plain and as a test | 553 |
| rtbuiltins 6 / rtcore 21 / heap 5 integration binaries | 246 / 228 / 55 |

Each test binary is a whole-program link under release's thin LTO with one
codegen unit, so its cost is the size of the graph it links, not of its
own test code. The rt and rtapi integration binaries were 77% of the
build. Since 2026-11-23 (02578c37a) robigo-rtapi's sources grew from 6.0k
to 106k lines and its test files from 9 to 29; robigo-rt's sources from 51k
to 97k lines; robigo-rtbuiltins' from 36k to 57k.

Options, measured or bounded by the table:

- **A release-profile cache for the job** (it restores `rt`'s quick-profile
  cache, "No cache found" in every run, also on 2026-11-23): the
  dependencies are 162 unit-seconds, done 89 s into the build. It would save
  about 1.5 minutes of 30. Not taken.
- **Fewer LTO links**: one integration test binary per crate. Taken.

## The change

robigo-rt, robigo-rtapi and robigo-rtbuiltins set `autotests = false` and
declare `tests/all.rs`, a root with a `#[path = "x.rs"] mod x;` line per
test file. No test file moved: a branch that edits one merges cleanly, and
one that adds a file adds one line. `#[path]` makes each file's own
`mod common;` resolve in `tests/` as before, so each module keeps its own
copy of the helpers (statics included, as in its own binary);
`#![allow(clippy::duplicate_mod)]` says so. The files that need a process of
their own keep a `[[test]]` with the reason above it:

| crate | own binary | why |
|---|---|---|
| robigo-rt | poison | sets ROBIGO_POISON_DEAD / ROBIGO_POISON_PLANT, process-wide |
| robigo-rtapi | boot_db | run alone by rt-ci.py (`--test boot_db`), release and retry-torture builds |
| robigo-rtapi | conformance | the conformance runner, run alone by every step and script |
| robigo-rtapi | lazyload | built in release by the rt job's lazy-load step alone |

robigo-rtcore and robigo-heap keep one binary per file. Their 26
integration binaries cost 283 unit-seconds (3%). Nine of rtcore's files
document a process of their own (fork handlers, the live-isolate count,
environment knobs, a panic hook), and Miri runs `-p robigo-rtcore` whole.

`scripts/test-rt-ci.py` checks every crate with `autotests = false`: each
`tests/*.rs` is a `[[test]]` or a `#[path]` module of one, and each
`[[test]]` that is not such a root has a comment line above it. It runs in
the `rt` job, which runs when an rt crate changes, as adding a test file
does. Verified: a new `tests/zz_new.rs` fails it with the line to add, and
a `[[test]]` without its comment fails it too.

What the merge changed, and what was done about it:

- Test names gain their module (`toplevel::a_booted_...`). Three places
  named a test by its bare name. `toplevel.rs`'s
  `a_booted_session_outside_its_child_panics` asserted its own name in
  booted()'s message: it now reads libtest's name. capi.rs's misuse tests
  rerun the binary with `--exact child_...`: `child()` now prefixes the
  file's module path. Both pass in the merged binary, and capi.rs would
  pass alone too. `cost.rs` and the two `hook_cost.rs` doc commands and
  docs/g3.md's `--test ref_eval` now name `all` and the module.
- rdb_roundtrip and rdb_crosscheck are modules of `all`. ci.yml's lazy-load
  step and `scripts/rt-rdb-roundtrip.sh` run them as `--test all --
  rdb_roundtrip:: --nocapture`. In the `rt` job the quick `all` binaries
  are already built by then.
- No test needed a process of its own beyond the table above. None failed
  in the merged binaries except `toplevel`'s self-name (fixed above).

## Proof that nothing got lost

`cargo test --profile quick -p <the six rt crates> --no-run
--message-format=json`, then each test executable's `--list` (and
`--list --ignored`), before (a1652ca9b) and after (7827e786c), names
compared per crate with an integration file's tests prefixed by its file:

| crate | test binaries before → after | tests | ignored |
|---|---|---:|---:|
| robigo-heap | 6 → 6 | 212 = 212 | 0 = 0 |
| robigo-rt | 23 → 3 | 244 = 244 | 2 = 2 |
| robigo-rtapi | 31 → 6 | 184 = 184 | 0 = 0 |
| robigo-rtbuiltins | 7 → 2 | 36 = 36 | 1 = 1 |
| robigo-rtcore | 22 → 22 | 241 = 241 | 7 = 7 |

The same sets, name for name. `cargo test --no-fail-fast --profile quick -p
<the six> -- --skip rt_conformance` with `ROBIGO_RT_HOME_DB=1`: every
binary ok.

## After

Cold, the same machine and command as above:

| build | before | after |
|---|---:|---:|
| release (the shard's), wall | 40m13s | **14m51s** |
| release, unit-seconds | 9,605 | 3,359 |
| release, test binaries | 90 | 40 |
| release, peak memory | 6.8 GB | 6.2 GB |
| quick (every other shard's), wall | 3m24s | 4m00s |
| quick, unit-seconds | 787 | 880 |

The quick profile gains nothing (no LTO: a test binary there is cheap) and
measured slightly slower, under a higher box load (14 against 6); the
quick-profile shards' budgets are not changed.

CI, dispatched once on 7827e786c (run 48181395593), job
`rt-release-crate-tests` 147890681956: success, 23:28:41 → 23:41:33Z,
**12m52s** (main's push run on a285938a1 hit the 34-minute timeout again
the same hour, 23:15:37 → 23:49:42Z). The log's steps:

| step | before (main, cancelled) | after |
|---|---:|---:|
| setup (container, checkout, caches) | | 0m39s |
| the R_HOME tree | | 0m05s |
| the crates' tests (release profile), built | over 30m | 8m57s |
| base's database tree (rt-home-db.sh) | | 1m12s |
| the crates' tests (release profile), run | | 1m54s |
| rt-ci.py's own total | | 12.13 min |

Budget (`scripts/rt-ci.py` BUDGETS, the rule: ⌈measured × 1.2⌉, timeout
twice that, at least TIMEOUT_FLOOR): ⌈12.13 × 1.2⌉ = **15** minutes (was
17), timeout 2 × 15 = **30** minutes in ci.yml (was 34); scripts/test-rt-ci.py
checks the relation.

## Shard jit and pool.R's limit (2026-12-09)

PR #1207's `rt-jit` failed on 2026-12-08 (run 48178977639, job
147880514014): rt-bc-mutate stopped `tests/bc-mutate/pool.R` (a fixed start,
under gctorture) at its 120-second limit, after 23.86 of the shard's 24
minutes (the later steps did not run). This branch's dispatched run
(48181395593, job 147890681670, this branch at 7827e786c, on main a1652ca9b) ran the whole
shard:

| step (minutes) | 2026-12-06 (job 145881335329) | 2026-12-08 (job 147880514014) | 2026-12-09 (job 147890681670) |
|---|---:|---:|---:|
| the build (`cargo test --release --no-run`, cached) | 1.93 | 3.95 | 2.91 |
| base's database tree (rt-home-db.sh) | 0.92 | 1.99 | 1.68 |
| the start tortured | 12.63 | 15.80 | 15.79 |
| conformance with ROBIGO_BC_CROSSCHECK=1 | 0.83 | (not run) | 2.73 |
| rt-bc-mutate (pool.R included) | 1.50 | 2.01, pool.R at the limit | 1.46 |
| the shard | 19.78 | 23.86 (stopped) | 26.69 |

**Two runner speeds, and more cases.** Seven rt-jit step tables from
2026-12-06 to 2026-12-09 (main's runs in between were cancelled before rt-jit;
the PR runs of #1161, #1164 and #1171 fill the gap) show hosted runners of
at least two speeds. The home-db tree step tells them apart: about 0.92 min
on the fast kind, 1.19-1.99 on the slow. The tortured start takes about
12.5 min on the fast kind and 15.8-17.6 on the slow, before and after every
candidate commit, so it did not grow on main. The 2026-12-06 measurement
(and the old budget of 24) came from a fast run. The crosscheck conformance
did grow, from cases: 0.83 → 1.83 on the fast kind as tests/r gained 61
ratcheted cases (#1152 53, #1145 8), then about 2.4-3.0 with #1171, which
ratcheted tests/r/capi/gctorture.R (C code run under gctorture). The new
budget of 33 is from a slow-class run.

pool.R alone, locally (`taskset -c 20`, box load 15 of 24 CPUs): 138.0 s.
rt-bc-mutate now prints each fixed start's wall time, so the next runs
measure it directly.

- `FIXED_LIMIT`: pool.R is at most 90 s on a hosted runner (the whole step,
  91 starts on 4 workers: 1.50 min on 2026-12-06, 1.46 on 2026-12-09), so
  2 × ⌈90 × 1.2⌉ = 216 s. A hang still ends there.
- Shard jit's budget, from the whole run: ⌈26.69 × 1.2⌉ = 33 min, timeout 66.

## Every rt shard's budget against 30 runs (2026-12-09)

#1224's `rt-gctorture` (job 147898428924) was cancelled at its 52-minute
timeout on a slow runner. Its release build took 4.0 min, its home-db tree
2.47, and "conformance under gctorture (E3)" 22.5. The young:16 step was
22 minutes in when the job ended. BUDGETS still had gctorture at 26, from
21.53 measured on 2026-11-23. Since then its conformance steps grew from about 723
cases (tests/rt 560 + ratcheted tests/r 163) to about 1,542 (913 + 629).

Against the completed jobs of the 30 runs of 2026-12-08/09 (job wall time,
about a minute over a shard's own total; runner class not read), five
shards' means were above 83% of their budgets, so the rule's 1.2 no longer
held. Each is re-set from its slowest completed job:

| shard | old budget | mean (completed) | slowest (run) | new budget | timeout |
|---|---:|---:|---|---:|---:|
| modes (`rt`) | 27 | 36.9 | 46.4 (48138369885) | ⌈55.68⌉ = 56 | 112 |
| gctorture | 26 | 39.7 | 51.8 (48166416962); ≥ 52 in job 147898428924 | ⌈62.4⌉ = 63, a lower bound | 126 |
| feature-builds | 28 | 39.9 | 51.3 (48107656236) | ⌈61.56⌉ = 62 | 124 |
| builtin-diff | 12 | 13.1 | 16.4 (48091635584) | ⌈19.68⌉ = 20 | 40 |
| debug-assertions | 5 | 14.7 | 19.9 (48161994610) | ⌈23.88⌉ = 24 | 48 |

jit's mean, 26.0, is 79% of its new 33 and stays. release-crate-tests has no
completed job in those runs (the old layout timed out); its 15 is from this
branch's run.
