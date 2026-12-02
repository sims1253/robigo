## 2026-12-02: H6's premise 2 closed: binarytrees' RSS rise is binary and boot pages, not the heap's

H6's premise 2 (`2026-11-21-h6-bar.md`), run under its amendment
(`2026-12-02-h6-premise2-amendment.md`), closes with the numbers and no
code. Since `060c20af`, `suite/binarytrees.R`'s peak RSS rose by 1.3–1.4 MiB
with the same boot, and robigo-heap's peak did not rise. In the sessions,
main's default boot (`rdb`) adds 6,200 KiB more on the desktop and
6,416 KiB in the container. A separate probe that evicts the binary first
(`exitmaps.py`) measures that boot's cost as 6,496 and 6,684 KiB, and splits
those totals: 4.4 MiB of the boot's anonymous memory, the rest its trees'
mapped files, the binary and libraries. The records are in
`data/2026-12-02-h6-binarytrees-rss/`.

### What ran

- **`scripts/rss.py`** as this PR fixes it: VmHWM at the exit stop, ASLR
  off (`RSS_METHOD = "vmhwm-exit-aslr-off"`). `/bin/true` measured
  1,716 KiB on the desktop and 1,340 KiB in the container, the floor every
  run was checked against.
- **Binaries** (`binaries.txt`: sha256, GNU build ID, size). Release,
  `--locked`, one build at a time, `-j6`, each in a private target:
  - for the desktop, built on the desktop (glibc 2.44);
  - for the container, built in CI's rust image
    (`ghcr.io/sims1253/robigo-ci:rust-067c755acfb94a9c`), as perf-rt-build
    builds them. The desktop's binaries need glibc 2.44, and CI's oracle
    image has 2.41.
- **Trees:** each rdb binary booted from the R_HOME trees it wrote
  (`scripts/rt-home-db.sh`), in its own checkout.
- **Desktop:** AMD Ryzen 9 5900X, WSL2. Five sessions under `setarch -R`;
  attempts 1, 3 and 5 are valid. In attempts 2 and 4, one or two of
  `060c20af`'s runs read 22,768 KiB against 23,020 KiB, a range of 1.1%,
  so they were repeated, as the rule says. Load 3.5–4.0 throughout,
  MemAvailable 45.2–45.3 GB, THP `madvise` (enabled and defrag), no swap
  in or out.
- **CI's container:** one session, valid. It ran on the desktop in
  perf-rt's image (`ghcr.io/sims1253/robigo-ci:oracle-4.6.2-49a8ee77bb6c46db`,
  `--security-opt seccomp=unconfined` as perf-rt runs it), not on a GitHub
  runner. Load 3.9–4.9, MemAvailable 45.4 GB, no swap.
- **Deviations from the amendment:** the container session used binaries
  built in CI's image, not the desktop's (above). `pair.py` got one fix
  before the container session, because the image has no `file` command
  (`310e0332f`). Neither changes what is measured.

### The numbers

Medians of five runs, KiB. Every range was 0 KiB in the valid sessions
except one 4 KiB range (`060c20af`, desktop attempt 3).

| pair | older | newer | difference | heap peak, older → newer |
|---|---:|---:|---:|---|
| M1's loader, desktop | `060c20af` 23,020 | `2ed9b23f4` 24,396 | +1,376 (+6.0%) | not printed → 14,056,064 bytes |
| M1's loader, container | 22,548 | 24,032 | +1,484 (+6.6%) | not printed → 14,056,064 bytes |
| rdb, desktop | `2ed9b23f4` 30,596 | `853f8fa21` 30,604 | +8 (+0.03%) | 17,140,992 → 17,123,632 bytes |
| rdb, container | 30,448 | 30,472 | +24 (+0.08%) | 17,140,928 → 17,123,568 bytes |

All three desktop sessions gave identical medians.

**The heap.** `060c20af` prints no heap-peak line. Its report says it
collected once (at a return) and allocated 19,256,928 bytes.
`2ed9b23f4` under M1's loader allocated 13,786,752 bytes, collected
never, and peaked at 14,056,064 bytes in use. So the newer binary
allocates 28% less on binarytrees.

**Supporting measurement** (`anon.py`, not part of the rule): each
configuration's peak anonymous memory, from rt-startup.py's system-call
stops, three runs each.

| configuration | anonymous peak, desktop | container |
|---|---:|---:|
| `060c20af` | 17,936 | 17,940 |
| `2ed9b23f4`, M1's loader | 15,340 | 15,340 |
| `2ed9b23f4`, rdb | 19,800 | 19,772 |
| `853f8fa21`, rdb | 19,788 | 19,776 |

Under M1's loader, anonymous memory fell by 2.5 MiB while the peak RSS rose
by 1.3–1.4 MiB. So the rise is file pages. The binary grew from 16.0 MB
to 34.7 MB between the two commits (`binaries.txt`).

### The close condition

- **Pair rdb:** the difference (+8 and +24 KiB) is larger than the
  0 KiB ranges, so it is not inside the spread. The heap peak fell, by
  17,360 bytes. It closes on the second branch.
- **Pair M1:** +1,376 and +1,484 KiB, not inside the spread. The heap did
  not rise: the newer binary allocates 28% fewer bytes, and its anonymous
  peak is 2.5 MiB lower. The rise is the binary's pages. It closes on the
  second branch. Here the heap comparison uses the allocation lines and
  the anonymous peak, because `060c20af` prints no peak line; the
  amendment named the allocation lines for this pair.

Nothing is investigated. H6 changes no heap code for this item.

### Where the pages are at the peak

Sol's review (round 1) found that an earlier draft of this section took the
anonymous peaks' difference from other runs than the peaks' difference.
System-call stops change the total, so that attribution did not hold.
`exitmaps.py` now splits each peak into mappings, reading
`/proc/PID/smaps` at the same stop as the peak:
- **without stops:** at the exit stop, where `rss.py` reads VmHWM;
- **with stops:** at the system-call stop with the highest VmRSS.

Each mapping's resident pages are split into anonymous pages and file
pages. The file pages are grouped by owner: the binary, the R_HOME trees
(`.robigo/`), the shared libraries, and other files. Three runs were made per
configuration and mode (`desktop-exitmaps*`, `ci-container-exitmaps*`;
the container's in perf-rt's image with the CI-built binaries). Each run
is `rss.py`'s, except that `exitmaps.py` first evicted the binary's cached
pages (`POSIX_FADV_DONTNEED`; nothing else mapped the binaries). So the
binary's pages here are the exec's own faults, not the sessions' cache
state ("The page cache", below), and the totals differ from the
sessions'. Each binary booted from trees written by the same build.

KiB at the peak, in the eviction probe's runs, not the sessions': desktop
main reads 30,456 KiB here and 30,604 KiB in the sessions, and the cache
state is the difference. For the three newer configurations, VmRSS at the
exit equals VmHWM, and the highest stop gives the same numbers, so each
row is that probe's peak without stops.

| configuration | peak | anonymous | binary | trees | libraries | other |
|---|---:|---:|---:|---:|---:|---:|
| desktop: `2ed9b23f4`, M1's loader | 23,936 | 15,340 | 5,632 | 0 | 2,736 | 228 |
| desktop: `2ed9b23f4`, rdb | 30,432 | 19,800 | 6,080 | 1,332 | 2,992 | 228 |
| desktop: `853f8fa21`, rdb | 30,456 | 19,788 | 6,116 | 1,332 | 2,992 | 228 |
| container: `2ed9b23f4`, M1's loader | 23,572 | 15,340 | 5,628 | 0 | 2,440 | 164 |
| container: `2ed9b23f4`, rdb | 30,256 | 19,808 | 6,012 | 1,664 | 2,608 | 164 |
| container: `853f8fa21`, rdb | 30,328 | 19,780 | 6,112 | 1,664 | 2,608 | 164 |

`060c20af` unmaps its heap before it exits: its exit stop holds 6,152 KiB
on the desktop and 5,912 KiB in the container. So its split is the mapping
snapshot at the highest sampled VmRSS. `exitmaps.py` picks that stop by
`/proc/PID/status`' VmRSS, an approximate counter, then reads `smaps`
there. The snapshot was the same in all three runs:
- desktop: 23,120 = 17,936 anonymous + 2,768 binary + 2,408 libraries + 8;
- container: 22,876 = 17,940 + 2,772 + 2,156 + 8.

It is above each run's own exit VmHWM, by run:

| run | desktop VmHWM | gap | container VmHWM | gap |
|---|---:|---:|---:|---:|
| 1 | 22,684 | 436 | 22,516 | 360 |
| 2 | 22,300 | 820 | 22,696 | 180 |
| 3 | 22,876 | 244 | 22,696 | 180 |

We did not find why. The newer binaries' figures do not depend on this:
their exit VmRSS, VmHWM and mapping sums agree in both modes.

**What main's default costs, in the eviction probe.** On the same binary
(`2ed9b23f4`), the rdb boot adds 6,496 KiB to M1's loader on the desktop
and 6,684 KiB in the container in that probe (in the sessions: 6,200 and
6,416 KiB, not split). The probe's totals split as follows:

| | desktop | container |
|---|---:|---:|
| anonymous (the boot's heap and tables) | +4,460 | +4,468 |
| the trees' mapped files | +1,332 | +1,664 |
| the binary's pages | +448 | +384 |
| libraries | +256 | +168 |

From `060c20af`'s snapshot to `2ed9b23f4`, both on M1's loader, the
mappings differ as follows:
- anonymous memory: −2,596 KiB (desktop) and −2,600 KiB (container);
- the binary's pages: +2,864 and +2,856;
- libraries and other files: +548 and +440.

The binary grew from 16.0 MB to 34.7 MB. This confirms the close above.

### The page cache moves the binary's pages

A finding, not a fix in this PR. The binary's resident pages depend on how
its file got into the page cache. Fault-around and large folios can map
more pages than the one that faulted, and what the cache holds depends on
how the file was read. Each run below evicted the binary's pages first
(`posix_fadvise` `DONTNEED`), then filled the cache one way, then ran
(`pagecache.py`, `desktop-pagecache.txt`):

| `2ed9b23f4`, M1's loader, desktop | VmHWM | binary's pages |
|---|---:|---:|
| evicted: the exec's own faults | 23,936 | 5,632 |
| read in 64 KiB chunks (a sha256, as `pair.py` does) | 24,400 | 6,096 |
| read with `cat` | 24,000 | 5,696 |
| evicted again | 23,936 | 5,632 |

That is up to 464 KiB, 1.9% of the peak, from the cache alone. It is
almost all of `rss.py`'s 2% threshold (`RSS_THRESHOLD`).

The sessions' cache state is not known run by run. `pair.py` hashes a
pair's binaries after that pair's rounds (`ident()`), so a session's first
rounds ran with the cache as earlier sessions, builds and copies left it.
The three desktop sessions gave identical medians.

Round 1 of this PR made `rss.py` evict the binary before each run. Sol's
round 2 showed that this cannot set a known state:
- `DONTNEED` leaves every page resident while another process maps the
  file;
- on overlayfs it leaves pages that were not fsynced;
- in perf-rt's image, main's binarytrees moved from 28,972 to 29,124 KiB
  with that state, while the method still claimed eviction.

So round 2 measured with the cache as found (`vmhwm-exit-aslr-off`).
Sol's round 3 then showed that the gate could fail identical builds.
In perf-rt's image, the same executable and byte-identical trees read:
- 29,620 KiB with the translation cache freshly copied;
- 28,976 KiB with it dropped.

That is +2.22% in three of three trials, with the 644 KiB in the mapped tree
files. With the production unpacker, it failed at +2.15% when only main's
executable and cache files were dropped (`r3-gate-cache.py` and
`r3-gate-artifacts.py`, Sol's). One discarded warm-up run per side did not
fix it: the reproducers still failed at +2.2% and +2.1%. A file written by
a copy and a file read back after a drop stay in different cache states,
even after one run of each.

So `rss.py` now gives each program's own files one state before its
measured runs (`prepare()`):
1. A first run lists the files the program maps.
2. Its own files are dropped (fsync, then `DONTNEED`): the executable, and
   mapped files under its own root (robigo-rt's `.robigo`, GNU R's R_HOME).
3. `mincore` must show none of their pages left; otherwise the
   measurement is refused, because another process maps them.
4. One discarded run faults them back in.

The method is `RSS_METHOD = "vmhwm-exit-aslr-off-dropped-warmup"`. rt-bars
and rt-gnur both go through it. Shared system libraries stay as the system
caches them.

With it, both reproducers passed in perf-rt's image, three trials each:
- every one-sided and two-sided drop of the trees, the executable or both;
- 21 verdicts, all passing;
- the largest difference was −0.07% (`sol-r3-control.txt`).

A cold measurement, the startup bars and the launcher boundary remain
#1105.

With the eviction, `exitmaps.py`'s runs give these pairs; they are not
`rss.py`'s method:

| pair | desktop | container |
|---|---|---|
| M1's loader | 22,876 → 23,936 (+1,060) | 22,696 → 23,572 (+876) |
| rdb | 30,432 → 30,456 (+24) | 30,256 → 30,328 (+72) |

The close does not change: the heap did not rise.

### The bars

- **GNU R's caps.** `benchmarks/rt/m1-bars.toml` holds GNU R's caps in
  `[gnur.rss]`. They are re-measured with `RSS_METHOD` in perf-rt's
  image, with the stock build and five runs: medians 42,320 / 54,360 /
  123,648 KiB, ranges 0 / 0 / 164 KiB (`gnur-caps-container.*`).
  `prepare()` dropped `exec/R` and `libRblas.so`. Rounds 1 and 2's caps
  (42,276 / 54,316 / 123,680 and 42,284 / 54,324 / 123,688) are replaced.
- **The method version.** The caps carry the method that read them
  (`[gnur] rss_method`). `rt-bars` refuses any GNU R RSS read another way:
  - an `rt-gnur` file without `rss_method` or with another value;
  - the bars file's own caps, for any program that no `rt-gnur` file
    measured.

  CI's `rt-gnur` cache key hashes `rss.py` and `perf.py`, so CI measures
  GNU R again.
- **Today's cap.** `today`'s 32,156 KiB for binarytrees is now labeled a
  policy cap. It is M1's E2 bar, which was read with `ru_maxrss`, and the
  foreman keeps it. With `RSS_METHOD`, main reads 28,980 KiB in perf-rt's
  image, 9.9% under the cap (`main-853f8fa21-container.*`, same session as
  the caps; listgrow 52,540, churn 86,724). The sessions' ambient cache read
  30,604 KiB on the desktop and 30,472 KiB in the container.
- **Sol's measurement.** Sol measured main in perf-rt's image with VmHWM
  and the cache as found (round 1):
  - main: binarytrees 28,944, listgrow 52,504, churn 86,680 KiB;
  - GNU R: 42,340, 54,380, 123,744 KiB.

  Every bar passed. listgrow warned (3.5% under GNU R).

### Historical RSS records

The following were read with `wait4`'s `ru_maxrss`:
- D5's binarytrees readings (`2026-11-16-d5-recycle.md`);
- M1's exit readings (`2026-11-16-m1-exit-evidence.md`);
- the M1 baselines' RSS table (`docs/ledger/g3.md`), and E2's 32,156 from it;
- m2m3-bars' peak-RSS table (`2026-11-17-m2m3-bars.md`, all eight
  programs);
- the replaced `[gnur.rss]` values;
- the churn decision's MB figures in `m1-bars.toml`.

They are now historical:
- A reading under about 26 MiB may be the floor (the amendment).
- A reading above that is the program's own peak, but it was read with ASLR
  on and with the page cache as found.

Compare them with new readings only after measuring both sides again.

None of them is reused as a baseline. GNU R's caps are re-measured above.
`today`'s 32,156 KiB stays as the foreman's policy cap. D8's, D13's and
D12's rules measure their variants against each other in one session
(X3 did; X8 was decided without an RSS bar). rt-bars measures main's
binary on the same runner every time. Every robigo-rt peak since this PR
is read with `RSS_METHOD`.

`docs/ledger/g3.md`'s protocol and `docs/verification.md` now give the new
method.

### A correction to the amendment's history

The amendment counts D5's 23,040 KiB (`060c20af`) as a floor reading. The
unclamped `060c20af` reads 23,020 KiB on the desktop and 22,548 KiB in the
container. So D5's number was probably the binary's own peak: the parent's
RSS was lower then than the 23–26 MiB later measured. M1's exit readings
(23,704 and 26,472 KiB) and the m2m3 baseline (26,692 KiB, 0 range) were
taken at later commits. Whether each was the floor or the binary's own
peak cannot be told now. No decision rests on them.
