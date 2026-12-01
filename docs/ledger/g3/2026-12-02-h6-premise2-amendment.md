## 2026-12-02: H6's premise 2, amended: binarytrees' peak RSS without the floor

This entry amends premise 2 of H6's bar (`2026-11-21-h6-bar.md`), which its
amendment 2 tied to an idle m0pad. It is committed before the runs it
governs (§15.2). The rule is the council's tiebreak T1 (2026-12-02), which
stands in for the lead's decision. The runs' records go to
`data/2026-12-02-h6-binarytrees-rss/`.

### Why

`scripts/rss.py` read a program's peak RSS as `ru_maxrss` from `wait4`. On
Linux a child's `ru_maxrss` starts at its parent's RSS at the fork and
keeps it across the exec. `rss.py` imports `corpus` and `perf` at module
level, which raised its own RSS. So every program that peaked below the
Python parent read as the parent's RSS. The foreman measured `/bin/true`
at 5,520 KiB from a bare parent and 16,720 KiB after those imports; Gemini
measured 26,036 KiB with all of `rss.py`'s imports.

`suite/binarytrees.R` peaks below that floor. Every binarytrees reading
taken with `rss.py` since the imports were added measured Python, not the
binary:

| record | KiB (range) | where |
|---|---:|---|
| D5, `060c20af` | 23,040 (23,040–23,168) | `2026-11-16-d5-recycle.md` |
| M1's exit, CI | 23,704 | `2026-11-16-m1-exit-evidence.md` |
| M1's exit, this host | 26,472 | `2026-11-16-m1-exit-evidence.md` |
| m2m3-bars' baseline, `fb429442` | 26,692 (26,692–26,692) | `2026-11-17-m2m3-bars.md` |
| X3, all four cells | 26,420–26,592, 0 KiB range in 15 of 16 | `2026-12-02-x3-decision.md` |

Premise 2's question (CI 2.9% above D5, this host 11.7% above CI)
compared these floors. The difference between hosts was the difference
between their Python processes' RSS.

### The measurement

`scripts/rss.py` now reads the program's `VmHWM` at its exit stop under
ptrace, as `scripts/rt-startup.py` reads a start's (its `memory()`, without
system-call stops), with address randomization off for the program.
`VmHWM` is the exec'd program's own memory's high-water mark. `rss.py`
measures `/bin/true` the same way first, and refuses a program whose
smallest run is not at least 4 times that. `scripts/test-rss.py` checks
both (perf-rt job). This PR's first commit makes the change.

### The rule

**Binaries.** Release builds, `cargo build --release --locked -p
robigo-rtapi --bin robigo-rt`, each in a private target, one build at a
time, `-j6`. Each binary's sha256 and GNU build ID are recorded.

**Pairs.** T1 asks for `060c20af` against main in the same boot mode, with
main's default (`rdb`) recorded separately. Main has no boot that
`060c20af` has: #1082 (`ab79c74bd`) removed M1's loader, the only way
`060c20af` boots. So the comparison goes through `2ed9b23f4`, main's last
commit before #1082, which has both boots:
- **pair M1:** `060c20af` against `2ed9b23f4` with `ROBIGO_RT_BOOT=m1`
  (M1's loader on both). This is T1's like-for-like pair.
- **pair rdb:** `2ed9b23f4` against main `853f8fa21`, both with the `rdb`
  boot (the default), each from the R_HOME trees its own binary writes
  (`scripts/rt-home-db.sh`, `ROBIGO_RT_CHECKOUT`). This is main's default,
  recorded separately, and it carries pair M1 to main.

**Program.** `benchmarks/suite/binarytrees.R`, unchanged between
`060c20af` and main. Environment as `rss.py`'s: `R_DEFAULT_PACKAGES=NULL`
and the oracle locale.

**Desktop record (primary).** Three sessions. In each session, each pair
runs five rounds; a round runs each binary once, and the order alternates
between rounds. Each run is `rss.py`'s `peak()`, and the session runs under
`setarch -R`. A session is valid only if both hold:
- each binary's five-run range is at most 0.5% of its median;
- `/proc/vmstat`'s `pswpin` and `pswpout` do not move during it.

Otherwise the session is repeated. Beside each session the record holds
the load average at its start and end, `MemAvailable`, the THP settings
(`enabled`, `defrag`), and each binary's `ROBIGO_GC_STATS=1` report (one
run per binary). `060c20af` prints no heap-peak line. Its report gives
collections and bytes allocated. On binarytrees it collects once, at the
return, so its peak in use is its bytes allocated plus the boot heap. Pair
M1's heap comparison uses the same two lines on both binaries;
pair rdb's uses the peak line, which both print.

**CI's container record (second).** The same driver, one session, in CI's
perf-rt image (`ghcr.io/sims1253/robigo-ci:oracle-4.6.2-49a8ee77bb6c46db`,
`scripts/ci-image.sh refs`), with the same binaries. The record says who
ran it and how.

**m0pad** is optional, a third record, and gates nothing.

### Closing

The item closes with the numbers and no code if, in every valid session of
both pairs, either holds:
- the difference between the two binaries' medians is inside the spread:
  no larger than the larger of their two five-run ranges;
- or the difference is not the heap's: `ROBIGO_GC_STATS`' heap peak did
  not rise from the older binary to the newer, so the RSS moved with
  binary and boot pages.

Only a rise in the heap peak is investigated, and its cause is found
before H6 changes heap code. Either way, the closing entry records the
numbers and this note on the floor.
