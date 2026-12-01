## 2026-12-01: a damaged gzip stream as GNU R reads it (#1070)

The code is L's (`crates/robigo-rt/src/connections.rs`, `GzReader`). The
gap was ledgered in `2026-11-21-gz-read-buffer.md`: robigo-rt raised an
error ("crc error", or the inflater's message) where GNU R 4.6.2 warns.

## What GNU R does

Two readers, both now ported into `GzReader` (`GzKind`):

- **`R_gzread` (gzfile, gzio.h).** A bad trailer warns "invalid or
  incomplete compressed data" at once and returns the bytes made so far;
  a bad deflate stream returns them without a word. A call that made
  nothing, and every later call, warns and returns -1 ("error reading the
  file" for a failed read of the file). A truncated stream returns what
  there is, then 0. A trailer cut in its length field gives every byte,
  then the error (`getLong` sets `Z_DATA_ERROR` on its last byte's `EOF`).
- **`gzcon_read`.** A bad CRC prints "crc error <read> <computed>" to
  stderr and returns the partial count; the next reads inflate again (the
  stream is done), read four more bytes as the CRC and print again, the
  `EOF`s counting as C's `(uLong) -1` ("fffefefeff"). Trailing data after a
  good member warns "file stream has trailing content ..." and is then read
  as it is. It never returns -1.

`gzfile_read` returns `R_gzread(...)/size` as `size_t`, so -1 reaches the
callers as `SIZE_MAX / size`, and each maps that its own way:

| caller | -1 |
|---|---|
| `buff_fill` (`readLines`, `scan` and the parser on a text gzfile) | `(int) < 0`: "error reading from the connection" |
| `gzfile_fgetc_internal` (a binary gzfile's `readLines`) | `R_EOF` |
| `readBin`, one byte or one element of another size | "error reading from the connection" |
| `readBin`, elements of the type's own size (4, 8, 16 bytes) | `SIZE_MAX / size` elements: the loop goes on, one more warning per block of 8096; the sum wraps, so the result is `n` long, or "invalid value" when the sum wrapped below 0 |
| `readChar`, `useBytes` | the warning "truncating string with embedded nuls", `""` |
| `readChar` in UTF-8 | a byte at a time: a NUL per failed read, a warning each |
| `InBytesConn` (`readRDS`, `unserialize`, `load`) | "error reading from connection" |

GNU R's text gzfile is buffered (`set_buffer`); robigo-rt's was not, which
changed the warnings `readLines` gives. It is now.

## The design

`GzReader::read` returns the C count (`GZ_NEG` for -1) and records what GNU
R's reader would warn or print as `GzEvent`s. `with_conn` takes them from
the connection after its closure and raises them, in order, before the
closure's result: GNU R's warnings come from the read, before the caller's
error. The reader stays testable without a `Cx`, and every read path, the
C API's included, goes through `with_conn`. unserialize reads through
`read_raw` with `&Cx`, so `InStream` raises the pending events before its
error and when the object is read: a read that warns either reads the
stream's last bytes or fails.

GNU R sets `Z_DATA_ERROR` after the trailer's `warning()` returns. A
handler that leaves the read (`tryCatch(warning = )`, `options(warn = 2)`)
leaves the stream at `Z_STREAM_END`, so later reads return 0, and a
`buff_fill`'s bytes are lost. `GzEvent::Warning { ends, fill }` and
`GzReader::escaped` reproduce that.

The block buffer of `2026-11-21` stays: a stop found inflating ahead (the
state, the events) is reached by the read that reaches the block's
boundary, as before. `R_gzread`'s `z_eof` break is a stop too.

## Left as it is

- `readBin` with `swap` on the `SIZE_MAX / size` count: GNU R swaps `m`
  elements, past its vector; robigo-rt swaps the elements it returns. The
  elements past the data are zeros (GNU R's are whatever the memory held).
- A gzcon over a connection whose read returns a negative `int` (a damaged
  gzfile inside a gzcon): GNU R's main loop returns that count as
  `(uInt)`; robigo-rt raises "not implemented yet". `gzcon_byte` and
  `gzcon_check_header`'s "error reading from the connection" are ported.
- `conn_read` (robigo-rt's buffer-then-read) after buffered bytes and -1
  returns the buffered bytes; GNU R reads a text stream a character at a
  time there.

## Tests

- `tests/rt/connections/gzfile-damaged.R`, recorded on GNU R 4.6.2: the
  issue's reproduction, a bad trailer after 40000 bytes (every `readBin`
  type, `readChar` both ways, `readLines` on text and binary connections,
  `scan`), handlers that leave the read, a corrupt deflate stream and a
  truncated one (made by hand of stored blocks, so the bytes do not depend
  on the compressor), trailers cut in the CRC and in the length, a bad
  header, `readRDS`, `unserialize`, `load`, and gzcon's CRC message and
  trailing data. robigo-rt's stdout and stderr are GNU R's.
- `gz_reader_tests` (connections.rs): both readers, the partial count and
  its warning, -1 after it, an empty read after an error, the escape, the
  truncation, the cut trailer, a bad header.

## Measured

Callgrind instructions, quick-profile binaries of main `db8cb8e6b` and this
branch, each booting from its own database tree, two runs each (equal to
within 60 instructions):

| | main | this |
|---|---:|---:|
| `--vanilla -e 1` | 111,672,641 | 111,751,979 (+0.07%) |
| 5 × `readLines` of a 20000-line gzfile, 5 × `readRDS`, 20000 × `readBin(con, "raw", 4)` | 2,874,137,959 | 2,386,130,285 (−17.0%) |

Without the fast path in `GzReader::read` (a read the block serves short
of its boundary returns at once) the boot was +0.42%: readRDS of base.rdx
makes 9,310 small reads. The workload's gain is the text gzfile's buffer.
These are quick builds; the release perf gate is the foreman's.
