# 2026-12-08: bzip2 data stops R CMD INSTALL (track R1)

S's 436-package load sweep had 37 packages blocked by "error reading from
connection" during `robigo CMD INSTALL`. Four failed on it directly (bigD,
fontawesome, lubridate, wk); the rest depend on them.

## Cause

Every one of the four ships bzip2-compressed data (`BZh` magic): bigD and
fontawesome in `R/sysdata.rda` (the "** R" step's sysdata DB), lubridate
and wk in `data/*.rda` (lazydata). `load()` opens these through `gzfile`,
which sees the bzip2 magic and reads them as a `bzfile`.

robigo's bzfile read made one `Read::read` call on `MultiBzDecoder`, which
returns at the end of each bzip2 block (and each stream). On bigD's
sysdata.rda, `readBin(con, "raw", 1e6)` gave 1000000, 1000000, 699943, ...
(3 x 900k blocks), on `bzfile` and `gzfile` alike. `serialize.c:InBytesConn`
needs the exact count, so `load()` stopped with "error reading from
connection". GNU R's `connections.c:bzfile_read` loops `BZ2_bzRead` until
the request is filled, reopening on `BZ_STREAM_END` for a further stream.
The port does the same, with its "too large a block specified" check.

Damaged input follows libbzip2's state machine, so the port is two
levels deep. `crates/robigo-rt/src/connections/bzread.rs` ports the
`BZFILE` read functions (bzlib.c 1.0.8: `BZ2_bzReadOpen`, `BZ2_bzRead`
with its `myfeof` and `BZ_UNEXPECTED_EOF` check, and
`BZ2_bzReadGetUnused`) over the crate's raw `Decompress` stream, which
is libbz2-rs-sys's port of `BZ2_bzDecompress`. `bzfile_read` runs on top of that. A first version
looped `MultiBzDecoder::read` and dropped the decoder at the first error.
Review on #1243 showed what that loses: the stream consumes the bad
bytes and goes on from them at the next read. The cases are in
bzfile-blocks.R, recorded with GNU R 4.6.2:

- Bytes after a stream that start no other stream. At `BZ_STREAM_END`
  with bytes left, `bzfile_read` reopens with them as `unused`.
  `BZ2_bzReadOpen` does not check the magic, so it returns `BZ_OK`, and
  the "has trailing content that appears not to be compressed by bzip2"
  warning (connections.c:2081) does not fire. It is reached only when
  the reopen itself fails, which the crate's stream cannot do. The next
  `BZ2_bzRead` fails with `BZ_DATA_ERROR_MAGIC` and gives line 2094's
  "appears not to be compressed by bzip2". The read keeps what it
  decoded before that. Each later read warns again while bad bytes are
  left (ten junk bytes: every read; one junk byte: the first read only).
- One junk byte between two streams: a warning, then the second stream
  reads.
- A junk byte inside the header (`BZh9`, junk, then the block): the first
  read gives 0 silently (`BZ_DATA_ERROR`), and the next reads the data.
- Truncated streams, cut at half or by the last byte: a large read gives
  0 silently (`BZ_UNEXPECTED_EOF`, and `BZ2_bzRead` returns 0 on an
  error). Small reads get the bytes decoded before the end.
- Reading again after an error inside a block's data (not a header) is
  undefined in libbzip2. A review probe flipped one bit in a block: on
  the second read GNU R 4.6.2 died with "stack smashing detected", and
  robigo aborts on the port's bounds check, both with exit 134. Neither
  this PR nor any test relies on that case.

Format detection, also found in review: `gzfile()` and `file()` choose
the decompressor with `comp_type_from_file`. robigo's version read 7
bytes and took bzip2 from "BZh" alone. GNU R reads 10 bytes and also
needs the block size and the block or end-of-stream magic (PR#18768), so
a text file that starts with "BZh" was read as bzip2 and came back empty.
GNU R also raises the lzop error, which robigo did not. The function now
runs compress.rs's `comp_type_from_memory` port (`with_zlib` FALSE for
files) over 10 bytes. The same review found two older differences in
`file()`, fixed here too:
- `file("file://...")` is GNU R's `newfile()` as it is, with no stat
  check and no detection, so it reads a compressed file's bytes
  unchanged.
- The connections it makes for compressed files get `compress = 0`, so
  opening a bzip2 one for writing fails with "initializing bzip2
  compression for file '%s' failed", where robigo wrote at level 9.

tests/rt/connections/comp-type-magic.R covers all three and fails on the
previous binary.

## Audit: which reads fill the request

Probe (`readBin(con, "raw", 1e6)` until empty, on a 2.5 MB file in every
format and opener, plus `readRDS` of each compression), run on GNU R 4.6.2
and on robigo before the fix: everything matched except bzip2.

| connection | GNU R (`connections.c`) | robigo |
|---|---|---|
| `file` | `fread`, fills | fills |
| `gzfile` on gzip, multi-member too; `gzcon` on a file or a rawConnection | `R_gzread` / `gzcon_read` fill until the stream ends | fills (probe matches) |
| `bzfile`, `gzfile` on bzip2 | `bzfile_read` loops `BZ2_bzRead` | **stopped at every block: fixed** |
| `xzfile` (and `gzfile` on xz), multi-stream too; lzma alone | `xzfile_read` loops, `LZMA_CONCATENATED` | fills (probe matches) |
| `rawConnection` | `raw_read`: what is left | same |
| `url` http(s) (by reading; `url("file://...")` opens a file connection, probed above) | `curl_read` fills until the transfer ends | `read_bytes` loops the same way |
| `pipe` | `fread`, fills | loops like `fread` |
| `fifo` | one `read(2)`: short is legitimate | same |
| `socket` | `sock_read_helper` loops over receives; short when non-blocking or at the end | same |
| text connections | no read method | 'read' not enabled |

Callers: `readBin` stops at the first short result of `con->read`, even
when it splits a large request into several reads, in GNU R and in ours;
`InBytesConn` errors on a short count in both. So the fill belongs in
the connection's read method, which is where the fix is.

## Proof

- `tests/rt/connections/bzfile-blocks.R` (recorded with GNU R 4.6.2): reads
  across 100k-byte blocks and across two concatenated streams, through
  `bzfile` and `gzfile`, then `load()` and `readRDS` of bzip2 files. Before
  the fix robigo read 99981-byte pieces and both `identical()` checks gave
  FALSE.
- `robigo CMD INSTALL` from CRAN sources on the Colab VM (CI's environment),
  dependencies installed by the same robigo first:

| package | main a1652ca9b | this branch |
|---|---|---|
| bigD 0.3.1 | ERROR: unable to build sysdata DB (`load`: error reading from connection) | installs, loads |
| fontawesome 0.5.3 | ERROR: unable to build sysdata DB (same) | installs, loads |
| lubridate 1.9.5 | ERROR: lazydata failed (same) | installs, loads |
| wk 0.9.5 | ERROR: lazydata failed (same) | past lazydata; the test-load fails: `wk.so: undefined symbol: RAW_GET_REGION` |

wk is past lazydata; the remaining failure is `RAW_GET_REGION`, owned by
track A. The C API exports `INTEGER_GET_REGION` only, not `REAL_`,
`LOGICAL_`, `RAW_` or `COMPLEX_GET_REGION`; the foreman put the family in
A2's first PR, so this PR does not port it.

## Re-entry after a data error (bot review round 2)

`bzfile_read` keeps the BZFILE after `BZ_DATA_ERROR` (connections.c:2086-2099),
so the next `BZ2_bzRead` re-enters `BZ2_bzDecompress` in the state the error
left. libbz2-rs-sys 0.2.6 reads the coding tables in one go when enough input
is buffered. An error inside that fast path saved `BZ_X_SELECTOR_3` with the
selector loop's locals, where libbzip2 saves `BZ_X_CODING_1`
(decompress.c:327). On re-entry 0.2.6 decoded garbage where GNU R reads
nothing. 0.2.7 (Cargo.lock; its diff touches only `decompress.rs`) keeps
`t`, `i`, `curr` and the state current in that path.

The sweep used 564 files, each a valid stream followed by a stream with one
byte flipped (282 positions × 2 masks). A C driver shaped like `bzfile_read`
read each file, once linked against libbzip2 1.0.8 and once against each
port version:

- libbzip2 crashed on 54 files (53 aborts, 1 segfault). That is the
  undefined mid-block re-entry above, and both port versions abort on all 54.
- On the other 510 files libbzip2 is deterministic. 0.2.6 differs from it on
  99 of them, 0.2.7 on 2.
- On those 2, both port versions abort at the port's bounds check
  (decompress.rs:1022, a selector MTF value past the 6 groups), where
  libbzip2 reads past `pos[6]` (undefined behaviour in C).

`tests/rt/connections/bzfile-reentry.R` records GNU R 4.6.2's reads (4096,
4096, 3808, then 0 for every read after). It fails on 866d233ce, which
gives 4096 there.
