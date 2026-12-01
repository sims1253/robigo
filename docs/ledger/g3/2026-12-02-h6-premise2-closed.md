## 2026-12-02: H6's premise 2 closed: binarytrees' RSS rise is binary and boot pages, not the heap's

H6's premise 2 (`2026-11-21-h6-bar.md`), run under its amendment
(`2026-12-02-h6-premise2-amendment.md`), closes with the numbers and no
code. Since `060c20af`, `suite/binarytrees.R`'s peak RSS rose by 1.3–1.4 MiB
with the same boot, and robigo-heap's peak did not rise. Main's default
boot (`rdb`) adds 6.1 MiB more, which is boot memory. The records are in
`data/2026-12-02-h6-binarytrees-rss/`.

### What ran

- **`scripts/rss.py`** as this PR fixes it: VmHWM at the exit stop, ASLR
  off. `/bin/true` measured 1,716 KiB on the desktop and 1,340 KiB in the
  container, the floor every run was checked against.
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

### What main's default costs, and the bars

From `060c20af` to main's default boot the peak rises by 7,584 KiB
(23,020 → 30,604, desktop):
- +1,376 KiB: the larger binary's pages (pair M1);
- +6,200 KiB: the rdb boot against M1's loader on the same binary. Of
  that, 4,460 KiB is anonymous (the boot's heap and tables) and the rest is
  file pages (the databases and the trees);
- +8 KiB: `2ed9b23f4` to main.

`benchmarks/rt/m1-bars.toml` holds binarytrees to `today`'s 32,156 KiB and
GNU R's 42,428 KiB. Main reads 30,604 KiB, 4.8% under `today`'s cap. That
is inside perf.py's 5% warning margin (`RSS_MARGIN_WARN`), so rt-bars will
warn on it once it measures with the fixed `rss.py`.

### A correction to the amendment's history

The amendment counts D5's 23,040 KiB (`060c20af`) as a floor reading. The
unclamped `060c20af` reads 23,020 KiB on the desktop and 22,548 KiB in the
container. So D5's number was probably the binary's own peak: the parent's
RSS was lower then than the 23–26 MiB later measured. M1's exit readings
(23,704 and 26,472 KiB) and the m2m3 baseline (26,692 KiB, 0 range) were
taken at later commits. Whether each was the floor or the binary's own
peak cannot be told now. No decision rests on them.
