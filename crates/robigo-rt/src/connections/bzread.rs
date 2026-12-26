//! A `bzfile` connection's read side: libbzip2's `BZFILE` read functions
//! (bzlib.c 1.0.8: `BZ2_bzReadOpen`, `BZ2_bzRead`, `BZ2_bzReadGetUnused`)
//! over the bzip2 crate's raw stream, and GNU R's `bzfile_read` on top.
//!
//! The stream is libbz2-rs-sys's port of libbzip2's `BZ2_bzDecompress`
//! state machine, so input that is not bzip2 behaves as in GNU R where
//! GNU R is deterministic. An error in a stream or block header
//! (`BZ_DATA_ERROR_MAGIC`, `BZ_DATA_ERROR`) leaves the stream in that
//! header's state, and the next read goes on from the following input. A
//! bad header followed by more bad bytes warns on every read; a bad byte
//! followed by a valid stream reads that stream. Reading again after an
//! error inside a block's data is undefined in libbzip2 (GNU R can
//! overrun its stack there) and aborts here with the port's bounds-check
//! panic.
//!
//! The reopen at a stream's end hands over the input the stream has not
//! consumed. That is exact because the end-of-stream states read one byte
//! at a time (earlier states read up to 7 bytes ahead into the bit
//! buffer).
use bzip2::{Decompress, Status};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read};

const BZ_MAX_UNUSED: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BzErr {
    Ok,
    StreamEnd,
    Sequence,
    Param,
    Mem,
    Data,
    DataMagic,
    Io,
    UnexpectedEof,
}

pub(super) struct BzRead {
    file: BufReader<File>,
    eof: bool,
    error: bool,
    /// `bzf->buf`; the input not yet decompressed is `buf[next_in..buf_n]`
    buf: Box<[u8; BZ_MAX_UNUSED]>,
    next_in: usize,
    buf_n: usize,
    strm: Decompress,
    /// Read-ahead decoded output buffer populated by `read_buffered`.
    obuf: Vec<u8>,
    opos: usize,
    oend: usize,
    /// Deferred `BZ_DATA_ERROR_MAGIC` warning at `oend`.
    ahead_magic_warn: bool,
}

impl BzRead {
    // R: connections.c:bzfile_open, BZ2_bzReadOpen(&bzerror, fp, 0, 0, NULL, 0).
    // The crate's stream asserts its own initialisation, so the open's
    // "appears not to be compressed by bzip2" (on a failed
    // BZ2_bzDecompressInit) cannot happen here.
    pub(super) fn open(file: File) -> BzRead {
        BzRead {
            file: BufReader::new(file),
            eof: false,
            error: false,
            buf: Box::new([0; BZ_MAX_UNUSED]),
            next_in: 0,
            buf_n: 0,
            strm: Decompress::new(false),
            obuf: Vec::new(),
            opos: 0,
            oend: 0,
            ahead_magic_warn: false,
        }
    }

    /// `bzfile_read`'s loop. The bytes read, and whether to warn that
    /// the file appears not to be compressed by bzip2.
    // R: connections.c:bzfile_read (the caller checks INT_MAX)
    pub(super) fn read(&mut self, out: &mut [u8]) -> (usize, bool) {
        let mut nread = 0;
        let avail = self.oend - self.opos;
        if avail > 0 {
            let take = avail.min(out.len());
            out[..take].copy_from_slice(&self.obuf[self.opos..self.opos + take]);
            self.opos += take;
            nread = take;
            if nread == out.len() {
                return (nread, false);
            }
        }
        if self.ahead_magic_warn {
            self.ahead_magic_warn = false;
            return (nread, true);
        }
        let (more, warn) = self.read_raw_into(&mut out[nread..]);
        (nread + more, warn)
    }

    fn read_raw_into(&mut self, out: &mut [u8]) -> (usize, bool) {
        let mut nread = 0;
        while nread < out.len() {
            let (n, err) = self.bz_read(&mut out[nread..]);
            match err {
                // "this could mean multiple streams so we need to check".
                // BZ2_bzReadGetUnused gives BZ_OK after BZ_STREAM_END, and
                // BZ2_bzReadOpen does not look at the magic, so the
                // reopen's "has trailing content that appears not to be
                // compressed by bzip2" warning cannot fire: bytes after a
                // stream that start no other fail at the next read, with
                // BZ_DATA_ERROR_MAGIC.
                BzErr::StreamEnd => {
                    let unused = self.buf_n - self.next_in;
                    if unused > 0 || !self.eof {
                        self.reopen_with_unused();
                    }
                }
                BzErr::Ok => {}
                // "bzlib docs say in this case n is invalid": BZ2_bzRead
                // returns 0 on an error
                err => return (nread + n, err == BzErr::DataMagic),
            }
            nread += n;
        }
        (nread, false)
    }

    /// Read at least `need` bytes into `dst`, using a 32 KiB read-ahead buffer
    /// for small reads so streaming readers (e.g. `readRDS`) don't invoke
    /// bzip2 decompression 4 bytes at a time. Returns `(got_need, extra, magic_warn)`.
    /// When fewer than `need` bytes are available, `dst` is left unchanged and
    /// all buffered and newly decoded bytes remain in `obuf` for later reads.
    pub(super) fn read_buffered(&mut self, need: usize, dst: &mut Vec<u8>) -> Result<(usize, usize, bool), ()> {
        const CHUNK: usize = 32 * 1024;
        let avail = self.oend - self.opos;
        if avail >= need {
            let take = if dst.try_reserve(avail).is_ok() {
                avail
            } else if dst.try_reserve(need).is_ok() {
                need
            } else {
                return Err(());
            };
            dst.extend_from_slice(&self.obuf[self.opos..self.opos + take]);
            self.opos += take;
            return Ok((need, take - need, false));
        }
        // Check deferred magic warning before draining `obuf`, so buffered
        // bytes remain readable on subsequent calls if this read fails short.
        if self.ahead_magic_warn {
            self.ahead_magic_warn = false;
            return Ok((avail, 0, true));
        }
        if need > CHUNK {
            let start = dst.len();
            if dst.try_reserve(need).is_err() {
                return Err(());
            }
            if avail > 0 {
                dst.extend_from_slice(&self.obuf[self.opos..self.oend]);
            }
            let rem = need - avail;
            let fill_start = dst.len();
            dst.resize(fill_start + rem, 0);
            let (got, warn) = self.read_raw_into(&mut dst[fill_start..]);
            if got == rem {
                self.opos = 0;
                self.oend = 0;
                return Ok((need, 0, warn));
            }
            if got > 0 {
                let total = avail + got;
                let mut saved = Vec::new();
                if saved.try_reserve_exact(total).is_ok() {
                    saved.extend_from_slice(&dst[start..start + total]);
                    self.obuf = saved;
                    self.opos = 0;
                    self.oend = total;
                }
            }
            dst.truncate(start);
            return Ok((avail + got, 0, warn));
        }
        if self.obuf.len() < CHUNK {
            self.obuf.resize(CHUNK, 0);
        }
        if avail > 0 && self.opos > 0 {
            self.obuf.copy_within(self.opos..self.oend, 0);
        }
        self.opos = 0;
        self.oend = avail;
        let mut obuf = std::mem::take(&mut self.obuf);
        let (got, warn) = self.read_raw_into(&mut obuf[avail..CHUNK]);
        self.obuf = obuf;
        let total = avail + got;
        self.oend = total;
        if total >= need {
            if warn {
                self.ahead_magic_warn = true;
            }
            let take = if dst.try_reserve(total).is_ok() {
                total
            } else if dst.try_reserve(need).is_ok() {
                need
            } else {
                return Err(());
            };
            dst.extend_from_slice(&self.obuf[..take]);
            self.opos = take;
            Ok((need, take - need, false))
        } else {
            Ok((total, 0, warn))
        }
    }

    pub(super) fn unread(&mut self, count: usize) {
        if self.opos >= count {
            self.opos -= count;
        }
    }

    // R: bzlib.c:BZ2_bzReadOpen
    fn reopen_with_unused(&mut self) {
        let (from, to) = (self.next_in, self.buf_n);
        self.buf.copy_within(from..to, 0);
        self.next_in = 0;
        self.buf_n = to - from;
        self.strm = Decompress::new(false);
    }

    /// `myfeof`: `fgetc` then `ungetc`. A read error counts as the end, and
    /// sets `ferror` as `fgetc` does. glibc's `fgetc` returns `EOF` without
    /// reading once the end-of-file flag is set, even if the file has
    /// grown since.
    // R: bzlib.c:myfeof
    fn myfeof(&mut self) -> bool {
        if self.eof {
            return true;
        }
        loop {
            match self.file.fill_buf() {
                Ok([]) => {
                    self.eof = true;
                    return true;
                }
                Ok(_) => return false,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.error = true;
                    return true;
                }
            }
        }
    }

    /// `fread(bzf->buf, 1, BZ_MAX_UNUSED, bzf->handle)`, called only after
    /// `myfeof` found more input.
    fn fread(&mut self) -> usize {
        let mut n = 0;
        while n < BZ_MAX_UNUSED {
            match self.file.read(&mut self.buf[n..]) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.error = true;
                    break;
                }
            }
        }
        n
    }

    // R: bzlib.c:BZ2_bzRead
    fn bz_read(&mut self, out: &mut [u8]) -> (usize, BzErr) {
        let len = out.len();
        let mut done = 0;
        loop {
            if self.error {
                return (0, BzErr::Io);
            }
            if self.next_in == self.buf_n && !self.myfeof() {
                let n = self.fread();
                if self.error {
                    return (0, BzErr::Io);
                }
                self.buf_n = n;
                self.next_in = 0;
            }
            let (in0, out0) = (self.strm.total_in(), self.strm.total_out());
            let ret = self.strm.decompress(&self.buf[self.next_in..self.buf_n], &mut out[done..]);
            self.next_in += (self.strm.total_in() - in0) as usize;
            done += (self.strm.total_out() - out0) as usize;
            let ret = match ret {
                Ok(Status::Ok) => BzErr::Ok,
                Ok(Status::StreamEnd) => BzErr::StreamEnd,
                Ok(Status::MemNeeded) => BzErr::Mem,
                // (BZ2_bzDecompress returns none of the compressor's
                // statuses)
                Ok(_) => BzErr::Sequence,
                Err(bzip2::Error::Sequence) => BzErr::Sequence,
                Err(bzip2::Error::Data) => BzErr::Data,
                Err(bzip2::Error::DataMagic) => BzErr::DataMagic,
                Err(bzip2::Error::Param) => BzErr::Param,
            };
            if ret != BzErr::Ok && ret != BzErr::StreamEnd {
                return (0, ret);
            }
            if ret == BzErr::Ok && self.myfeof() && self.next_in == self.buf_n && done < len {
                return (0, BzErr::UnexpectedEof);
            }
            if ret == BzErr::StreamEnd {
                return (done, BzErr::StreamEnd);
            }
            if done == len {
                return (len, BzErr::Ok);
            }
        }
    }
}
