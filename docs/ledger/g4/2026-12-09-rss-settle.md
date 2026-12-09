# 2026-12-09: rss.py's drop waits longer, bounded, and reports what stayed

Track C (`g4-packages`, #1190), with #1111. Branch `ci/g4-rss-settle`,
rebased onto `main` at 55d54985f (after #1225, 57d20383e).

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
  at most `DROP_PAUSE_MAX` = 2 s. The longer wait comes out of a budget of
  `DROP_WAIT` = 30 s per row (`DropBudget`): one measured program, that is
  rss.py's `measure()` or one start of rt-startup.py, whatever its number of
  drops. It records every check in a trail: time, then pages per file.
- Since #1225 a cold row drops before every measured run, in rss.py and in
  rt-startup.py's `_drop_rss`. A bound per drop would make a row of slow
  drops take minutes without failing, and a perf-rt job time out with no
  cause in its log. The caller holds the budget for the row and passes it to
  each drop. It is not a module global: rt-startup.py runs many rows in one
  process, and one row's slow drop must not eat the next row's time. A drop
  that needs more than the row has left is refused. The refusal says how much
  of the row's budget earlier drops had used. So a row waits at most 30 s
  beyond its quick tries, which is the bound #1224 had per drop before the
  rebase; with K drops in a row the whole is about 30 s + 0.9·K s, since the
  quick tries (DROP_TRIES at DROP_PAUSE) are not counted against the budget.
- A refusal now says how many drops over how long. For each file it gives
  the mappers as before, plus `cache_detail()`: cachestat's dirty and
  writeback counts, and the 256 KiB ranges of the file that hold the pages.
  The trail follows. So the next refusal says whether the pages are dirty or
  under writeback, where in the binary they sit (the ELF header and notes, or
  text pages), and whether their number changes over 30 s.
- A row whose drops needed the longer wait prints one `rss.py: note:` line
  when the row ends, refused or not. It is labelled with the row's command
  (and, in rt-startup.py, the start's name, since a binary's starts share
  one command). It gives how many of the row's drops emptied only in the
  longer wait and the time those drops spent in it, then the time all the
  row's drops spent against its budget (a refused drop's included), and
  the slowest one's trail. A refused drop is in the refusal, not in the
  count. It prints one line per row, not one per run, because a log of
  identical notes hides the one that matters. `perf.py rt-bars` shows
  rss.py's stderr only when rss.py fails, so it now echoes these notes on
  success too. A passing run that needed the wait leaves the evidence in
  the log. A refusal keeps rss.py's own lines whole after the
  3,000-character tail of its stderr, once: a line the tail holds whole is
  not repeated (the line the cut falls in is only its end there).
  A refused drop names its row too: a binary's starts share their files,
  and a row whose first drop is refused prints no note.

A real run on a1652ca9b, before the per-row budget (release robigo-rt,
churn.R, rdb boot; a process holding one page of the binary mapped):
refused after 27 drops over 31.6 s, "(16 pages;
mapped by pid 68965 (python3); dirty 0, writeback 0; pages in the 256 KiB
ranges at 256 KiB, of 95838 KiB)", then the trail. Without the holder:
churn.R 88,912 KiB, binarytrees.R 31,920 KiB, no note.

Cost: nothing when the first drop empties the cache, which is the normal
case. A refusal now takes up to 30 s per row instead of 1 s.

**Where the 30 s comes from: not from data.** No slow drop has been seen
to empty. #1111's three cases (4, 10 and 25 pages of main's binary) were
refused after the first ten drops, about 1 s. No run has yet shown how long
such pages take to go, if they go at all. So `DROP_WAIT` is a bound, not a
measurement. The row's note, with the slowest drop's trail, is the data that
will set it. If the slowest drop seen takes 3 s, the constant comes down to
fit it.

## Tests

`scripts/test-rss.py`: the doubling pause and the bound, on a fake clock
(`settle()`'s schedule and trail); the note after a slow drop and none
after a quick one; the refusal's text with a real mapping, which now
includes cache_detail and the trail. After the rebase onto #1225, on a fake
clock: a row's second slow drop is refused by what is left, naming what the
earlier drops used; a new row gets a whole budget; two slow drops make one
note. Also: a cold run's slow drop is noted, a cold refusal carries the
trail, a direct prepare (`inspect_exit` on a real pid) passes through the
longer wait, and a drop without a budget gets one of its own. Mutations
each fail at least one test: a budget that ignores what was spent, a note
per drop, a budget shared across rows, rt-startup's drop or prepare without
the row's budget, no note on the way out or none on a refusal, a note that
counts refused drops, no cap on the longer wait's last sleep, the wait
counted from the first try, perf.py without the echo, without rss.py's
own lines or repeating them (a cut tail's first line never counted whole,
no line of a cut tail counted whole, or a cut rss.py line taken for shown
by its end), a note's time that includes a
refused drop's, a label of the command's first word, run() or run_gnur() not naming each start, a
start whose note is lost when its drop is refused, and a refusal without
its row.
`scripts/test-rss.py`: 56 tests on the host (3 overlay ones skipped), and
55 with `ROBIGO_TEST_OVERLAY=1` in `robigo-oracle:4.6.2` as perf-rt runs
them (seccomp unconfined, the tests on a bind mount; the one skipped needs
a user other than root). `scripts/test-rt-startup.py` (58 tests: each
start has its own budget and note, its drops spend that one budget
through rss.py, a refused start still prints its note, and run() and
run_gnur() name each start) and `scripts/test-perf-rt-bars.py` (82 tests:
notes echoed on a pass, rss.py's own lines kept whole on a failure and
shown once, however the tail is cut) pass.

## Next

If CI refuses again, the message holds the trail and the ranges. If a run
needs the wait, its log holds a note. Either one decides the next step:
pages that empty within seconds would set `DROP_WAIT` from the
measurement. Pages that never empty, dirty or under writeback, or held in
the ELF header, would each point at a different holder.
