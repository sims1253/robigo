# 2026-12-09: rss.py's drop waits longer, bounded, and reports what stayed

Track C (`g4-packages`, #1190), with #1111. Branch `ci/g4-rss-settle`,
base `main` at a285938a1.

## Why

`perf-rt` failed at random in "M1 bars": `scripts/rss.py`'s prepare()
refused to measure because pages of main's binary stayed in the page cache
through its ten drops 0.1 s apart, and no process in the container mapped
it:

| run, job | PR | pages | when |
|---|---|---:|---|
| 46812796103, 143228201863 | #1111 | 25 | first program, main's binary |
| 48127006138, 147716889332 | #1203 | 4 | first program (binarytrees.R), main's binary, 8m46s into the step |
| 48166416962, 147846179972 | #1206 | 10 | first program (binarytrees.R), main's binary, 9m06s into the step |

The same PRs passed on other runs. In each, the PR's own binary had passed
the same prepare() minutes earlier.

## What was looked for, and not found

`docs/ledger/g3/2026-12-02-h6-rss-prepare-flake.md` (#1111) ruled out a
process that maps the binary, plain repeats (200 prepare() runs), a slow
disk (a loop device at 4 MB/s with CI's 128 KiB readahead) and memory
pressure, and found the drop is best-effort (POSIX_FADV_DONTNEED passes
over a page that is locked, isolated, or has another reference).

Checked again here, on a release robigo-rt of a1652ca9b with its trees:

- **Something the measured start leaves running.** rt-startup.py's
  memory() SIGKILLs the processes a start makes at the leader's exit stop
  and detaches them, but never waits for them. A killed fork still tearing
  down its address space would hold the binary's pages while
  `/proc/PID/maps` already shows nothing. But `strace -f -e
  trace=clone,clone3,fork,vfork,execve` of `robigo-rt --vanilla` on
  binarytrees.R, listgrow.R and churn.R (the three RSS programs, rdb boot)
  shows no clone of any kind: robigo-rt starts no process and no thread
  there. Ruled out.
- **The steps before main's rss.py.** perf.py's rt-bars runs, in order,
  each binary's callgrind rows (`rt_instr`, every `subprocess.run` waited
  for) and then its rss.py. Nothing runs beside rss.py, and nothing that
  reads main's binary runs right before it but the same kind of callgrind
  rows that precede the PR binary's passing rss.py. The "always main's
  binary" pattern (three of three) has a 1-in-8 chance if either binary
  could fail alike. No cause was found for it.

The holder lies outside what the container can see: in the kernel, or on
the runner's host. 4, 10 and 25 pages are each less than one 128 KiB
readahead window (32 pages) and one reclaim batch (32 pages), as #1111
noted.

## The change

What is left is the answer the brief allows when the cause cannot be seen:
a longer, bounded wait, and evidence from CI itself.

- `settle()` keeps the ten drops 0.1 s apart (`DROP_TRIES`, `DROP_PAUSE`).
  While pages stay, it goes on dropping with the pause doubled each time,
  at most `DROP_PAUSE_MAX` = 2 s, until `DROP_WAIT` = 30 s have passed since
  the first drop. It records every check in a trail: time, then pages per
  file.
- A refusal now says how many drops over how long. For each file it gives
  the mappers as before, plus `cache_detail()`: cachestat's dirty and
  writeback counts, and the 256 KiB ranges of the file that hold the pages.
  The trail follows. So the next refusal says whether the pages are dirty or
  under writeback, where in the binary they sit (the ELF header and notes, or
  text pages), and whether their number changes over 30 s.
- A drop that emptied only during the longer wait prints an `rss.py: note:`
  line with its trail. `perf.py rt-bars` shows rss.py's stderr only when
  rss.py fails, so it now echoes these notes on success too. A passing run
  that needed the wait leaves the evidence in the log. A refusal keeps
  rss.py's own lines whole after the 3,000-character tail of its stderr.

A real run (release robigo-rt, churn.R, rdb boot; a process holding one
page of the binary mapped): refused after 27 drops over 31.6 s, "(16 pages;
mapped by pid 68965 (python3); dirty 0, writeback 0; pages in the 256 KiB
ranges at 256 KiB, of 95838 KiB)", then the trail. Without the holder:
churn.R 88,912 KiB, binarytrees.R 31,920 KiB, no note.

Cost: nothing when the first drop empties the cache, which is the normal
case. A refusal now takes 30 s instead of 1 s.

## Tests

`scripts/test-rss.py`: the doubling pause and the bound, on a fake clock
(`settle()`'s schedule and trail); the note after a slow drop and none
after a quick one; the refusal's text with a real mapping, which now
includes cache_detail and the trail. 38 tests on the host (3 overlay ones
skipped), and all 38 with `ROBIGO_TEST_OVERLAY=1` in `robigo-oracle:4.6.2`,
as perf-rt runs them. `scripts/test-perf-rt-bars.py` passes.

## Next

If CI refuses again, the message holds the trail and the ranges. If a run
needs the wait, its log holds a note. Either one decides the next step:
pages that empty within seconds would set `DROP_WAIT` from the
measurement. Pages that never empty, dirty or under writeback, or held in
the ELF header, would each point at a different holder.
