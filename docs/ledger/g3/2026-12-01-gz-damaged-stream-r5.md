## 2026-12-01: the gz damaged-stream port after review 4 (#1070)

Follows `2026-12-01-gz-damaged-stream-r4.md` and corrects two of its claims
(the sweep's classes, the serialize figure). Review 4 (Claude Fable 5.2 for
Sol, `~/.cache/robigo-research/g3-foreman/delegates/GZ1070-review-r4.md`,
probes in `gz1070-r4-probes/`), and review 5's C and `open_with_mode`
(`GZ1070-review-r5.md`, `gz1070-r5-probes/`).

## Fixed

- **A.** An exit at a held warning of a gzcon's open clears the stale count
  (`Undo::GzconOpen`). GNU R's longjmp out of `gzcon_byte`'s `icon->read`
  never assigns `avail_in`, so its next read reads the connection again.
- **B.** scan closes a connection it opened when its open is left or
  refused. GNU R sets scan's context before the open (scan.c:do_scan).
  main leaves a refused open the same way, so this is older than the
  branch; the branch added the exit at a held warning.
- **C.** Besides its `return 0` at `Z_STREAM_END`, gzcon_read has four
  returns. Two are divided by the item size: the compressed branch's count
  (`(size_t)(len - priv->s.avail_out)/size`) and the transparent branch's
  (`(size_t) len/size`, `len` being `(uInt) -1` after the wrapped
  connection's -1 with nothing buffered). Two are returned as they are:
  `avail_in` after the wrapped connection's negative count in the
  compressed branch, and the transparent branch's `avail_out` when `(int)
  avail_out < 0`. The reader marks those two (`GzStep::Whole`), and
  `read_items` (readBin's sized reads, the C API's `con->read`) divides
  every other count. Review 4's fix told them apart by the value. It left
  the transparent -1 undivided, a regression: readBin of size 2, 4 or 8
  errored where GNU R warns three times and gives 3 (review 5's t2.R, now
  in the case). It also left undivided any count above `INT_MAX` that the
  C API's `con->read` made with `size > 1`.
- **D.** An open that is left or refused leaves `mode` as the reader set
  it ("rt" for readLines), since GNU R's `strcpy(con->mode, mode)` comes
  after the open (`open_with_mode`). The mode goes back on the connection
  the open began on (`with_conn_id`): a handler in the open that closes it
  and opens another in its slot leaves the other's mode alone (t3.R). GNU R
  writes freed memory there and reads it; robigo-rt says "not implemented".
- `read_from` takes the block (`from_block(out, n)`) with any count made.
- `tests/rt/connections/gzfile-damaged.R` has q9's four cases and t2.R's,
  re-recorded on GNU R 4.6.2. q9, q1, q2, q3, q8 and t2 match GNU R.

## Corrections to the r4 entry

**The sweep's classes.** The r4 entry's classes did not hold (review 4,
"E"). On r4's binary, 2,090 lines differed:
- 705 have the "not implemented" error; 72 of those already differ before
  it.
- 1,186 are other unopened-mode lines. 603 of them go with `con->save`
  reset at open (the older finding the foreman files). 583 stay: B 453,
  C 59, A 56, the pending-symbol tail 5, garbage 10.
- The rest are GNU R's uninitialized memory and the pending-symbol rows.

Re-run on this branch (Fable's s4 chunks, robigo-rt only, against round 3's
two GNU R runs), 1,528 of the 39,028 lines GNU R gives the same twice
still differ:
- 705 have the "not implemented" error (the stale buffer); 68 of them
  already differ before it.
- 624 are in the unopened mode: 603 go with `con->save` reset at open (the
  older finding); 21 stay, which are pending-symbol rows (big.cut9,
  rndl.cut9) and garbage bytes.
- 185 are a garbage byte or bytes: GNU R's result holds memory it never
  wrote, robigo-rt's zeros.
- 14 are other: 12 pending-symbol rows with an exit (rndl two/twocrc,
  readLines and scan) and 2 garbage tails.

**The serialize figure.** The r4 entry said serialize was "within +11k of
main". It is not. Measured below, `unserialize_keyed` (the lazy-load path)
is +138,856 over main and `do_unserialize_from_conn` is −733,381
(`read_fast`). The net is what the gate judges.

## The two limits, stated as they are

1. **The pending symbol.** GNU R reads the wrapped connection whenever
   `avail_in == 0`, even while zlib still holds a decoded symbol or more
   output. robigo-rt gives what its block holds first. They differ in two
   cases:
   - **A read of the wrapped connection that warns, with a handler that
     leaves:** 12 sweep rows (rndl two/twocrc, readLines and scan, exit1).
   - **A read of the wrapped connection that returns -1, with no handler
     at all:** about 70 rows, most of them among the 68 above. The bytes
     given before the -1 are a few more or fewer than GNU R's. On
     `files2/big.cut9.both.gz`, `readLines(con)` gives 1,473 lines in GNU R
     and 1,482 in robigo-rt. On `ser.cut9.both`, `unserialize(con)` warns
     and errors in GNU R and returns the list silently in robigo-rt (q4.R).

   Reads of 2 to 1000 bytes showed no difference, and reads of 1 showed one
   (q6.R). A gzcon over a plain file or an intact gzfile is exact (q8.R).
   Matching it needs zlib's own input consumption, read by read.
2. **The stale buffer.** After a wrapped connection's -1 on a stream that
   was set up, GNU R inflates from a stale pointer with 2^32 − 1 bytes
   counted; it segfaulted in 47 of the sweep's chunks. robigo-rt raises
   "robigo: a gzcon read after its connection's read failed is not
   implemented yet". In 444 of the 705 rows, GNU R's read at that point
   gives nothing and warns nothing. So a "read until empty" loop that ends
   in GNU R stops with that error in robigo-rt (q4.R). The 444 are a GNU
   R result with no warning of nothing (418), `0` (22) or `0, 0` (4,
   read.dcf's dim). Fable counted 426 with its own definition.

## Measured

Callgrind, quick builds, each binary on a tree it built itself, two runs
each:

| | main `db8cb8e6b` | this branch | |
|---|---:|---:|---:|
| start-up, checkout layout | 98,228,197 | 97,623,921 | −604,276 (−0.615%) |
| start-up, install layout | 98,213,416 | 97,604,160 | −609,256 (−0.620%) |
| gz workload, checkout | 2,859,489,605 | 2,347,176,189 | −17.9% |
| gz workload, install | 2,859,255,252 | 2,346,963,636 | −17.9% |
| `unserialize_keyed` (install) | 35,531,920 | 35,670,776 | +138,856 |
| `do_unserialize_from_conn` (install) | 7,687,603 | 6,954,222 | −733,381 |

The release perf gate is the foreman's.
