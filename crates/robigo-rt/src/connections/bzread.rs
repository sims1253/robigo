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
    buf: Box<[u8; BZ_MAX_UNUSED]>,
    next_in: usize,
    buf_n: usize,
    strm: Decompress,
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
        }
    }

    // R: connections.c:bzfile_read (the caller checks INT_MAX)
    pub(super) fn read(&mut self, out: &mut [u8]) -> (usize, bool) {
        let mut nread = 0;
        while nread < out.len() {
            let (n, err) = self.bz_read(&mut out[nread..]);
            match err {
                BzErr::StreamEnd => {
                    let unused = self.buf_n - self.next_in;
                    if unused > 0 || !self.eof {
                        self.reopen_with_unused();
                    }
                }
                BzErr::Ok => {}
                err => return (nread + n, err == BzErr::DataMagic),
            }
            nread += n;
        }
        (nread, false)
    }

    // R: bzlib.c:BZ2_bzReadOpen
    fn reopen_with_unused(&mut self) {
        let (from, to) = (self.next_in, self.buf_n);
        self.buf.copy_within(from..to, 0);
        self.next_in = 0;
        self.buf_n = to - from;
        self.strm = Decompress::new(false);
    }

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
