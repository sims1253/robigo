## 2026-12-01: the gz damaged-stream port after review 3 (#1070)

Follows `2026-12-01-gz-damaged-stream-r3.md`. Review 3 (Claude Fable 5.2
for Sol, `~/.cache/robigo-research/g3-foreman/delegates/GZ1070-review-r3.md`,
probes in `gz1070-r3-probes/`).

## A correction: the r3 entry's start-up number

The r3 entry's table ("+0.002%") is wrong. Its binaries did not boot from
trees they built. `ROBIGO_RT_CHECKOUT` named per-binary trees, but both
binaries took about 111.7M instructions, which is what a binary takes on a
tree another binary built: it misses the translation cache. Measured right
(below), r3's branch was +0.070% over main. Every measurement here is of a
binary on a tree it built itself, in both layouts:
- **checkout layout:** the binary at its build path, the worktree's
  `.robigo/rt-home-db` rebuilt by it, its `.rt-home-db-builder` checked.
- **install layout:** `DIR/bin/robigo-rt` beside
  `DIR/lib/robigo`, made by `rt-home-db.sh --robigo-rt DIR/bin/robigo-rt
  DIR/lib/robigo`.

## Fixed

- **F1.** A member's end whose next member goes on passes on what its
  reads of the wrapped connection held. Before, the held warning went with
  the stop that was dropped.
- **F2.** A gzcon's read of its input that holds a warning stops before it
  uses the bytes (`GzStep::Again`). The caller gives the warning, and the
  read goes on (`read_on`). A warning that leaves the read leaves the gzcon
  as GNU R's longjmp out of `icon->read` does (`Undo`):
  - in a fill: no input;
  - at a member's end: `Z_STREAM_END`;
  - in the open: no input, no `inflateInit2`.
- **The slot after an open that errored** (n2). The gzcon was never set up
  (`inflate_init`). After the wrapped connection's -1 it reads nothing
  (`Z_STREAM_ERROR`). `gzcon_byte`'s -1 is kept as GNU R's stale
  `avail_in`; `gzcon_check_header`'s is not, since that code checks the
  count before assigning it.
- **`close_quiet`** closes only the connection its reader began on.
- **gzcon's "too large a block specified"** comes after its
  `Z_STREAM_END` return.
- **Tests:**
  - The conformance case covers F1 (a member of exactly 16384 bytes, made
    by hand), F2 (an unopened gzcon, the open, a regular fill with reads of
    20000 and 3), the failed open's slot, serializeInfoFromConn,
    `load(verbose = TRUE)`, an exit at the second warning, and reads in the
    handlers of readChar and scan.
  - Unit tests: `buff_fill_cx`, `drive_need` and `with_conn_id` with a `Cx`
    (a recording warning hook in a bare isolate), and F1 and F2 at the
    connection layer.

## Start-up

Two changes:
- `InStream` keeps a connection's state in one boxed field, none for
  memory, and the lazy-load path calls its reader directly. That brought
  serialize within +11k of main.
- A gzfile read the block serves goes straight through
  `GzReader::read_fast`, with no step made and dropped. That covers most of
  readRDS of base.rdx's 9,310 small reads.

Callgrind, quick builds, two runs each:

| | main `db8cb8e6b` | this branch | |
|---|---:|---:|---:|
| start-up, checkout layout | 98,223,866 | 97,629,203 | −594,663 (−0.605%) |
| start-up, install layout | 98,213,144 | 97,612,051 | −601,093 (−0.612%) |
| gz workload, checkout | 2,859,484,290 | 2,347,160,205 | −17.9% |
| gz workload, install | 2,859,258,731 | 2,347,149,438 | −17.9% |

The release perf gate is the foreman's.

## The chunked sweep (Fable's s4, re-run on robigo-rt only)

Of the 39,028 lines GNU R gave the same twice, 2,090 differ:
- 1,192 are the unopened mode, where `con->save` is not reset at open (an
  older finding, filed).
- 699 are reads after a wrapped connection's -1 on a stream that was set
  up. GNU R then inflates its stale buffer with 2^32 − 1 bytes counted,
  which reads memory past the buffer. robigo-rt says "not implemented yet".
- 120 are a garbage byte in GNU R's uninitialized result.
- 79 are other. They are uninitialized memory GNU R prints, plus one case:
  a handler that leaves at a held warning in a gzcon read a byte at a time.
  GNU R's inflater still holds the next symbol in its bit buffer then;
  robigo-rt's block-ahead inflate has already decoded it into the aborted
  read (`rndl two both rb rl exit1`).

## Left as it is

- The held cases (unserialize, and a gzcon's reads of the connection it
  wraps): a handler that reads the gzcon itself mid-read sees its state
  after the read.
- The one block-ahead case above.
- The older findings the foreman files: `con->save` at open, a refused
  gzcon still readable, `load(verbose = )` depth after an error. Also L3
  and L4 from the r3 entry.
