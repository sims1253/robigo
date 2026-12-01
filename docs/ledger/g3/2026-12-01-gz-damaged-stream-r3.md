## 2026-12-01: the gz damaged-stream port after review 2 (#1070)

Follows `2026-12-01-gz-damaged-stream-r2.md`. Review 2 (Claude Fable 5.2
for Sol, `~/.cache/robigo-research/g3-foreman/delegates/GZ1070-review-r2.md`,
probes in `gz1070-r2-probes/`) found the cases below; each is now GNU R
4.6.2's, and `tests/rt/connections/gzfile-damaged.R` has them.

It corrects one claim of the r2 entry: "A text connection is read through
its buffer, as Rconn_fgetc reads it". unserialize from a text connection
reads the buffer and fills it as `buff_fill` does, but not character by
character as `Rconn_fgetc` and `InCharConn` do (L4 below).

## Fixed

- **M1, a gzcon over a gzfile that holds gzip data.** The gzcon's reads of
  the wrapped connection at a member's end (`gzcon_byte`,
  `gzcon_check_header`) happen while the block is filled ahead. What they
  hold, and the error GNU R raises there, are now part of the stop
  (`Stop::held`, `Act::Err`), so the read that reaches it gets them. The
  state is `Z_STREAM_END` after that, as in GNU R, so later reads give
  nothing. `read_cx` and `conn_read_raw_held` give what a read held on its
  error too. The open raises the header read's error after what it held
  (`finish_open`, `GzconConn::open_err`). A refused open keeps what was
  held (`GzconConn::held`).
- **M2.** unserialize's version and encoding-name errors give what was
  held first.
- **M3.** Rconn_fgetc's CR is taken off the connection while its read
  runs (`drive_need`), so a handler's read does not see it, and an error
  or a jump out of the read loses it, as GNU R's C stack does.
- **A read in a handler of a held warning** (unserialize, load): while the
  warning's handlers run, the reader is in the state it warned in; after
  them, in the state the read left (`raise_held`).
- **L1.** On a gzip connection, scan's own warnings come as they arise
  (`Getc::warning`).
- **L2.** read.dcf reads again after a last line without a newline, as
  `Rconn_getline2`'s loop does.
- **L5.** A read resumes only on the connection it began on (`Conn::id`;
  otherwise robigo-rt's "not implemented yet" error, where GNU R uses freed
  memory). The readers' cleanup on their error raises nothing
  (`close_quiet`).
- **L6.** The gzcon's reader and writer no longer keep a pointer beside
  the `Box` they read through. The wrapped connection is lent for each
  call (`GzconConn::reading`, `writing`), and the pointer is cleared before
  the `Box` is used again.
- **L7.** `buff_fill_cx` keeps robigo-rt's own refusals.
- **Counts.** gzfile_read's "too large a block specified" (above
  `UINT_MAX`) and gzcon_read's (above `INT_MAX`) are ported, so
  `transparent_read`'s `u32` never truncates.

## Follow-ups (older than this branch)

- **L3: parse reads a connection to its end before parsing**
  (`connections::read_to_end`). On a damaged stream, GNU R parses as it
  reads: it reports a syntax error before the damage, leaves the rest
  unread, and on a second parse warns per read. Probe: `g1.R` ("parse
  twice", "parse syntax error first") in `gz1070-r2-probes/`, and sweep2's
  `ps` rows.
- **L4: text-mode unserialize is not `InCharConn`/`Rconn_fgetc`.**
  - After a successful unserialize, a second one gives GNU R's "unknown
    input format" (it reads 0xFF bytes at EOF); robigo-rt gives "error
    reading from connection". This happens on a plain `file(p, "r")` too.
  - A CR is not looked ahead.
  - Probes: `f1.R`, `g1.R` ("text unserialize"), and sweep2's `un r` rows.
- **readBin on an unopened gzfile:** GNU R errors "can only read from a
  binary connection", because the connection is text until it is opened;
  robigo-rt reads. Probe: `e0.R`, `d1.R`.
- **unserialize of a compact intseq** (ALTREP) in a damaged stream:
  robigo-rt's "not implemented yet" (sweep2 `ser mid un` rows).

## Left as it is (by design)

- The held cases (unserialize, and a gzcon's reads of the connection it
  wraps) give their warnings after the read, with the state set around the
  handlers. A handler that reads the gzcon itself mid-read sees the
  gzcon's state after the read, not GNU R's mid-read state (probe `h1.R`,
  "transparent, nested").
- GNU R's uninitialized elements of a `readBin` whose count wrapped are
  zeros in robigo-rt (`e1.R`, "readBin int").

## Measured

Callgrind instructions, quick-profile binaries of main `db8cb8e6b` and
this branch, each booting from its own database tree, two runs each:

| | main | this |
|---|---:|---:|
| `--vanilla -e 1` | 111,767,787 | 111,769,657 (+0.002%) |
| the gz workload of the r2 entry | 2,875,915,322 | 2,398,313,523 (−16.6%) |

How the start-up cost was removed:
- **serialize.** The reader is generic over whether it reads a connection
  (`Reader<V, C>`). Memory streams (the lazy-load database, raw vectors)
  have no sync points at all; review 2 measured +448k there.
- **connections.** The held read's fast path is `#[inline(always)]`, with
  the step loop and the error path out of line.
