## 2026-12-02: rss.py's drop is tried again and checked with cachestat

#1111 changes no code, but its perf-rt failed in `rt-bars`. In
`scripts/rss.py`'s prepare(), the first program on main's binary was
refused: `dist/robigo-rt-main (25 pages)` were still in the page cache after
the drop
(https://github.com/sims1253/robigo/actions/runs/46812796103/job/143228201863).
The PR's own binary passed the same step a few minutes earlier, and #1109's
run, which included #1108, passed it too.

### What was ruled out

These ran in perf-rt's image with CI's own `perf-rt-bins` artifact from
that run (`robigo-rt-main`, `rt-trees-main.tar`).

- **A process that maps the binary.** No process mapped it during any
  probe run. robigo-rt starts no process: strace on `binarytrees.R`,
  `listgrow.R` and a one-line script shows no clone, fork, vfork or exec.
  So `kill_group` has nothing to wait for. `rt_instr` waits for every run
  it starts (`subprocess.run` in each pool thread, and idiom-vs-r.py's own
  `subprocess.run` for valgrind).
- **Plain repeats.** prepare() ran 200 times on `churn.R` and 20 times
  on `binarytrees.R`: no refusal.
- **A slow disk.** The files sat on an ext4 image on a loop device with
  direct I/O, 128 KiB readahead (a CI disk's default; this desktop's
  disk has 8 MiB) and a 4 MB/s read limit. prepare() ran 20 times on
  `churn.R` and 10 times on `binarytrees.R`, and 6 more times each with
  an `rt_instr` callgrind run of the `fib` row before it. No refusal, and
  no page in the cache at any check.
- **Memory pressure.** A 600 MiB container limit, with a reader streaming
  a 700 MiB file during 40 prepare() runs: no refusal.

So the exact holder of CI's 25 pages is not reproduced here.

### What was shown

- **POSIX_FADV_DONTNEED is best-effort.** It skips a page that the kernel
  holds at that moment: a page locked for a read in flight, or one that
  reclaim or migration has isolated. Such a page then stays. 25 pages is
  less than one 128 KiB readahead window (32 pages) and less than one
  reclaim batch (32).
- **The old check could not see a read in flight, and it passed while
  pages were still arriving.** On the loop device at 1 MB/s, a 2 MiB
  POSIX_FADV_WILLNEED read was in flight. mincore counted 0 pages while
  cachestat(2) counted 512. Pages that a read in flight brings in land
  after the drop: 256 pages at +1.0 s, 512 at +2.0 s. A second drop
  emptied the file. In three trials with a 512 KiB read, the old sequence
  (drop, then mincore) passed with 0 pages, and 1.5 s later the cache held
  128 pages. So the runs would have started from an unknown state. If the
  pages land between the drop and the check instead, the old check
  refuses, which is CI's failure.

### Sol, round 1: cachestat is blind on overlayfs

cachestat(2) reads the cache of the inode it is given. On overlayfs that
is the overlay's inode, and its cache is empty: the pages belong to the
backing file. Sol held one page of `base.rtc` mapped under
`/tmp/rt-startup-trees-*` in perf-rt's image. The base revision refused
with 16 pages. 005b66336 counted 0 and went on to the warm-up. In CI, the
trees are unpacked under `/tmp`, which is on the container's layer.

This change, run on CI's main binary and trees in perf-rt's image
(005b66336 was not rerun on these rows; Sol's run above is its record):

| trees home | base.rtc page held | prepare() now |
|---|---|---|
| `/tmp` (overlayfs) | yes | refused: on an overlayfs |
| `/tmp` (overlayfs) | no | refused: on an overlayfs |
| `/__w/_temp` (bind mount) | yes | refused: 16 pages, mapped by the holder |
| `/__w/_temp` (bind mount) | no | accepted: 28,992 / 52,548 / 86,540 KiB |

### The change

- **`cached_pages()` takes the larger of cachestat(2) and mincore(2).**
  cachestat counts a page whose read is still in flight, and mincore
  misses it. mincore sees a page through a mapping where cachestat is
  blind, as on overlayfs. A failed cachestat (ENOSYS, EPERM) raises.
- **A file on overlayfs is refused before the drop** (`on_overlayfs()`,
  statfs's `OVERLAYFS_SUPER_MAGIC`). I chose to refuse rather than count
  with mincore alone, which cannot see a read in flight. With mincore
  alone, an empty count does not show an empty cache, and the method
  promises one. The refusal says where the files should go.
- **CI's perf-rt puts the files it measures on bind mounts.** The rt-gnur
  and M1 bars steps set `TMPDIR="$RUNNER_TEMP"` (`/__w/_temp`), so the
  trees are unpacked there. The robigo-rt binaries are in `dist/` in the
  workspace. GNU R's stock build is under `~/.cache` in `/github/home`.
  All of these are bind mounts of the runner's disk. GNU R's stock build
  on a bind mount measured 42,248 / 54,288 / 123,652 KiB, the same as
  Sol's run. The image's own GNU R (`/usr/lib/R`) is on the layer, so
  rss.py refuses it now. To measure GNU R in a container, use a build
  outside the image (`scripts/gnur-stock.sh`), as CI does.
- **`settle()` drops until the cache is empty.** It drops, checks, and if
  pages remain, drops again 0.1 s later, at most 10 times (`DROP_TRIES`,
  `DROP_PAUSE`). prepare() still refuses if pages remain after the last
  drop.
- **The refusal names who maps the file.** `mappers()` matches the file's
  device and inode in `/proc/*/maps`, so hard links count. It reads the
  maps as bytes. When it finds nothing, the refusal says "no visible
  mapping found".
- **The overlayfs tests run in CI.** test-rss.py runs them where it finds
  a writable overlayfs. CI's perf-rt sets `ROBIGO_TEST_OVERLAY=1`, so
  there they fail rather than skip.

In the throttled trials, settle() made 6 drops, ended with no page, and
the file still held no page 1.5 s later.

The method is the same: the runs start after one warm-up run from an
empty cache, now checked on every file CI measures. So `RSS_METHOD` and
the caps are unchanged.
