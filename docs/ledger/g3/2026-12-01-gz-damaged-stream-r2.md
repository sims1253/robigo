## 2026-12-01: a damaged gzip stream's warnings in the read (#1070, Sol r1)

Corrects `2026-12-01-gz-damaged-stream.md`, whose design ("The design":
warnings raised after the read as data, `GzEvent`, `escaped()`) Sol's
review at `1e6bffd71` rejected. GNU R calls `warning()` inside `R_gzread`:
a calling handler runs before `Z_DATA_ERROR` is set and before a text
buffer fill's bytes are stored, and an exiting handler leaves the stream
as it was at that moment. Sol's eight repros
(`~/.cache/robigo-research/g3-foreman/delegates/GZ1070-sol-r1.md`) are in
`tests/rt/connections/gzfile-damaged.R`; robigo-rt's output is GNU R
4.6.2's.

## The design

- **The reader reads in steps.** `GzReader::read` returns `GzStep`: the
  count, or `Warn(msg, cont)` / `Print(text, cont)` where GNU R's reader
  calls `warning()` / `REprintf()`, with the stream in GNU R's state
  there (the trailer's warning before `Z_DATA_ERROR`; after it when
  `getLong` met EOF; gzcon's malformed next header after it). The caller
  gives it, then `resume(cont)`. A handler that leaves never resumes, so
  the state is GNU R's at its longjmp. The unit tests drive the steps with
  a recording loop and check the state at each warning.
- **The connection layer gives them outside the table's borrow.**
  `read_cx` (readBin, readChar, the C API's read and fgetc, R_ReadConnection,
  load's magic) borrows the connection per step. An fgetc that needs a
  gzip read returns `FgetcErr::Need` with nothing consumed; `drive_need`
  makes the read outside the borrow and the fgetc is made again. A buffer
  fill resets the buffer first (`buff_reset`) and reads into its own
  memory, storing the bytes when the read ends, so a handler's read sees
  GNU R's empty buffer and a leaving handler loses the bytes as GNU R
  does. Rconn_fgetc's CR is kept across the read (`cr_pending`).
- **The text readers.** readLines and readDCF read a line with the
  connection borrowed and go on after a fill (`line_of`: the line's bytes
  are the only state). scan's state is deep, so it reads a gzip connection
  a character per borrow (`Getc`: `Shared`; other connections `Direct`,
  borrowed throughout); a warning that leaves runs scan's cleanup. The
  parser's `read_to_end` fills a buffered gzip connection as Rconn_fgetc
  does, so a -1 after buffered bytes warns once, with buff_fill's message.
- **unserialize holds them.** Its reader fills objects nothing has rooted
  yet (vector data through raw pointers), so no R code may run inside a
  stream read. The connection's read runs to its end and returns what it
  warned or printed as `Held`, each with the reader's state when GNU R
  warned. `InStream` keeps them with where the read's bytes start, and the
  reader gives them at each item, after each string and vector, before a
  hook, a namespace lookup, its own warnings and trace output, and before
  any error it raises (`InStream::error`). A warning that leaves restores
  the state it was given in (`Conn::gz_restore`). A failed read stays
  failed: the environment look-ahead's failed read is not made again. A
  text connection is read through its buffer, as Rconn_fgetc reads it.
- **gzcon over a damaged gzfile (finding 8).** The wrapped connection's -1
  is counted as gzcon_read counts it, `(uInt) -1`: a transparent read is
  one byte short; the main loop returns `(uInt) avail_in` as the count.
  What the wrapped connection warns is held by the gzcon's reader
  (`ConnReader`) and given after the gzcon's step, and after the open's
  header read.

## Left as it is

- The held cases are given after the read, not in it: a handler of a
  warning that unserialize's read or a gzcon's wrapped connection makes
  cannot read that connection mid-read, and an error robigo-rt's runtime
  raises inside an item before the reader's next sync point (an
  allocation's) comes before the warning. Both need R code to run inside
  a read that GNU R's non-moving collector allows and robigo-rt's does not.
- gzcon's main loop after a wrapped connection's -1: GNU R's input buffer
  then counts 2^32 - 1 bytes and its next inflate reads past it; robigo-rt
  leaves the buffer empty.
- `readBin` with `swap` on a `SIZE_MAX / size` count, as in the entry this
  corrects.

## Measured

Callgrind instructions, quick-profile binaries of main `db8cb8e6b` and
this branch, each booting from its own database tree, two runs each (equal
to within ten instructions):

| | main | this |
|---|---:|---:|
| `--vanilla -e 1` | 111,766,885 | 111,866,984 (+0.09%) |
| 5 × `readLines` of a 20000-line gzfile, 5 × `readRDS`, 20000 × `readBin(con, "raw", 4)` | 2,875,909,160 | 2,391,385,947 (−16.8%) |

On the way: the first cut of this design cost the boot +4.5% (`Reader::int`
no longer inlined, a per-integer check) and the workload most of its gain
(readLines a character per borrow). Syncing per item, not per integer, a
fast path for a read done in one step, a reused held list, and readLines a
line per borrow brought it to the table's numbers. These are quick builds;
the release perf gate is the foreman's.
