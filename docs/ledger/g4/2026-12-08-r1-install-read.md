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
Parity holds for valid streams. On damaged input it differs in small ways:
before a decoder error robigo keeps the bytes it decoded in that request
(GNU R discards them for a truncated member), and robigo drops the decoder
after the first warning where GNU R can warn again on a later read of
trailing garbage.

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
