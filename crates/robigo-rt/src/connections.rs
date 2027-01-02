//! connections.c, the part serialization needs (L1): the connection table
//! (`Connections[]`, 128 slots, 0 to 2 the standard ones), `file()` and
//! `gzfile()` (`do_url`'s file branch, `do_gzfile`), `gzcon()` and
//! `close()`, and the reads and writes `serialize.c`'s connection streams
//! make (`R_ReadConnection`, `R_WriteConnection`, a connection's `read` and
//! `write`).
//!
//! The table lives in the isolate ([`Cx::ext`], docs/g3.md §11). A
//! connection object is GNU R's: the slot number as an integer of class
//! `c(<class>, "connection")` with a `conn_id` attribute, an external
//! pointer to the connection's id.
//!
//! What is not here says so when reached ("robigo: ... is not implemented
//! yet"): URLs, clipboards and fifos, `bzfile`/`xzfile`/`zstdfile` (and
//! `file()`/`gzfile()` of a file compressed that way), re-encoding
//! (`encoding` other than `""` and `"native.enc"` on a text connection),
//! and the finalizer that closes a connection nothing refers to (GNU R's
//! "closing unused connection" warning).
//!
//! gzip: GNU R's own `gzio.h` (a gzip header with no name and no time, OS
//! code 3, raw deflate, the CRC-32 and length trailer; reading accepts a
//! file without the magic as uncompressed, and concatenated members) over
//! the zlib-rs backend. Deflate's output is a valid stream of the same
//! data but not byte for byte zlib's at the same level: zlib-rs makes
//! different choices than GNU R's zlib (its window and memory level are
//! the same), so a file `gzfile` writes may differ from GNU R's in its
//! compressed bytes, never in what it decompresses to.
use crate::rconn::{CMethods, RconnC};
use flate2::{Crc, Decompress, FlushDecompress, Status};
use robigo_heap::types::*;
use robigo_rtbuiltins::attrib::{Attr, Attrs};
use robigo_rtcore::{Args, Char, Cx, Encoding, Global, Out, RResult, RSym, Ref, Root};
use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::{Read, Write};

pub mod binary;
mod bzread;
pub mod compress;
pub mod internet;
pub mod readers;
pub mod scan;
pub mod sock;
mod stdio;

const NCONNECTIONS: usize = 128;
const Z_BUFSIZE: usize = 16384;
const OS_CODE: u8 = 0x03;
const NA_INTEGER: i32 = i32::MIN;

const NSINKS: usize = 21;

struct SinkEntry {
    icon: i32,
    /// `SinkConsClose`: 0 = leave open, 1 = close on pop, 2 = destroy on pop.
    close: u8,
    split: bool,
    pin: Option<Global>,
}

pub type RegisterConnFinalizer = fn(&mut Cx, i32, Root<'_>) -> RResult<()>;

type GzDecompressPool = std::rc::Rc<Cell<Option<Decompress>>>;

/// A [`Decompress`] borrowed from an isolate's [`GzDecompressPool`] (or
/// standalone when `pool` is `None`). Returns the decompressor to the pool on
/// drop so sequential gzip reads avoid repeating `zlib_rs::inflate::init`'s
/// 32 KiB zero-init `memset`, while nested/reentrant readers safely allocate
/// a fresh temporary when the slot is empty and never alias or panic.
struct PooledDecompress {
    inner: Option<Decompress>,
    pool: Option<GzDecompressPool>,
}

impl PooledDecompress {
    fn acquire(pool: Option<GzDecompressPool>) -> Self {
        let d = match pool.as_ref().and_then(|p| p.take()) {
            Some(mut d) => {
                d.reset(false);
                d
            }
            None => Decompress::new(false),
        };
        PooledDecompress { inner: Some(d), pool }
    }
}

impl std::ops::Deref for PooledDecompress {
    type Target = Decompress;

    #[inline]
    fn deref(&self) -> &Decompress {
        self.inner.as_ref().expect("robigo: PooledDecompress live until drop")
    }
}

impl std::ops::DerefMut for PooledDecompress {
    #[inline]
    fn deref_mut(&mut self) -> &mut Decompress {
        self.inner.as_mut().expect("robigo: PooledDecompress live until drop")
    }
}

impl Drop for PooledDecompress {
    fn drop(&mut self) {
        if let (Some(pool), Some(d)) = (self.pool.take(), self.inner.take()) {
            let prev = pool.replace(Some(d));
            drop(prev);
        }
    }
}

pub struct Connections {
    slots: RefCell<Vec<Option<Box<Conn>>>>,
    current_id: Cell<usize>,
    c_methods: Cell<Option<CMethods>>,
    conn_finalizer: Cell<Option<RegisterConnFinalizer>>,
    sinks: RefCell<Vec<SinkEntry>>,
    /// `R_ErrorCon`: connection index receiving `REprintf` (default `2` = stderr).
    error_con: Cell<i32>,
    error_con_pin: RefCell<Option<Global>>,
    /// Bitmask of connection slots (`0..128`) whose output `textConnection`
    /// received bytes via a `&Cx` sink and need their bound R variable synced
    /// when `&mut Cx` is available.
    dirty_outtext_mask: Cell<u128>,
    /// Reusable raw-deflate decompressor for [`GzReader`], owned by this
    /// isolate (`docs/g3.md §11`).
    gz_decompress_pool: GzDecompressPool,
}
impl robigo_rtcore::Persist for Connections {
    #[cold]
    #[inline(never)]
    fn persist_encode(&self, enc: &mut robigo_rtcore::PersistEncoder) {
        enc.write_u64(self.current_id.get() as u64);
    }

    #[cold]
    #[inline(never)]
    fn persist_decode(dec: &mut robigo_rtcore::PersistDecoder<'_>) -> Result<Self, robigo_rtcore::PersistError> {
        let id = usize::try_from(dec.read_u64()?).map_err(|_| robigo_rtcore::PersistError::LengthOverflow)?;
        if id < 3 {
            return Err(robigo_rtcore::PersistError::Invalid("connections current_id < 3"));
        }
        let c = Connections::new();
        c.current_id.set(id);
        Ok(c)
    }

    #[cold]
    #[inline(never)]
    fn persist_diff(&self, other: &Self, cmp: &mut robigo_rtcore::PersistDiff) {
        cmp.push_field("current_id");
        self.current_id.get().persist_diff(&other.current_id.get(), cmp);
        cmp.pop();
    }
}
robigo_rtcore::impl_persist_ext!(Connections, "rt::Connections");

pub fn can_snapshot(cx: &Cx) -> Result<(), &'static str> {
    let Some(t) = cx.ext::<Connections>() else { return Ok(()) };
    if t.current_id.get() < 3 {
        return Err("connection id counter corrupted");
    }
    let slots = t.slots.borrow();
    for i in 0..3 {
        let Some(c) = slots.get(i).and_then(|s| s.as_deref()) else {
            return Err("standard connection closed");
        };
        if !c.isopen()
            || !matches!(c.imp, Imp::Std)
            || c.id != i + 1
            || !c.push_back.is_empty()
            || c.ex_ptr.is_some()
            || c.ex_ptr_weak.is_some()
        {
            return Err("standard connection modified");
        }
    }
    if slots.iter().skip(3).any(Option::is_some)
        || !t.sinks.borrow().is_empty()
        || t.error_con.get() != 2
        || t.error_con_pin.borrow().is_some()
        || t.dirty_outtext_mask.get() != 0
    {
        return Err("non-standard connection or sink open");
    }
    Ok(())
}

impl Connections {
    pub fn new() -> Connections {
        let mut slots: Vec<Option<Box<Conn>>> = (0..NCONNECTIONS).map(|_| None).collect();
        for (i, d) in ["stdin", "stdout", "stderr"].iter().enumerate() {
            let mut c = Conn::new("terminal", d.as_bytes(), if i == 0 { "r" } else { "w" }, Imp::Std);
            c.set_isopen(true);
            c.set_canread(i == 0);
            c.set_canwrite(i != 0);
            c.id = i + 1;
            let mut b = Box::new(c);
            attach_c(&mut b, None);
            slots[i] = Some(b);
        }
        Connections {
            slots: RefCell::new(slots),
            current_id: Cell::new(3),
            c_methods: Cell::new(None),
            conn_finalizer: Cell::new(None),
            sinks: RefCell::new(Vec::new()),
            error_con: Cell::new(2),
            error_con_pin: RefCell::new(None),
            dirty_outtext_mask: Cell::new(0),
            gz_decompress_pool: std::rc::Rc::new(Cell::new(None)),
        }
    }

    fn gz_pool(&self) -> GzDecompressPool {
        std::rc::Rc::clone(&self.gz_decompress_pool)
    }

    pub fn clear_gz_pool(&self) {
        self.gz_decompress_pool.set(None);
    }
}

/// Drop any cached [`Decompress`] in this isolate's gzip pool so idle
/// zlib-rs inflate state (~47 KiB) is not retained after startup or batch
/// `.rds` reads finish.
pub fn clear_gz_pool(cx: &Cx) {
    if let Some(t) = cx.ext::<Connections>() {
        t.clear_gz_pool();
    }
}

impl Default for Connections {
    fn default() -> Connections {
        Connections::new()
    }
}

fn attach_c(b: &mut Box<Conn>, m: Option<CMethods>) {
    let p: *mut Conn = &mut **b;
    b.c.private = p.cast();
    b.c.id = b.id as *mut std::ffi::c_void;
    if let Some(m) = m {
        b.c.set_methods(&m);
    }
}

pub fn set_conn_finalizer(cx: &Cx, hook: RegisterConnFinalizer) {
    table(cx).conn_finalizer.set(Some(hook));
}

pub fn set_c_methods(cx: &Cx, m: CMethods) {
    let t = table(cx);
    t.c_methods.set(Some(m));
    for b in t.slots.borrow_mut().iter_mut().flatten() {
        b.c.set_methods(&m);
    }
}

fn table(cx: &Cx) -> &Connections {
    cx.ext::<Connections>().expect("robigo: the connection table is not installed (robigo_rt::install)")
}

/// Input iconv state (`R: connections.c:set_iconv, dummy_fgetc`).
struct InConv {
    cd: robigo_rtcore::clib::Iconv,
    inbuf: [u8; 25],
    /// Negative values encode pending BOM checks (`-2`, `-3`, `-21`, `-31`, `-32`).
    inavail: i16,
    outbuf: [u8; 50],
    outpos: usize,
    navail: usize,
    eof_signalled: bool,
    /// True when bytes were appended to `inbuf` before returning `FgetcErr::Need`.
    pending_new: bool,
}

pub struct Conn {
    /// GNU R's state of the connection (`struct Rconn`, the A5 note's
    /// decision C): C reads and writes it through `Rconnection`, so these
    /// fields are the connection's (the accessors below read them).
    pub c: RconnC,
    pub class: &'static str,
    pub description: Vec<u8>,
    /// `c.class` and `c.description` point into these.
    class_c: CString,
    description_c: CString,
    /// `c.buff` points into this (`buff_init`'s buffer).
    buff: Vec<u8>,
    pub id: usize,
    /// `ex_ptr`: the `conn_id` external pointer (strong root for built-in connections).
    ex_ptr: Option<Global>,
    /// Weak reference whose key is `conn_id` (for custom connections so GC can finalize it,
    /// while `getConnection()` can still recover the live `conn_id`).
    ex_ptr_weak: Option<Global>,
    imp: Imp,
    /// `PushBack`'s lines, GNU R's order (the last is the line being read);
    /// `c.push_back` points at `push_back_ptrs`, their addresses, so C
    /// reads `con->PushBack` as GNU R lays it out ([`Conn::sync_push_back`]).
    push_back: Vec<CString>,
    push_back_ptrs: Vec<*mut c_char>,
    inconv: Option<InConv>,
    outconv: Option<robigo_rtcore::clib::Iconv>,
    iconv_err: Option<String>,
    /// What the gzip read an fgetc asked for gave ([`FgetcErr::Need`],
    /// [`drive_need`]): the character, or `R_EOF`, the next fgetc returns.
    ready: Option<c_int>,
    cr_pending: bool,
}

macro_rules! rconn_flags {
    ($($get:ident $set:ident;)*) => {
        $(
            #[inline]
            pub fn $get(&self) -> bool {
                self.c.$get != 0
            }
            #[inline]
            pub fn $set(&mut self, v: bool) {
                self.c.$get = v as c_int;
            }
        )*
    };
}

impl Conn {
    rconn_flags! {
        isopen set_isopen;
        canread set_canread;
        canwrite set_canwrite;
        canseek set_canseek;
        text set_text;
        blocking set_blocking;
        is_gzcon set_is_gzcon;
        incomplete set_incomplete;
    }

    pub fn status(&self) -> i32 {
        self.c.status
    }

    pub fn set_status(&mut self, s: i32) {
        self.c.status = s;
    }

    /// `mode`: at most 4 characters, as GNU R keeps it.
    pub fn mode(&self) -> String {
        self.c.mode()
    }

    pub fn set_mode(&mut self, m: &str) {
        self.c.set_mode(m);
    }

    pub fn encname(&self) -> String {
        self.c.encname()
    }

    pub fn set_encname(&mut self, e: &str) {
        self.c.set_encname(e);
    }

    pub(crate) fn set_description(&mut self, desc: &[u8]) {
        self.description = desc.to_vec();
        let cut = desc.iter().position(|&b| b == 0).unwrap_or(desc.len());
        self.description_c = CString::new(&desc[..cut]).expect("cut at NUL");
        self.c.description = self.description_c.as_ptr().cast_mut();
    }

    /// Point `c.push_back` at the lines and set `c.n_push_back` (the
    /// position is the caller's).
    fn sync_push_back(&mut self) {
        self.push_back_ptrs = self.push_back.iter().map(|l| l.as_ptr().cast_mut()).collect();
        self.c.push_back =
            if self.push_back_ptrs.is_empty() { std::ptr::null_mut() } else { self.push_back_ptrs.as_mut_ptr() };
        self.c.n_push_back = self.push_back.len() as c_int;
    }

    /// The lines C left (`nPushBack` lowered from C, as a package's own
    /// clear would: the lines above it are gone).
    fn push_back_len(&mut self) -> usize {
        let n = self.c.n_push_back.max(0) as usize;
        if n < self.push_back.len() {
            self.push_back.truncate(n);
            self.sync_push_back();
        }
        n
    }

    /// `con_pushback(con, newLine, line)`: `line` up to its first NUL
    /// (`strcpy`), then a newline if `new_line`, on top; read from its
    /// start.
    // R: connections.c:con_pushback
    pub(crate) fn push_back_line(&mut self, line: &[u8], new_line: bool) -> Result<(), String> {
        let n = self.push_back_len();
        if n == c_int::MAX as usize {
            return Err("maximum number of pushback lines exceeded".into());
        }
        let cut = line.iter().position(|&b| b == 0).unwrap_or(line.len());
        let mut l = line[..cut].to_vec();
        if new_line {
            l.push(b'\n');
        }
        self.push_back.push(CString::new(l).expect("cut at the first NUL"));
        self.sync_push_back();
        self.c.pos_push_back = 0;
        Ok(())
    }

    fn clear_push_back(&mut self) {
        self.push_back.clear();
        self.sync_push_back();
    }

    /// The warnings `R_ExpandFileName` gives in this connection's open
    /// (`file_open`'s and `gzfile_open`'s, before they open anything; a
    /// `gzcon`'s when it opens the wrapped connection). The callback has
    /// no `Cx` to give them, so the open's caller gives them first
    /// ([`run_open`]).
    fn open_warnings(&self) -> Vec<String> {
        match &self.imp {
            Imp::File(_) if !self.description.is_empty() => expand_file_name(&self.description).1,
            Imp::Gz(_) | Imp::Bz(_) | Imp::Xz(_) => expand_file_name(&self.description).1,
            Imp::Gzcon(g) if !g.inner.isopen() => g.inner.open_warnings(),
            _ => Vec::new(),
        }
    }
}

enum Imp {
    Std,
    Text(TextConn),
    OutText(OutTextConn),
    Raw(RawConn),
    Fifo(FifoConn),
    Pipe(PipeConn),
    Sock(sock::SockConn),
    ServSock(sock::ServSockConn),
    Url(internet::UrlConn),
    File(FileConn),
    Gz(GzFile),
    Bz(BzFile),
    Xz(XzFile),
    Gzcon(Box<GzconConn>),
    Custom,
}

struct BzFile {
    compress: u32,
    io: Option<BzIo>,
}

enum BzIo {
    Read(bzread::BzRead),
    Write(bzip2::write::BzEncoder<File>),
}

struct XzFile {
    compress: i32,
    alone: bool,
    io: Option<XzIo>,
}

struct XzReader {
    file: File,
    stream: liblzma::stream::Stream,
    buf: [u8; 8192],
    pos: usize,
    len: usize,
    eof: bool,
    done: bool,
    /// Read-ahead decoded output buffer populated by `read_buffered`.
    obuf: Vec<u8>,
    opos: usize,
    oend: usize,
    ahead_warn: Option<&'static str>,
}

impl XzReader {
    // R: connections.c:xzfile_read
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        if out.is_empty() {
            return Ok(GzStep::Done(0));
        }
        let mut given = 0usize;
        let avail = self.oend - self.opos;
        if avail > 0 {
            let take = avail.min(out.len());
            out[..take].copy_from_slice(&self.obuf[self.opos..self.opos + take]);
            self.opos += take;
            given = take;
            if given == out.len() {
                return Ok(GzStep::Done(given));
            }
        }
        if let Some(msg) = self.ahead_warn.take() {
            return Ok(GzStep::Warn(msg, Cont::Ret(given)));
        }
        if self.done {
            return Ok(GzStep::Done(given));
        }
        match self.read_raw_into(&mut out[given..])? {
            GzStep::Done(k) => Ok(GzStep::Done(given + k)),
            GzStep::Warn(msg, Cont::Ret(k)) => Ok(GzStep::Warn(msg, Cont::Ret(given + k))),
            other => Ok(other),
        }
    }

    fn read_raw_into(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        if out.is_empty() || self.done {
            return Ok(GzStep::Done(0));
        }
        let mut given = 0usize;
        loop {
            if self.pos == self.len && !self.eof {
                self.pos = 0;
                self.len = 0;
                while self.len < self.buf.len() {
                    let n = std::io::Read::read(&mut self.file, &mut self.buf[self.len..])?;
                    if n == 0 {
                        self.eof = true;
                        break;
                    }
                    self.len += n;
                }
            }
            let action = if self.eof { liblzma::stream::Action::Finish } else { liblzma::stream::Action::Run };
            let before_in = self.stream.total_in();
            let before_out = self.stream.total_out();
            let res = self.stream.process(&self.buf[self.pos..self.len], &mut out[given..], action);
            let used = (self.stream.total_in() - before_in) as usize;
            let have = (self.stream.total_out() - before_out) as usize;
            self.pos += used;
            given += have;
            match res {
                Ok(liblzma::stream::Status::Ok) => {
                    if given == out.len() {
                        return Ok(GzStep::Done(given));
                    }
                }
                Ok(liblzma::stream::Status::StreamEnd) => {
                    self.done = true;
                    return Ok(GzStep::Done(given));
                }
                Ok(liblzma::stream::Status::MemNeeded) => {
                    // liblzma-rs maps LZMA_BUF_ERROR (10) to Status::MemNeeded
                    return Ok(GzStep::Warn("lzma decoding result 10", Cont::Ret(given)));
                }
                Ok(liblzma::stream::Status::GetCheck) => {
                    return Ok(GzStep::Warn("lzma decoding result 3", Cont::Ret(given)));
                }
                Err(e) => {
                    let msg = match e {
                        liblzma::stream::Error::Mem | liblzma::stream::Error::MemLimit => {
                            "lzma decoder needed more memory"
                        }
                        liblzma::stream::Error::Format => "lzma decoder format error",
                        liblzma::stream::Error::Data => "lzma decoder corrupt data",
                        liblzma::stream::Error::Program => "lzma decoding result 11",
                        _ => "lzma decoder corrupt data",
                    };
                    return Ok(GzStep::Warn(msg, Cont::Ret(given)));
                }
            }
        }
    }

    fn save_short_read(&mut self, bytes: &[u8]) {
        let mut saved = Vec::new();
        if saved.try_reserve_exact(bytes.len()).is_ok() {
            saved.extend_from_slice(bytes);
            self.obuf = saved;
            self.opos = 0;
            self.oend = bytes.len();
        }
    }

    #[inline(never)]
    fn read_buffered(&mut self, need: usize, dst: &mut Vec<u8>, held: &mut Vec<Held>) -> Result<usize, String> {
        const CHUNK: usize = 32 * 1024;
        let avail = self.oend - self.opos;
        if avail >= need {
            let take = if dst.try_reserve(avail).is_ok() {
                avail
            } else if dst.try_reserve(need).is_ok() {
                need
            } else {
                return Err("cannot allocate memory to read from connection".into());
            };
            dst.extend_from_slice(&self.obuf[self.opos..self.opos + take]);
            self.opos += take;
            return Ok(take - need);
        }
        // Check deferred warning and EOF before draining `obuf`, so buffered
        // bytes stay intact for subsequent reads when this call fails short.
        if let Some(msg) = self.ahead_warn.take() {
            held.push(Held::Warn { msg, z: Zerr::Ok, depth: 0, undo: Undo::None });
            return Err("error reading from connection".into());
        }
        if self.done {
            return Err("error reading from connection".into());
        }
        if need > CHUNK {
            let start = dst.len();
            if dst.try_reserve(need).is_err() {
                return Err("cannot allocate memory to read from connection".into());
            }
            if avail > 0 {
                dst.extend_from_slice(&self.obuf[self.opos..self.oend]);
            }
            let rem = need - avail;
            let fill_start = dst.len();
            dst.resize(fill_start + rem, 0);
            let res = self.read_raw_into(&mut dst[fill_start..]);
            match res {
                Ok(GzStep::Done(k)) if k == rem => {
                    self.opos = 0;
                    self.oend = 0;
                    return Ok(0);
                }
                Ok(GzStep::Warn(msg, Cont::Ret(k))) => {
                    held.push(Held::Warn { msg, z: Zerr::Ok, depth: 0, undo: Undo::None });
                    if k == rem {
                        self.opos = 0;
                        self.oend = 0;
                        return Ok(0);
                    }
                    if k > 0 {
                        self.save_short_read(&dst[start..start + avail + k]);
                    }
                    dst.truncate(start);
                    return Err("error reading from connection".into());
                }
                Ok(GzStep::Done(k)) => {
                    if k > 0 {
                        self.save_short_read(&dst[start..start + avail + k]);
                    }
                    dst.truncate(start);
                    return Err("error reading from connection".into());
                }
                _ => {
                    dst.truncate(start);
                    return Err("error reading from connection".into());
                }
            }
        }
        // `need <= CHUNK`: compact any unread bytes to the front of `obuf` and
        // refill `obuf[avail..CHUNK]` so short reads or warnings retain all
        // decoded bytes in `obuf[0..avail + got]`.
        if self.obuf.len() < CHUNK {
            self.obuf.resize(CHUNK, 0);
        }
        if avail > 0 && self.opos > 0 {
            self.obuf.copy_within(self.opos..self.oend, 0);
        }
        self.opos = 0;
        self.oend = avail;
        let mut obuf = std::mem::take(&mut self.obuf);
        let res = self.read_raw_into(&mut obuf[avail..CHUNK]);
        self.obuf = obuf;
        match res {
            Ok(GzStep::Done(got)) => {
                let total = avail + got;
                self.oend = total;
                if total >= need {
                    let take = if dst.try_reserve(total).is_ok() {
                        total
                    } else if dst.try_reserve(need).is_ok() {
                        need
                    } else {
                        return Err("cannot allocate memory to read from connection".into());
                    };
                    dst.extend_from_slice(&self.obuf[..take]);
                    self.opos = take;
                    Ok(take - need)
                } else {
                    Err("error reading from connection".into())
                }
            }
            Ok(GzStep::Warn(msg, Cont::Ret(got))) => {
                let total = avail + got;
                self.oend = total;
                if total >= need {
                    self.ahead_warn = Some(msg);
                    let take = if dst.try_reserve(total).is_ok() {
                        total
                    } else if dst.try_reserve(need).is_ok() {
                        need
                    } else {
                        return Err("cannot allocate memory to read from connection".into());
                    };
                    dst.extend_from_slice(&self.obuf[..take]);
                    self.opos = take;
                    Ok(take - need)
                } else {
                    held.push(Held::Warn { msg, z: Zerr::Ok, depth: 0, undo: Undo::None });
                    Err("error reading from connection".into())
                }
            }
            Ok(GzStep::Warn(msg, _)) => {
                held.push(Held::Warn { msg, z: Zerr::Ok, depth: 0, undo: Undo::None });
                Err("error reading from connection".into())
            }
            _ => Err("error reading from connection".into()),
        }
    }

    fn unread(&mut self, count: usize) {
        if self.opos >= count {
            self.opos -= count;
        }
    }
}

enum XzIo {
    Read(Box<XzReader>),
    Write(liblzma::write::XzEncoder<File>),
}

struct FileConn {
    fp: Option<stdio::Stream<File>>,
    rpos: i64,
    wpos: i64,
    last_was_write: bool,
}

impl FileConn {
    // R: connections.c:file_read
    fn to_read(&mut self) -> Option<&mut stdio::Stream<File>> {
        let fp = self.fp.as_mut()?;
        if self.last_was_write {
            self.wpos = fp.ftello();
            self.last_was_write = false;
            fp.fseeko(self.rpos, stdio::Whence::Set);
        }
        Some(fp)
    }

    // R: connections.c:file_write
    fn to_write(&mut self) -> Option<&mut stdio::Stream<File>> {
        let fp = self.fp.as_mut()?;
        if !self.last_was_write {
            self.rpos = fp.ftello();
            self.last_was_write = true;
            fp.fseeko(self.wpos, stdio::Whence::Set);
        }
        Some(fp)
    }
}

pub(crate) struct TextConn {
    pub(crate) data: Vec<u8>,
    pub(crate) cur: usize,
}

pub(crate) struct OutTextConn {
    /// Live `STRSXP` holding all lines synced so far (often growable so
    /// `sync_outtext_slot` can append in place when unshared).
    pub(crate) data: Option<Global>,
    /// Complete lines (terminated by `\n`) buffered since the last sync to `data`.
    pub(crate) pending: Vec<Vec<u8>>,
    pub(crate) lastline: Vec<u8>,
    pub(crate) env: Option<Global>,
    pub(crate) sym: Option<Global>,
    pub(crate) dirty: bool,
}

pub(crate) struct RawConn {
    pub(crate) data: Vec<u8>,
    pub(crate) pos: usize,
}

struct FifoConn {
    file: Option<File>,
}

struct PipeConn {
    child: Option<std::process::Child>,
    stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
    stdin: Option<std::io::BufWriter<std::process::ChildStdin>>,
}

struct GzFile {
    compress: u32,
    io: Option<GzIo>,
}

enum GzIo {
    Read(GzReader<File>),
    Write(GzWriter<File>),
}

struct GzconConn {
    inner: Box<Conn>,
    level: u32,
    allow: bool,
    io: Option<GzconIo>,
    held: Vec<Held>,
    /// The error GNU R raises in the open (`gzcon_check_header`'s "error
    /// reading from the connection"), for the caller to raise after what
    /// the read held ([`finish_open`]).
    open_err: Option<String>,
}

impl GzconConn {
    /// `f` on the reader, the wrapped connection lent to it for the call:
    /// the pointer it reads through ([`ConnReader::con`]) is made from the
    /// `Box` here and cleared before anything uses the `Box` again.
    fn reading<T>(&mut self, f: impl FnOnce(&mut GzReader<ConnReader>) -> T) -> Option<T> {
        let GzconConn { inner, io, .. } = self;
        let Some(GzconIo::Read(r)) = io else { return None };
        r.src.con = &mut **inner;
        let v = f(r);
        r.src.con = std::ptr::null_mut();
        Some(v)
    }

    fn writing<T>(&mut self, f: impl FnOnce(&mut GzWriter<ConnWriter>) -> T) -> Option<T> {
        let GzconConn { inner, io, .. } = self;
        let Some(GzconIo::Write(w)) = io else { return None };
        w.dst.0 = &mut **inner;
        let v = f(w);
        w.dst.0 = std::ptr::null_mut();
        Some(v)
    }
}

enum GzconIo {
    Read(GzReader<ConnReader>),
    Write(GzWriter<ConnWriter>),
}

struct ConnReader {
    /// The wrapped connection, lent for a call of the reader
    /// ([`GzconConn::reading`]); null between calls.
    con: *mut Conn,
    held: Vec<Held>,
}
struct ConnWriter(*mut Conn);

impl GzSrc for ConnReader {
    /// `icon->read(buf, 1, buf.len(), icon)`: one read, its C count (a
    /// damaged gzfile's [`GZ_NEG`] as it is).
    fn src_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        assert!(!self.con.is_null(), "robigo: a gzcon's reader used without its connection");
        // SAFETY: `con` was made from the `&mut Box<Conn>` of the gzcon that
        // owns this reader, for this call of the reader only, and nothing
        // uses that `Box` (or another pointer to the connection) until the
        // call returns and clears it ([`GzconConn::reading`]): the reference
        // is the only access to the connection while it lives.
        #[allow(unsafe_code)]
        let c = unsafe { &mut *self.con };
        conn_read_held(c, buf, 1, &mut self.held)
    }

    fn held(&mut self) -> Option<&mut Vec<Held>> {
        Some(&mut self.held)
    }
}

impl Write for ConnWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        assert!(!self.0.is_null(), "robigo: a gzcon's writer used without its connection");
        // SAFETY: as for `ConnReader::src_read` ([`GzconConn::writing`]).
        #[allow(unsafe_code)]
        let c = unsafe { &mut *self.0 };
        // gzcon_write's one `icon->write` per block: a short count is the
        // write error, not a request to write the rest (a file's short count
        // is a flush that failed and dropped the buffer)
        let n = match conn_write(c, buf, false)? {
            WriteRes::Done(n) | WriteRes::Interrupted(n) => n,
        };
        if n < buf.len() {
            return Err(std::io::Error::other("write error on 'gzcon' connection"));
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Conn {
    /// Whether reading the connection may warn, print, or wait on an
    /// interruptible stream: its reads are made outside the connection table's
    /// borrow.
    pub(crate) fn needs_cx_read(&self) -> bool {
        self.inconv.is_some()
            || matches!(
                self.imp,
                Imp::Std
                    | Imp::Gz(_)
                    | Imp::Bz(_)
                    | Imp::Xz(_)
                    | Imp::Gzcon(_)
                    | Imp::Sock(_)
                    | Imp::Url(_)
                    | Imp::Custom
            )
    }

    pub(crate) fn is_custom(&self) -> bool {
        matches!(self.imp, Imp::Custom)
    }

    pub fn class_bytes(&self) -> &[u8] {
        self.class_c.as_bytes()
    }

    fn take_held(&mut self) -> Vec<Held> {
        let Imp::Gzcon(g) = &mut self.imp else { return Vec::new() };
        let mut held = std::mem::take(&mut g.held);
        if let Some(GzconIo::Read(r)) = &mut g.io {
            held.append(&mut r.src.held);
        }
        held
    }

    fn take_open_err(&mut self) -> Option<String> {
        let Imp::Gzcon(g) = &mut self.imp else { return None };
        g.open_err.take()
    }

    fn gz_z_err(&self, depth: u8) -> Option<Zerr> {
        match &self.imp {
            Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) if depth == 0 => Some(r.z_err()),
            Imp::Gzcon(g) if depth > 0 => g.inner.gz_z_err(depth - 1),
            Imp::Gzcon(g) => match &g.io {
                Some(GzconIo::Read(r)) => Some(r.z_err()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Set the state of the gzip reader `depth` connections down: as GNU
    /// R's was when a warning of the read left it ([`raise_held`]); `fill`:
    /// the read was a buffer fill, whose bytes GNU R had not stored.
    fn gz_restore(&mut self, depth: u8, z: Zerr, undo: Undo) {
        if depth > 0 {
            if let Imp::Gzcon(g) = &mut self.imp {
                g.inner.gz_restore(depth - 1, z, if undo == Undo::Fill { Undo::Fill } else { Undo::None });
                // the gzcon that read the warning's connection
                if depth == 1
                    && let Some(GzconIo::Read(r)) = &mut g.io
                {
                    r.undo(undo);
                }
            }
            return;
        }
        if undo == Undo::Fill {
            self.c.buff_pos = self.c.buff_stored_len;
        }
        match &mut self.imp {
            Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => r.set_z_err(z),
            Imp::Gzcon(g) => {
                if let Some(GzconIo::Read(r)) = &mut g.io {
                    r.set_z_err(z);
                }
            }
            _ => {}
        }
    }

    // R: connections.c:init_con
    fn new(class: &'static str, description: &[u8], mode: &str, imp: Imp) -> Conn {
        let class_c = CString::new(class).expect("a class name has no NUL");
        let description_c =
            CString::new(description.iter().copied().filter(|&b| b != 0).collect::<Vec<u8>>()).expect("NULs removed");
        let mut c = Conn {
            c: RconnC::new(mode),
            class,
            description: description.to_vec(),
            class_c,
            description_c,
            buff: Vec::new(),
            id: 0,
            ex_ptr: None,
            ex_ptr_weak: None,
            imp,
            push_back: Vec::new(),
            push_back_ptrs: Vec::new(),
            inconv: None,
            outconv: None,
            iconv_err: None,
            ready: None,
            cr_pending: false,
        };
        c.c.class = c.class_c.as_ptr().cast_mut();
        c.c.description = c.description_c.as_ptr().cast_mut();
        c
    }
}

type OpenResult = Result<(), String>;

pub(crate) const R_PATH_MAX: usize = 4096;

/// `R_ExpandFileName_unix(s)` (when readline's expansion left a tilde): a leading `~` or `~user` (up to the first
/// `/`) is that home directory: `HOME` for `~` (the password entry when it
/// is unset or empty), the password entry for `~user`. A name with no such
/// directory is left as it is, and so is one whose expansion would not fit
/// in `R_PATH_MAX`, with the text of GNU R's warning.
// R: sys-unix.c:R_ExpandFileName_unix
pub fn expand_file_name_unix(s: &[u8]) -> (Vec<u8>, Option<String>) {
    if s.first() != Some(&b'~') {
        return (s.to_vec(), None);
    }
    let slash = s[1..].iter().position(|&c| c == b'/').map(|k| k + 1);
    let user = &s[1..slash.unwrap_or(s.len())];
    let home: Option<Vec<u8>> = if user.is_empty() {
        // follow readline (and not libedit) in preferring HOME
        match robigo_inputs::var_os("HOME") {
            Some(h) if !h.is_empty() => Some(robigo_rtcore::clib::os_bytes(h.as_os_str()).to_vec()),
            _ => robigo_rtcore::clib::passwd_home(None),
        }
    } else {
        robigo_rtcore::clib::passwd_home(Some(user))
    };
    let Some(home) = home else { return (s.to_vec(), None) };
    match slash {
        // ~name
        None => (home, None),
        // ~name/path: "%s/%s" of the home and what follows the slash
        Some(k) => {
            let mut v = home;
            v.push(b'/');
            v.extend_from_slice(&s[k + 1..]);
            if v.len() >= R_PATH_MAX {
                let msg =
                    format!("expanded path length {} would be too long for\n{}\n", v.len(), String::from_utf8_lossy(s));
                return (s.to_vec(), Some(msg));
            }
            (v, None)
        }
    }
}

/// readline's `tilde_expand_word(s)`: `~` and `~/...` take `HOME`, even
/// empty (the password entry of the process's user when it is unset, and
/// nothing when that has none either); `~user` and `~user/...` the user's
/// password entry, or stay as they are.
// R: readline's tilde.c:tilde_expand_word (no hooks: R sets none)
fn tilde_expand_word(s: &[u8]) -> Vec<u8> {
    if s.first() != Some(&b'~') {
        return s.to_vec();
    }
    // isolate_tilde_prefix: what follows the tilde, up to a slash
    let user_len = s[1..].iter().position(|&c| c == b'/').map_or(s.len(), |k| k + 1);
    let home = if user_len == 1 {
        match robigo_inputs::var_os("HOME") {
            Some(h) => Some(robigo_rtcore::clib::os_bytes(h.as_os_str()).to_vec()),
            None => robigo_rtcore::clib::passwd_home(None),
        }
        .unwrap_or_default()
    } else {
        match robigo_rtcore::clib::passwd_home(Some(&s[1..user_len])) {
            Some(h) => h,
            None => return s.to_vec(),
        }
    };
    // glue_prefix_and_suffix(home, s, user_len)
    [&home[..], &s[user_len..]].concat()
}

// R: sys-std.c:R_ExpandFileName_readline
fn expand_file_name_readline(s: &[u8]) -> (Vec<u8>, Option<String>) {
    let mut v = tilde_expand_word(s);
    if v.len() >= R_PATH_MAX {
        let msg = format!("expanded path length {} would be too long for\n{}\n", v.len(), String::from_utf8_lossy(s));
        v.truncate(R_PATH_MAX - 1);
        return (v, Some(msg));
    }
    (v, None)
}

/// `R_ExpandFileName(s)`: readline's expansion (GNU R's `UsingReadline`
/// is TRUE unless `--no-readline`, which robigo-rt does not take: so in
/// Rscript and `R -f` too), unless what it gives still starts with `~` or
/// `~/`, then [`expand_file_name_unix`]'s.
// R: sys-unix.c:R_ExpandFileName
pub fn expand_file_name(s: &[u8]) -> (Vec<u8>, Vec<String>) {
    let (c, w) = expand_file_name_readline(s);
    let mut ws: Vec<String> = w.into_iter().collect();
    if c.first() != Some(&b'~') || (c.len() > 1 && c[1] != b'/') {
        return (c, ws);
    }
    let (u, w2) = expand_file_name_unix(s);
    ws.extend(w2);
    (u, ws)
}

pub fn r_expand_file_name(cx: &mut robigo_rtcore::Cx, name: &[u8]) -> robigo_rtcore::RResult<Vec<u8>> {
    let (v, ws) = expand_file_name(name);
    for w in ws {
        cx.warning(&w)?;
    }
    Ok(v)
}

fn path_of(name: &[u8]) -> std::path::PathBuf {
    robigo_rtcore::clib::path_from_bytes(name).into_owned()
}

pub fn strerror(e: &std::io::Error) -> String {
    robigo_rtcore::clib::strerror(e)
}

fn errno_text(errno: i32) -> String {
    strerror(&std::io::Error::from_raw_os_error(errno))
}

fn is_dir(name: &[u8]) -> bool {
    robigo_inputs::is_dir(path_of(name))
}

// glibc: libio/fileops.c:_IO_new_file_fopen
fn fopen(name: &[u8], mode: &str) -> std::io::Result<stdio::Stream<File>> {
    stdio::Stream::open(open_file(name, mode)?, mode)
}

fn open_file(name: &[u8], mode: &str) -> std::io::Result<File> {
    let m = mode.as_bytes();
    let plus = m.get(1) == Some(&b'+') || m.get(2) == Some(&b'+');
    let mut o = std::fs::OpenOptions::new();
    match m.first() {
        Some(b'w') => {
            o.write(true).create(true).truncate(true).read(plus);
        }
        Some(b'a') => {
            o.append(true).create(true).read(plus);
        }
        _ => {
            o.read(true).write(plus);
        }
    }
    let reads = !matches!(m.first(), Some(b'w' | b'a')) || plus;
    robigo_inputs::open_with(&o, path_of(name), reads)
}

// R: connections.c:file_open
fn file_open(c: &mut Conn, temp_dir: Option<&[u8]>) -> OpenResult {
    let temp = c.description.is_empty();
    let (name, mut fp) = if temp {
        // R: connections.c:828-830: R_tmpnam("Rf", R_TempDir); create atomically
        // with O_CREAT|O_EXCL in the session's private temp directory and retain
        // the open handle.
        if c.mode().is_empty() {
            c.set_mode("w+");
        }
        let dir = match temp_dir {
            Some(d) => path_of(d).to_path_buf(),
            None => robigo_inputs::temp_dir(),
        };
        let why = robigo_inputs::Why::blocks("file(\"\"): an anonymous file's name");
        let pid = robigo_inputs::pid(why);
        let mode = c.mode();
        let mut opened = None;
        for _ in 0..1000 {
            let r = robigo_rtcore::clib::rand(why) as u32;
            let cand = dir.join(format!("Rf{pid:x}{r:06x}"));
            match robigo_inputs::open_with(
                std::fs::OpenOptions::new().create_new(true).read(true).write(true),
                &cand,
                false,
            ) {
                Ok(file) => {
                    let _ = robigo_inputs::remove_file(&cand);
                    let name = cand.into_os_string().into_encoded_bytes();
                    let fp = match stdio::Stream::open(file, &mode) {
                        Ok(f) => f,
                        Err(e) => {
                            let shown = String::from_utf8_lossy(&name);
                            return Err(format!("cannot open file '{shown}': {}", strerror(&e)));
                        }
                    };
                    opened = Some((name, fp));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    let shown = cand.to_string_lossy();
                    return Err(format!("cannot open file '{shown}': {}", strerror(&e)));
                }
            }
        }
        c.c.canseek = 1;
        c.c.save = crate::rconn::NO_SAVE;
        match opened {
            Some(pair) => pair,
            None => return Err("cannot open temporary file".into()),
        }
    } else {
        let name = expand_file_name(&c.description).0;
        if name == b"stdin" {
            return Err("robigo: 'file(\"stdin\")' is not implemented yet".into());
        }
        let shown = String::from_utf8_lossy(&name).into_owned();
        let fp = match fopen(&name, &c.mode()) {
            Ok(f) => f,
            Err(e) => return Err(format!("cannot open file '{shown}': {}", strerror(&e))),
        };
        (name, fp)
    };
    let shown = String::from_utf8_lossy(&name).into_owned();
    // isDir: fstat's S_ISDIR
    if stdio::SysFile::stat(fp.fd()).is_ok_and(|m| m.is_dir) {
        return Err(format!("cannot open file '{shown}': it is a directory"));
    }
    let mode = c.mode();
    let m = mode.as_bytes();
    let mlen = m.len();
    c.set_isopen(true);
    c.set_canwrite(m[0] == b'w' || m[0] == b'a');
    c.set_canread(!c.canwrite());
    if mlen >= 2 && m[1] == b'+' {
        c.set_canread(true);
        c.set_canwrite(true);
    }
    c.set_text(!(mlen >= 2 && m[mlen - 1] == b'b'));
    if c.canread() && c.text() && stdio::SysFile::stat(fp.fd()).is_ok_and(|m| m.is_reg) {
        buff_init(c);
    }
    let wpos = if c.canwrite() { fp.ftello() } else { 0 };
    let canread = c.canread();
    if let Imp::File(f) = &mut c.imp {
        f.fp = Some(fp);
        f.rpos = 0;
        f.wpos = wpos;
        f.last_was_write = !canread;
    }
    Ok(())
}

/// `set_iconv(con)`: set up input/output iconv converters on a text connection
/// (`R: connections.c:set_iconv`).
// R: connections.c:set_iconv
#[cold]
#[inline(never)]
fn set_iconv(c: &mut Conn, utf8locale: bool) {
    c.inconv = None;
    c.outconv = None;
    c.iconv_err = None;
    let enc = c.encname();
    if !c.text() || enc.is_empty() || enc == "native.enc" {
        c.c.utf8out = 0;
        return;
    }
    if c.canread() {
        let use_utf8 = !utf8locale && c.c.utf8out != 0;
        let to = if use_utf8 { "UTF-8" } else { "" };
        let from = if enc == "UTF-8-BOM" { "UTF-8" } else { enc.as_str() };
        match robigo_rtcore::clib::Iconv::open(to.as_bytes(), from.as_bytes(), utf8locale) {
            Ok(mut cd) => {
                let mut outbuf = [0u8; 50];
                let (_, written, _) = cd.iconv(None, &mut outbuf);
                let inavail = match enc.as_str() {
                    "UCS-2LE" | "UTF-16LE" => -2,
                    "UTF-8-BOM" => -3,
                    _ => 0,
                };
                c.inconv = Some(InConv {
                    cd,
                    inbuf: [0; 25],
                    inavail,
                    outbuf,
                    outpos: 0,
                    navail: written,
                    eof_signalled: false,
                    pending_new: false,
                });
            }
            Err(_) => {
                c.iconv_err = Some(format!("unsupported conversion from '{enc}' to '{to}'"));
                return;
            }
        }
    }
    if c.canwrite() {
        match robigo_rtcore::clib::Iconv::open(enc.as_bytes(), b"", utf8locale) {
            Ok(mut cd) => {
                let mut init = [0u8; 25];
                let _ = cd.iconv(None, &mut init);
                c.outconv = Some(cd);
            }
            Err(_) => {
                c.iconv_err = Some(format!("unsupported conversion from '{enc}' to ''"));
            }
        }
    }
}

/// What `comp_type_from_file` finds from a file's first ten bytes: 0 not
/// compressed (or unreadable), 1 gzip, 2 bzip2, 3 xz, 4 zstd, 5 lzma
/// (xz's subtype 1), 6 lzop (an error to the caller, as
/// `comp_type_from_memory` raises).
// R: connections.c:comp_type_from_file, with_zlib = FALSE
fn comp_type_from_file(name: &[u8]) -> u8 {
    let mut buf = [0u8; 10];
    let Ok(mut f) = robigo_inputs::open(path_of(name)) else { return 0 };
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    match compress::detect_compression(&buf[..n], false) {
        Some((2, _)) => 1,
        Some((3, _)) => 2,
        Some((4, 0)) => 3,
        Some((4, _)) => 5,
        Some((6, _)) => 4,
        Some((-1, _)) => 6,
        _ => 0,
    }
}

const LZOP_UNSUPPORTED: &str = "this is a lzop-compressed file which this build of R does not support";

// R: connections.c:gzfile_open
fn gzfile_open(c: &mut Conn, gz_pool: Option<&GzDecompressPool>) -> OpenResult {
    let name = expand_file_name(&c.description).0;
    let shown = String::from_utf8_lossy(&name).into_owned();
    if is_dir(&name) {
        return Err(format!("cannot open file '{shown}': it is a directory"));
    }
    let mode = c.mode();
    let write = mode.contains('w') || mode.starts_with('a');
    let Imp::Gz(g) = &mut c.imp else { unreachable!() };
    let io = if write {
        let f = if mode.starts_with('a') { open_file(&name, "ab") } else { open_file(&name, "wb") };
        match f {
            Ok(f) => GzIo::Write(GzWriter::new(f, g.compress)),
            Err(e) => return Err(format!("cannot open compressed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    } else {
        match robigo_inputs::open(path_of(&name)) {
            Ok(f) => GzIo::Read(GzReader::new_pooled(f, GzKind::File, true, gz_pool.cloned())),
            Err(e) => return Err(format!("cannot open compressed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    };
    g.io = Some(io);
    c.set_isopen(true);
    c.set_canwrite(mode.starts_with('w') || mode.starts_with('a'));
    c.set_canread(!c.canwrite());
    c.set_text(!mode.contains('b'));
    // set_buffer
    if c.canread() && c.text() {
        buff_init(c);
    }
    Ok(())
}

// R: connections.c:bzfile_open
fn bzfile_open(c: &mut Conn) -> OpenResult {
    let name = expand_file_name(&c.description).0;
    let shown = String::from_utf8_lossy(&name).into_owned();
    let mode = c.mode();
    let write = mode.starts_with('w') || mode.starts_with('a');
    let Imp::Bz(b) = &mut c.imp else { unreachable!() };
    let io = if write {
        let f = if mode.starts_with('a') { open_file(&name, "ab") } else { open_file(&name, "wb") };
        match f {
            // BZ2_bzWriteOpen refuses a block size of 0 (file()'s compress)
            Ok(_) if b.compress == 0 => {
                return Err(format!("initializing bzip2 compression for file '{shown}' failed"));
            }
            Ok(f) => BzIo::Write(bzip2::write::BzEncoder::new(f, bzip2::Compression::new(b.compress.clamp(1, 9)))),
            Err(e) => return Err(format!("cannot open bzip2-ed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    } else {
        match robigo_inputs::open(path_of(&name)) {
            #[allow(clippy::disallowed_methods)] // inputs: checks if just-opened file is a directory
            Ok(f) if f.metadata().is_ok_and(|m| m.is_dir()) => {
                return Err(format!("cannot open file '{shown}': it is a directory"));
            }
            Ok(f) => BzIo::Read(bzread::BzRead::open(f)),
            Err(e) => return Err(format!("cannot open bzip2-ed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    };
    b.io = Some(io);
    c.set_isopen(true);
    c.set_canwrite(write);
    c.set_canread(!c.canwrite());
    c.set_text(!mode.contains('b'));
    if c.canread() && c.text() {
        buff_init(c);
    }
    Ok(())
}

// R: connections.c:xzfile_open
fn xzfile_open(c: &mut Conn) -> OpenResult {
    let name = expand_file_name(&c.description).0;
    let shown = String::from_utf8_lossy(&name).into_owned();
    let mode = c.mode();
    let write = mode.starts_with('w') || mode.starts_with('a');
    let Imp::Xz(x) = &mut c.imp else { unreachable!() };
    let io = if write {
        let f = if mode.starts_with('a') { open_file(&name, "ab") } else { open_file(&name, "wb") };
        match f {
            Ok(f) => {
                let mut preset = x.compress.unsigned_abs().min(9);
                if x.compress < 0 {
                    preset |= liblzma::stream::PRESET_EXTREME;
                }
                // R: connections.c:2233 uses LZMA_CHECK_CRC32
                let stream = liblzma::stream::Stream::new_easy_encoder(preset, liblzma::stream::Check::Crc32)
                    .map_err(|e| format!("cannot initialize xz encoder: {e}"))?;
                XzIo::Write(liblzma::write::XzEncoder::new_stream(f, stream))
            }
            Err(e) => return Err(format!("cannot open compressed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    } else {
        match robigo_inputs::open(path_of(&name)) {
            #[allow(clippy::disallowed_methods)] // inputs: checks if just-opened file is a directory
            Ok(f) if f.metadata().is_ok_and(|m| m.is_dir()) => {
                return Err(format!("cannot open file '{shown}': it is a directory"));
            }
            Ok(f) => {
                // R: connections.c:2213-2218
                let stream = if x.alone {
                    liblzma::stream::Stream::new_lzma_decoder(536_870_912)
                } else {
                    liblzma::stream::Stream::new_stream_decoder(536_870_912, liblzma::stream::CONCATENATED)
                }
                .map_err(|e| format!("cannot initialize xz decoder: {e}"))?;
                XzIo::Read(Box::new(XzReader {
                    file: f,
                    stream,
                    buf: [0u8; 8192],
                    pos: 0,
                    len: 0,
                    eof: false,
                    done: false,
                    obuf: Vec::new(),
                    opos: 0,
                    oend: 0,
                    ahead_warn: None,
                }))
            }
            Err(e) => return Err(format!("cannot open compressed file '{shown}', probable reason '{}'", strerror(&e))),
        }
    };
    x.io = Some(io);
    c.set_isopen(true);
    c.set_canwrite(write);
    c.set_canread(!c.canwrite());
    c.set_text(!mode.contains('b'));
    if c.canread() && c.text() {
        buff_init(c);
    }
    Ok(())
}

// R: connections.c:gzcon_open
fn gzcon_open(
    c: &mut Conn,
    allow_intr: bool,
    temp_dir: Option<&[u8]>,
    utf8locale: bool,
    gz_pool: Option<&GzDecompressPool>,
) -> Result<(), (String, bool)> {
    let Imp::Gzcon(g) = &mut c.imp else { unreachable!() };
    if !g.inner.isopen() {
        open_conn(&mut g.inner, allow_intr, temp_dir, utf8locale, gz_pool).map_err(|m| (m, false))?;
    }
    // (c.c's fields: the gzcon's private part stays borrowed)
    c.c.isopen = 1;
    c.c.canwrite = g.inner.c.canwrite;
    c.c.canread = (c.c.canwrite == 0) as c_int;
    if c.c.canread != 0 {
        let r = GzReader::new_pooled(
            ConnReader { con: std::ptr::null_mut(), held: Vec::new() },
            GzKind::Con,
            g.allow,
            gz_pool.cloned(),
        );
        g.io = Some(GzconIo::Read(r));
        let h = g.reading(|r| r.check_header()).expect("a reader");
        // what the read of the header held stays when the reader goes; a
        // warning of it that leaves leaves the open before inflateInit2
        g.held = g.reading(|r| std::mem::take(&mut r.src.held)).expect("a reader");
        for e in &mut g.held {
            e.undo_at_gzcon(Undo::GzconOpen);
        }
        let (fail, drop_io) = match h {
            // gzcon_check_header's error("error reading from the
            // connection"), raised by the caller after what was held: the
            // open stops before inflateInit2
            Err(e) => {
                g.open_err = Some(strerror(&e));
                g.reading(|r| r.inflate_init = false);
                return Err((String::new(), false));
            }
            // R: connections.c:gzcon_open leaves transparent reader intact so
            // subsequent reads still see the plain stream if the conn stays open.
            Ok(Header::Transparent) if !g.allow => ("file stream does not have gzip magic number", false),
            Ok(Header::Bad) => ("file stream does not have valid gzip header", true),
            Ok(_) => return Ok(()),
        };
        if drop_io {
            g.io = None;
        }
        return Err((fail.into(), true));
    }
    let w = GzWriter::without_header(ConnWriter(std::ptr::null_mut()), g.level);
    g.io = Some(GzconIo::Write(w));
    let head = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, OS_CODE];
    g.writing(|w| w.dst.write(&head));
    Ok(())
}

/// `con->open(con)`: false with the warning GNU R gives.
fn open_conn(
    c: &mut Conn,
    allow_intr: bool,
    temp_dir: Option<&[u8]>,
    utf8locale: bool,
    gz_pool: Option<&GzDecompressPool>,
) -> OpenResult {
    // R: connections.c:file_open/gzfile_open/text_open/etc.: reset con->save on open (#1094).
    c.c.save = crate::rconn::NO_SAVE;
    let r = match c.imp {
        Imp::Std => Ok(()),
        // text_open: nothing saved
        Imp::Text(_) => return Ok(()),
        Imp::OutText(_) => return Ok(()),
        Imp::Raw(_) => return Ok(()),
        Imp::File(_) => file_open(c, temp_dir),
        Imp::Fifo(_) => fifo_open(c),
        Imp::Pipe(_) => pipe_open(c),
        Imp::Sock(_) => sock::sock_open(c, allow_intr),
        Imp::ServSock(_) => return Ok(()),
        Imp::Url(_) => internet::url_open(c, allow_intr),
        Imp::Gz(_) => gzfile_open(c, gz_pool),
        Imp::Bz(_) => bzfile_open(c),
        Imp::Xz(_) => xzfile_open(c),
        Imp::Gzcon(_) => match gzcon_open(c, allow_intr, temp_dir, utf8locale, gz_pool) {
            Ok(()) => return Ok(()),
            Err((m, _)) => Err(m),
        },
        Imp::Custom => Err("robigo: custom connection open must run via Cx".to_owned()),
    };
    if r.is_ok() {
        set_iconv(c, utf8locale);
    }
    r
}

fn close_conn(c: &mut Conn) -> Option<String> {
    let mut err = None;
    c.inconv = None;
    c.outconv = None;
    c.iconv_err = None;
    buff_free(c);
    match &mut c.imp {
        Imp::Std | Imp::Text(_) | Imp::OutText(_) | Imp::Raw(_) | Imp::Custom => {}
        Imp::Fifo(f) => {
            f.file = None;
            c.set_status(0);
        }
        Imp::Pipe(p) => {
            if let Some(mut stdin) = p.stdin.take() {
                let _ = stdin.flush();
            }
            p.stdout = None;
            let status = match p.child.take() {
                Some(mut ch) => match ch.wait() {
                    Ok(s) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::ExitStatusExt;
                            s.into_raw()
                        }
                        #[cfg(not(unix))]
                        {
                            s.code().unwrap_or(-1)
                        }
                    }
                    Err(_) => -1,
                },
                None => 0,
            };
            c.set_status(status);
        }
        Imp::Sock(s) => {
            s.close();
        }
        Imp::ServSock(s) => {
            s.fd = None;
        }
        Imp::Url(u) => {
            u.close();
        }
        Imp::File(f) => {
            // (c.c's fields: the file's private part stays borrowed)
            // con->status = fclose(this->fp): the buffered output written,
            // then the descriptor closed; checkClose's warning when either
            // failed, with errno (cleared first) as the failure left it
            // R: connections.c:file_close, checkClose
            if c.c.isopen != 0
                && let Some(mut fp) = f.fp.take()
            {
                fp.clear_errno();
                c.c.status = fp.fclose();
                if c.c.status < 0 {
                    err = Some(match robigo_rtcore::clib::errno() {
                        0 => "Problem closing connection".to_string(),
                        e => format!("Problem closing connection:  {}", errno_text(e)),
                    });
                }
            }
        }
        Imp::Gz(g) => {
            if let Some(GzIo::Write(w)) = g.io.take()
                && let Err(e) = w.finish()
            {
                err = Some(format!("Problem closing connection:  {}", strerror(&e)));
            }
        }
        Imp::Bz(b) => {
            if let Some(BzIo::Write(w)) = b.io.take()
                && let Err(e) = w.finish()
            {
                err = Some(format!("Problem closing connection:  {}", strerror(&e)));
            }
        }
        Imp::Xz(x) => {
            if let Some(XzIo::Write(w)) = x.io.take()
                && let Err(e) = w.finish()
            {
                err = Some(format!("Problem closing connection:  {}", strerror(&e)));
            }
        }
        Imp::Gzcon(g) => {
            if let Some(GzconIo::Write(mut w)) = g.io.take()
                && {
                    w.dst.0 = &mut *g.inner;
                    w.finish().is_err()
                }
            {
                err = Some("Problem closing connection:  writing error whilst flushing 'gzcon' connection".into());
            }
            g.io = None;
            if g.inner.isopen() {
                close_conn(&mut g.inner);
                g.inner.set_isopen(false);
            }
        }
    }
    c.set_isopen(false);
    err
}

/// What a gzip stream's read warned or printed where no R code may run
/// (the reader unserialize streams from, a gzcon's read of the connection
/// it wraps): the read ran on, and the caller gives these after it, in
/// order ([`raise_held`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// `warning(msg)`; `z`: the state of the reader `depth` connections
    /// down when GNU R warned, which it is left in if the warning leaves
    /// ([`Conn::gz_restore`]), with what else GNU R's longjmp leaves
    /// (`undo`).
    Warn {
        msg: &'static str,
        z: Zerr,
        depth: u8,
        undo: Undo,
    },
    WarnOwned(String),
    Print(String),
    /// A libcurl streaming error on a wrapped URL connection: warn first, then
    /// close the inner URL connection.
    UrlError(String),
    Interrupted,
}

impl Held {
    fn undo_at_gzcon(&mut self, u: Undo) {
        if let Held::Warn { undo, .. } = self
            && *undo == Undo::None
        {
            *undo = u;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Undo {
    None,
    Fill,
    GzconInput,
    GzconEnd,
    GzconOpen,
}

fn conn_read_raw(c: &mut Conn, buf: &mut [u8], allow_intr: bool) -> std::io::Result<GzStep> {
    let canread = c.canread();
    match &mut c.imp {
        Imp::Std => Err(std::io::Error::other("robigo: reading the standard connections is not implemented yet")),
        // null_read
        Imp::Text(_) | Imp::OutText(_) => Err(std::io::Error::other("'read' not enabled for this connection")),
        Imp::Raw(r) => {
            if !canread {
                return Err(std::io::Error::other("'read' not enabled for this connection"));
            }
            let avail = r.data.len().saturating_sub(r.pos);
            let used = buf.len().min(avail);
            buf[..used].copy_from_slice(&r.data[r.pos..r.pos + used]);
            r.pos += used;
            Ok(GzStep::Done(used))
        }
        Imp::Fifo(f) => {
            let Some(file) = f.file.as_mut() else {
                return Err(std::io::Error::other("connection is not open"));
            };
            match file.read(buf) {
                Ok(n) => Ok(GzStep::Done(n)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(GzStep::Done(0)),
                Err(e) => Err(e),
            }
        }
        Imp::Pipe(p) => {
            let Some(stdout) = p.stdout.as_mut() else {
                return Err(std::io::Error::other("cannot read from this connection"));
            };
            // Loop like fread(3) so blocking binary reads don't return short
            // when the child writes in bursts.
            let mut total = 0;
            while total < buf.len() {
                match stdout.read(&mut buf[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return if total > 0 { Ok(GzStep::Done(total)) } else { Err(e) },
                }
            }
            Ok(GzStep::Done(total))
        }
        Imp::Sock(s) => {
            let blocking = c.c.blocking != 0;
            match s.read_bytes(buf, blocking, allow_intr) {
                sock::SockRead::Done(n, inc) => {
                    c.c.incomplete = i32::from(inc);
                    Ok(GzStep::Done(n))
                }
                sock::SockRead::Interrupted(n) => Ok(GzStep::Interrupted(n)),
            }
        }
        Imp::ServSock(_) => Err(std::io::Error::other("'read' not enabled for this connection")),
        Imp::Url(u) => match u.read_bytes(buf, allow_intr) {
            Ok(n) => Ok(GzStep::Done(n)),
            Err(internet::UrlFetchErr::Interrupted(n)) => Ok(GzStep::Interrupted(n)),
            Err(internet::UrlFetchErr::Transfer(msg)) => Ok(GzStep::UrlError(msg)),
        },
        // R: connections.c:file_read
        Imp::File(f) => {
            let fp = f.to_read().ok_or_else(|| std::io::Error::other("not open"))?;
            let res = fp.fread(buf);
            if res != buf.len() && fp.feof() {
                // see file_fgetc_internal
                fp.clearerr();
            }
            Ok(GzStep::Done(res))
        }
        // R: connections.c:gzfile_read (len is unsigned)
        Imp::Gz(g) => match &mut g.io {
            Some(GzIo::Read(_)) if buf.len() as u64 > u32::MAX as u64 => {
                Err(std::io::Error::other("too large a block specified"))
            }
            Some(GzIo::Read(r)) => r.read(buf),
            _ => Ok(GzStep::Done(0)),
        },
        // R: connections.c:bzfile_read (BZ2 uses 'int' for len)
        Imp::Bz(b) => match &mut b.io {
            Some(BzIo::Read(_)) if buf.len() as u64 > i32::MAX as u64 => {
                Err(std::io::Error::other("too large a block specified"))
            }
            Some(BzIo::Read(r)) => match r.read(buf) {
                (got, false) => Ok(GzStep::Done(got)),
                (got, true) => {
                    let shown = String::from_utf8_lossy(&expand_file_name(&c.description).0).into_owned();
                    Ok(GzStep::WarnOwned(
                        format!("file '{shown}' appears not to be compressed by bzip2"),
                        Cont::Ret(got),
                    ))
                }
            },
            _ => Ok(GzStep::Done(0)),
        },
        Imp::Xz(x) => match &mut x.io {
            Some(XzIo::Read(r)) => r.read(buf),
            _ => Ok(GzStep::Done(0)),
        },
        // R: connections.c:gzcon_read (the wrapped connection only needs
        // to handle INT_MAX)
        Imp::Gzcon(g) => match &g.io {
            // (after gzcon_read's return at Z_STREAM_END)
            Some(GzconIo::Read(r)) if buf.len() as u64 > i32::MAX as u64 && r.z_err() != Zerr::StreamEnd => {
                Err(std::io::Error::other("too large a block specified"))
            }
            Some(GzconIo::Read(_)) => g.reading(|r| r.read(buf)).expect("a reader"),
            _ => Ok(GzStep::Done(0)),
        },
        Imp::Custom => Err(std::io::Error::other("robigo: custom connection read must run via Cx")),
    }
}

fn conn_resume(c: &mut Conn, cont: Cont) -> GzStep {
    match &mut c.imp {
        Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => r.resume(cont),
        Imp::Gzcon(g) => match &mut g.io {
            Some(GzconIo::Read(r)) => r.resume(cont),
            _ => match cont {
                Cont::Ret(n) => GzStep::Done(n),
                _ => GzStep::Done(0),
            },
        },
        _ => match cont {
            Cont::Ret(n) => GzStep::Done(n),
            _ => GzStep::Done(0),
        },
    }
}

#[inline(always)]
fn conn_read_raw_held(
    c: &mut Conn,
    buf: &mut [u8],
    depth: u8,
    held: &mut Vec<Held>,
    allow_intr: bool,
) -> std::io::Result<usize> {
    // a gzfile's read the block serves: no step to make or drop
    if let Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) = &mut c.imp
        && let Some(k) = r.read_fast(buf)
    {
        return Ok(k);
    }
    match conn_read_raw(c, buf, allow_intr) {
        Ok(GzStep::Done(k)) if !matches!(c.imp, Imp::Gzcon(_)) => Ok(k),
        r => held_rest(c, buf, r, depth, held),
    }
}

#[inline(never)]
fn held_rest(
    c: &mut Conn,
    buf: &mut [u8],
    r: std::io::Result<GzStep>,
    depth: u8,
    held: &mut Vec<Held>,
) -> std::io::Result<usize> {
    let mut r = r;
    loop {
        // (what the step held came before what it says, or its error)
        held.extend(c.take_held().into_iter().map(|h| deeper(h, depth)));
        r = match r? {
            GzStep::Done(k) | GzStep::Whole(k) => return Ok(k),
            GzStep::Warn(msg, k) => {
                let z = c.gz_z_err(0).unwrap_or(Zerr::Ok);
                held.push(Held::Warn { msg, z, depth, undo: Undo::None });
                Ok(conn_resume(c, k))
            }
            GzStep::WarnOwned(msg, k) => {
                held.push(Held::WarnOwned(msg));
                Ok(conn_resume(c, k))
            }
            GzStep::Print(t, k) => {
                held.push(Held::Print(t));
                Ok(conn_resume(c, k))
            }
            GzStep::UrlError(msg) => {
                held.push(Held::UrlError(msg));
                return Err(std::io::Error::other("cannot read from connection"));
            }
            GzStep::Interrupted(_) => {
                held.push(Held::Interrupted);
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "interrupted"));
            }
            GzStep::Again => conn_read_on(c, buf),
        };
    }
}

fn deeper(h: Held, depth: u8) -> Held {
    match h {
        Held::Warn { msg, z, depth: d, undo } => Held::Warn { msg, z, depth: d + depth, undo },
        p => p,
    }
}

fn from_buffer(c: &mut Conn, buf: &mut [u8]) -> usize {
    let unread = c.c.buff_stored_len - c.c.buff_pos;
    let k = unread.min(buf.len());
    if k > 0 {
        let from = c.c.buff_pos;
        buf[..k].copy_from_slice(&c.buff[from..from + k]);
        c.c.buff_pos += k;
    }
    k
}

/// `k` bytes from the buffer and then the stream's `n` (a count past what
/// was asked for, `rest`, is a negative `int`'s): after bytes from the
/// buffer a failed read gives those, and the next read meets the error.
fn after_buffer(k: usize, n: usize, rest: usize) -> usize {
    if n > rest { if k > 0 { k } else { n } } else { k + n }
}

#[inline]
fn conn_read_held(c: &mut Conn, buf: &mut [u8], depth: u8, held: &mut Vec<Held>) -> std::io::Result<usize> {
    let k = from_buffer(c, buf);
    if k == buf.len() {
        return Ok(k);
    }
    let n = conn_read_raw_held(c, &mut buf[k..], depth, held, false)?;
    Ok(after_buffer(k, n, buf.len() - k))
}

/// `con->read(buf, 1, buf.len(), con)` of connection `n`, what a gzip
/// stream's reader warns or prints given where GNU R gives it, in the read:
/// the connection is not borrowed then, and is in the state GNU R's is (a
/// handler that reads it sees that; one that leaves the read leaves it
/// so). The bytes read, or [`GZ_NEG`].
// R: gzio.h:R_gzread, connections.c:gzcon_read
pub(crate) fn read_cx(cx: &mut Cx, n: i32, buf: &mut [u8]) -> RResult<std::io::Result<usize>> {
    read_items(cx, n, buf, 1)
}

/// [`read_cx`] as `con->read(buf, size, buf.len() / size, con)`: the
/// `size`-byte items read. Every reader divides its byte count, R_gzread's
/// -1 ([`GZ_NEG`]) too, but for gzcon_read's two counts returned as they
/// are ([`GzStep::Whole`]).
// R: connections.c:file_read, gzfile_read, gzcon_read
pub(crate) fn read_items(cx: &mut Cx, n: i32, buf: &mut [u8], size: usize) -> RResult<std::io::Result<usize>> {
    if let Some((con_ptr, canread, read_fn)) =
        with_conn(cx, n, |c| if c.is_custom() { Some((&mut c.c as *mut RconnC, c.canread(), c.c.read)) } else { None })?
    {
        if !canread {
            return Ok(Err(std::io::Error::other("'read' not enabled for this connection")));
        }
        let Some(f) = read_fn else {
            return Ok(Err(std::io::Error::other("'read' not enabled for this connection")));
        };
        let nitems = buf.len().checked_div(size).unwrap_or(0);
        // SAFETY: `f` is `size_t (*read)(void *, size_t, size_t, Rconnection)`.
        #[allow(unsafe_code)]
        let w = match unsafe { cx.call_c(f, [buf.as_mut_ptr() as usize, size, nitems, con_ptr as usize], 0) }? {
            robigo_rtcore::Native6::Word(w) => w,
            _ => unreachable!(),
        };
        if w == usize::MAX {
            return Ok(Err(std::io::Error::other("error reading from the connection")));
        }
        return Ok(Ok(w));
    }
    let mut offset = 0usize;
    let allow_intr = !cx.interrupts_suspended();
    let (id, mut r, held) = with_conn(cx, n, |c| {
        let r = conn_read_raw(c, buf, allow_intr);
        (c.id, r, c.take_held())
    })?;
    // (what the step held came before what it says, or its error)
    raise_held(cx, n, id, held)?;
    loop {
        let st = match r {
            Ok(st) => st,
            Err(e) => return Ok(Err(e)),
        };
        let next = match st {
            GzStep::Done(k) => return Ok(Ok((offset + k) / size)),
            GzStep::Whole(k) => return Ok(Ok(k)),
            GzStep::Interrupted(k) => {
                offset += k;
                cx.check_user_interrupt()?;
                if offset >= buf.len() {
                    return Ok(Ok(offset / size));
                }
                let allow_intr = !cx.interrupts_suspended();
                with_conn_id(cx, n, id, |c| (conn_read_raw(c, &mut buf[offset..], allow_intr), c.take_held()))?
            }
            GzStep::Warn(msg, k) => {
                cx.warning(msg)?;
                with_conn_id(cx, n, id, |c| (Ok(conn_resume(c, k)), c.take_held()))?
            }
            GzStep::WarnOwned(msg, k) => {
                cx.warning(&msg)?;
                with_conn_id(cx, n, id, |c| (Ok(conn_resume(c, k)), c.take_held()))?
            }
            GzStep::Print(t, k) => {
                cx.reprintf(t.as_bytes());
                with_conn_id(cx, n, id, |c| (Ok(conn_resume(c, k)), c.take_held()))?
            }
            GzStep::UrlError(msg) => {
                // R: libcurl.c:Curl_read — warning from curlMultiCheckerrs
                // runs before Curl_close(con) and error("cannot read from
                // connection"), so options(warn = 2) leaves isOpen() true.
                cx.warning(&msg)?;
                with_conn_id(cx, n, id, |c| {
                    if let Imp::Url(u) = &mut c.imp {
                        u.close();
                    }
                    c.set_isopen(false);
                })?;
                return Ok(Err(std::io::Error::other("cannot read from connection")));
            }
            GzStep::Again => with_conn_id(cx, n, id, |c| (conn_read_on(c, &mut buf[offset..]), c.take_held()))?,
        };
        raise_held(cx, n, id, next.1)?;
        r = next.0;
    }
}

fn conn_read_on(c: &mut Conn, buf: &mut [u8]) -> std::io::Result<GzStep> {
    match &mut c.imp {
        Imp::Gzcon(g) => g.reading(|r| r.read_on(buf)).unwrap_or(Ok(GzStep::Done(0))),
        _ => Ok(GzStep::Done(0)),
    }
}

/// [`with_conn`] on the connection `id` names, still in slot `n`: a handler
/// that ran in a read may have closed it, and another taken its slot (GNU
/// R's read goes on with freed memory).
fn with_conn_id<T>(cx: &mut Cx, n: i32, id: usize, f: impl FnOnce(&mut Conn) -> T) -> RResult<T> {
    match with_conn_quiet(cx, n, |c| (c.id == id).then(|| f(c))) {
        Some(Some(v)) => Ok(v),
        _ => Err(cx.error("robigo: a connection closed while it was being read is not implemented yet")),
    }
}

pub(crate) fn with_conn_quiet<T>(cx: &Cx, n: i32, f: impl FnOnce(&mut Conn) -> T) -> Option<T> {
    let mut t = table(cx).slots.borrow_mut();
    usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref_mut()).map(f)
}

/// Close connection `n` if it is still the one `id` names and open (the
/// cleanup of a reader that opened it, on its error: a handler may have
/// closed it and another taken its slot): `checkClose`'s warning, if any.
pub(crate) fn close_quiet(cx: &mut Cx, n: i32, id: usize) -> Option<String> {
    let custom = with_conn_quiet(cx, n, |c| {
        if c.id == id && c.isopen() && c.is_custom() { Some((&mut c.c as *mut RconnC, c.c.close)) } else { None }
    })
    .flatten();
    if let Some((con_ptr, close_fn)) = custom {
        if let Some(f) = close_fn {
            // SAFETY: `f` is `void (*close)(Rconnection)`.
            #[allow(unsafe_code)]
            let _ = unsafe { cx.call_c(f, [con_ptr as usize], 0) };
        }
        return None;
    }
    with_conn_quiet(cx, n, |c| if c.id == id && c.isopen() { close_conn(c) } else { None }).flatten()
}

fn conn_read_cx(cx: &mut Cx, n: i32, buf: &mut [u8]) -> RResult<std::io::Result<usize>> {
    let k = with_conn(cx, n, |c| from_buffer(c, buf))?;
    if k == buf.len() {
        return Ok(Ok(k));
    }
    let r = read_cx(cx, n, &mut buf[k..])?;
    cx.check_user_interrupt()?;
    Ok(r.map(|m| after_buffer(k, m, buf.len() - k)))
}

/// Give R what a read of connection `n` held ([`Held`]), in order. A
/// warning that leaves leaves the rest ungiven and its reader in the state
/// GNU R's was in when it warned.
// R: gzio.h:R_gzread, connections.c:gzcon_read
fn raise_held(cx: &mut Cx, n: i32, id: usize, held: Vec<Held>) -> RResult<()> {
    for h in held {
        match h {
            Held::Warn { msg, z, depth, undo } => {
                // the reader in the state it warned in while the handlers
                // run (one may read the connection), then as the read
                // left it
                let mine = |c: &mut Conn| c.id == id;
                let now = with_conn_quiet(cx, n, |c| {
                    mine(c).then(|| {
                        let now = c.gz_z_err(depth);
                        c.gz_restore(depth, z, Undo::None);
                        now
                    })
                })
                .flatten()
                .flatten();
                if let Err(e) = cx.warning(msg) {
                    with_conn_quiet(cx, n, |c| {
                        if mine(c) {
                            c.gz_restore(depth, z, undo);
                        }
                    });
                    return Err(e);
                }
                if let Some(now) = now {
                    with_conn_quiet(cx, n, |c| {
                        if mine(c) {
                            c.gz_restore(depth, now, Undo::None);
                        }
                    });
                }
            }
            Held::WarnOwned(msg) => {
                cx.warning(&msg)?;
            }
            Held::Print(text) => cx.reprintf(text.as_bytes()),
            Held::UrlError(msg) => {
                cx.warning(&msg)?;
                with_conn_quiet(cx, n, |c| {
                    if c.id == id {
                        close_url_inner(c);
                    }
                });
            }
            Held::Interrupted => cx.check_user_interrupt()?,
        }
    }
    Ok(())
}

fn close_url_inner(c: &mut Conn) {
    match &mut c.imp {
        Imp::Url(u) => {
            u.close();
            c.set_isopen(false);
        }
        Imp::Gzcon(g) => close_url_inner(&mut g.inner),
        _ => {}
    }
}

pub(crate) enum WriteRes {
    Done(usize),
    Interrupted(usize),
}

fn conn_write(c: &mut Conn, buf: &[u8], allow_intr: bool) -> std::io::Result<WriteRes> {
    let canwrite = c.canwrite();
    match &mut c.imp {
        Imp::Std => Err(std::io::Error::other("robigo: writing the standard connections is not implemented yet")),
        // null_write
        Imp::Text(_) | Imp::OutText(_) => Err(std::io::Error::other("'write' not enabled for this connection")),
        Imp::Raw(r) => {
            if !canwrite {
                return Err(std::io::Error::other("'write' not enabled for this connection"));
            }
            let end = r
                .pos
                .checked_add(buf.len())
                .ok_or_else(|| std::io::Error::other("attempting to add too many elements to raw vector"))?;
            if end > r.data.len() {
                r.data.resize(end, 0);
            }
            r.data[r.pos..end].copy_from_slice(buf);
            r.pos = end;
            Ok(WriteRes::Done(buf.len()))
        }
        Imp::Fifo(f) => {
            let blocking = c.c.blocking != 0;
            let Some(file) = f.file.as_mut() else {
                return Err(std::io::Error::other("connection is not open"));
            };
            if blocking {
                file.write_all(buf).map(|()| WriteRes::Done(buf.len()))
            } else {
                file.write(buf).map(WriteRes::Done)
            }
        }
        Imp::Pipe(p) => {
            let Some(stdin) = p.stdin.as_mut() else {
                return Err(std::io::Error::other("cannot write to this connection"));
            };
            stdin.write_all(buf).map(|()| WriteRes::Done(buf.len()))
        }
        Imp::Sock(s) => match s.write_bytes(buf, allow_intr) {
            sock::SockWrite::Done(true) => Ok(WriteRes::Done(buf.len())),
            sock::SockWrite::Done(false) => Ok(WriteRes::Done(0)),
            sock::SockWrite::Interrupted(n) => Ok(WriteRes::Interrupted(n)),
        },
        Imp::ServSock(_) | Imp::Url(_) => Err(std::io::Error::other("'write' not enabled for this connection")),
        // R: connections.c:file_write
        Imp::File(f) => {
            let fp = f.to_write().ok_or_else(|| std::io::Error::other("not open"))?;
            Ok(WriteRes::Done(fp.fwrite(buf)))
        }
        Imp::Gz(g) => match &mut g.io {
            Some(GzIo::Write(w)) => w.write_data(buf).map(WriteRes::Done),
            _ => Ok(WriteRes::Done(0)),
        },
        Imp::Bz(b) => match &mut b.io {
            Some(BzIo::Write(w)) => std::io::Write::write_all(w, buf).map(|()| WriteRes::Done(buf.len())),
            _ => Ok(WriteRes::Done(0)),
        },
        Imp::Xz(x) => match &mut x.io {
            Some(XzIo::Write(w)) => std::io::Write::write_all(w, buf).map(|()| WriteRes::Done(buf.len())),
            _ => Ok(WriteRes::Done(0)),
        },
        Imp::Gzcon(g) => g.writing(|w| w.write_data(buf)).unwrap_or(Ok(0)).map(WriteRes::Done),
        Imp::Custom => Err(std::io::Error::other("robigo: custom connection write must run via Cx")),
    }
}

// ---- the buffer and the C view (getConnection, Rconn_fgetc, the methods) ----

const RBUFFCON_LEN_DEFAULT: usize = 4096;

pub(crate) const R_EOF: c_int = -1;

// R: connections.c:buff_init, buff_set_len
fn buff_init(c: &mut Conn) {
    c.buff = vec![0; RBUFFCON_LEN_DEFAULT];
    c.c.buff = c.buff.as_mut_ptr();
    c.c.buff_len = RBUFFCON_LEN_DEFAULT;
    c.c.buff_pos = 0;
    c.c.buff_stored_len = 0;
}

// R: connections.c:con_close1
fn buff_free(c: &mut Conn) {
    c.buff = Vec::new();
    c.c.buff = std::ptr::null_mut();
    c.c.buff_len = 0;
    c.c.buff_pos = 0;
    c.c.buff_stored_len = 0;
}

// R: connections.c:buff_reset
fn buff_reset(c: &mut Conn) -> usize {
    let (pos, stored) = (c.c.buff_pos, c.c.buff_stored_len);
    c.buff.copy_within(pos..stored, 0);
    c.c.buff_pos = 0;
    c.c.buff_stored_len = stored - pos;
    c.c.buff_len - c.c.buff_stored_len
}

fn buff_store(c: &mut Conn, bytes: &[u8]) {
    let at = c.c.buff_stored_len;
    let k = bytes.len().min(c.c.buff_len - at);
    c.buff[at..at + k].copy_from_slice(&bytes[..k]);
    c.c.buff_stored_len += k;
}

// R: connections.c:buff_fill
fn buff_fill_held(c: &mut Conn, held: &mut Vec<Held>, allow_intr: bool) -> std::io::Result<usize> {
    let free = buff_reset(c);
    let stored = c.c.buff_stored_len;
    let mut tmp = std::mem::take(&mut c.buff);
    let from = held.len();
    let r = conn_read_raw_held(c, &mut tmp[stored..stored + free], 0, held, allow_intr);
    c.buff = tmp;
    c.c.buff = c.buff.as_mut_ptr();
    for h in &mut held[from..] {
        if let Held::Warn { undo, .. } = h {
            *undo = Undo::Fill;
        }
    }
    let n = r?;
    if (n as c_int) < 0 {
        return Err(std::io::Error::other("error reading from the connection"));
    }
    c.c.buff_stored_len += n.min(free);
    Ok(n)
}

// R: connections.c:buff_fill
fn buff_fill_cx(cx: &mut Cx, n: i32) -> RResult<Result<usize, String>> {
    let (id, free) = with_conn(cx, n, |c| (c.id, buff_reset(c)))?;
    let mut tmp = vec![0u8; free];
    match read_cx(cx, n, &mut tmp)? {
        Ok(k) if (k as c_int) >= 0 => {
            with_conn_id(cx, n, id, |c| buff_store(c, &tmp[..k.min(free)]))?;
            Ok(Ok(k))
        }
        // robigo-rt's own refusal, or one GNU R raises in the read
        Err(e) if e.raw_os_error().is_none() => Ok(Err(e.to_string())),
        _ => Ok(Err("error reading from the connection".to_owned())),
    }
}

/// Why a character could not be read with the connection borrowed: GNU
/// R's error, or a gzip read to make outside the borrow first
/// ([`drive_need`]), after which the fgetc is made again.
#[derive(Debug)]
pub(crate) enum FgetcErr {
    Msg(String),
    Need,
    Warn(String),
}

impl From<String> for FgetcErr {
    fn from(m: String) -> FgetcErr {
        FgetcErr::Msg(m)
    }
}

// R: connections.c:buff_fgetc
fn buff_fgetc(c: &mut Conn) -> Result<c_int, FgetcErr> {
    if let Some(v) = c.ready.take() {
        return Ok(v);
    }
    if c.c.buff_stored_len == c.c.buff_pos {
        if c.needs_cx_read() {
            return Err(FgetcErr::Need);
        }
        match buff_fill_held(c, &mut Vec::new(), false) {
            Ok(0) => return Ok(R_EOF),
            Ok(_) => {}
            Err(_) => return Err(FgetcErr::Msg("error reading from the connection".to_owned())),
        }
    }
    let v = c.buff[c.c.buff_pos];
    c.c.buff_pos += 1;
    Ok(v as c_int)
}

// R: connections.c:file_fgetc_internal (and the other classes')
fn fgetc_internal(c: &mut Conn) -> Result<c_int, FgetcErr> {
    if let Some(v) = c.ready.take() {
        return Ok(v);
    }
    // R: connections.c:file_fgetc_internal
    if let Imp::File(f) = &mut c.imp
        && let Some(fp) = f.to_read()
    {
        let v = match fp.fgetc() {
            Some(b) => b as c_int,
            None => {
                // Clear the end-of-file indicator so that data appended to
                // the file may be read by later calls.
                if fp.feof() {
                    fp.clearerr();
                }
                R_EOF
            }
        };
        return Ok(v);
    }
    if c.needs_cx_read() {
        return Err(FgetcErr::Need);
    }
    let mut b = [0u8; 1];
    match conn_read_raw_held(c, &mut b, 0, &mut Vec::new(), false) {
        Ok(1) => Ok(b[0] as c_int),
        Ok(_) => Ok(R_EOF),
        Err(e) => Err(FgetcErr::Msg(strerror(&e))),
    }
}

/// The gzip read an fgetc of connection `n` asked for ([`FgetcErr::Need`]),
/// made outside the connection's borrow: a buffer fill (`buff_fill`), or
/// `gzfile_fgetc_internal`'s and `gzcon_fgetc`'s read of one byte
/// (`R_gzread(fp, &c, 1) == 1 ? c : R_EOF`). What it gives the next fgetc
/// is in [`Conn::ready`] or the buffer.
// R: connections.c:buff_fgetc, gzfile_fgetc_internal, gzcon_fgetc
pub(crate) fn drive_need(cx: &mut Cx, n: i32) -> RResult<Result<(), String>> {
    // Rconn_fgetc's CR is on its stack in GNU R: a read in a handler does
    // not see it, and an error or a jump out of the read loses it
    let (id, buffered, is_std_read, cr, custom) = with_conn(cx, n, |c| {
        let custom = if c.is_custom() { Some((&mut c.c as *mut RconnC, c.c.fgetc, c.c.fgetc_internal)) } else { None };
        (c.id, !c.c.buff.is_null(), matches!(c.imp, Imp::Std) && c.canread(), std::mem::take(&mut c.cr_pending), custom)
    })?;
    let ready = if is_std_read {
        Some(crate::repl::stdin_fgetc(cx)?)
    } else if let Some((con_ptr, fgetc_fn, fgetc_int_fn)) = custom {
        let ours = our_fgetc(cx);
        let call_f = if fgetc_fn.map(|f| f as usize) != ours && fgetc_fn.is_some() { fgetc_fn } else { fgetc_int_fn };
        if let Some(f) = call_f {
            // SAFETY: `f` is `int (*)(Rconnection)`.
            #[allow(unsafe_code)]
            let w = match unsafe { cx.call_c(f, [con_ptr as usize], 0) }? {
                robigo_rtcore::Native6::Word(w) => w as c_int,
                _ => unreachable!(),
            };
            Some(w)
        } else {
            let mut b = [0u8; 1];
            match read_cx(cx, n, &mut b)? {
                Ok(1) => Some(b[0] as c_int),
                Ok(_) => Some(R_EOF),
                Err(e) => return Ok(Err(strerror(&e))),
            }
        }
    } else if buffered {
        match buff_fill_cx(cx, n)? {
            Ok(0) => Some(R_EOF),
            Ok(_) => None,
            Err(m) => return Ok(Err(m)),
        }
    } else {
        let mut b = [0u8; 1];
        match read_cx(cx, n, &mut b)? {
            Ok(1) => Some(b[0] as c_int),
            Ok(_) => Some(R_EOF),
            Err(e) => return Ok(Err(strerror(&e))),
        }
    };
    with_conn_id(cx, n, id, |c| {
        if ready.is_some() {
            c.ready = ready;
        }
        c.cr_pending = cr;
    })?;
    Ok(Ok(()))
}

/// `con->fgetc(con)`, `dummy_fgetc`: through the buffer when there is one,
/// else `fgetc_internal`. robigo has no re-encoding (`inconv` is never set).
// R: connections.c:dummy_fgetc
fn dummy_fgetc(c: &mut Conn) -> Result<c_int, FgetcErr> {
    // a text connection's fgetc is text_fgetc: the byte as C's (signed)
    // char, so 0xFF reads as R_EOF
    // R: connections.c:text_fgetc
    if let Imp::Text(t) = &mut c.imp {
        return Ok(match t.data.get(t.cur) {
            Some(&b) => {
                t.cur += 1;
                b as i8 as c_int
            }
            None => R_EOF,
        });
    }
    let canread = c.canread();
    if let Imp::Raw(r) = &mut c.imp {
        if !canread {
            return Err(FgetcErr::Msg("'getc' not enabled for this connection".to_owned()));
        }
        let b = r.data.get(r.pos).copied();
        if b.is_some() {
            r.pos += 1;
        }
        return Ok(match b {
            Some(b) => b as c_int,
            None => R_EOF,
        });
    }
    if let Imp::OutText(_) = &c.imp {
        return Err(FgetcErr::Msg("'getc' not enabled for this connection".to_owned()));
    }
    if !c.c.inconv.is_null() {
        return Err(FgetcErr::Msg("robigo: re-encoding a custom C connection is not implemented yet".to_owned()));
    }
    if c.inconv.is_some() {
        return dummy_fgetc_iconv(c);
    }
    if !c.c.buff.is_null() { buff_fgetc(c) } else { fgetc_internal(c) }
}

/// `dummy_fgetc` when `con->inconv` is active (`R: connections.c:548-668`).
// R: connections.c:dummy_fgetc
#[cold]
#[inline(never)]
fn dummy_fgetc_iconv(c: &mut Conn) -> Result<c_int, FgetcErr> {
    use robigo_rtcore::clib::IconvStop;
    loop {
        if let Some(ic) = c.inconv.as_mut() {
            if ic.navail > 0 {
                let b = ic.outbuf[ic.outpos];
                ic.outpos += 1;
                ic.navail -= 1;
                return Ok(b as c_int);
            }
            if ic.eof_signalled {
                return Ok(R_EOF);
            }
        }
        // Take inconv out temporarily so we can call buff_fgetc / fgetc_internal on `c`.
        let mut ic = c.inconv.take().unwrap();
        let (mut check_bom, mut check_bom8) = (false, false);
        let saved_inavail = ic.inavail;
        if ic.inavail < 0 {
            match ic.inavail {
                -2 => {
                    ic.inavail = 0;
                    check_bom = true;
                }
                -3 => {
                    ic.inavail = 0;
                    check_bom8 = true;
                }
                -21 => {
                    ic.inavail = 1;
                    check_bom = true;
                }
                -31 => {
                    ic.inavail = 1;
                    check_bom8 = true;
                }
                -32 => {
                    ic.inavail = 2;
                    check_bom8 = true;
                }
                _ => ic.inavail = 0,
            }
        }
        let mut inew = 0usize;
        let unbuffered = c.c.buff.is_null();
        while (ic.inavail as usize) < 25 {
            let ch = if !unbuffered { buff_fgetc(c) } else { fgetc_internal(c) };
            match ch {
                Ok(R_EOF) => break,
                Ok(v) => {
                    let b = v as u8;
                    ic.inbuf[ic.inavail as usize] = b;
                    ic.inavail += 1;
                    inew += 1;
                    if unbuffered && (b == b'\n' || b == b'\r') {
                        break;
                    }
                }
                Err(e) => {
                    // Restore pending BOM marker if we haven't read anything yet
                    if inew == 0 && saved_inavail < 0 {
                        ic.inavail = saved_inavail;
                    }
                    if inew > 0 {
                        ic.pending_new = true;
                    }
                    c.inconv = Some(ic);
                    return Err(e);
                }
            }
        }
        if check_bom || check_bom8 {
            if ic.inavail == 0 {
                ic.inavail = if check_bom { -2 } else { -3 };
                c.inconv = Some(ic);
                return Ok(R_EOF);
            }
            if ic.inavail == 1 {
                if check_bom && ic.inbuf[0] == 0xFF {
                    ic.inavail = -21;
                    c.inconv = Some(ic);
                    return Ok(R_EOF);
                }
                if check_bom8 && ic.inbuf[0] == 0xEF {
                    ic.inavail = -31;
                    c.inconv = Some(ic);
                    return Ok(R_EOF);
                }
            }
            if ic.inavail == 2 && check_bom8 && ic.inbuf[1] == 0xBB {
                ic.inavail = -32;
                c.inconv = Some(ic);
                return Ok(R_EOF);
            }
        }
        if inew == 0 && !ic.pending_new {
            c.inconv = Some(ic);
            return Ok(R_EOF);
        }
        ic.pending_new = false;
        if check_bom && ic.inavail >= 2 && ic.inbuf[0] == 0xFF && ic.inbuf[1] == 0xFE {
            let n = (ic.inavail - 2) as usize;
            ic.inbuf.copy_within(2..2 + n, 0);
            ic.inavail -= 2;
        }
        if check_bom8 && ic.inavail >= 3 && &ic.inbuf[..3] == b"\xef\xbb\xbf" {
            let n = (ic.inavail - 3) as usize;
            ic.inbuf.copy_within(3..3 + n, 0);
            ic.inavail -= 3;
        }
        let inlen = ic.inavail as usize;
        let (read, written, stop) = ic.cd.iconv(Some(&ic.inbuf[..inlen]), &mut ic.outbuf);
        let rem = inlen - read;
        ic.outpos = 0;
        ic.navail = written;
        let mut warn = None;
        match stop {
            None => {
                ic.inavail = rem as i16;
            }
            Some(IconvStop::Incomplete | IconvStop::TooBig) => {
                if rem > 0 && read > 0 {
                    ic.inbuf.copy_within(read..inlen, 0);
                }
                ic.inavail = rem as i16;
            }
            Some(IconvStop::Illegal) => {
                let mut dummy = [0u8; 0];
                let _ = ic.cd.iconv(None, &mut dummy);
                ic.inavail = 0;
                ic.eof_signalled = true;
                let desc = String::from_utf8_lossy(&c.description);
                warn = Some(format!("invalid input found on input connection '{desc}'"));
            }
        }
        c.inconv = Some(ic);
        if let Some(msg) = warn {
            return Err(FgetcErr::Warn(msg));
        }
    }
}

#[derive(Debug)]
pub(crate) enum IoErr {
    Msg(String),
    MsgBytes(Vec<u8>),
    R(robigo_rtcore::RError),
}

impl From<String> for IoErr {
    fn from(m: String) -> IoErr {
        IoErr::Msg(m)
    }
}

/// `Rconn_fgetc` for the text readers (`readLines`, `scan`): [`Direct`]
/// with the connection borrowed for the whole read, or [`Shared`],
/// borrowing it per character so that a gzip stream's fills can warn.
pub(crate) trait Getc {
    fn getc(&mut self) -> Result<c_int, IoErr>;

    /// A reader's own `warning(msg)` in the read: given at once where the
    /// connection is not borrowed (true), else left to the caller to give
    /// after the read (false: with the connection borrowed throughout, no
    /// gzip warning can come between).
    fn warning(&mut self, msg: &'static str) -> Result<bool, IoErr>;

    /// Fast buffered read peek: returns `Some((bytes, is_text_eof_ff))` when
    /// the underlying connection can serve raw bytes directly without pushback,
    /// saved characters, iconv, or custom `fgetc`. `is_text_eof_ff` is true for
    /// `textConnection`, where byte `0xFF` means `R_EOF`.
    #[inline]
    fn peek_avail(&mut self) -> Option<(&[u8], bool)> {
        None
    }

    /// Consume `n` bytes previously returned by [`Self::peek_avail`].
    ///
    /// Every impl whose [`Self::peek_avail`] can return `Some` must override
    /// this; the default no-op is only for impls that always return `None`
    /// (returning `Some` without advancing would loop callers forever).
    #[inline]
    fn consume(&mut self, _n: usize) {}
}

pub(crate) struct Direct<'a> {
    pub c: &'a mut Conn,
    pub ours: Option<usize>,
}

impl Getc for Direct<'_> {
    #[inline]
    fn getc(&mut self) -> Result<c_int, IoErr> {
        match conn_fgetc(self.c, self.ours) {
            Ok(v) => Ok(v),
            Err(FgetcErr::Msg(m)) => Err(IoErr::Msg(m)),
            Err(FgetcErr::Warn(_)) => self.getc(),
            Err(FgetcErr::Need) => {
                Err(IoErr::Msg("robigo: a gzip connection read with the connection borrowed".to_owned()))
            }
        }
    }

    fn warning(&mut self, _msg: &'static str) -> Result<bool, IoErr> {
        Ok(false)
    }

    #[inline]
    fn peek_avail(&mut self) -> Option<(&[u8], bool)> {
        self.c.fast_read_avail(self.ours)
    }

    #[inline]
    fn consume(&mut self, n: usize) {
        self.c.fast_consume(n);
    }
}

/// [`Getc`] of connection `n`, draining buffered non-CR chunks locally so
/// `scan` does not borrow the connection per byte; gzip fills and warnings
/// run outside the borrow ([`drive_need`]).
pub(crate) struct Shared<'a> {
    cx: &'a mut Cx,
    n: i32,
    ours: Option<usize>,
    buf: [u8; 4096],
    pos: usize,
    len: usize,
}

impl<'a> Shared<'a> {
    pub(crate) fn new(cx: &'a mut Cx, n: i32, ours: Option<usize>) -> Self {
        Self { cx, n, ours, buf: [0u8; 4096], pos: 0, len: 0 }
    }

    /// Put any unconsumed buffered bytes back into the connection before
    /// yielding control (warning, error, or end of scan).
    fn rewind(&mut self) -> Result<(), IoErr> {
        if self.pos < self.len {
            let rem = self.len - self.pos;
            with_conn(self.cx, self.n, |c| {
                c.c.buff_pos -= rem;
            })
            .map_err(IoErr::R)?;
            self.pos = 0;
            self.len = 0;
        }
        Ok(())
    }

    fn rewind_lossy(&mut self) {
        let _ = self.rewind();
    }

    #[inline]
    fn fill_chunk(&mut self) -> Result<bool, IoErr> {
        let ours = self.ours;
        let drained = with_conn(self.cx, self.n, |c| -> usize {
            if !c.pending_fgetc()
                && !c.is_custom()
                && c.c.fgetc.map(|f| f as usize) == ours
                && !matches!(c.imp, Imp::Text(_) | Imp::Raw(_) | Imp::OutText(_))
                && c.c.inconv.is_null()
                && c.inconv.is_none()
                && !c.c.buff.is_null()
                && c.ready.is_none()
                && c.c.buff_pos < c.c.buff_stored_len
            {
                let avail = &c.buff[c.c.buff_pos..c.c.buff_stored_len];
                let limit = avail.len().min(self.buf.len());
                let slice = &avail[..limit];
                let count = memchr::memchr(b'\r', slice).unwrap_or(limit);
                if count > 0 {
                    self.buf[..count].copy_from_slice(&slice[..count]);
                    c.c.buff_pos += count;
                    return count;
                }
            }
            0
        })
        .map_err(IoErr::R)?;
        if drained > 0 {
            self.pos = 0;
            self.len = drained;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[cold]
    #[inline(never)]
    fn getc_slow(&mut self) -> Result<c_int, IoErr> {
        if self.fill_chunk()? {
            self.pos = 1;
            return Ok(self.buf[0] as c_int);
        }
        fgetc_cx(self.cx, self.n, |c| conn_fgetc(c, self.ours))
    }
}

impl Drop for Shared<'_> {
    fn drop(&mut self) {
        self.rewind_lossy();
    }
}

impl Getc for Shared<'_> {
    #[inline(always)]
    fn getc(&mut self) -> Result<c_int, IoErr> {
        if self.pos < self.len {
            let b = self.buf[self.pos];
            self.pos += 1;
            return Ok(b as c_int);
        }
        self.getc_slow()
    }

    fn warning(&mut self, msg: &'static str) -> Result<bool, IoErr> {
        self.rewind()?;
        self.cx.warning(msg).map_err(IoErr::R)?;
        Ok(true)
    }

    #[inline]
    fn peek_avail(&mut self) -> Option<(&[u8], bool)> {
        if self.pos < self.len {
            return Some((&self.buf[self.pos..self.len], false));
        }
        match self.fill_chunk() {
            Ok(true) => Some((&self.buf[self.pos..self.len], false)),
            Ok(false) | Err(_) => None,
        }
    }

    #[inline]
    fn consume(&mut self, n: usize) {
        debug_assert!(self.pos + n <= self.len);
        self.pos += n;
    }
}

fn fgetc_cx(cx: &mut Cx, n: i32, mut f: impl FnMut(&mut Conn) -> Result<c_int, FgetcErr>) -> Result<c_int, IoErr> {
    loop {
        match with_conn(cx, n, &mut f) {
            Err(e) => return Err(IoErr::R(e)),
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(FgetcErr::Msg(m))) => return Err(IoErr::Msg(m)),
            Ok(Err(FgetcErr::Warn(m))) => {
                if let Err(e) = cx.warning(&m) {
                    return Err(IoErr::R(e));
                }
            }
            Ok(Err(FgetcErr::Need)) => match drive_need(cx, n) {
                Err(e) => return Err(IoErr::R(e)),
                Ok(Err(m)) => return Err(IoErr::Msg(m)),
                Ok(Ok(())) => {}
            },
        }
    }
}

fn fgetc_cx_r(cx: &mut Cx, n: i32, f: impl FnMut(&mut Conn) -> Result<c_int, FgetcErr>) -> RResult<c_int> {
    match fgetc_cx(cx, n, f) {
        Ok(v) => Ok(v),
        Err(IoErr::R(e)) => Err(e),
        Err(IoErr::Msg(m)) => Err(cx.error(&m)),
        Err(IoErr::MsgBytes(m)) => Err(cx.error_bytes(&m)),
    }
}

/// `R_IsNA(x)`: NA, not another NaN (the low word 1954).
// R: arithmetic.c:R_IsNA
fn r_is_na(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & 0xffff_ffff) == 1954
}

/// `con->seek(con, where, origin, rw)` of a file: the position before
/// (the read position for `rw` 1, the write one for 2; buffered output
/// counted), then the move (none for `where` NA).
// R: connections.c:file_seek
fn file_seek(c: &mut Conn, where_: f64, origin: c_int, rw: c_int) -> Result<f64, String> {
    let (canread, canwrite) = (c.canread(), c.canwrite());
    let Imp::File(f) = &mut c.imp else {
        return Err(format!("robigo: seeking a '{}' connection is not implemented yet", c.class));
    };
    let Some(fp) = f.fp.as_mut() else { return Err("connection is not open".into()) };
    // make sure both positions are set
    let mut pos = fp.ftello();
    if f.last_was_write {
        f.wpos = pos;
    } else {
        f.rpos = pos;
    }
    if rw == 1 {
        if !canread {
            return Err("connection is not open for reading".into());
        }
        pos = f.rpos;
        f.last_was_write = false;
    }
    if rw == 2 {
        if !canwrite {
            return Err("connection is not open for writing".into());
        }
        pos = f.wpos;
        f.last_was_write = true;
    }
    if r_is_na(where_) {
        return Ok(pos as f64);
    }
    let whence = match origin {
        2 => stdio::Whence::Cur,
        3 => stdio::Whence::End,
        _ => stdio::Whence::Set,
    };
    // (a move the system refuses leaves the stream where it was)
    fp.fseeko(where_ as i64, whence);
    let now = fp.ftello();
    if f.last_was_write {
        f.wpos = now;
    } else {
        f.rpos = now;
    }
    Ok(pos as f64)
}

// R: connections.c:Rconn_seek, buff_seek
pub(crate) fn rconn_seek(c: &mut Conn, mut where_: f64, origin: c_int, rw: c_int) -> Result<f64, String> {
    if c.c.buff.is_null() || rw == 2 {
        return file_seek(c, where_, origin, rw);
    }
    let unread_len = (c.c.buff_stored_len - c.c.buff_pos) as f64;
    if r_is_na(where_) {
        // tell
        return Ok(file_seek(c, where_, origin, rw)? - unread_len);
    }
    if origin == 2 {
        // current
        if where_ < unread_len && (c.c.buff_pos as f64 + where_) >= 0.0 {
            c.c.buff_pos = ((c.c.buff_pos as isize) + (where_ as isize)) as usize;
            return file_seek(c, robigo_heap::NA_REAL, origin, rw);
        }
        where_ -= unread_len;
    }
    c.c.buff_pos = 0;
    c.c.buff_stored_len = 0;
    file_seek(c, where_, origin, rw)
}

fn slot_of(cx: &Cx, con: *const RconnC) -> Option<i32> {
    table(cx)
        .slots
        .borrow()
        .iter()
        .position(|s| s.as_deref().is_some_and(|c| std::ptr::eq(&c.c, con)))
        .map(|i| i as i32)
}

fn with_c<T>(cx: &mut Cx, con: *mut RconnC, f: impl FnOnce(&mut Conn) -> Result<T, String>) -> RResult<T> {
    let Some(n) = slot_of(cx, con) else {
        return Err(cx.error("robigo: a connection robigo did not make is not implemented yet"));
    };
    match with_conn(cx, n, f)? {
        Ok(v) => Ok(v),
        Err(m) => Err(cx.error(&m)),
    }
}

// R: connections.c:getConnection
pub fn get_connection(cx: &mut Cx, n: i32) -> RResult<*mut RconnC> {
    with_conn(cx, n, |c| &mut c.c as *mut RconnC)
}

// R: connections.c:R_new_custom_connection
pub fn new_custom_connection_slot(
    cx: &mut Cx,
    description: &[u8],
    mode: &str,
    class_name: &[u8],
) -> RResult<(i32, *mut RconnC, *mut c_void)> {
    let t = table(cx);
    let mut slots = t.slots.borrow_mut();
    let Some(ncon) = (3..NCONNECTIONS).find(|&i| slots[i].is_none()) else {
        drop(slots);
        return Err(cx.error("all connections are in use"));
    };
    let id = t.current_id.get().wrapping_add(1);
    t.current_id.set(id);
    let mut c = Conn::new("custom", description, mode, Imp::Custom);
    c.class_c =
        CString::new(class_name.iter().copied().filter(|&b| b != 0).collect::<Vec<u8>>()).expect("NULs removed");
    c.c.class = c.class_c.as_ptr().cast_mut();
    c.c.description = c.description_c.as_ptr().cast_mut();
    c.id = id;
    c.c.id = id as *mut c_void;
    c.c.encname[0] = 0;
    c.set_canread(true);
    c.set_canwrite(true);
    c.set_canseek(false);
    c.set_blocking(true);
    c.set_isopen(false);
    c.set_text(!mode.contains('b'));
    if let Some(m) = t.c_methods.get() {
        c.c.vfprintf = m.vfprintf;
        c.c.fgetc = Some(m.fgetc);
    }
    let mut b = Box::new(c);
    let con_ptr: *mut RconnC = &mut b.c;
    let id_ptr = b.c.id;
    slots[ncon] = Some(b);
    Ok((ncon as i32, con_ptr, id_ptr))
}

/// Store the weak reference holding a custom connection's `conn_id` key so
/// `getConnection()` can recover it while live without preventing GC finalization.
pub fn set_custom_ex_ptr_weak(cx: &mut Cx, ncon: i32, weak: Root<'_>) {
    let g = cx.global(weak.bind(cx));
    let unused = {
        let mut slots = table(cx).slots.borrow_mut();
        if let Some(Some(c)) = slots.get_mut(ncon as usize) {
            c.ex_ptr_weak = Some(g);
            None
        } else {
            Some(g)
        }
    };
    if let Some(g) = unused {
        cx.release_global(g);
    }
}

// R: connections.c:conFinalizer
pub fn finalize_connection_by_id(cx: &mut Cx, id_ptr: *mut c_void) -> RResult<()> {
    if id_ptr.is_null() {
        return Ok(());
    }
    let found = {
        let slots = table(cx).slots.borrow();
        (3..NCONNECTIONS).find_map(|i| {
            let c = slots[i].as_deref()?;
            if c.c.id == id_ptr || (c.id as *mut c_void) == id_ptr {
                let is_text = c.class_bytes() == b"textConnection";
                Some((i, c.isopen(), is_text, c.description.clone()))
            } else {
                None
            }
        })
    };
    if let Some((i, isopen, is_text, desc)) = found {
        // Destroy first, then warn (GNU R's order: options(warn = 2) must not skip cleanup).
        let _ = con_destroy(cx, i)?;
        if isopen && !is_text {
            let d = String::from_utf8_lossy(&desc);
            cx.warning(&format!("closing unused connection {i} ({d})"))?;
        }
    }
    Ok(())
}

// R: connections.c:file_open, gzfile_open, gzcon_open
pub fn c_open(cx: &mut Cx, con: *mut RconnC) -> RResult<bool> {
    let Some(n) = slot_of(cx, con) else {
        return Err(cx.error("robigo: a connection robigo did not make is not implemented yet"));
    };
    let allow_intr = !cx.interrupts_suspended();
    let temp_dir = cx.temp_dir();
    let utf8locale = cx.locale().utf8;
    let gz_pool = table(cx).gz_pool();
    match run_open(cx, n, |c| open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool)))? {
        Ok(()) => Ok(true),
        Err(w) => {
            if let Some(msg) = w.strip_prefix(internet::REPRINTF_PREFIX) {
                cx.reprintf(msg.as_bytes());
            } else if !w.is_empty() {
                cx.warning(&w)?;
            }
            Ok(false)
        }
    }
}

// R: connections.c:file_close, gzfile_close, gzcon_close
pub fn c_close(cx: &mut Cx, con: *mut RconnC) -> RResult<()> {
    with_c(cx, con, |c| {
        close_conn(c);
        Ok(())
    })
}

fn slot_c(cx: &mut Cx, con: *mut RconnC) -> RResult<i32> {
    match slot_of(cx, con) {
        Some(n) => Ok(n),
        None => Err(cx.error("robigo: a connection robigo did not make is not implemented yet")),
    }
}

pub fn c_fgetc(cx: &mut Cx, con: *mut RconnC) -> RResult<c_int> {
    let n = slot_c(cx, con)?;
    fgetc_cx_r(cx, n, dummy_fgetc)
}

pub fn c_fgetc_internal(cx: &mut Cx, con: *mut RconnC) -> RResult<c_int> {
    let n = slot_c(cx, con)?;
    fgetc_cx_r(cx, n, fgetc_internal)
}

/// `con->read(ptr, size, nitems, con)`: the items read whole (a damaged
/// gzfile's -1 as `SIZE_MAX / size`, gzfile_read's).
// R: connections.c:file_read (fread), gzfile_read
pub fn c_read(cx: &mut Cx, buf: &mut [u8], size: usize, con: *mut RconnC) -> RResult<usize> {
    let n = slot_c(cx, con)?;
    // (an empty request still reaches the method: file_read moves to the
    // read position first, which writes what is buffered; the division is
    // kept off 0, and 0 items come back)
    match read_items(cx, n, buf, size.max(1))? {
        Ok(_) if size == 0 => Ok(0),
        Ok(k) => Ok(k),
        Err(e) => Err(cx.error(&strerror(&e))),
    }
}

// R: connections.c:file_write (fwrite)
pub fn c_write(cx: &mut Cx, buf: &[u8], size: usize, con: *mut RconnC) -> RResult<usize> {
    let mut offset = 0usize;
    loop {
        let allow_intr = !cx.interrupts_suspended();
        let res = with_c(cx, con, |c| conn_write(c, &buf[offset..], allow_intr).map_err(|e| strerror(&e)))?;
        match res {
            WriteRes::Done(n) => return Ok((offset + n).checked_div(size).unwrap_or(0)),
            WriteRes::Interrupted(n) => {
                offset += n;
                cx.check_user_interrupt()?;
                if offset >= buf.len() {
                    return Ok(offset.checked_div(size).unwrap_or(0));
                }
            }
        }
    }
}

/// What the process's `exit` does for the isolate's file connections left
/// open: each stream's buffered output written, failures ignored (glibc's
/// `_IO_cleanup`, after the `atexit` handlers; GNU R does not close them).
/// glibc walks its list of streams, the newest opened first, and reaches a
/// file a `gzcon` wraps as any other.
// glibc: libio/genops.c:_IO_cleanup, _IO_flush_all
pub fn flush_at_exit(cx: &Cx) {
    fn streams<'a>(c: &'a mut Conn, out: &mut Vec<&'a mut stdio::Stream<File>>) {
        match &mut c.imp {
            Imp::File(f) => out.extend(f.fp.as_mut()),
            Imp::Gzcon(g) => streams(&mut g.inner, out),
            Imp::Std
            | Imp::Text(_)
            | Imp::OutText(_)
            | Imp::Raw(_)
            | Imp::Fifo(_)
            | Imp::Pipe(_)
            | Imp::Sock(_)
            | Imp::ServSock(_)
            | Imp::Url(_)
            | Imp::Gz(_)
            | Imp::Bz(_)
            | Imp::Xz(_)
            | Imp::Custom => {}
        }
    }
    let mut slots = table(cx).slots.borrow_mut();
    let mut open = Vec::new();
    for c in slots.iter_mut().flatten() {
        streams(c, &mut open);
    }
    open.sort_by_key(|s| std::cmp::Reverse(s.opened()));
    for s in open {
        s.flush_at_exit();
    }
}

pub fn c_fflush(cx: &mut Cx, con: *mut RconnC) -> RResult<c_int> {
    match with_c(cx, con, |c| Ok(conn_fflush(c)))? {
        Some(r) => Ok(r),
        None => {
            cx.flush_console();
            Ok(0)
        }
    }
}

// R: connections.c:file_seek, gzfile_seek, raw_seek, null_seek
pub fn c_seek(cx: &mut Cx, con: *mut RconnC, where_pos: f64, origin: c_int, rw: c_int) -> RResult<f64> {
    let n = slot_c(cx, con)?;
    conn_seek_inner(cx, n, where_pos, origin, rw)
}

// R: connections.c:file_truncate, raw_truncate, null_truncate
pub fn c_truncate(cx: &mut Cx, con: *mut RconnC) -> RResult<()> {
    let n = slot_c(cx, con)?;
    conn_truncate_cx(cx, n)
}

// R: connections.c:Rconn_printf
pub fn c_vfprintf(cx: &mut Cx, con: *mut RconnC, buf: &[u8]) -> RResult<c_int> {
    let n = slot_c(cx, con)?;
    printf_write(cx, n, buf)?;
    Ok(buf.len().min(c_int::MAX as usize) as c_int)
}

// R: connections.c:con_pushback
pub fn c_push_back(cx: &mut Cx, con: *mut RconnC, new_line: bool, line: &[u8]) -> RResult<()> {
    let n = slot_c(cx, con)?;
    let r = with_conn(cx, n, |c| c.push_back_line(line, new_line))?;
    r.map_err(|m| cx.error(&m))
}

// R: connections.c:Rconn_seek, buff_seek
fn rconn_seek_cx(cx: &mut Cx, n: i32, mut where_pos: f64, origin: i32, rw: i32) -> RResult<f64> {
    let (buffered, buff_pos, unread_len) =
        with_conn(cx, n, |c| (!c.c.buff.is_null(), c.c.buff_pos, (c.c.buff_stored_len - c.c.buff_pos) as f64))?;
    if !buffered || rw == 2 {
        return conn_seek_inner(cx, n, where_pos, origin, rw);
    }
    // R: connections.c:buff_seek tests `ISNA(where)` (NA_REAL only, not NaN):
    // `seek(con, NaN)` drops the read buffer and falls through to `con->seek`.
    if robigo_text::is_na(where_pos) {
        return Ok(conn_seek_inner(cx, n, where_pos, origin, rw)? - unread_len);
    }
    if origin == 2 {
        if where_pos < unread_len && (buff_pos as f64 + where_pos) >= 0.0 {
            with_conn(cx, n, |c| {
                // R: connections.c:buff_seek `con->buff_pos += (size_t) where;`
                let next = (c.c.buff_pos as isize) + (where_pos as isize);
                c.c.buff_pos = next as usize;
            })?;
            return conn_seek_inner(cx, n, robigo_heap::NA_REAL, origin, rw);
        } else {
            where_pos -= unread_len;
        }
    }
    with_conn(cx, n, |c| {
        c.c.buff_pos = 0;
        c.c.buff_stored_len = 0;
    })?;
    conn_seek_inner(cx, n, where_pos, origin, rw)
}

// R: connections.c:file_seek, gzfile_seek, raw_seek, null_seek
fn conn_seek_inner(cx: &mut Cx, n: i32, where_pos: f64, origin: i32, rw: i32) -> RResult<f64> {
    enum SeekOut {
        Pos(f64),
        WarnPos(String, f64),
        Err(String),
    }
    let out = with_conn(cx, n, |c| {
        let (canread, canwrite) = (c.canread(), c.canwrite());
        match &mut c.imp {
            Imp::File(f) => {
                let Some(fp) = f.fp.as_mut() else {
                    return SeekOut::Err("connection is not open".into());
                };
                let mut pos = fp.ftello();
                if f.last_was_write {
                    f.wpos = pos;
                } else {
                    f.rpos = pos;
                }
                if rw == 1 {
                    if !canread {
                        return SeekOut::Err("connection is not open for reading".into());
                    }
                    pos = f.rpos;
                    f.last_was_write = false;
                }
                if rw == 2 {
                    if !canwrite {
                        return SeekOut::Err("connection is not open for writing".into());
                    }
                    pos = f.wpos;
                    f.last_was_write = true;
                }
                if where_pos.is_nan() {
                    return SeekOut::Pos(pos as f64);
                }
                let whence = match origin {
                    2 => stdio::Whence::Cur,
                    3 => stdio::Whence::End,
                    _ => stdio::Whence::Set,
                };
                fp.fseeko(where_pos as i64, whence);
                if f.last_was_write {
                    f.wpos = fp.ftello();
                } else {
                    f.rpos = fp.ftello();
                }
                SeekOut::Pos(pos as f64)
            }
            Imp::Gz(gz) => {
                use std::io::Seek;
                match gz.io.as_mut() {
                    Some(GzIo::Read(r)) => {
                        let pos = r.out_pos;
                        if where_pos.is_nan() {
                            return SeekOut::Pos(pos as f64);
                        }
                        let target: i64 = match origin {
                            2 => pos as i64 + where_pos as i64,
                            3 => {
                                return SeekOut::Err(
                                    "whence = \"end\" is not implemented for gzfile connections".into(),
                                );
                            }
                            _ => where_pos as i64,
                        };
                        if target < 0 {
                            return SeekOut::WarnPos(
                                "seek on a gzfile connection returned an internal error".into(),
                                pos as f64,
                            );
                        }
                        let target = target as u64;
                        if target < pos {
                            if r.src.seek(std::io::SeekFrom::Start(0)).is_err() {
                                return SeekOut::WarnPos(
                                    "seek on a gzfile connection returned an internal error".into(),
                                    pos as f64,
                                );
                            }
                            r.reset();
                        }
                        let mut skip = target.saturating_sub(r.out_pos);
                        let mut scratch = [0u8; 4096];
                        while skip > 0 {
                            let want = (skip as usize).min(scratch.len());
                            match r.read(&mut scratch[..want]) {
                                Ok(GzStep::Done(0)) | Ok(GzStep::Done(GZ_NEG)) | Err(_) => break,
                                Ok(GzStep::Done(k)) => skip -= k as u64,
                                _ => break,
                            }
                        }
                        SeekOut::Pos(pos as f64)
                    }
                    Some(GzIo::Write(w)) => {
                        let pos = w.deflate.total_in();
                        if where_pos.is_nan() {
                            return SeekOut::Pos(pos as f64);
                        }
                        let target: i64 = match origin {
                            2 => pos as i64 + where_pos as i64,
                            3 => {
                                return SeekOut::Err(
                                    "whence = \"end\" is not implemented for gzfile connections".into(),
                                );
                            }
                            _ => where_pos as i64,
                        };
                        if target < pos as i64 {
                            return SeekOut::WarnPos(
                                "seek on a gzfile connection returned an internal error".into(),
                                pos as f64,
                            );
                        }
                        let mut pad = (target as u64) - pos;
                        let zeros = [0u8; 4096];
                        while pad > 0 {
                            let chunk = (pad as usize).min(zeros.len());
                            if w.write_data(&zeros[..chunk]).is_err() {
                                return SeekOut::WarnPos(
                                    "seek on a gzfile connection returned an internal error".into(),
                                    pos as f64,
                                );
                            }
                            pad -= chunk as u64;
                        }
                        SeekOut::Pos(pos as f64)
                    }
                    None => SeekOut::Err("connection is not open".into()),
                }
            }
            Imp::Raw(r) => {
                let oldpos = r.pos;
                if where_pos.is_nan() {
                    return SeekOut::Pos(oldpos as f64);
                }
                let newpos = match origin {
                    2 => oldpos as f64 + where_pos,
                    3 => r.data.len() as f64 + where_pos,
                    _ => where_pos,
                };
                if newpos < 0.0 || newpos > r.data.len() as f64 {
                    return SeekOut::Err("attempt to seek outside the range of the raw connection".into());
                }
                r.pos = newpos as usize;
                SeekOut::Pos(oldpos as f64)
            }
            Imp::Text(_) | Imp::OutText(_) => SeekOut::Err("seek is not relevant for text connection".into()),
            _ => SeekOut::Err("'seek' not enabled for this connection".into()),
        }
    })?;
    match out {
        SeekOut::Pos(p) => Ok(p),
        SeekOut::WarnPos(w, p) => {
            cx.warning(&w)?;
            Ok(p)
        }
        SeekOut::Err(m) => Err(cx.error(&m)),
    }
}

// R: connections.c:file_truncate, raw_truncate, null_truncate
fn conn_truncate_cx(cx: &mut Cx, n: i32) -> RResult<()> {
    let r = with_conn(cx, n, |c| {
        let (isopen, canwrite) = (c.isopen(), c.canwrite());
        match &mut c.imp {
            Imp::File(f) => {
                use std::io::Seek;
                if !isopen || !canwrite {
                    return Err("can only truncate connections open for writing".to_string());
                }
                let Some(fp) = f.fp.as_mut() else {
                    return Err("can only truncate connections open for writing".to_string());
                };
                if !f.last_was_write {
                    f.rpos = fp.ftello();
                }
                let size = fp.fd().stream_position().map_err(|_| "file truncation failed".to_string())?;
                fp.fd().set_len(size).map_err(|_| "file truncation failed".to_string())?;
                f.last_was_write = true;
                f.wpos = fp.ftello();
                Ok(())
            }
            Imp::Raw(r) => {
                if !canwrite {
                    return Err("truncation not enabled for this connection".to_string());
                }
                r.data.truncate(r.pos);
                Ok(())
            }
            _ => Err("truncation not enabled for this connection".to_string()),
        }
    })?;
    r.map_err(|m| cx.error(&m))
}

// R: connections.c:file_fflush, null_fflush, gzfile_fflush, stdout_fflush,
//    stderr_fflush
fn conn_fflush(c: &mut Conn) -> Option<c_int> {
    match &mut c.imp {
        Imp::File(f) => Some(f.fp.as_mut().map_or(0, |fp| fp.fflush())),
        Imp::Std => None,
        Imp::Text(_)
        | Imp::OutText(_)
        | Imp::Raw(_)
        | Imp::Fifo(_)
        | Imp::Sock(_)
        | Imp::ServSock(_)
        | Imp::Url(_)
        | Imp::Gz(_)
        | Imp::Bz(_)
        | Imp::Xz(_)
        | Imp::Gzcon(_)
        | Imp::Custom => Some(0),
        Imp::Pipe(p) => {
            if let Some(stdin) = p.stdin.as_mut() {
                let _ = stdin.flush();
            }
            Some(0)
        }
    }
}

// R: connections.c:do_flush
pub fn do_flush(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "flush", 1, true)?;
    let i = conn_number(cx, args.root(0))?;
    let r = with_conn(cx, i, |c| if c.canwrite() { Some(conn_fflush(c)) } else { None })?;
    if r == Some(None) {
        cx.flush_console();
    }
    sync_outtext_slot(cx, i)?;
    out.set(cx, cx.nil());
    Ok(())
}

pub fn rconn_fgetc(cx: &mut Cx, con: *mut RconnC) -> RResult<c_int> {
    let ours = our_fgetc(cx);
    let n = slot_c(cx, con)?;
    fgetc_cx_r(cx, n, |c| conn_fgetc(c, ours))
}

pub fn rconn_fgetc_slot(cx: &mut Cx, n: i32) -> RResult<c_int> {
    let ours = our_fgetc(cx);
    fgetc_cx_r(cx, n, |c| conn_fgetc(c, ours))
}

/// Fill `dst` with up to `dst.len()` bytes as `Rconn_fgetc` would return them
/// (with CR/CRLF mapped to LF, pushback/iconv/gzip/warnings respected).
/// Returns `0` only at EOF. Callers must only use this when reading to EOF
/// (e.g. `count.fields`) so unread tail bytes are never over-consumed.
pub fn rconn_fgetc_chunk_slot(cx: &mut Cx, n: i32, dst: &mut [u8]) -> RResult<usize> {
    if dst.is_empty() {
        return Ok(0);
    }
    cx.check_user_interrupt()?;
    let ours = our_fgetc(cx);
    let mut written = 0usize;
    loop {
        enum Step {
            Filled,
            Eof,
            Need,
            Warn(String),
            Msg(String),
        }
        let step = with_conn(cx, n, |c| {
            while written < dst.len() {
                if let Some((avail, is_text_ff)) = c.fast_read_avail(ours) {
                    if avail.is_empty() {
                        return Step::Eof;
                    }
                    let limit = avail.len().min(dst.len() - written);
                    let chunk = &avail[..limit];
                    let cr_or_ff =
                        if is_text_ff { memchr::memchr2(b'\r', 0xFF, chunk) } else { memchr::memchr(b'\r', chunk) };
                    match cr_or_ff {
                        None => {
                            dst[written..written + limit].copy_from_slice(chunk);
                            c.fast_consume(limit);
                            written += limit;
                        }
                        Some(idx) => {
                            let b = chunk[idx];
                            if idx > 0 {
                                dst[written..written + idx].copy_from_slice(&chunk[..idx]);
                                written += idx;
                            }
                            c.fast_consume(idx + 1);
                            if is_text_ff && b == 0xFF {
                                return Step::Eof;
                            }
                            match after_cr(c) {
                                Ok(R_EOF) => return Step::Eof,
                                Ok(ch) => {
                                    dst[written] = ch as u8;
                                    written += 1;
                                }
                                Err(FgetcErr::Need) => return Step::Need,
                                Err(FgetcErr::Warn(m)) => return Step::Warn(m),
                                Err(FgetcErr::Msg(m)) => return Step::Msg(m),
                            }
                        }
                    }
                    continue;
                }
                match conn_fgetc(c, ours) {
                    Ok(R_EOF) => return Step::Eof,
                    Ok(ch) => {
                        dst[written] = ch as u8;
                        written += 1;
                    }
                    Err(FgetcErr::Need) => return Step::Need,
                    Err(FgetcErr::Warn(m)) => return Step::Warn(m),
                    Err(FgetcErr::Msg(m)) => return Step::Msg(m),
                }
            }
            Step::Filled
        })?;
        match step {
            Step::Filled | Step::Eof => return Ok(written),
            Step::Msg(m) => return Err(cx.error(&m)),
            Step::Warn(m) => {
                cx.warning(&m)?;
                if written > 0 {
                    return Ok(written);
                }
            }
            Step::Need => {
                if written > 0 {
                    return Ok(written);
                }
                match drive_need(cx, n)? {
                    Ok(()) => {}
                    Err(m) => return Err(cx.error(&m)),
                }
            }
        }
    }
}

/// The address of the C API's `fgetc` method (none before it is installed,
/// as a connection's own `c.fgetc` is then): [`conn_fgetc`]'s check that C
/// did not replace a connection's method.
fn our_fgetc(cx: &Cx) -> Option<usize> {
    table(cx).c_methods.get().map(|m| m.fgetc as usize)
}

/// `Rconn_fgetc(con)`: a character saved by a look-ahead, else the
/// pushback's (a line popped at its end), else the stream's next, a CR or
/// CRLF read as LF. `ours` is [`our_fgetc`]: a `fgetc` method C replaced is
/// not robigo's. A gzip stream's read is asked for ([`FgetcErr::Need`]),
/// and the fgetc made again after it.
impl Conn {
    /// Whether `conn_fgetc` yields a pending character before reading from
    /// the underlying stream. Kept next to [`conn_fgetc`] and shared by
    /// `Shared::getc_slow`'s drain guard and `read_to_end`'s pre-stream loop.
    fn pending_fgetc(&mut self) -> bool {
        self.cr_pending
            || self.c.save2 != crate::rconn::NO_SAVE
            || self.push_back_len() > 0
            || self.c.save != crate::rconn::NO_SAVE
    }

    /// Borrow a chunk of raw unread bytes directly when no pushback, saved
    /// byte, unread buffer, iconv, or custom `fgetc` is active; a connection
    /// with an `RconnC::buff` is served from that buffer, filled in-borrow
    /// when empty (`None` if reading needs `Cx`, such as a gzip connection).
    /// Returns `Some((slice, is_text_eof_ff))`, where `slice.is_empty()` means
    /// EOF for `File`/`Raw`/`Text`, and `None` means the caller must use
    /// [`conn_fgetc`].
    #[inline]
    pub(crate) fn fast_read_avail(&mut self, ours: Option<usize>) -> Option<(&[u8], bool)> {
        if self.pending_fgetc()
            || self.ready.is_some()
            || !self.c.inconv.is_null()
            || self.inconv.is_some()
            || self.is_custom()
            || self.c.fgetc.map(|f| f as usize) != ours
        {
            return None;
        }
        let canread = self.canread();
        if matches!(self.imp, Imp::Text(_) | Imp::Raw(_) | Imp::OutText(_)) {
            return match &mut self.imp {
                Imp::Raw(r) if canread => Some((&r.data[r.pos..], false)),
                Imp::Text(t) => Some((&t.data[t.cur..], true)),
                _ => None,
            };
        }
        if !self.c.buff.is_null() {
            if self.c.buff_pos == self.c.buff_stored_len {
                if self.needs_cx_read() {
                    return None;
                }
                match buff_fill_held(self, &mut Vec::new(), false) {
                    Ok(0) => return Some((&[], false)),
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
            return Some((&self.buff[self.c.buff_pos..self.c.buff_stored_len], false));
        }
        match &mut self.imp {
            Imp::File(f) => f.to_read().map(|fp| (fp.read_avail(), false)),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn fast_consume(&mut self, n: usize) {
        match &mut self.imp {
            Imp::Raw(r) => {
                r.pos += n;
                return;
            }
            Imp::Text(t) => {
                t.cur += n;
                return;
            }
            _ => {}
        }
        if !self.c.buff.is_null() {
            debug_assert!(self.c.buff_pos + n <= self.c.buff_stored_len);
            self.c.buff_pos += n;
            return;
        }
        if let Imp::File(f) = &mut self.imp
            && let Some(fp) = f.to_read()
        {
            fp.consume(n);
            return;
        }
        unreachable!("fast_consume called without fast_read_avail");
    }
}

// R: connections.c:Rconn_fgetc
pub(crate) fn conn_fgetc(c: &mut Conn, ours: Option<usize>) -> Result<c_int, FgetcErr> {
    if c.cr_pending {
        // the character after a CR, which a gzip read was made for
        c.cr_pending = false;
        return after_cr(c);
    }
    if c.c.save2 != crate::rconn::NO_SAVE {
        let v = c.c.save2;
        c.c.save2 = crate::rconn::NO_SAVE;
        return Ok(v);
    }
    let n = c.push_back_len();
    if n == 0 {
        // map CR or CRLF to LF
        if c.c.save != crate::rconn::NO_SAVE {
            let v = c.c.save;
            c.c.save = crate::rconn::NO_SAVE;
            return Ok(v);
        }
        if !c.is_custom() && c.c.fgetc.map(|f| f as usize) != ours {
            return Err(FgetcErr::Msg("robigo: a connection whose fgetc C replaced is not implemented yet".to_owned()));
        }
        let v = dummy_fgetc(c)?;
        if v == b'\r' as c_int {
            return after_cr(c);
        }
        return Ok(v);
    }
    let line = c.push_back[n - 1].as_bytes_with_nul();
    let pos = c.c.pos_push_back.max(0) as usize;
    let Some(&b) = line.get(pos) else {
        return Err(FgetcErr::Msg("robigo: a pushback position C set past its line is not implemented yet".to_owned()));
    };
    c.c.pos_push_back += 1;
    if pos + 1 >= line.len() - 1 {
        // last character on a line, so pop the line
        c.push_back.pop();
        c.sync_push_back();
        c.c.pos_push_back = 0;
    }
    Ok(b as c_int)
}

/// Rconn_fgetc after a CR: LF for CRLF, else LF with the next character
/// saved (a second CR saved as LF).
// R: connections.c:Rconn_fgetc
pub(crate) fn after_cr(c: &mut Conn) -> Result<c_int, FgetcErr> {
    let v = match dummy_fgetc(c) {
        Err(FgetcErr::Need) => {
            c.cr_pending = true;
            return Err(FgetcErr::Need);
        }
        Err(FgetcErr::Warn(m)) => {
            c.cr_pending = true;
            return Err(FgetcErr::Warn(m));
        }
        r => r?,
    };
    if v != b'\n' as c_int {
        c.c.save = if v != b'\r' as c_int { v } else { b'\n' as c_int };
        return Ok(b'\n' as c_int);
    }
    Ok(v)
}

// ---- gzip, as gzio.h has it -------------------------------------------------

enum Header {
    Ok,
    Transparent,
    Bad,
    Eof,
}

/// `(size_t)(int)-1`: R_gzread's -1 as `gzfile_read`'s count of bytes. A
/// count of items is it divided by the item's size, as GNU R's is.
pub(crate) const GZ_NEG: usize = usize::MAX;

const GZ_INVALID: &str = "invalid or incomplete compressed data";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Zerr {
    Ok,
    StreamEnd,
    DataError,
    Errno,
    BufError,
    StreamError,
}

/// Which of GNU R's two gzip readers: `R_gzread` (a gzfile) or
/// `gzcon_read` (a gzcon). They differ at a damaged stream: R_gzread warns
/// and returns -1 once it is in error; gzcon_read prints a bad CRC to the
/// console, warns about trailing data, and goes on reading.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GzKind {
    File,
    Con,
}

/// What a step of a [`GzReader`]'s read leaves its caller: the count, or
/// what GNU R's reader does in the middle of the read, `warning(msg)` or
/// `REprintf(text)`, after which the caller resumes the read
/// ([`GzReader::resume`]). The stream's state is GNU R's at that point: a
/// handler that reads the connection sees it so, and one that leaves the
/// read (an exiting handler, `options(warn = 2)`) leaves it so, as GNU R's
/// `warning()` longjmps out of the read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GzStep {
    Done(usize),
    /// gzcon_read's count returned as it is, not divided by the item size:
    /// `avail_in` after the wrapped connection's negative count, and the
    /// transparent branch's `avail_out` when `(int) avail_out < 0`.
    Whole(usize),
    Warn(&'static str, Cont),
    WarnOwned(String, Cont),
    Print(String, Cont),
    UrlError(String),
    Interrupted(usize),
    /// A gzcon's read of the connection it wraps held something (a
    /// warning there): the read stopped before it used the bytes, for the
    /// caller to give that and go on ([`GzReader::read_on`]); a warning
    /// that leaves leaves the gzcon as GNU R's longjmp out of `icon->read`
    /// does ([`Undo::GzconInput`]).
    Again,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cont {
    Ret(usize),
    Then { z: Option<Zerr>, n: usize },
}

#[derive(Debug)]
enum Act {
    Warn(&'static str),
    Print(String),
    /// gzcon_read's return of a wrapped connection's negative count as
    /// `(uInt) avail_in`, undivided ([`GzStep::Whole`]).
    Whole(usize),
    Err(std::io::Error),
    Pause,
}

/// Where the loop stops: the stream's state there (before anything is
/// warned or printed), what GNU R's reader then warns or prints, and the
/// state it sets after that. A stop found inflating ahead into the block
/// ([`GzReader::ahead`]) is reached by the read that would have met it
/// inflating in place.
#[derive(Debug)]
struct Stop {
    z_err: Zerr,
    act: Option<Act>,
    then: Option<Zerr>,
    held: Vec<Held>,
}

impl Stop {
    fn at(z_err: Zerr) -> Stop {
        Stop { z_err, act: None, then: None, held: Vec::new() }
    }

    fn act(z_err: Zerr, act: Act, then: Option<Zerr>) -> Stop {
        Stop { z_err, act: Some(act), then, held: Vec::new() }
    }
}

trait GzSrc {
    fn src_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;

    fn held(&mut self) -> Option<&mut Vec<Held>> {
        None
    }
}

impl<T: Read> GzSrc for T {
    fn src_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if n == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(n)
    }
}

/// R_gzread and gzcon_read: a gzip reader over `src` that takes a stream
/// without the magic as uncompressed (`transparent`, when `allow`),
/// concatenated members, and stops at trailing data that is not a member.
/// A read returns the bytes it made, or [`GZ_NEG`] for R_gzread's -1, in
/// steps: what GNU R's reader warns or prints as it reads ([`GzStep`]).
/// When `seek` and `tell` on gz connections are ported: a seek drops the
/// block buffer (`obuf`, `opos`, `oend`, `ahead`), and `tell` is a position
/// counted across members and transparent reads (gzio.h's `s->out`, which
/// `R_gztell` returns), less the bytes not yet read from the buffer
/// (`oend - opos`): not the inflater's `total_out`, which a new member
/// resets and a transparent read never moves.
struct GzReader<R> {
    src: R,
    kind: GzKind,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    src_eof: bool,
    ferror: bool,
    inflate: PooledDecompress,
    crc: Crc,
    transparent: bool,
    allow: bool,
    started: bool,
    z_err: Zerr,
    obuf: Vec<u8>,
    opos: usize,
    oend: usize,
    /// Where inflating the block stopped, at its boundary `oend`: the read
    /// that reaches it meets it (a member's trailer is checked when its
    /// last byte comes out, and inflate goes on to the next block header or
    /// symbol, and so to a bad one, with the output full).
    ahead: Option<Stop>,
    pending_src: Option<usize>,
    partial: Option<usize>,
    inflate_init: bool,
    /// gzcon_read returned a wrapped connection's negative count: GNU R's
    /// `avail_in` holds it, and its next read inflates a stale buffer.
    stale: bool,
    out_pos: u64,
}

impl<R: GzSrc> GzReader<R> {
    #[cfg(test)]
    fn new(src: R, kind: GzKind, allow: bool) -> GzReader<R> {
        Self::new_pooled(src, kind, allow, None)
    }

    fn new_pooled(src: R, kind: GzKind, allow: bool, pool: Option<GzDecompressPool>) -> GzReader<R> {
        GzReader {
            src,
            kind,
            buf: vec![0; Z_BUFSIZE],
            pos: 0,
            end: 0,
            src_eof: false,
            ferror: false,
            inflate: PooledDecompress::acquire(pool),
            crc: Crc::new(),
            transparent: false,
            allow,
            started: false,
            z_err: Zerr::Ok,
            obuf: Vec::new(),
            opos: 0,
            oend: 0,
            ahead: None,
            pending_src: None,
            partial: None,
            inflate_init: true,
            stale: false,
            out_pos: 0,
        }
    }

    /// Reset a `GzReader` after rewinding its source while reusing its
    /// `Decompress` instance and scratch buffers in place.
    fn reset(&mut self) {
        self.pos = 0;
        self.end = 0;
        self.src_eof = false;
        self.ferror = false;
        self.inflate.reset(false);
        self.crc = Crc::new();
        self.transparent = false;
        self.started = false;
        self.z_err = Zerr::Ok;
        self.obuf.clear();
        self.opos = 0;
        self.oend = 0;
        self.ahead = None;
        self.pending_src = None;
        self.partial = None;
        self.inflate_init = true;
        self.stale = false;
        self.out_pos = 0;
    }

    /// Rewind a `GzReader` onto a fresh source while reusing its `Decompress`
    /// instance and scratch buffers in place.
    #[cfg(test)]
    fn reset_with_src(&mut self, src: R) {
        self.src = src;
        self.reset();
    }

    /// One read of the source into `buf[at..]`: `fread`'s count (a failed
    /// read of a file is none, with `ferror` set), or the wrapped
    /// connection's; `None` for its negative `int`, gzcon's error.
    fn src_read_at(&mut self, at: usize) -> std::io::Result<Option<usize>> {
        let want = self.buf.len() - at;
        match self.src.src_read(&mut self.buf[at..]) {
            Ok(n) if n <= want => Ok(Some(n)),
            Ok(_) => Ok(None),
            Err(e) => match self.kind {
                GzKind::File => {
                    self.ferror = true;
                    Ok(Some(0))
                }
                GzKind::Con => Err(e),
            },
        }
    }

    fn fill(&mut self, msg: &str) -> std::io::Result<()> {
        if self.pos < self.end || self.src_eof {
            return Ok(());
        }
        let Some(n) = self.src_read_at(0)? else {
            // gzcon_byte assigns avail_in before it checks the count: a
            // negative one stays, 2^32 - 1 bytes of stale input
            self.stale = true;
            return Err(std::io::Error::other(msg.to_owned()));
        };
        self.pos = 0;
        self.end = n;
        if n == 0 {
            self.src_eof = true;
        }
        Ok(())
    }

    /// `get_byte(s)` / `gzcon_byte(priv)`: the next input byte, `EOF` (-1)
    /// at the end of the source. A file's failed read sets `*z` to
    /// `Z_ERRNO`; a wrapped connection's is GNU R's error.
    // R: gzio.h:get_byte, connections.c:gzcon_byte
    fn get_byte(&mut self, z: &mut Zerr) -> std::io::Result<c_int> {
        if self.src_eof {
            return Ok(-1);
        }
        self.fill("error reading from the connection")?;
        if self.ferror {
            self.ferror = false;
            *z = Zerr::Errno;
        }
        if self.pos == self.end {
            return Ok(-1);
        }
        self.pos += 1;
        Ok(self.buf[self.pos - 1] as c_int)
    }

    fn byte(&mut self) -> std::io::Result<Option<u8>> {
        let mut z = Zerr::Ok;
        let b = self.get_byte(&mut z)?;
        Ok(u8::try_from(b).ok())
    }

    fn peek2(&mut self) -> std::io::Result<Option<[u8; 2]>> {
        if self.end - self.pos < 2 {
            let rest = self.buf[self.pos..self.end].to_vec();
            self.buf[..rest.len()].copy_from_slice(&rest);
            self.pos = 0;
            self.end = rest.len();
            while self.end < 2 && !self.src_eof {
                // (gzcon_check_header checks the count before it assigns it)
                let Some(n) = self.src_read_at(self.end)? else {
                    return Err(std::io::Error::other("error reading from the connection"));
                };
                if n == 0 {
                    self.src_eof = true;
                }
                self.end += n;
            }
            if self.end < 2 {
                return Ok(None);
            }
        }
        Ok(Some([self.buf[self.pos], self.buf[self.pos + 1]]))
    }

    // R: gzio.h:check_header, connections.c:gzcon_check_header
    fn check_header(&mut self) -> std::io::Result<Header> {
        self.started = true;
        let h = match self.peek2()? {
            Some(h) => h,
            None => {
                if self.end > self.pos {
                    self.transparent = true;
                    return Ok(Header::Transparent);
                }
                return Ok(Header::Eof);
            }
        };
        if h != [0x1f, 0x8b] {
            self.transparent = true;
            return Ok(Header::Transparent);
        }
        self.pos += 2;
        let (Some(method), Some(flags)) = (self.byte()?, self.byte()?) else { return Ok(Header::Bad) };
        if method != 8 || flags & 0xE0 != 0 {
            return Ok(Header::Bad);
        }
        for _ in 0..6 {
            self.byte()?;
        }
        if flags & 0x04 != 0 {
            let lo = self.byte()?.unwrap_or(0) as usize;
            let hi = self.byte()?.unwrap_or(0) as usize;
            for _ in 0..(lo | hi << 8) {
                if self.byte()?.is_none() {
                    break;
                }
            }
        }
        for flag in [0x08, 0x10] {
            if flags & flag != 0 {
                while let Some(c) = self.byte()? {
                    if c == 0 {
                        break;
                    }
                }
            }
        }
        if flags & 0x02 != 0 {
            self.byte()?;
            self.byte()?;
        }
        if self.src_eof && self.pos >= self.end {
            return Ok(Header::Bad);
        }
        Ok(Header::Ok)
    }

    /// `getLong(s)`: four bytes little-endian as a `uLong`, an `EOF` among
    /// them counting as C's `(uLong) -1`; an `EOF` last sets `Z_DATA_ERROR`.
    // R: gzio.h:getLong
    fn get_long(&mut self, z: &mut Zerr) -> std::io::Result<u64> {
        let mut x = self.get_byte(z)? as i64 as u64;
        x = x.wrapping_add((self.get_byte(z)? as i64 as u64) << 8);
        x = x.wrapping_add((self.get_byte(z)? as i64 as u64) << 16);
        let c = self.get_byte(z)?;
        if c == -1 {
            *z = Zerr::DataError;
        }
        Ok(x.wrapping_add((c as i64 as u64) << 24))
    }

    /// A member's end (`inflate` returned `Z_STREAM_END`): its trailer
    /// checked and the next member's header read, as R_gzread or gzcon_read
    /// does. Where the loop stops (`Ok`, nothing to do: the next member is
    /// under way).
    // R: gzio.h:R_gzread, connections.c:gzcon_read
    fn member_end(&mut self) -> std::io::Result<Stop> {
        let sum = self.crc.sum() as u64;
        let mut z = Zerr::StreamEnd;
        match self.kind {
            GzKind::File => {
                // (getLong's EOF last sets Z_DATA_ERROR before the warning)
                if self.get_long(&mut z)? != sum {
                    return Ok(Stop::act(z, Act::Warn(GZ_INVALID), Some(Zerr::DataError)));
                }
                self.get_long(&mut z)?;
                // The uncompressed length may differ from what came out for
                // concatenated .gz files: check for such files
                match self.check_header()? {
                    Header::Ok => z = Zerr::Ok,
                    Header::Bad => z = Zerr::DataError,
                    Header::Transparent => {}
                    Header::Eof => self.transparent = false,
                }
                if self.ferror {
                    self.ferror = false;
                    z = Zerr::Errno;
                }
            }
            GzKind::Con => {
                let mut crc: u64 = 0;
                for _ in 0..4 {
                    crc >>= 8;
                    crc = crc.wrapping_add((self.get_byte(&mut z)? as i64 as u64) << 24);
                }
                if crc != sum {
                    // (z_err = Z_DATA_ERROR, then REprintf)
                    let text = format!("crc error {crc:x} {sum:x}\n");
                    return Ok(Stop::act(Zerr::DataError, Act::Print(text), None));
                }
                // get (and ignore) length
                for _ in 0..4 {
                    self.get_byte(&mut z)?;
                }
                match self.check_header()? {
                    Header::Ok => z = Zerr::Ok,
                    Header::Bad => z = Zerr::DataError,
                    Header::Transparent => {}
                    Header::Eof => self.transparent = false,
                }
                if self.transparent || z == Zerr::DataError {
                    let msg = "file stream has trailing content that appears not to be compressed by gzip";
                    return Ok(Stop::act(z, Act::Warn(msg), Some(Zerr::DataError)));
                }
            }
        }
        if z == Zerr::Ok {
            self.inflate.reset(false);
            self.crc = Crc::new();
        }
        Ok(Stop::at(z))
    }

    // R: gzio.h:R_gzread, connections.c:gzcon_read
    fn step(&mut self, dst: &mut [u8]) -> std::io::Result<(usize, Option<Stop>)> {
        if self.stale {
            // GNU R's avail_in is 2^32 - 1: no read of the source; a stream
            // never set up fails, and one set up inflates a stale buffer
            if !self.inflate_init {
                return Ok((0, Some(Stop::at(Zerr::StreamError))));
            }
            return Err(std::io::Error::other(
                "robigo: a gzcon read after its connection's read failed is not implemented yet",
            ));
        }
        if self.pending_src.is_some() || (self.pos == self.end && !self.src_eof) {
            let n = match self.pending_src.take() {
                Some(n) => n,
                None => {
                    let before = self.src.held().map_or(0, |h| h.len());
                    let n = match self.src.src_read(&mut self.buf) {
                        Ok(n) => n,
                        Err(e) if self.kind == GzKind::Con => return Err(e),
                        Err(_) => {
                            self.ferror = true;
                            0
                        }
                    };
                    // the read warned: the gzcon stops before it uses the
                    // bytes, as GNU R's warning() is inside icon->read
                    if let Some(h) = self.src.held()
                        && h.len() > before
                    {
                        for e in &mut h[before..] {
                            e.undo_at_gzcon(Undo::GzconInput);
                        }
                        self.pending_src = Some(n);
                        return Ok((0, Some(Stop::act(self.z_err, Act::Pause, None))));
                    }
                    n
                }
            };
            if n > self.buf.len() {
                // `(int) avail_in < 0`: return avail_in
                self.stale = true;
                return Ok((0, Some(Stop::act(self.z_err, Act::Whole(n as u32 as usize), None))));
            }
            self.pos = 0;
            self.end = n;
            if n == 0 {
                self.src_eof = true;
            }
        }
        if !self.inflate_init {
            return Ok((0, Some(Stop::at(Zerr::StreamError))));
        }
        if self.ferror {
            self.ferror = false;
            return Ok((0, Some(Stop::at(Zerr::Errno))));
        }
        let before_in = self.inflate.total_in();
        let before_out = self.inflate.total_out();
        let r = self.inflate.decompress(&self.buf[self.pos..self.end], dst, FlushDecompress::None);
        let used = (self.inflate.total_in() - before_in) as usize;
        let made = (self.inflate.total_out() - before_out) as usize;
        self.pos += used;
        self.crc.update(&dst[..made]);
        let stop = match r {
            Err(_) => Stop::at(Zerr::DataError),
            Ok(Status::StreamEnd) => {
                // the member's end reads the source: what it held, and an
                // error GNU R raises there (the state Z_STREAM_END), are
                // the stop's, met by the read that reaches it
                let from = self.src.held().map_or(0, |h| h.len());
                let mut stop = match self.member_end() {
                    Ok(stop) => stop,
                    Err(e) if self.kind == GzKind::Con => Stop::act(Zerr::StreamEnd, Act::Err(e), None),
                    Err(e) => return Err(e),
                };
                if let Some(h) = self.src.held() {
                    stop.held = h.split_off(from);
                    for e in &mut stop.held {
                        e.undo_at_gzcon(Undo::GzconEnd);
                    }
                }
                stop
            }
            Ok(Status::BufError) => Stop::at(Zerr::BufError),
            Ok(Status::Ok) => Stop::at(Zerr::Ok),
        };
        if stop.z_err != Zerr::Ok || stop.act.is_some() || self.src_eof || !stop.held.is_empty() {
            return Ok((made, Some(stop)));
        }
        Ok((made, None))
    }

    fn reach(&mut self, stop: Stop, n: usize) -> std::io::Result<GzStep> {
        self.z_err = stop.z_err;
        if !stop.held.is_empty()
            && let Some(h) = self.src.held()
        {
            h.extend(stop.held);
        }
        Ok(match stop.act {
            None => self.finish(n),
            Some(Act::Warn(m)) => GzStep::Warn(m, Cont::Then { z: stop.then, n }),
            Some(Act::Print(t)) => GzStep::Print(t, Cont::Then { z: stop.then, n }),
            Some(Act::Whole(v)) => GzStep::Whole(v),
            Some(Act::Err(e)) => return Err(e),
            Some(Act::Pause) => {
                self.partial = Some(n);
                GzStep::Again
            }
        })
    }

    fn finish(&mut self, n: usize) -> GzStep {
        if self.kind == GzKind::File && n == 0 {
            match self.z_err {
                Zerr::DataError => return GzStep::Warn(GZ_INVALID, Cont::Ret(GZ_NEG)),
                Zerr::Errno => return GzStep::Warn("error reading the file", Cont::Ret(GZ_NEG)),
                _ => {}
            }
        }
        GzStep::Done(n)
    }

    fn resume(&mut self, cont: Cont) -> GzStep {
        match cont {
            Cont::Ret(v) => GzStep::Done(v),
            Cont::Then { z, n } => {
                if let Some(z) = z {
                    self.z_err = z;
                }
                self.finish(n)
            }
        }
    }

    /// Copy what the block holds into `out[n..]`: the new count, and the
    /// stop found ahead ([`GzReader::ahead`]) if the copy reached it, which
    /// a read reaching the block's boundary does.
    fn from_block(&mut self, out: &mut [u8], n: usize) -> (usize, Option<Stop>) {
        let left = self.oend - self.opos;
        let want = out.len() - n;
        let k = left.min(want);
        out[n..n + k].copy_from_slice(&self.obuf[self.opos..self.opos + k]);
        self.opos += k;
        if want > 0 && want >= left {
            return (n + k, self.ahead.take());
        }
        (n + k, None)
    }

    /// A read of a stream that is not gzip: the bytes in the input buffer,
    /// then the source's, counted as GNU R's `uInt avail_out` counts them (a
    /// wrapped connection's -1 is `(uInt) -1` bytes: the count is one short,
    /// or a `size_t` count past what was asked for).
    // R: gzio.h:R_gzread, connections.c:gzcon_read
    fn transparent_read(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        // (the connection layer refuses a larger block: "too large a block
        // specified")
        debug_assert!(out.len() as u64 <= u32::MAX as u64);
        let len = out.len() as u32;
        let k = (self.end - self.pos).min(out.len());
        out[..k].copy_from_slice(&self.buf[self.pos..self.pos + k]);
        self.pos += k;
        let mut avail_out = len - k as u32;
        if avail_out > 0 {
            if self.kind == GzKind::File && (avail_out as usize) < self.buf.len() {
                if !self.src_eof {
                    // Refill the 16 KiB input buffer like GNU R's buffered `FILE *`
                    // instead of issuing tiny unbuffered `read(2)` syscalls.
                    let n = self.src.src_read(&mut self.buf).unwrap_or(0);
                    self.pos = 0;
                    self.end = n;
                    let take = n.min(avail_out as usize);
                    out[k..k + take].copy_from_slice(&self.buf[..take]);
                    self.pos = take;
                    avail_out -= take as u32;
                }
            } else {
                let got = match self.src.src_read(&mut out[k..]) {
                    Ok(m) => m as u32,
                    Err(e) if self.kind == GzKind::Con => return Err(e),
                    // (fread's error is not looked at)
                    Err(_) => 0,
                };
                avail_out = avail_out.wrapping_sub(got);
                if (avail_out as i32) < 0 {
                    // return (size_t) priv->s.avail_out, undivided
                    return Ok(GzStep::Whole(avail_out as usize));
                }
            }
        }
        // (size_t) len/size: after the wrapped connection's -1 with nothing
        // in the buffer, `(uInt) -1` divided
        let len = len.wrapping_sub(avail_out);
        if len == 0 {
            self.src_eof = true;
        }
        Ok(GzStep::Done(len as usize))
    }

    // R: gzio.h:R_gzread, connections.c:gzcon_read
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        if let Some(k) = self.read_fast(out) {
            return Ok(GzStep::Done(k));
        }
        let step = self.read_slow(out)?;
        if let GzStep::Done(k) = step
            && k != GZ_NEG
        {
            self.out_pos = self.out_pos.saturating_add(k as u64);
        }
        Ok(step)
    }

    /// A read the block serves short of its boundary: R_gzread would
    /// inflate these bytes and return (the block holds bytes only while
    /// the stop found filling it is not reached, so the state is no error).
    #[inline(always)]
    fn read_fast(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.transparent && self.z_err == Zerr::Ok {
            let left = self.end - self.pos;
            if out.len() <= left {
                out.copy_from_slice(&self.buf[self.pos..self.pos + out.len()]);
                self.pos += out.len();
                self.out_pos = self.out_pos.saturating_add(out.len() as u64);
                return Some(out.len());
            }
            return None;
        }
        let left = self.oend - self.opos;
        if out.len() < left {
            out.copy_from_slice(&self.obuf[self.opos..self.opos + out.len()]);
            self.opos += out.len();
            self.out_pos = self.out_pos.saturating_add(out.len() as u64);
            return Some(out.len());
        }
        None
    }

    #[inline(never)]
    fn read_slow(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        if !self.started {
            // R_gzopen's check_header (gzcon_open checks it itself)
            match self.check_header()? {
                Header::Ok | Header::Eof => {}
                Header::Transparent if self.allow => {}
                Header::Transparent | Header::Bad => self.z_err = Zerr::DataError,
            }
            if self.ferror {
                self.ferror = false;
                self.z_err = Zerr::Errno;
            }
        }
        match (self.kind, self.z_err) {
            (GzKind::File, Zerr::DataError) => return Ok(GzStep::Warn(GZ_INVALID, Cont::Ret(GZ_NEG))),
            (GzKind::File, Zerr::Errno) => return Ok(GzStep::Warn("error reading the file", Cont::Ret(GZ_NEG))),
            (_, Zerr::StreamEnd) => return Ok(GzStep::Done(0)),
            _ => {}
        }
        self.read_from(out, 0)
    }

    fn read_on(&mut self, out: &mut [u8]) -> std::io::Result<GzStep> {
        let n = self.partial.take().unwrap_or(0);
        let step = self.read_from(out, n)?;
        if let GzStep::Done(k) = step
            && k != GZ_NEG
        {
            self.out_pos = self.out_pos.saturating_add(k as u64);
        }
        Ok(step)
    }

    fn read_from(&mut self, out: &mut [u8], n: usize) -> std::io::Result<GzStep> {
        let (mut n, mut stop) = self.from_block(out, n);
        loop {
            if let Some(st) = &stop
                && st.z_err == Zerr::Ok
                && st.act.is_none()
                && !self.src_eof
            {
                let st = stop.take().expect("a stop");
                if let Some(h) = self.src.held() {
                    h.extend(st.held);
                }
            }
            if n >= out.len() || stop.is_some() {
                break;
            }
            if self.transparent {
                return self.transparent_read(out);
            }
            if out.len() - n >= Z_BUFSIZE {
                // a large read: inflated in place, a stop met at once
                let (made, st) = self.step(&mut out[n..])?;
                n += made;
                stop = st;
            } else {
                // a small one: a block into the buffer, then from there
                let mut ob = std::mem::take(&mut self.obuf);
                ob.resize(Z_BUFSIZE, 0);
                let st = self.step(&mut ob);
                self.obuf = ob;
                let (made, st) = st?;
                (self.opos, self.oend, self.ahead) = (0, made, st);
                (n, stop) = self.from_block(out, n);
            }
        }
        match stop {
            Some(stop) => self.reach(stop, n),
            None => Ok(self.finish(n)),
        }
    }

    fn undo(&mut self, u: Undo) {
        if matches!(u, Undo::None | Undo::Fill) {
            return;
        }
        self.partial = None;
        match u {
            Undo::None | Undo::Fill => {}
            // avail_in never assigned: no input, the read's bytes lost
            Undo::GzconInput => {
                self.pending_src = None;
                self.pos = self.end;
            }
            // left in gzcon_byte or gzcon_check_header: Z_STREAM_END
            Undo::GzconEnd => {
                self.z_err = Zerr::StreamEnd;
                self.opos = self.oend;
                self.ahead = None;
            }
            // left in gzcon_open's first read: no input, no inflateInit2,
            // and avail_in never assigned (gzcon_byte's longjmp is inside
            // icon->read)
            Undo::GzconOpen => {
                self.stale = false;
                (self.pos, self.end, self.src_eof) = (0, 0, false);
                self.transparent = false;
                self.inflate_init = false;
                self.pending_src = None;
                self.opos = self.oend;
                self.ahead = None;
            }
        }
    }

    fn z_err(&self) -> Zerr {
        self.z_err
    }

    fn set_z_err(&mut self, z: Zerr) {
        self.z_err = z;
    }
}

struct GzWriter<W: Write> {
    dst: W,
    deflate: compress::RawDeflate,
    crc: Crc,
    out: Vec<u8>,
    header: bool,
}

impl<W: Write> GzWriter<W> {
    // R: gzio.h:225 (gzfile uses MAX_MEM_LEVEL = 9; honored by RawDeflate's
    // system-libz backend, while the flate2 fallback fixes mem_level at 8).
    fn new(dst: W, level: u32) -> GzWriter<W> {
        GzWriter {
            dst,
            deflate: compress::RawDeflate::new(level, 9),
            crc: Crc::new(),
            out: Vec::with_capacity(Z_BUFSIZE),
            header: true,
        }
    }

    // R: connections.c:6314 (gzcon uses DEF_MEM_LEVEL = 8)
    fn without_header(dst: W, level: u32) -> GzWriter<W> {
        GzWriter {
            dst,
            deflate: compress::RawDeflate::new(level, 8),
            crc: Crc::new(),
            out: Vec::with_capacity(Z_BUFSIZE),
            header: false,
        }
    }

    fn put_header(&mut self) -> std::io::Result<()> {
        if self.header {
            self.header = false;
            self.dst.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, OS_CODE])?;
        }
        Ok(())
    }

    fn write_data(&mut self, mut data: &[u8]) -> std::io::Result<usize> {
        self.put_header()?;
        let n = data.len();
        self.crc.update(data);
        while !data.is_empty() {
            self.out.clear();
            let (used, _) = self.deflate.compress_vec(data, &mut self.out, false)?;
            data = &data[used..];
            self.dst.write_all(&self.out)?;
            if used == 0 && self.out.is_empty() {
                self.out.reserve(Z_BUFSIZE);
            }
        }
        Ok(n)
    }

    fn finish(mut self) -> std::io::Result<()> {
        self.put_header()?;
        loop {
            self.out.clear();
            self.out.reserve(Z_BUFSIZE);
            let (_, done) = self.deflate.compress_vec(&[], &mut self.out, true)?;
            self.dst.write_all(&self.out)?;
            if done {
                break;
            }
        }
        let mut t = [0u8; 8];
        t[..4].copy_from_slice(&self.crc.sum().to_le_bytes());
        t[4..].copy_from_slice(&(self.deflate.total_in() as u32).to_le_bytes());
        self.dst.write_all(&t)?;
        self.dst.flush()
    }
}

// ---- the table ----------------------------------------------------------------

// R: connections.c:NextConnection
fn next_connection(cx: &mut Cx) -> RResult<usize> {
    let free = table(cx).slots.borrow().iter().skip(3).position(|c| c.is_none()).map(|i| i + 3);
    match free {
        Some(i) => Ok(i),
        None => {
            cx.collect();
            crate::fin::run_pending_finalizers(cx);
            let free = table(cx).slots.borrow().iter().skip(3).position(|c| c.is_none()).map(|i| i + 3);
            free.ok_or_else(|| cx.error(&format!("all {NCONNECTIONS} connections are in use")))
        }
    }
}

// R: connections.c:getConnection
/// What `f`'s reads of a gzip stream gave R ([`GzEvent`]) is given when
/// it returns, before its result.
pub fn with_conn<T>(cx: &mut Cx, n: i32, f: impl FnOnce(&mut Conn) -> T) -> RResult<T> {
    let r = {
        let mut t = table(cx).slots.borrow_mut();
        usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref_mut()).map(f)
    };
    r.ok_or_else(|| cx.error("invalid connection"))
}

pub fn read_exact(cx: &mut Cx, n: i32, buf: &mut [u8], msg: &str) -> RResult<()> {
    let r = with_conn(cx, n, |c| {
        if !c.isopen() {
            return Err("connection is not open".to_string());
        }
        if !c.canread() {
            return Err("cannot read from this connection".to_string());
        }
        Ok(())
    })?;
    r.map_err(|m| cx.error(&m))?;
    let m = match conn_read_cx(cx, n, buf)? {
        Ok(k) if k == buf.len() => return Ok(()),
        Ok(_) => msg.to_string(),
        Err(e) if e.kind() == std::io::ErrorKind::Other => e.to_string(),
        Err(_) => msg.to_string(),
    };
    Err(cx.error(&m))
}

pub fn read_upto(cx: &mut Cx, n: i32, buf: &mut [u8]) -> RResult<usize> {
    match conn_read_cx(cx, n, buf)? {
        Ok(k) => Ok(k),
        Err(e) if e.raw_os_error().is_none() => Err(cx.error(&e.to_string())),
        Err(_) => Ok(0),
    }
}

pub(crate) fn raise_pending(cx: &mut Cx, n: i32, held: Vec<Held>) -> RResult<()> {
    let id = with_conn_quiet(cx, n, |c| c.id).unwrap_or(0);
    raise_held(cx, n, id, held)
}

/// `InBytesConn`: exactly `buf.len()` bytes from connection `n`
/// (`CheckInConn`'s messages, then "error reading from connection"). A
/// text connection is read through its buffer, as `Rconn_fgetc` reads it
/// (a fill's error is "error reading from the connection"). What a gzip
/// stream's reads warn or print is held in `held` ([`Held`]): the caller
/// is reading into objects no R code may see yet.
// R: serialize.c:InBytesConn, CheckInConn; connections.c:buff_fgetc
pub(crate) fn read_raw(cx: &Cx, n: i32, buf: &mut [u8], held: &mut Vec<Held>) -> Result<(), String> {
    let allow_intr = !cx.interrupts_suspended();
    let mut t = table(cx).slots.borrow_mut();
    let Some(c) = usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref_mut()) else {
        return Err("invalid connection".into());
    };
    if !c.isopen() {
        return Err("connection is not open".into());
    }
    if !c.canread() {
        return Err("cannot read from this connection".into());
    }
    if c.text() {
        // R: serialize.c:InCharConn: text-mode unserialize reads through
        // Rconn_fgetc (CR look-ahead, and R_EOF (-1) becomes 0xFF) (#1091).
        let ours = our_fgetc(cx);
        for dst in buf.iter_mut() {
            loop {
                match conn_fgetc(c, ours) {
                    Ok(v) => {
                        *dst = v as u8;
                        break;
                    }
                    Err(FgetcErr::Warn(m)) => held.push(Held::WarnOwned(m)),
                    Err(FgetcErr::Msg(m)) => return Err(m),
                    Err(FgetcErr::Need) => {
                        if !c.c.buff.is_null() {
                            match buff_fill_held(c, held, allow_intr) {
                                Ok(0) => c.ready = Some(R_EOF),
                                Ok(_) => {}
                                Err(e) if e.raw_os_error().is_none() => return Err(e.to_string()),
                                Err(_) => return Err("error reading from the connection".into()),
                            }
                        } else {
                            let mut one = [0u8; 1];
                            match conn_read_raw_held(c, &mut one, 0, held, allow_intr) {
                                Ok(0) => c.ready = Some(R_EOF),
                                Ok(_) => c.ready = Some(one[0] as c_int),
                                Err(e) if e.raw_os_error().is_none() => return Err(e.to_string()),
                                Err(_) => return Err("error reading from the connection".into()),
                            }
                        }
                    }
                }
            }
        }
        return Ok(());
    }
    if !c.c.buff.is_null() {
        let mut k = 0;
        while k < buf.len() {
            k += from_buffer(c, &mut buf[k..]);
            if k == buf.len() {
                break;
            }
            match buff_fill_held(c, held, allow_intr) {
                Ok(0) => return Err("error reading from connection".into()),
                Ok(_) => {}
                Err(e) if e.raw_os_error().is_none() => return Err(e.to_string()),
                Err(_) => return Err("error reading from the connection".into()),
            }
        }
        return Ok(());
    }
    // (a binary connection: con->read)
    match conn_read_raw_held(c, buf, 0, held, allow_intr) {
        Ok(k) if k == buf.len() => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::Other => Err(e.to_string()),
        _ => Err("error reading from connection".into()),
    }
}

fn borrow_gz_before<R>(r: &mut GzReader<R>, need: usize, dst: &mut Vec<u8>) -> Option<Result<usize, String>> {
    if r.transparent && r.z_err == Zerr::Ok {
        let left = r.end - r.pos;
        if left >= need {
            let take = if dst.try_reserve(left).is_ok() {
                left
            } else if dst.try_reserve(need).is_ok() {
                need
            } else {
                return Some(Err("cannot allocate memory to read from connection".into()));
            };
            dst.extend_from_slice(&r.buf[r.pos..r.pos + take]);
            r.pos += take;
            r.out_pos = r.out_pos.saturating_add(take as u64);
            return Some(Ok(take - need));
        }
    } else {
        let left = r.oend - r.opos;
        if left > need {
            let take = left - 1;
            let take = if dst.try_reserve(take).is_ok() {
                take
            } else if dst.try_reserve(need).is_ok() {
                need
            } else {
                return Some(Err("cannot allocate memory to read from connection".into()));
            };
            dst.extend_from_slice(&r.obuf[r.opos..r.opos + take]);
            r.opos += take;
            r.out_pos = r.out_pos.saturating_add(take as u64);
            return Some(Ok(take - need));
        }
    }
    None
}

fn borrow_gz_after<R>(r: &mut GzReader<R>, dst: &mut Vec<u8>) -> usize {
    if r.transparent && r.z_err == Zerr::Ok {
        let extra = r.end - r.pos;
        if extra > 0 && dst.try_reserve(extra).is_ok() {
            dst.extend_from_slice(&r.buf[r.pos..r.end]);
            r.pos = r.end;
            r.out_pos = r.out_pos.saturating_add(extra as u64);
            return extra;
        }
    } else {
        let left = r.oend - r.opos;
        if left > 1 {
            let extra = left - 1;
            if dst.try_reserve(extra).is_ok() {
                dst.extend_from_slice(&r.obuf[r.opos..r.opos + extra]);
                r.opos += extra;
                r.out_pos = r.out_pos.saturating_add(extra as u64);
                return extra;
            }
        }
    }
    0
}

fn unread_gz_reader<R>(r: &mut GzReader<R>, count: usize) {
    if r.transparent {
        if r.pos >= count {
            r.pos -= count;
            r.out_pos = r.out_pos.saturating_sub(count as u64);
        }
    } else if r.opos >= count {
        r.opos -= count;
        r.out_pos = r.out_pos.saturating_sub(count as u64);
    }
}

/// Drain up to `max_take` already-buffered non-CR bytes (and non-0xFF for
/// `Imp::Text`) from a text connection without running `conn_fgetc` per byte.
/// Never triggers syscalls or refills.
#[inline(never)]
fn text_drain_buffered(c: &mut Conn, ours: Option<usize>, dst: &mut Vec<u8>, max_take: usize) -> usize {
    if max_take == 0
        || c.pending_fgetc()
        || c.ready.is_some()
        || !c.c.inconv.is_null()
        || c.inconv.is_some()
        || c.is_custom()
        || c.c.fgetc.map(|f| f as usize) != ours
    {
        return 0;
    }
    if let Imp::Text(t) = &mut c.imp {
        let avail = &t.data[t.cur..];
        let limit = avail.len().min(max_take);
        let slice = &avail[..limit];
        let count = memchr::memchr2(b'\r', 0xFF, slice).unwrap_or(limit);
        if count > 0 && dst.try_reserve(count).is_ok() {
            dst.extend_from_slice(&slice[..count]);
            t.cur += count;
            return count;
        }
        return 0;
    }
    if matches!(c.imp, Imp::Raw(_) | Imp::OutText(_)) {
        return 0;
    }
    if !c.c.buff.is_null() {
        let avail = &c.buff[c.c.buff_pos..c.c.buff_stored_len];
        let limit = avail.len().min(max_take);
        let slice = &avail[..limit];
        let count = memchr::memchr(b'\r', slice).unwrap_or(limit);
        if count > 0 && dst.try_reserve(count).is_ok() {
            dst.extend_from_slice(&slice[..count]);
            c.c.buff_pos += count;
            return count;
        }
        return 0;
    }
    if let Imp::File(f) = &mut c.imp
        && let Some(fp) = f.to_read()
    {
        let avail = fp.buffered_avail();
        let limit = avail.len().min(max_take);
        let slice = &avail[..limit];
        let count = memchr::memchr(b'\r', slice).unwrap_or(limit);
        if count > 0 && dst.try_reserve(count).is_ok() {
            dst.extend_from_slice(&slice[..count]);
            fp.consume(count);
            return count;
        }
    }
    0
}

/// Like [`read_raw`], appending at least `need` bytes into `dst`, and also
/// borrowing already-buffered (or read-ahead) bytes for `gzfile`, `gzcon`,
/// `bzfile`, `xzfile`, `file`, `rawConnection`, `c.buff`, and text connections
/// (`textConnection`, `file("rt")`, `gzfile("rt")`, etc.) so streaming readers
/// (`readRDS`/`load`/`unserialize`) do not invoke FFI/read 4 bytes or 1 byte at
/// a time. Returns the number of extra bytes appended beyond `need`; the caller
/// must return any unconsumed suffix via [`unread_gz`] before leaving the
/// connection.
pub(crate) fn read_raw_buffered(
    cx: &Cx,
    n: i32,
    need: usize,
    dst: &mut Vec<u8>,
    held: &mut Vec<Held>,
) -> Result<usize, String> {
    const READAHEAD_CAP: usize = 32 * 1024;
    let allow_intr = !cx.interrupts_suspended();
    let ours = our_fgetc(cx);
    let mut t = table(cx).slots.borrow_mut();
    let Some(c) = usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref_mut()) else {
        return Err("invalid connection".into());
    };
    if !c.isopen() {
        return Err("connection is not open".into());
    }
    if !c.canread() {
        return Err("cannot read from this connection".into());
    }
    if c.text() {
        let start = dst.len();
        let mut taken = text_drain_buffered(c, ours, dst, need.max(READAHEAD_CAP));
        if taken >= need {
            return Ok(taken - need);
        }
        // Refill `c.buff` or `File`'s stdio buffer once if empty, then try fast drain again.
        if !c.pending_fgetc()
            && c.ready.is_none()
            && c.c.inconv.is_null()
            && c.inconv.is_none()
            && !c.is_custom()
            && c.c.fgetc.map(|f| f as usize) == ours
            && !matches!(c.imp, Imp::Text(_) | Imp::Raw(_) | Imp::OutText(_))
        {
            if !c.c.buff.is_null() && c.c.buff_pos == c.c.buff_stored_len {
                match buff_fill_held(c, held, allow_intr) {
                    Ok(0) => c.ready = Some(R_EOF),
                    Ok(_) => {
                        if held.is_empty() {
                            taken += text_drain_buffered(c, ours, dst, (need - taken).max(READAHEAD_CAP));
                            if taken >= need {
                                return Ok(taken - need);
                            }
                        }
                    }
                    Err(e) if e.raw_os_error().is_none() => {
                        dst.truncate(start);
                        return Err(e.to_string());
                    }
                    Err(_) => {
                        dst.truncate(start);
                        return Err("error reading from the connection".into());
                    }
                }
            } else if c.c.buff.is_null()
                && let Imp::File(f) = &mut c.imp
                && let Some(fp) = f.to_read()
                && fp.buffered_avail().is_empty()
            {
                let avail = fp.read_avail();
                if !avail.is_empty() {
                    let limit = avail.len().min((need - taken).max(READAHEAD_CAP));
                    let slice = &avail[..limit];
                    let count = memchr::memchr(b'\r', slice).unwrap_or(limit);
                    if count > 0 && dst.try_reserve(count).is_ok() {
                        dst.extend_from_slice(&slice[..count]);
                        fp.consume(count);
                        taken += count;
                        if taken >= need {
                            return Ok(taken - need);
                        }
                    }
                }
            }
        }
        let rem = need - taken;
        if dst.try_reserve(rem).is_err() {
            dst.truncate(start);
            return Err("cannot allocate memory to read from connection".into());
        }
        for _ in 0..rem {
            loop {
                match conn_fgetc(c, ours) {
                    Ok(v) => {
                        dst.push(v as u8);
                        break;
                    }
                    Err(FgetcErr::Warn(m)) => held.push(Held::WarnOwned(m)),
                    Err(FgetcErr::Msg(m)) => {
                        dst.truncate(start);
                        return Err(m);
                    }
                    Err(FgetcErr::Need) => {
                        if !c.c.buff.is_null() {
                            match buff_fill_held(c, held, allow_intr) {
                                Ok(0) => c.ready = Some(R_EOF),
                                Ok(_) => {}
                                Err(e) if e.raw_os_error().is_none() => {
                                    dst.truncate(start);
                                    return Err(e.to_string());
                                }
                                Err(_) => {
                                    dst.truncate(start);
                                    return Err("error reading from the connection".into());
                                }
                            }
                        } else {
                            let mut one = [0u8; 1];
                            match conn_read_raw_held(c, &mut one, 0, held, allow_intr) {
                                Ok(0) => c.ready = Some(R_EOF),
                                Ok(_) => c.ready = Some(one[0] as c_int),
                                Err(e) if e.raw_os_error().is_none() => {
                                    dst.truncate(start);
                                    return Err(e.to_string());
                                }
                                Err(_) => {
                                    dst.truncate(start);
                                    return Err("error reading from the connection".into());
                                }
                            }
                        }
                    }
                }
            }
        }
        let extra = if held.is_empty() { text_drain_buffered(c, ours, dst, READAHEAD_CAP) } else { 0 };
        return Ok(extra);
    }
    if c.c.buff.is_null() {
        match &mut c.imp {
            Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => {
                if let Some(res) = borrow_gz_before(r, need, dst) {
                    return res;
                }
            }
            Imp::Gzcon(g) => {
                if let Some(GzconIo::Read(r)) = &mut g.io
                    && let Some(res) = borrow_gz_before(r, need, dst)
                {
                    return res;
                }
            }
            Imp::Bz(BzFile { io: Some(BzIo::Read(r)), .. }) => {
                if need as u64 > i32::MAX as u64 {
                    return Err("too large a block specified".into());
                }
                let start = dst.len();
                match r.read_buffered(need, dst) {
                    Ok((got, extra, false)) if got == need => return Ok(extra),
                    Ok((got, extra, true)) => {
                        let shown = String::from_utf8_lossy(&expand_file_name(&c.description).0).into_owned();
                        held.push(Held::WarnOwned(format!("file '{shown}' appears not to be compressed by bzip2")));
                        if got == need {
                            return Ok(extra);
                        }
                        dst.truncate(start);
                        return Err("error reading from connection".into());
                    }
                    Ok(_) => {
                        dst.truncate(start);
                        return Err("error reading from connection".into());
                    }
                    Err(()) => {
                        dst.truncate(start);
                        return Err("cannot allocate memory to read from connection".into());
                    }
                }
            }
            Imp::Xz(XzFile { io: Some(XzIo::Read(r)), .. }) => {
                return r.read_buffered(need, dst, held);
            }
            Imp::Raw(r) => {
                let avail = r.data.len().saturating_sub(r.pos);
                if avail >= need {
                    let take = avail.min(need.max(64 * 1024));
                    let take = if dst.try_reserve(take).is_ok() {
                        take
                    } else if dst.try_reserve(need).is_ok() {
                        need
                    } else {
                        return Err("cannot allocate memory to read from connection".into());
                    };
                    dst.extend_from_slice(&r.data[r.pos..r.pos + take]);
                    r.pos += take;
                    return Ok(take - need);
                }
            }
            Imp::File(f) => {
                if let Some(fp) = f.to_read() {
                    let avail = fp.read_avail();
                    if avail.len() >= need {
                        let take = avail.len().min(need.max(64 * 1024));
                        let take = if dst.try_reserve(take).is_ok() {
                            take
                        } else if dst.try_reserve(need).is_ok() {
                            need
                        } else {
                            return Err("cannot allocate memory to read from connection".into());
                        };
                        dst.extend_from_slice(&avail[..take]);
                        fp.consume(take);
                        return Ok(take - need);
                    }
                }
            }
            _ => {}
        }
    }
    let start = dst.len();
    if dst.try_reserve(need).is_err() {
        return Err("cannot allocate memory to read from connection".into());
    }
    dst.resize(start + need, 0);
    if !c.c.buff.is_null() {
        let mut k = 0;
        while k < need {
            k += from_buffer(c, &mut dst[start + k..]);
            if k == need {
                break;
            }
            match buff_fill_held(c, held, allow_intr) {
                Ok(0) => {
                    dst.truncate(start);
                    return Err("error reading from connection".into());
                }
                Ok(_) => {}
                Err(e) if e.raw_os_error().is_none() => {
                    dst.truncate(start);
                    return Err(e.to_string());
                }
                Err(_) => {
                    dst.truncate(start);
                    return Err("error reading from the connection".into());
                }
            }
        }
        if held.is_empty() && c.c.buff_pos < c.c.buff_stored_len {
            let extra = c.c.buff_stored_len - c.c.buff_pos;
            if dst.try_reserve(extra).is_ok() {
                dst.extend_from_slice(&c.buff[c.c.buff_pos..c.c.buff_stored_len]);
                c.c.buff_pos = c.c.buff_stored_len;
                return Ok(extra);
            }
        }
        return Ok(0);
    }
    match conn_read_raw_held(c, &mut dst[start..], 0, held, allow_intr) {
        Ok(k) if k == need => {
            if !held.is_empty() {
                return Ok(0);
            }
            match &mut c.imp {
                Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => Ok(borrow_gz_after(r, dst)),
                Imp::Gzcon(g) => {
                    if let Some(GzconIo::Read(r)) = &mut g.io {
                        Ok(borrow_gz_after(r, dst))
                    } else {
                        Ok(0)
                    }
                }
                Imp::File(f) => {
                    if let Some(fp) = f.to_read() {
                        let avail = fp.buffered_avail();
                        if !avail.is_empty() && dst.try_reserve(avail.len()).is_ok() {
                            let extra = avail.len();
                            dst.extend_from_slice(avail);
                            fp.consume(extra);
                            return Ok(extra);
                        }
                    }
                    Ok(0)
                }
                _ => Ok(0),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::Other => {
            dst.truncate(start);
            Err(e.to_string())
        }
        _ => {
            dst.truncate(start);
            Err("error reading from connection".into())
        }
    }
}

/// Whether binary reads on connection `n` can safely be batched into larger
/// `con->read` chunks (no per-call decoder warning semantics like compressed
/// `gzfile`/`bzfile`/`xzfile`/`gzcon` or custom C connections).
pub(super) fn can_batch_binary_read(cx: &Cx, n: i32) -> bool {
    let t = table(cx).slots.borrow();
    let Some(c) = usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref()) else {
        return false;
    };
    if c.is_custom() {
        return false;
    }
    match &c.imp {
        Imp::File(_) | Imp::Raw(_) | Imp::Pipe(_) => true,
        Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => r.transparent && r.z_err == Zerr::Ok,
        _ => false,
    }
}

pub(crate) fn unread_gz(cx: &Cx, n: i32, count: usize) {
    if count == 0 {
        return;
    }
    let mut t = table(cx).slots.borrow_mut();
    let Some(c) = usize::try_from(n).ok().filter(|&i| i < NCONNECTIONS).and_then(|i| t[i].as_deref_mut()) else {
        return;
    };
    if let Imp::Text(text) = &mut c.imp {
        if text.cur >= count {
            text.cur -= count;
        }
        return;
    }
    if let Imp::Raw(raw) = &mut c.imp {
        if raw.pos >= count {
            raw.pos -= count;
        }
        return;
    }
    if !c.c.buff.is_null() {
        if c.c.buff_pos >= count {
            c.c.buff_pos -= count;
        }
        return;
    }
    match &mut c.imp {
        Imp::File(f) => {
            if let Some(fp) = f.to_read() {
                fp.unconsume(count);
            }
        }
        Imp::Gz(GzFile { io: Some(GzIo::Read(r)), .. }) => unread_gz_reader(r, count),
        Imp::Gzcon(g) => {
            if let Some(GzconIo::Read(r)) = &mut g.io {
                unread_gz_reader(r, count);
            }
        }
        Imp::Bz(BzFile { io: Some(BzIo::Read(r)), .. }) => r.unread(count),
        Imp::Xz(XzFile { io: Some(XzIo::Read(r)), .. }) => r.unread(count),
        _ => {}
    }
}

pub fn write_all(cx: &mut Cx, n: i32, buf: &[u8], msg: &str) -> RResult<()> {
    if let Some((con_ptr, isopen, canwrite, write_fn)) = with_conn(cx, n, |c| {
        if c.is_custom() { Some((&mut c.c as *mut RconnC, c.isopen(), c.canwrite(), c.c.write)) } else { None }
    })? {
        if !isopen {
            return Err(cx.error("connection is not open"));
        }
        if !canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        let Some(f) = write_fn else {
            return Err(cx.error("'write' not enabled for this connection"));
        };
        // SAFETY: `f` is `size_t (*write)(const void *, size_t, size_t, Rconnection)`.
        #[allow(unsafe_code)]
        let w = match unsafe { cx.call_c(f, [buf.as_ptr() as usize, 1, buf.len(), con_ptr as usize], 0) }? {
            robigo_rtcore::Native6::Word(w) => w,
            _ => unreachable!(),
        };
        if w != buf.len() {
            return Err(cx.error(msg));
        }
        return Ok(());
    }
    let mut offset = 0usize;
    loop {
        let allow_intr = !cx.interrupts_suspended();
        let r = with_conn(cx, n, |c| {
            if !c.isopen() {
                return Err("connection is not open".to_string());
            }
            if !c.canwrite() {
                return Err("cannot write to this connection".to_string());
            }
            match conn_write(c, &buf[offset..], allow_intr) {
                Ok(WriteRes::Done(k)) if offset + k == buf.len() => Ok(None),
                Ok(WriteRes::Interrupted(k)) => Ok(Some(k)),
                Err(e) if e.kind() == std::io::ErrorKind::Other => Err(e.to_string()),
                _ => Err(msg.to_string()),
            }
        })?;
        match r {
            Ok(None) => return Ok(()),
            Ok(Some(k)) => {
                offset += k;
                cx.check_user_interrupt()?;
                if offset >= buf.len() {
                    return Ok(());
                }
            }
            Err(m) => return Err(cx.error(&m)),
        }
    }
}

enum WriteErr {
    Interrupted,
    Msg(String),
}

// R: connections.c:Rconn_printf, file_vfprintf
fn rconn_printf(c: &mut Conn, parts: &[&[u8]], allow_intr: bool) -> Result<(), WriteErr> {
    let converted;
    let parts_slice: &[&[u8]] = if let Some(cd) = c.outconv.as_mut() {
        // R: connections.c:dummy_vfprintf (con->outconv)
        let raw = parts.concat();
        let mut out = Vec::with_capacity(raw.len());
        let mut pos = 0usize;
        let mut buf = [0u8; 4096];
        loop {
            let (consumed, written, err) = cd.iconv(Some(&raw[pos..]), &mut buf);
            out.extend_from_slice(&buf[..written]);
            pos += consumed;
            if let Some(stop) = err {
                if stop == robigo_rtcore::clib::IconvStop::TooBig && pos < raw.len() {
                    continue;
                }
                let _ = cd.iconv(None, &mut []);
            }
            break;
        }
        converted = [out];
        // For files with outconv, GNU R's file_vfprintf delegates to dummy_vfprintf (con->write).
        if matches!(c.imp, Imp::File(_)) {
            robigo_rtcore::clib::set_errno(0);
            return match conn_write(c, &converted[0], allow_intr) {
                Ok(WriteRes::Done(_)) => Ok(()),
                Ok(WriteRes::Interrupted(_)) => Err(WriteErr::Interrupted),
                Err(e) => match e.raw_os_error() {
                    Some(0) => Err(WriteErr::Msg("Error writing to connection".to_string())),
                    Some(errno) => Err(WriteErr::Msg(format!("Error writing to connection:  {}", errno_text(errno)))),
                    None => Err(WriteErr::Msg(e.to_string())),
                },
            };
        }
        &[converted[0].as_slice()]
    } else {
        parts
    };
    let parts = parts_slice;
    // errno = 0, then con->vfprintf: file_vfprintf's move to the write
    // position is inside the call, and its errno is the message's
    robigo_rtcore::clib::set_errno(0);
    let (res, errno) = match &mut c.imp {
        Imp::File(f) => {
            if let Some(fp) = f.fp.as_mut() {
                fp.clear_errno();
            }
            let Some(fp) = f.to_write() else { return Err(WriteErr::Msg("not open".into())) };
            let res = fp.vfprintf(parts);
            (res, robigo_rtcore::clib::errno())
        }
        Imp::OutText(ot) => {
            for part in parts {
                let mut slice = *part;
                while let Some(nl) = memchr::memchr(b'\n', slice) {
                    ot.lastline.extend_from_slice(&slice[..nl]);
                    ot.pending.push(std::mem::take(&mut ot.lastline));
                    ot.dirty = true;
                    slice = &slice[nl + 1..];
                }
                ot.lastline.extend_from_slice(slice);
            }
            let incomplete = !ot.lastline.is_empty();
            c.set_incomplete(incomplete);
            (0, 0)
        }
        _ => match conn_write(c, &parts.concat(), allow_intr) {
            Ok(WriteRes::Done(_)) => (0, 0),
            Ok(WriteRes::Interrupted(_)) => return Err(WriteErr::Interrupted),
            Err(e) => match e.raw_os_error() {
                Some(errno) => (-1, errno),
                // robigo-rt's own refusals
                None => return Err(WriteErr::Msg(e.to_string())),
            },
        },
    };
    if res < 0 {
        return Err(WriteErr::Msg(match errno {
            0 => "Error writing to connection".to_string(),
            e => format!("Error writing to connection:  {}", errno_text(e)),
        }));
    }
    Ok(())
}

// R: connections.c:Rconn_printf, stdout_vfprintf, stderr_vfprintf
/// `dummy_vfprintf` for a custom connection: calls `con->write`, ignores its
/// numeric return value, and propagates errors raised by the callback.
fn custom_printf_bytes(cx: &mut Cx, n: i32, buf: &[u8]) -> RResult<()> {
    let (con_ptr, isopen, canwrite, write_fn) =
        with_conn(cx, n, |c| (&mut c.c as *mut RconnC, c.isopen(), c.canwrite(), c.c.write))?;
    if !isopen {
        return Err(cx.error("connection is not open"));
    }
    if !canwrite {
        return Err(cx.error("cannot write to this connection"));
    }
    let Some(f) = write_fn else {
        return Err(cx.error("'write' not enabled for this connection"));
    };
    // SAFETY: `f` is `size_t (*write)(const void *, size_t, size_t, Rconnection)`.
    // GNU R's `dummy_vfprintf` ignores `con->write`'s return value (only propagating
    // errors raised inside the callback).
    #[allow(unsafe_code)]
    let _ = unsafe { cx.call_c(f, [buf.as_ptr() as usize, 1, buf.len(), con_ptr as usize], 0)? };
    Ok(())
}

pub fn printf_write(cx: &mut Cx, n: i32, buf: &[u8]) -> RResult<()> {
    if with_conn(cx, n, |c| c.is_custom())? {
        return custom_printf_bytes(cx, n, buf);
    }
    if with_conn(cx, n, |c| matches!(c.imp, Imp::Std) && c.canwrite())? {
        if n == 1 {
            cx.write_console_out(buf);
        } else {
            cx.reprintf(buf);
        }
        return Ok(());
    }
    let allow_intr = !cx.interrupts_suspended();
    let r = with_conn(cx, n, |c| rconn_printf(c, &[buf], allow_intr))?;
    match r {
        Ok(()) => {}
        Err(WriteErr::Interrupted) => cx.check_user_interrupt()?,
        Err(WriteErr::Msg(m)) => return Err(cx.error(&m)),
    }
    sync_outtext_slot(cx, n)?;
    Ok(())
}

/// Run an open `f` on connection `n`, after the warnings `R_ExpandFileName`
/// gives in it (GNU R gives them inside the open, before it opens the file,
/// so before the open's own warning, which is the caller's).
fn run_open(cx: &mut Cx, n: i32, f: impl FnOnce(&mut Conn) -> OpenResult) -> RResult<OpenResult> {
    let custom = with_conn(cx, n, |c| if c.is_custom() { Some((&mut c.c as *mut RconnC, c.c.open)) } else { None })?;
    if let Some((con_ptr, open_fn)) = custom {
        let Some(open_f) = open_fn else {
            return Ok(Err("'open' not enabled for this connection".to_owned()));
        };
        // SAFETY: `open_f` is `Rboolean (*open)(Rconnection)`.
        #[allow(unsafe_code)]
        let ok = match unsafe { cx.call_c(open_f, [con_ptr as usize], 0) }? {
            robigo_rtcore::Native6::Word(w) => (w as c_int) != 0,
            _ => unreachable!(),
        };
        return Ok(if ok { Ok(()) } else { Err(String::new()) });
    }
    let ws = with_conn(cx, n, |c| c.open_warnings())?;
    for w in ws {
        cx.warning(&w)?;
    }
    let r = with_conn(cx, n, f)?;
    cx.check_user_interrupt()?;
    finish_open(cx, n)?;
    Ok(r)
}

fn finish_open(cx: &mut Cx, n: i32) -> RResult<()> {
    let (id, held, err, iconv_err) =
        with_conn(cx, n, |c| (c.id, c.take_held(), c.take_open_err(), c.iconv_err.take()))?;
    raise_held(cx, n, id, held)?;
    if let Some(m) = iconv_err {
        let _ = con_destroy(cx, n as usize);
        return Err(cx.error(&m));
    }
    match err {
        Some(m) => Err(cx.error(&m)),
        None => Ok(()),
    }
}

pub fn open_with_mode(cx: &mut Cx, n: i32, mode: &str) -> RResult<bool> {
    let allow_intr = !cx.interrupts_suspended();
    let temp_dir = cx.temp_dir();
    let utf8locale = cx.locale().utf8;
    let gz_pool = table(cx).gz_pool();
    let (old, id) = with_conn(cx, n, |c| {
        let old = c.mode();
        let id = c.id;
        c.set_mode(mode);
        (old, id)
    })?;
    let r = run_open(cx, n, |c| open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool)))?;
    match r {
        // strcpy(con->mode, mode) after the open: an open that is left or
        // refused leaves `mode` set; one whose handler closed the
        // connection leaves it to whatever took the slot (GNU R writes
        // freed memory)
        Ok(()) => {
            with_conn_id(cx, n, id, |c| c.set_mode(&old))?;
            Ok(true)
        }
        Err(w) => {
            if let Some(msg) = w.strip_prefix(internet::REPRINTF_PREFIX) {
                cx.reprintf(msg.as_bytes());
            } else if !w.is_empty() {
                cx.warning(&w)?;
            }
            Ok(false)
        }
    }
}

pub fn close_only(cx: &mut Cx, n: i32) -> RResult<()> {
    let custom =
        with_conn(
            cx,
            n,
            |c| {
                if c.is_custom() && c.isopen() { Some((&mut c.c as *mut RconnC, c.c.close)) } else { None }
            },
        )?;
    if let Some((con_ptr, close_fn)) = custom {
        if let Some(f) = close_fn {
            robigo_rtcore::clib::set_errno(0);
            // SAFETY: `f` is `void (*close)(Rconnection)`.
            #[allow(unsafe_code)]
            unsafe {
                cx.call_c(f, [con_ptr as usize], 0)?;
            }
            let e = robigo_rtcore::clib::errno();
            let status = with_conn(cx, n, |c| c.status())?;
            if status < 0 && status != NA_INTEGER {
                let msg = match e {
                    0 => "Problem closing connection".to_string(),
                    e => format!("Problem closing connection:  {}", errno_text(e)),
                };
                cx.warning(&msg)?;
            }
        }
        return Ok(());
    }
    with_conn(cx, n, |c| {
        close_conn(c);
    })
}

#[derive(Clone, Copy, Debug)]
pub struct Flags {
    pub isopen: bool,
    pub canread: bool,
    pub canwrite: bool,
    pub text: bool,
}

pub fn flags(cx: &mut Cx, n: i32) -> RResult<Flags> {
    with_conn(cx, n, |c| Flags { isopen: c.isopen(), canread: c.canread(), canwrite: c.canwrite(), text: c.text() })
}

// R: connections.c:con_destroy, con_close1, checkClose
fn con_destroy(cx: &mut Cx, i: usize) -> RResult<i32> {
    let c = table(cx).slots.borrow_mut()[i].take();
    let Some(mut c) = c else { return Err(cx.error("invalid connection")) };
    if c.is_custom() {
        c.c.ex_ptr = std::ptr::null_mut();
        let con_ptr = &mut c.c as *mut RconnC;
        if c.isopen()
            && let Some(f) = c.c.close
        {
            // SAFETY: `f` is `void (*close)(Rconnection)` and `c` is alive on the stack.
            #[allow(unsafe_code)]
            let _ = unsafe { cx.call_c(f, [con_ptr as usize], 0) };
        }
        let status = c.status();
        c.clear_push_back();
        if let Some(f) = c.c.destroy {
            // SAFETY: `f` is `void (*destroy)(Rconnection)` and `c` is alive on the stack.
            #[allow(unsafe_code)]
            let _ = unsafe { cx.call_c(f, [con_ptr as usize], 0) };
        }
        if let Some(g) = c.ex_ptr.take() {
            cx.release_global(g);
        }
        if let Some(g) = c.ex_ptr_weak.take() {
            cx.release_global(g);
        }
        return Ok(status);
    }
    let err = if c.isopen() { close_conn(&mut c) } else { None };
    let status = c.status();
    c.clear_push_back();
    close_outtext(cx, &mut c, true)?;
    if let Some(w) = err {
        cx.warning(&w)?;
    }
    if let Some(g) = c.ex_ptr.take() {
        cx.release_global(g);
    }
    if let Some(g) = c.ex_ptr_weak.take() {
        cx.release_global(g);
    }
    if let Imp::Gzcon(g) = &mut c.imp {
        if let Some(p) = g.inner.ex_ptr.take() {
            cx.release_global(p);
        }
        if let Some(p) = g.inner.ex_ptr_weak.take() {
            cx.release_global(p);
        }
    }
    Ok(status)
}

// R: connections.c:checked_open
fn checked_open(cx: &mut Cx, ncon: usize) -> RResult<()> {
    // the open's warnings are given while the connection exists; one that
    // becomes an error destroys it (the context's cend, PR#18491), before
    // the file is opened when it is R_ExpandFileName's
    let ws = with_conn(cx, ncon as i32, |c| c.open_warnings())?;
    let mut warned = Ok(());
    for w in &ws {
        warned = cx.warning(w);
        if warned.is_err() {
            break;
        }
    }
    let r = if warned.is_ok() {
        loop {
            let allow_intr = !cx.interrupts_suspended();
            let temp_dir = cx.temp_dir();
            let utf8locale = cx.locale().utf8;
            let gz_pool = table(cx).gz_pool();
            let res = with_conn(cx, ncon as i32, |c| {
                open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool))
            })?;
            if res.is_err() && allow_intr && robigo_rtcore::sigint_pending() {
                if let Err(e) = cx.check_user_interrupt() {
                    let _ = con_destroy(cx, ncon);
                    return Err(e);
                }
                // Handler invoked `resume`: retry the open.
                continue;
            }
            break res;
        }
    } else {
        Ok(())
    };
    if warned.is_ok()
        && let Some(msg) = with_conn(cx, ncon as i32, |c| c.iconv_err.take())?
    {
        // R: connections.c:set_iconv_error destroys ncon and signals `msg`
        // (printing it when unhandled), then checked_open's cend_con_destroy
        // calls con_destroy(ncon) -> "invalid connection". Restore the handler
        // stack after the first signal so an enclosing tryCatch/try still
        // catches the cend error, matching GNU R's context unwind.
        let _ = con_destroy(cx, ncon);
        cx.scope(|cx, s| {
            let hs = s.root(cx, cx.handler_stack());
            let e = cx.error(&msg);
            cx.resolve_exit(e, None);
            cx.set_handler_stack(hs);
        });
        return Err(cx.error("invalid connection"));
    }
    if warned.is_ok() {
        warned = finish_open(cx, ncon as i32);
    }
    if warned.is_ok()
        && let Err(w) = &r
    {
        if let Some(msg) = w.strip_prefix(internet::REPRINTF_PREFIX) {
            cx.reprintf(msg.as_bytes());
        } else {
            warned = cx.warning(w);
        }
    }
    if warned.is_err() || r.is_err() {
        con_destroy(cx, ncon)?;
        warned?;
        return Err(cx.error("cannot open the connection"));
    }
    Ok(())
}

fn publish(cx: &mut Cx, ncon: usize, mut con: Conn, class: &str, out: Out<'_>) -> RResult<()> {
    let t = table(cx);
    let id = t.current_id.get() + 1;
    t.current_id.set(id);
    con.id = id;
    let mut b = Box::new(con);
    attach_c(&mut b, t.c_methods.get());
    t.slots.borrow_mut()[ncon] = Some(b);
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let ptr = o.root();
        cx.build(o, |cx| {
            let tag = cx.install(b"connection")?;
            // SAFETY: an EXTPTRSXP's car is its address (an untraced word),
            // here the connection's id; the tag is a live symbol.
            #[allow(unsafe_code)]
            unsafe {
                let nil = cx.nil().sexp();
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, nil, tag.as_ref().sexp())?;
                x.set_extptr_addr_for(
                    id as *mut u8,
                    robigo_inputs::Why::rebuilt(
                        "a connection's id (the connection table)",
                        "a count, made again with the connection table",
                    ),
                );
                Ok(Ref::from_sexp(x, cx))
            }
        })?;
        // R: connections.c:do_gzcon — finalizer is intentionally disabled for
        // gzcon ("as e.g. load() leaves no reference to the new connection").
        if class != "gzcon"
            && let Some(hook) = table(cx).conn_finalizer.get()
        {
            hook(cx, ncon as i32, ptr)?;
        } else {
            let g = cx.global(ptr.bind(cx));
            with_conn(cx, ncon as i32, |c| c.ex_ptr = Some(g))?;
        }
        cx.build(out, |cx| {
            let mut v = cx.alloc_copy(&[ncon as i32])?;
            let mut cl = cx.alloc_vector::<Char<'_>>(2)?;
            cl.set(0, cx.mk_char(class.as_bytes(), Encoding::Native)?);
            cl.set(1, cx.mk_char(b"connection", Encoding::Native)?);
            let mut a = Attrs::new();
            a.set_class(cx.sym(RSym::Class), Some(cl.finish().into()));
            a.install(Attr { tag: cx.install(b"conn_id")?, value: ptr.bind(cx) });
            a.apply(cx, &mut v)?;
            Ok(v.finish().into())
        })
    })
}

// ---- the builtins -------------------------------------------------------------

// R: connections.c:do_getallconnections
pub fn do_getallconnections(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "getAllConnections", 0, true)?;
    let ids: Vec<i32> =
        table(cx).slots.borrow().iter().enumerate().filter(|(_, c)| c.is_some()).map(|(i, _)| i as i32).collect();
    cx.build(out, |cx| Ok(cx.alloc_copy(&ids)?.finish().into()))
}

// R: connections.c:do_getconnection
pub fn do_getconnection(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "getConnection", 1, true)?;
    let what = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    if what == i32::MIN {
        return Err(cx.error("there is no connection NA"));
    }
    let found = if (0..NCONNECTIONS as i32).contains(&what) {
        table(cx).slots.borrow()[what as usize].as_ref().map(|c| {
            let ptr = c.ex_ptr.as_ref().map(|g| g.bind(cx).sexp()).or_else(|| {
                let wr = c.ex_ptr_weak.as_ref()?.bind(cx).sexp();
                // SAFETY: `wr` is a live WEAKREFSXP vector; payload element 0 is the key
                // (`R_WeakRefKey`, or `R_NilValue` once dead).
                #[allow(unsafe_code)]
                let key = unsafe { *(wr.std_data() as *const robigo_rtcore::Sexp) };
                (key != cx.nil().sexp()).then_some(key)
            });
            (c.class_bytes().to_vec(), ptr)
        })
    } else {
        None
    };
    let Some((class, ptr)) = found else {
        return Err(cx.error(&format!("there is no connection {what}")));
    };
    cx.scope(|cx, s| {
        let ptr = ptr.filter(|_| what > 2).map(|p| {
            // SAFETY: the connection's conn_id pointer, kept by its global.
            #[allow(unsafe_code)]
            let r = unsafe { Ref::from_sexp(p, cx) };
            s.root(cx, r)
        });
        cx.build(out, |cx| {
            let mut v = cx.alloc_copy(&[what])?;
            let mut cl = cx.alloc_vector::<Char<'_>>(2)?;
            cl.set(0, cx.mk_char(&class, Encoding::Native)?);
            cl.set(1, cx.mk_char(b"connection", Encoding::Native)?);
            let mut a = Attrs::new();
            a.set_class(cx.sym(RSym::Class), Some(cl.finish().into()));
            if let Some(p) = ptr {
                a.install(Attr { tag: cx.install(b"conn_id")?, value: p.bind(cx) });
            }
            a.apply(cx, &mut v)?;
            Ok(v.finish().into())
        })
    })
}

fn write_to_sink_con(cx: &Cx, con_num: i32, b: &[u8]) -> bool {
    if con_num == 1 {
        cx.write_console_out(b);
        cx.flush_console();
        return true;
    }
    if con_num == 2 {
        // stderr_vfprintf: REvprintf, under the message sink
        cx.reprintf(b);
        return true;
    }
    let Ok(mut slots) = table(cx).slots.try_borrow_mut() else {
        return false;
    };
    let Some(slot) = slots.get_mut(con_num as usize).and_then(|s| s.as_deref_mut()) else {
        return false;
    };
    let _ = rconn_printf(slot, &[b], false);
    if let Imp::OutText(ot) = &slot.imp
        && ot.dirty
        && ot.sym.is_some()
    {
        let t = table(cx);
        t.dirty_outtext_mask.set(t.dirty_outtext_mask.get() | (1u128 << (con_num as u32)));
    }
    let _ = conn_fflush(slot);
    true
}

// R: printutils.c:Rvprintf, connections.c:getActiveSink
fn write_out_sink(cx: &Cx, b: &[u8]) -> bool {
    let t = table(cx);
    let mut targets = [0i32; NSINKS];
    let mut len = 0usize;
    {
        let sinks = t.sinks.borrow();
        if sinks.is_empty() {
            return false;
        }
        let mut idx = sinks.len();
        while idx > 0 {
            idx -= 1;
            targets[len] = sinks[idx].icon;
            len += 1;
            if !sinks[idx].split {
                break;
            }
            if idx == 0 {
                targets[len] = 1;
                len += 1;
            }
        }
    }
    for &con_num in &targets[..len] {
        write_to_sink_con(cx, con_num, b);
    }
    true
}

// R: printutils.c:REvprintf_internal
fn write_err_sink(cx: &Cx, b: &[u8]) -> bool {
    let t = table(cx);
    let con_num = t.error_con.get();
    if con_num == 2 {
        return false;
    }
    if !write_to_sink_con(cx, con_num, b) {
        t.error_con.set(2);
        cx.set_err_sink(None);
        return false;
    }
    true
}

fn preserve_conn_ex_ptr(cx: &Cx, icon: i32) -> Option<Global> {
    let slots = table(cx).slots.borrow();
    let slot = slots.get(icon as usize).and_then(|s| s.as_deref())?;
    if let Some(g) = slot.ex_ptr.as_ref() {
        return Some(cx.global(g.bind(cx)));
    }
    let wr = slot.ex_ptr_weak.as_ref()?.bind(cx).sexp();
    // SAFETY: `wr` is a live WEAKREFSXP; payload element 0 is its key (`R_WeakRefKey`).
    #[allow(unsafe_code)]
    let key = unsafe { *(wr.std_data() as *const robigo_rtcore::Sexp) };
    if key == cx.nil().sexp() {
        return None;
    }
    // SAFETY: `key` is a live EXTPTRSXP in this isolate.
    #[allow(unsafe_code)]
    Some(cx.global(unsafe { Ref::from_sexp(key, cx) }))
}

// R: connections.c:switch_or_tee_stdout
fn switch_or_tee_stdout(cx: &mut Cx, icon: i32, close_on_exit: bool, tee: bool) -> RResult<bool> {
    let cur_out = table(cx).sinks.borrow().last().map_or(1, |s| s.icon);
    if icon == cur_out {
        return Ok(false);
    }
    if icon >= 0 && table(cx).sinks.borrow().len() >= NSINKS - 1 {
        return Err(cx.error("sink stack is full"));
    }
    if icon == 0 {
        return Err(cx.error("cannot switch output to stdin"));
    } else if icon == 1 || icon == 2 {
        table(cx).sinks.borrow_mut().push(SinkEntry { icon, close: 0, split: tee, pin: None });
        cx.set_out_sink(Some(write_out_sink));
    } else if icon >= 3 {
        let (isopen, canwrite) = with_conn(cx, icon, |c| (c.isopen(), c.canwrite()))?;
        let mut toclose = if close_on_exit { 2u8 } else { 0u8 };
        if !isopen {
            let allow_intr = !cx.interrupts_suspended();
            let temp_dir = cx.temp_dir();
            let utf8locale = cx.locale().utf8;
            let gz_pool = table(cx).gz_pool();
            let (open_res, canwrite_after, iconv_err) = with_conn(cx, icon, |c| {
                let saved_mode = c.mode();
                c.set_mode("wt");
                let r = open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool));
                c.set_mode(&saved_mode);
                let cw = c.canwrite();
                let ie = c.iconv_err.take();
                if r.is_ok() && (!cw || ie.is_some()) {
                    let _ = close_conn(c);
                }
                (r, cw, ie)
            })?;
            if let Some(m) = iconv_err {
                let _ = con_destroy(cx, icon as usize);
                return Err(cx.error(&m));
            }
            if let Err(w) = open_res {
                cx.warning(&w)?;
                return Err(cx.error("cannot open the connection"));
            }
            if !canwrite_after {
                return Err(cx.error("cannot write to this connection"));
            }
            toclose = 1;
        } else if !canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        let pin = preserve_conn_ex_ptr(cx, icon);
        table(cx).sinks.borrow_mut().push(SinkEntry { icon, close: toclose, split: tee, pin });
        cx.set_out_sink(Some(write_out_sink));
    } else {
        let popped = table(cx).sinks.borrow_mut().pop();
        let Some(entry) = popped else {
            cx.warning("no sink to remove")?;
            return Ok(false);
        };
        if table(cx).sinks.borrow().is_empty() {
            cx.set_out_sink(None);
        }
        flush_dirty_outtext(cx)?;
        if let Some(pin) = entry.pin {
            cx.release_global(pin);
        }
        if entry.icon >= 3 {
            if entry.close == 1 {
                let err = with_conn(cx, entry.icon, |c| if c.isopen() { close_conn(c) } else { None })?;
                if let Some(w) = err {
                    cx.warning(&w)?;
                }
            } else if entry.close == 2 {
                con_destroy(cx, entry.icon as usize)?;
            }
        }
    }
    Ok(true)
}

pub fn output_con(cx: &Cx) -> i32 {
    table(cx).sinks.borrow().last().map_or(1, |s| s.icon)
}

pub fn class(cx: &mut Cx, n: i32) -> RResult<&'static str> {
    with_conn(cx, n, |c| c.class)
}

// R: builtin.c:do_cat, cat_cleanup; connections.c:switch_stdout
pub fn with_output_to<T>(cx: &mut Cx, icon: i32, f: impl FnOnce(&mut Cx) -> RResult<T>) -> RResult<T> {
    let wasopen = with_conn(cx, icon, |c| c.isopen())?;
    let changed = switch_or_tee_stdout(cx, icon, false, false)?;
    let sinks_depth = table(cx).sinks.borrow().len().saturating_sub(usize::from(changed));
    let saved_error_con = table(cx).error_con.get();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(cx)));
    match res {
        Ok(r) => {
            // con->fflush(con)
            if with_conn(cx, icon, conn_fflush)?.is_none() {
                cx.flush_console();
            }
            if changed {
                switch_or_tee_stdout(cx, -1, false, false)?;
            }
            flush_dirty_outtext(cx)?;
            sync_outtext_slot(cx, icon)?;
            // (the line before might have closed it); con->close(con), whose
            // status no one checks (checkClose is close()'s)
            with_conn(cx, icon, |c| {
                if !wasopen && c.isopen() {
                    close_conn(c);
                }
            })?;
            r
        }
        Err(payload) => {
            if cx.is_healthy() {
                // Cleanup can run R-level work (`con_destroy` -> `close_outtext`)
                // on nested sink entries; contain any panic inside cleanup so we
                // never abort with a double panic during unwind.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = with_conn(cx, icon, conn_fflush);
                    if changed {
                        rollback_sinks_to(cx, sinks_depth, saved_error_con);
                    }
                    let _ = flush_dirty_outtext(cx);
                    let _ = sync_outtext_slot(cx, icon);
                    if !wasopen {
                        let _ = with_conn(cx, icon, |c| {
                            if c.isopen() {
                                close_conn(c);
                            }
                        });
                    }
                }))
                .is_err()
                {
                    cx.poison("panic during with_output_to sink cleanup");
                }
            }
            std::panic::resume_unwind(payload);
        }
    }
}

pub(crate) fn sink_checkpoint(cx: &Cx) -> (usize, i32) {
    // switch_or_tee_stdout and do_sink install the respective hooks with
    // the first redirection. Keep the default checkpoint for rollback:
    // even an export entered without sinks may install one before a panic.
    if !cx.has_console_sinks() {
        return (0, 2);
    }
    let Some(t) = cx.ext::<Connections>() else { return (0, 2) };
    (t.sinks.borrow().len(), t.error_con.get())
}

pub(crate) fn rollback_sinks_to(cx: &mut Cx, saved_depth: usize, saved_error_con: i32) {
    let Some(t) = cx.ext::<Connections>() else { return };
    let mut popped = Vec::new();
    {
        let mut sinks = t.sinks.borrow_mut();
        while sinks.len() > saved_depth {
            if let Some(entry) = sinks.pop() {
                popped.push(entry);
            }
        }
        if sinks.is_empty() {
            cx.set_out_sink(None);
        } else {
            cx.set_out_sink(Some(write_out_sink));
        }
    }
    for entry in popped {
        if let Some(pin) = entry.pin {
            cx.release_global(pin);
        }
        if entry.icon >= 3 {
            if entry.close == 1 {
                let _ = with_conn(cx, entry.icon, |c| if c.isopen() { close_conn(c) } else { None });
            } else if entry.close == 2 {
                let _ = con_destroy(cx, entry.icon as usize);
            }
        }
    }
    let t = table(cx);
    if t.error_con.get() != saved_error_con {
        let old_pin = t.error_con_pin.borrow_mut().take();
        if let Some(pin) = old_pin {
            cx.release_global(pin);
        }
        let new_pin = if saved_error_con > 2 { preserve_conn_ex_ptr(cx, saved_error_con) } else { None };
        *table(cx).error_con_pin.borrow_mut() = new_pin;
        table(cx).error_con.set(saved_error_con);
        if saved_error_con == 2 {
            cx.set_err_sink(None);
        } else {
            cx.set_err_sink(Some(write_err_sink));
        }
    }
}

// R: connections.c:do_sink
pub fn do_sink(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "sink", 4, true)?;
    let icon = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let close_on_exit = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 1));
    if close_on_exit == NA_INTEGER {
        return Err(cx.error("invalid 'closeOnExit' argument"));
    }
    let errcon = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    if errcon == NA_INTEGER {
        return Err(cx.error("invalid 'type' argument"));
    }
    let tee = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 3));
    if tee == NA_INTEGER {
        return Err(cx.error("invalid 'split' argument"));
    }
    if errcon == 0 {
        if icon >= 0 && table(cx).sinks.borrow().len() >= NSINKS - 2 {
            return Err(cx.error("sink stack is full"));
        }
        switch_or_tee_stdout(cx, icon, close_on_exit != 0, tee != 0)?;
    } else if icon < 0 || icon == 2 {
        let old_pin = table(cx).error_con_pin.borrow_mut().take();
        if let Some(pin) = old_pin {
            cx.release_global(pin);
        }
        table(cx).error_con.set(2);
        cx.set_err_sink(None);
    } else {
        with_conn(cx, icon, |_| ())?;
        let new_pin = if icon > 2 { preserve_conn_ex_ptr(cx, icon) } else { None };
        let old_pin = std::mem::replace(&mut *table(cx).error_con_pin.borrow_mut(), new_pin);
        if let Some(pin) = old_pin {
            cx.release_global(pin);
        }
        table(cx).error_con.set(icon);
        cx.set_err_sink(Some(write_err_sink));
    }
    out.set(cx, cx.nil());
    Ok(())
}

// R: connections.c:do_sinknumber
pub fn do_sinknumber(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "sink.number", 1, true)?;
    let errcon = robigo_rtbuiltins::util::as_logical_n(cx, args.get(cx, 0)).0;
    if errcon == i32::MIN {
        return Err(cx.error("invalid 'type' argument"));
    }
    let t = table(cx);
    let v = if errcon != 0 { t.sinks.borrow().len() as i32 } else { t.error_con.get() };
    cx.build(out, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
}

fn string_arg<'g>(x: Ref<'g>) -> Option<Vec<u8>> {
    match x.view() {
        robigo_rtcore::View::Str(v) if v.len() == 1 => Some(v.get(0).bytes().to_vec()),
        _ => None,
    }
}

fn description_arg(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<u8>> {
    let r = x.bind(cx);
    let ok = matches!(r.view(), robigo_rtcore::View::Str(v) if v.len() == 1 && v.get(0) != cx.na_string());
    if !ok {
        return Err(cx.error("invalid 'description' argument"));
    }
    let c = r.as_vector::<Char<'_>>().unwrap().get(0);
    match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale()) {
        Ok(b) => Ok(b.into_owned()),
        Err(_) => Err(cx.error("robigo: a file name not representable in the native encoding is not implemented yet")),
    }
}

fn encoding_arg(cx: &mut Cx, x: Root<'_>) -> RResult<String> {
    match string_arg(x.bind(cx)) {
        Some(b) if b.len() <= 100 => Ok(String::from_utf8_lossy(&b).into_owned()),
        _ => Err(cx.error("invalid 'encoding' argument")),
    }
}

// R: connections.c:do_url (PRIMVAL 1)
pub fn do_file(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "file", 6, true)?;
    let url = description_arg(cx, args.root(0))?;
    for scheme in [&b"http://"[..], b"ftp://", b"https://", b"ftps://"] {
        if url.starts_with(scheme) {
            return Err(cx.error("robigo: 'file()' of a URL is not implemented yet"));
        }
    }
    let Some(open) = string_arg(args.get(cx, 1)) else {
        return Err(cx.error("invalid 'open' argument"));
    };
    let mut open = String::from_utf8_lossy(&open).into_owned();
    let block = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    if block == NA_INTEGER {
        return Err(cx.error("invalid 'blocking' argument"));
    }
    let enc = encoding_arg(cx, args.root(3))?;
    let meth = args.get(cx, 4);
    let cmeth = match meth.view() {
        robigo_rtcore::View::Str(v) if !v.is_empty() => v.get(0).bytes().to_vec(),
        _ => Vec::new(),
    };
    if cmeth == b"wininet" {
        return Err(cx.error("method = \"wininet\" is only supported on Windows"));
    }
    let raw = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(5))?;
    let ncon = next_connection(cx)?;
    let (desc, class) = if let Some(rest) = url.strip_prefix(b"file://") {
        (rest.to_vec(), "file")
    } else {
        if url.is_empty() {
            if open.is_empty() {
                open = "w+".into();
            }
            if open != "w+" && open != "w+b" {
                open = "w+".into();
                cx.warning("file(\"\") only supports open = \"w+\" and open = \"w+b\": using the former")?;
            }
        }
        if matches!(&url[..], b"clipboard" | b"X11_primary" | b"X11_secondary" | b"X11_clipboard") {
            return Err(cx.error("robigo: clipboard connections are not implemented yet"));
        }
        (url.clone(), "file")
    };
    let efn = r_expand_file_name(cx, &desc)?;
    // a file:// URL is newfile() as it is: no stat, no compression check
    let plain = url.starts_with(b"file://");
    if !plain && !raw && !desc.is_empty() {
        if let Ok(m) = robigo_inputs::metadata(path_of(&efn)) {
            #[cfg(unix)]
            let is_fifo = {
                use std::os::unix::fs::FileTypeExt;
                m.file_type().is_fifo()
            };
            #[cfg(not(unix))]
            let is_fifo = false;
            if is_fifo {
                let shown = String::from_utf8_lossy(&url).into_owned();
                cx.warning(&format!("using 'raw = TRUE' because '{shown}' is a fifo or pipe"))?;
                return Err(cx.error("robigo: fifo connections are not implemented yet"));
            } else if !m.is_file() && efn != b"/dev/null" {
                let shown = String::from_utf8_lossy(&url).into_owned();
                cx.warning(&format!("'raw = FALSE' but '{shown}' is not a regular file"))?;
            }
        }
    }
    let mode = if open.is_empty() { "r".to_string() } else { open.clone() };
    // (GNU R passes compress = 0 to every type)
    let mut con = if !plain && !raw && (open.is_empty() || open == "r" || open == "rt") && !desc.is_empty() {
        match comp_type_from_file(&efn) {
            0 => new_file(&desc, &mode, raw),
            1 => new_gzfile(&desc, if open.is_empty() { "rt" } else { &open }, 0),
            2 => new_bzfile(&desc, if open.is_empty() { "rt" } else { &open }, 0),
            3 => new_xzfile(&desc, if open.is_empty() { "rt" } else { &open }, 0, false),
            5 => new_xzfile(&desc, if open.is_empty() { "rt" } else { &open }, 0, true),
            6 => return Err(cx.error(LZOP_UNSUPPORTED)),
            _ => return Err(cx.error("robigo: 'file()' of a zstd file is not implemented yet")),
        }
    } else {
        new_file(&desc, &mode, raw)
    };
    con.set_blocking(block != 0);
    con.set_encname(&enc.clone());
    if !con.encname().is_empty() && con.encname() != "native.enc" {
        con.set_canseek(false);
    }
    publish(cx, ncon, con, class, out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
    }
    Ok(())
}

// R: connections.c:newfile
fn new_file(desc: &[u8], mode: &str, raw: bool) -> Conn {
    let mut c =
        Conn::new("file", desc, mode, Imp::File(FileConn { fp: None, rpos: 0, wpos: 0, last_was_write: false }));
    c.set_canseek(!raw);
    c
}

// R: connections.c:newgzfile (init_con leaves text = TRUE until gzfile_open; #1092)
fn new_gzfile(desc: &[u8], mode: &str, compress: u32) -> Conn {
    let mut c = Conn::new("gzfile", desc, mode, Imp::Gz(GzFile { compress, io: None }));
    c.set_canseek(true);
    c
}

// R: connections.c:newbzfile (init_con leaves text = TRUE until bzfile_open; #1092)
fn new_bzfile(desc: &[u8], mode: &str, compress: u32) -> Conn {
    let mut c = Conn::new("bzfile", desc, mode, Imp::Bz(BzFile { compress, io: None }));
    c.set_canseek(false);
    c
}

// R: connections.c:newxzfile (init_con leaves text = TRUE until xzfile_open; #1092)
fn new_xzfile(desc: &[u8], mode: &str, compress: i32, alone: bool) -> Conn {
    let mut c = Conn::new("xzfile", desc, mode, Imp::Xz(XzFile { compress, alone, io: None }));
    c.set_canseek(false);
    c
}

/// `gzfile(description, open, encoding, compression)` (`bzfile`, `xzfile`
/// and `zstdfile` share it: `CODE`).
// R: connections.c:do_gzfile
pub fn do_gzfile<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let name = ["gzfile", "bzfile", "xzfile", "zstdfile"][CODE as usize];
    crate::prims::check_arity(cx, call, args.len(), name, 4, true)?;
    let file = description_arg(cx, args.root(0))?;
    let Some(open) = string_arg(args.get(cx, 1)) else {
        return Err(cx.error("invalid 'open' argument"));
    };
    let open = String::from_utf8_lossy(&open).into_owned();
    let enc = encoding_arg(cx, args.root(2))?;
    let compress = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?;
    let bad = match CODE {
        0 | 1 => compress == NA_INTEGER || !(0..=9).contains(&compress),
        2 => compress == NA_INTEGER || compress.abs() > 9,
        _ => compress == NA_INTEGER || compress.abs() > 19,
    };
    if bad {
        return Err(cx.error("invalid 'compress' argument"));
    }
    let mut ty = CODE;
    let mut xz_alone = false;
    if ty == 0 && (open.is_empty() || open.starts_with('r')) {
        ty = match comp_type_from_file(&r_expand_file_name(cx, &file)?) {
            0 | 1 => 0,
            2 => 1,
            3 => 2,
            5 => {
                xz_alone = true;
                2
            }
            6 => return Err(cx.error(LZOP_UNSUPPORTED)),
            _ => 3,
        };
    }
    if ty > 2 {
        return Err(cx.error(&format!(
            "robigo: '{}' connections are not implemented yet",
            ["gzfile", "bzfile", "xzfile", "zstdfile"][ty as usize]
        )));
    }
    let m = if open.is_empty() { "rb" } else { &open };
    let (mut con, cls) = match ty {
        0 => (new_gzfile(&file, m, compress as u32), "gzfile"),
        1 => (new_bzfile(&file, m, compress as u32), "bzfile"),
        _ => (new_xzfile(&file, m, compress, xz_alone), "xzfile"),
    };
    let ncon = next_connection(cx)?;
    con.set_blocking(true);
    con.set_encname(&enc.clone());
    if !con.encname().is_empty() && con.encname() != "native.enc" {
        con.set_canseek(false);
    }
    publish(cx, ncon, con, cls, out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
    }
    Ok(())
}

fn conn_number(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    if !robigo_rtbuiltins::attrib::inherits(x.bind(cx), b"connection") {
        return Err(cx.error("'con' is not a connection"));
    }
    Ok(robigo_rtbuiltins::coerce::vector::as_integer(cx, x.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0)
}

// R: connections.c:do_close
pub fn do_close(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "close", 2, true)?;
    let i = conn_number(cx, args.root(0))?;
    if (0..3).contains(&i) {
        return Err(cx.error("cannot close standard connections"));
    }
    if table(cx).sinks.borrow().iter().any(|s| s.icon == i) {
        return Err(cx.error("cannot close 'output' sink connection"));
    }
    if table(cx).error_con.get() == i {
        return Err(cx.error("cannot close 'message' sink connection"));
    }
    with_conn(cx, i, |_| ())?;
    let status = con_destroy(cx, i as usize)?;
    if status != NA_INTEGER {
        cx.build_scalar(out, status)
    } else {
        out.set(cx, cx.nil());
        Ok(())
    }
}

// R: connections.c:do_open
pub fn do_open(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "open", 3, true)?;
    let i = conn_number(cx, args.root(0))?;
    let isopen = with_conn(cx, i, |c| c.isopen())?;
    if i < 3 {
        return Err(cx.error("cannot open standard connections"));
    }
    if isopen {
        cx.warning("connection is already open")?;
        out.set(cx, cx.nil());
        return Ok(());
    }
    let open_str = {
        let s = args.get(cx, 1);
        let Some(sv) = s.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'open' argument"));
        };
        if sv.len() != 1 {
            return Err(cx.error("invalid 'open' argument"));
        }
        String::from_utf8_lossy(sv.get(0).bytes()).into_owned()
    };
    let block = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(2))?;
    with_conn(cx, i, |c| {
        if !open_str.is_empty() {
            c.set_mode(&open_str);
        }
        c.set_blocking(block);
    })?;
    let allow_intr = !cx.interrupts_suspended();
    let temp_dir = cx.temp_dir();
    let utf8locale = cx.locale().utf8;
    let gz_pool = table(cx).gz_pool();
    let open_res = run_open(cx, i, |c| open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool)))?;
    if open_res.is_ok()
        && let Some(m) = with_conn(cx, i, |c| c.iconv_err.take())?
    {
        let _ = con_destroy(cx, i as usize);
        return Err(cx.error(&m));
    }
    if let Err(w) = open_res {
        if let Some(msg) = w.strip_prefix(internet::REPRINTF_PREFIX) {
            cx.reprintf(msg.as_bytes());
        } else if !w.is_empty() {
            cx.warning(&w)?;
        }
        return Err(cx.error("cannot open the connection"));
    }
    with_conn(cx, i, |c| {
        if let Imp::Sock(s) = &mut c.imp {
            s.release_server();
        }
    })?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: connections.c:do_isseekable
pub fn do_isseekable(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "isSeekable", 1, true)?;
    let i = conn_number(cx, args.root(0))?;
    let can = with_conn(cx, i, |c| c.canseek())?;
    out.set(cx, cx.logical_value(can as i32));
    Ok(())
}

// R: connections.c:do_seek
pub fn do_seek(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "seek", 4, true)?;
    let i = conn_number(cx, args.root(0))?;
    if !with_conn(cx, i, |c| c.isopen())? {
        return Err(cx.error("connection is not open"));
    }
    let where_pos = robigo_rtbuiltins::coerce::vector::as_real_warn(cx, args.root(1))?;
    let origin = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))?;
    let rw = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?;
    if !where_pos.is_nan() {
        with_conn(cx, i, |c| {
            if c.push_back_len() > 0 {
                c.clear_push_back();
            }
        })?;
    }
    let pos = rconn_seek_cx(cx, i, where_pos, origin, rw)?;
    cx.build_scalar(out, pos)
}

// R: connections.c:do_truncate
pub fn do_truncate(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "truncate", 1, true)?;
    let i = conn_number(cx, args.root(0))?;
    conn_truncate_cx(cx, i)?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: connections.c:do_isatty
pub fn do_isatty(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "isatty", 1, true)?;
    let con = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let is = match con {
        0..=2 => robigo_inputs::is_terminal(con),
        _ => false,
    };
    out.set(cx, cx.logical_value(is as i32));
    Ok(())
}

fn has_non_names_attrib(cx: &Cx, x: Ref<'_>) -> bool {
    let Some(mut a) = x.attrib() else {
        return false;
    };
    let names_sym = cx.sym(RSym::Names).as_ref();
    while let Some(c) = a.as_cons() {
        if c.tag() != names_sym {
            return true;
        }
        a = c.cdr();
    }
    false
}

/// Append `pending` lines to the `STRSXP` in `data_root`, growing in place
/// when `allow_in_place` holds and `data_root` has room, or allocating a new
/// geometrically-sized growable `STRSXP` (copying existing `CHARSXP` pointers
/// without re-interning). Returns `true` if `data_root` was replaced with a
/// new `STRSXP`.
fn append_outtext_lines(cx: &mut Cx, data_root: Root<'_>, pending: &[Vec<u8>], allow_in_place: bool) -> RResult<bool> {
    if pending.is_empty() {
        return Ok(false);
    }
    let utf8 = cx.locale().utf8;
    cx.scope(|cx, s| {
        let old_len = data_root.bind(cx).len().unwrap_or(0);
        let new_len = old_len + pending.len();
        let can_in_place = allow_in_place
            && !data_root.bind(cx).is_altrep()
            && !has_non_names_attrib(cx, data_root.bind(cx))
            && cx.grow_in_place(data_root, new_len);
        let replaced = if can_in_place {
            if let Some(nm) = robigo_rtbuiltins::attrib::get_sym(cx, data_root.bind(cx), RSym::Names) {
                let nm_root = s.root(cx, nm);
                if !nm_root.bind(cx).is_altrep() && cx.grow_in_place(nm_root, new_len) {
                    let mut ul = cx.owned_list(nm_root)?;
                    for idx in old_len..new_len {
                        ul.set_blank(idx);
                    }
                } else {
                    let nm_std = if nm_root.bind(cx).needs_rooted_altrep() {
                        s.capture(cx, |cx, o| cx.altrep_to_std_vec(nm_root, false, o))?
                    } else {
                        nm_root
                    };
                    let cap = (old_len.saturating_mul(2)).max(new_len).max(16);
                    let new_nm = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let src = nm_std.bind(cx).as_vector::<Char<'_>>();
                            let mut nv = cx.alloc_vector::<Char<'_>>(cap)?;
                            let blank = cx.mk_char(b"", Encoding::Native)?;
                            let na = cx.na_string();
                            for idx in 0..old_len {
                                let ch = src.and_then(|v| (idx < v.len()).then(|| v.get(idx))).unwrap_or(blank);
                                nv.set(idx, ch);
                            }
                            for idx in old_len..new_len {
                                nv.set(idx, blank);
                            }
                            for idx in new_len..cap {
                                nv.set(idx, na);
                            }
                            if new_len < cap {
                                nv.set_growable(new_len);
                            }
                            Ok(nv.finish().into())
                        })
                    })?;
                    let names_sym = s.root(cx, cx.sym(RSym::Names).as_ref());
                    cx.install_attrib(data_root, names_sym, new_nm)?;
                }
            }
            false
        } else {
            let src_root = if data_root.bind(cx).needs_rooted_altrep() {
                s.capture(cx, |cx, o| cx.altrep_to_std_vec(data_root, false, o))?
            } else {
                data_root
            };
            let nm_opt = match robigo_rtbuiltins::attrib::get_sym(cx, data_root.bind(cx), RSym::Names) {
                Some(nm) => {
                    let nr = s.root(cx, nm);
                    if nr.bind(cx).needs_rooted_altrep() {
                        Some(s.capture(cx, |cx, o| cx.altrep_to_std_vec(nr, false, o))?)
                    } else {
                        Some(nr)
                    }
                }
                None => None,
            };
            let cap = (old_len.saturating_mul(2)).max(new_len).max(16);
            let new_vec = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let src = src_root.bind(cx).as_vector::<Char<'_>>();
                    let mut v = cx.alloc_vector::<Char<'_>>(cap)?;
                    let na = cx.na_string();
                    for idx in 0..old_len {
                        let ch = src.and_then(|sv| (idx < sv.len()).then(|| sv.get(idx))).unwrap_or(na);
                        v.set(idx, ch);
                    }
                    for idx in old_len..cap {
                        v.set(idx, na);
                    }
                    if new_len < cap {
                        v.set_growable(new_len);
                    }
                    if let Some(nm_std) = nm_opt {
                        let nsrc = nm_std.bind(cx).as_vector::<Char<'_>>();
                        let mut nv = cx.alloc_vector::<Char<'_>>(cap)?;
                        let blank = cx.mk_char(b"", Encoding::Native)?;
                        for idx in 0..old_len {
                            let ch = nsrc.and_then(|sv| (idx < sv.len()).then(|| sv.get(idx))).unwrap_or(blank);
                            nv.set(idx, ch);
                        }
                        for idx in old_len..new_len {
                            nv.set(idx, blank);
                        }
                        for idx in new_len..cap {
                            nv.set(idx, na);
                        }
                        if new_len < cap {
                            nv.set_growable(new_len);
                        }
                        let mut a = Attrs::new();
                        a.install(Attr { tag: cx.sym(RSym::Names), value: nv.finish().into() });
                        a.apply(cx, &mut v)?;
                    }
                    Ok(v.finish().into())
                })
            })?;
            data_root.reset(cx).set(cx, new_vec.bind(cx));
            true
        };
        let ch_slot = s.root(cx, cx.nil());
        for (i, bytes) in pending.iter().enumerate() {
            // R: connections.c:mkCharLocal (UTF-8 locale marks non-ASCII lines CE_UTF8)
            let enc = if utf8 && !bytes.is_ascii() { Encoding::Utf8 } else { Encoding::Native };
            let ch_out = ch_slot.reset(cx);
            cx.build(ch_out, |cx| Ok(cx.mk_char(bytes, enc)?.into()))?;
            cx.owned_list(data_root)?.set(old_len + i, ch_slot);
        }
        Ok(replaced)
    })
}

/// Unlock an output `textConnection`'s variable. The user may have removed
/// it: a write makes it again, and nothing is reported.
// R: connections.c:text_vfprintf, outtext_close
fn unlock_outtext(cx: &mut Cx, sym: Root<'_>, env: Root<'_>) -> RResult<()> {
    if cx.exists_var_in_frame(env, sym)? { cx.unlock_binding(sym, env) } else { Ok(()) }
}

/// Sync an output `textConnection`'s bound R variable in its target
/// environment (locking it, as GNU R's `text_vfprintf` does on each newline).
// R: connections.c:text_vfprintf
pub(crate) fn sync_outtext_slot(cx: &mut Cx, n: i32) -> RResult<()> {
    let update = {
        let mut slots = table(cx).slots.borrow_mut();
        let Some(slot) = slots.get_mut(n as usize).and_then(|s| s.as_deref_mut()) else {
            return Ok(());
        };
        if let Imp::OutText(ot) = &mut slot.imp
            && (ot.dirty || !ot.pending.is_empty())
            && let Some(data_g) = &ot.data
        {
            ot.dirty = false;
            let pending = std::mem::take(&mut ot.pending);
            let data_copy = cx.global(data_g.bind(cx));
            let binding = match (&ot.env, &ot.sym) {
                (Some(env_g), Some(sym_g)) => Some((cx.global(env_g.bind(cx)), cx.global(sym_g.bind(cx)))),
                _ => None,
            };
            Some((pending, data_copy, binding))
        } else {
            None
        }
    };
    if let Some((pending, data_g, binding)) = update {
        let mut new_data_g: Option<Global> = None;
        let r = cx.scope(|cx, s| {
            let data_root = s.root(cx, data_g.bind(cx));
            if let Some((ref env_g, ref sym_g)) = binding {
                let env = s.root(cx, env_g.bind(cx));
                let sym = s.root(cx, sym_g.bind(cx));
                let bound_matches = cx.binding_equals_raw(sym, env, data_root);
                let allow_in_place = bound_matches && !cx.shared(data_root.bind(cx));
                let replaced = append_outtext_lines(cx, data_root, &pending, allow_in_place)?;
                if replaced {
                    new_data_g = Some(cx.global(data_root.bind(cx)));
                }
                if replaced || !bound_matches {
                    unlock_outtext(cx, sym, env)?;
                    cx.define_var(sym, data_root, env)?;
                    cx.lock_binding_growable(sym, env)?;
                } else if !cx.binding_is_locked(sym, env).unwrap_or(false) {
                    cx.lock_binding_growable(sym, env)?;
                }
            } else {
                let allow_in_place = !cx.referenced(data_root.bind(cx));
                let replaced = append_outtext_lines(cx, data_root, &pending, allow_in_place)?;
                if replaced {
                    new_data_g = Some(cx.global(data_root.bind(cx)));
                }
            }
            Ok(())
        });
        cx.release_global(data_g);
        if let Some((env_g, sym_g)) = binding {
            cx.release_global(env_g);
            cx.release_global(sym_g);
        }
        if let Some(ng) = new_data_g {
            let old = {
                let mut slots = table(cx).slots.borrow_mut();
                if let Some(slot) = slots.get_mut(n as usize).and_then(|s| s.as_deref_mut())
                    && let Imp::OutText(ot) = &mut slot.imp
                {
                    ot.data.replace(ng)
                } else {
                    Some(ng)
                }
            };
            if let Some(old_g) = old {
                cx.release_global(old_g);
            }
        }
        r?;
    }
    Ok(())
}

pub fn flush_dirty_outtext(cx: &mut Cx) -> RResult<()> {
    let mut mask = table(cx).dirty_outtext_mask.replace(0);
    while mask != 0 {
        let i = mask.trailing_zeros() as i32;
        mask &= mask - 1;
        if let Err(e) = sync_outtext_slot(cx, i) {
            let t = table(cx);
            t.dirty_outtext_mask.set(t.dirty_outtext_mask.get() | mask);
            return Err(e);
        }
    }
    Ok(())
}

// R: connections.c:outtext_close, outtext_destroy
fn close_outtext(cx: &mut Cx, c: &mut Conn, release: bool) -> RResult<()> {
    let update = {
        let Imp::OutText(ot) = &mut c.imp else {
            return Ok(());
        };
        let had_last = !ot.lastline.is_empty();
        if had_last {
            ot.pending.push(std::mem::take(&mut ot.lastline));
        }
        let pending = std::mem::take(&mut ot.pending);
        let need_write = had_last || ot.dirty || !pending.is_empty();
        ot.dirty = false;
        let data_copy = ot.data.as_ref().map(|g| cx.global(g.bind(cx)));
        let binding = match (&ot.env, &ot.sym) {
            (Some(env_g), Some(sym_g)) => Some((cx.global(env_g.bind(cx)), cx.global(sym_g.bind(cx)))),
            _ => None,
        };
        if binding.is_some() || need_write { Some((need_write, pending, data_copy, binding)) } else { None }
    };
    c.set_incomplete(false);
    if let Some((need_write, pending, data_copy, binding)) = update {
        let mut new_data_g: Option<Global> = None;
        let r = cx.scope(|cx, s| {
            let binding_roots = binding.as_ref().map(|(e, sy)| (s.root(cx, e.bind(cx)), s.root(cx, sy.bind(cx))));
            if need_write && let Some(ref dg) = data_copy {
                let data_root = s.root(cx, dg.bind(cx));
                if let Some((env, sym)) = binding_roots {
                    let bound_matches = cx.binding_equals_raw(sym, env, data_root);
                    let allow_in_place = bound_matches && !cx.shared(data_root.bind(cx));
                    let replaced = append_outtext_lines(cx, data_root, &pending, allow_in_place)?;
                    if replaced {
                        new_data_g = Some(cx.global(data_root.bind(cx)));
                    }
                    unlock_outtext(cx, sym, env)?;
                    if replaced || !bound_matches {
                        cx.define_var(sym, data_root, env)?;
                    }
                } else {
                    let allow_in_place = !cx.referenced(data_root.bind(cx));
                    let replaced = append_outtext_lines(cx, data_root, &pending, allow_in_place)?;
                    if replaced {
                        new_data_g = Some(cx.global(data_root.bind(cx)));
                    }
                }
            } else if let Some((env, sym)) = binding_roots {
                unlock_outtext(cx, sym, env)?;
            }
            Ok(())
        });
        if let Some(dg) = data_copy {
            cx.release_global(dg);
        }
        if let Some((env_g, sym_g)) = binding {
            cx.release_global(env_g);
            cx.release_global(sym_g);
        }
        if let Some(ng) = new_data_g {
            let old = if let Imp::OutText(ot) = &mut c.imp { ot.data.replace(ng) } else { Some(ng) };
            if let Some(old_g) = old {
                cx.release_global(old_g);
            }
        }
        r?;
    }
    if release {
        let Imp::OutText(ot) = &mut c.imp else {
            return Ok(());
        };
        if let Some(data_g) = ot.data.take() {
            cx.release_global(data_g);
        }
        if let Some(sym_g) = ot.sym.take() {
            cx.release_global(sym_g);
        }
        if let Some(env_g) = ot.env.take() {
            cx.release_global(env_g);
        }
    }
    Ok(())
}

// R: connections.c:getConnectionCheck
fn conn_number_check(cx: &mut Cx, x: Root<'_>, cls: &str, var: &str) -> RResult<i32> {
    if !robigo_rtbuiltins::attrib::inherits(x.bind(cx), cls.as_bytes()) {
        return Err(cx.error(&format!("'{var}' is not a {cls}")));
    }
    let i = robigo_rtbuiltins::coerce::vector::as_integer(cx, x.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0;
    let internal_cls = with_conn(cx, i, |c| c.class)?;
    if internal_cls != cls {
        return Err(cx.error(&format!("internal connection is not a {cls}")));
    }
    Ok(i)
}

// R: connections.c:do_rawconnection, newraw, raw_init
pub fn do_rawconnection(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "rawConnection", 3, true)?;
    let desc = match args.get(cx, 0).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0) != cx.na_string() => {
            let s = robigo_rtbuiltins::coerce::text(v.get(0));
            robigo_rtbuiltins::text::to_native(s, cx.locale())
                .map(|b| b.into_owned())
                .unwrap_or_else(|_| v.get(0).bytes().to_vec())
        }
        _ => return Err(cx.error("invalid 'description' argument")),
    };
    let open = match args.get(cx, 2).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => return Err(cx.error("invalid 'open' argument")),
    };
    if open.contains('t') {
        return Err(cx.error("invalid 'open' argument"));
    }
    let ncon = next_connection(cx)?;
    let data = match args.get(cx, 1).as_vector::<u8>() {
        Some(rv) => rv.as_slice().map(<[u8]>::to_vec).unwrap_or_else(|| (0..rv.len()).map(|i| rv.get(i)).collect()),
        None => return Err(cx.error("invalid 'raw' argument")),
    };
    let mut canwrite = open.starts_with('w') || open.starts_with('a');
    let mut canread = open.starts_with('r');
    if open.len() >= 2 && open.as_bytes()[1] == b'+' {
        canread = true;
        canwrite = true;
    }
    let pos = if open.starts_with('a') { data.len() } else { 0 };
    let mut con = Conn::new("rawConnection", &desc, &open, Imp::Raw(RawConn { data, pos }));
    con.set_isopen(true);
    con.set_text(false);
    con.set_blocking(true);
    con.set_canseek(true);
    con.set_canread(canread);
    con.set_canwrite(canwrite);
    publish(cx, ncon, con, "rawConnection", out)
}

// R: connections.c:do_rawconvalue
pub fn do_rawconvalue(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "rawConnectionValue", 1, true)?;
    let i = conn_number_check(cx, args.root(0), "rawConnection", "con")?;
    let bytes = with_conn(cx, i, |c| -> Result<Vec<u8>, String> {
        if !c.canwrite() {
            return Err("'con' is not an output rawConnection".into());
        }
        let Imp::Raw(r) = &c.imp else {
            return Err("internal connection is not a rawConnection".into());
        };
        Ok(r.data.clone())
    })?
    .map_err(|m| cx.error(&m))?;
    cx.build(out, |cx| Ok(cx.alloc_copy(&bytes)?.finish().into()))
}

// R: connections.c:fifo_open
#[cfg(unix)]
fn fifo_open(c: &mut Conn) -> OpenResult {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    let mode = c.mode();
    let (name, is_temp) = if c.description.is_empty() {
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid = robigo_inputs::pid(robigo_inputs::Why::blocks("fifo(\"\"): an anonymous fifo's name"));
        let p = robigo_inputs::temp_dir().join(format!("Rf{pid}-{seq}"));
        (p.into_os_string().into_encoded_bytes(), true)
    } else {
        (expand_file_name(&c.description).0, false)
    };
    let shown = String::from_utf8_lossy(&name);
    let canwrite = mode.starts_with('w') || mode.starts_with('a');
    let mut canread = !canwrite;
    if mode.len() >= 2 && mode.as_bytes()[1] == b'+' {
        canread = true;
    }
    c.set_canwrite(canwrite);
    c.set_canread(canread);
    let path = path_of(&name);
    if canwrite {
        match robigo_inputs::metadata(&path) {
            Err(_) => {
                let Ok(cname) = CString::new(name.as_slice()) else {
                    return Err(format!("cannot create fifo '{shown}', reason 'invalid path'"));
                };
                // SAFETY: `cname` is a valid NUL-terminated C path string.
                #[allow(unsafe_code)]
                let res = unsafe { libc::mkfifo(cname.as_ptr(), 0o644) };
                if res != 0 {
                    let e = std::io::Error::last_os_error();
                    return Err(format!("cannot create fifo '{shown}', reason '{}'", strerror(&e)));
                }
            }
            Ok(md) => {
                if !md.file_type().is_fifo() {
                    return Err(format!("'{shown}' exists but is not a fifo"));
                }
            }
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    if canread && canwrite {
        opts.read(true).write(true);
    } else if canread {
        opts.read(true);
    } else {
        opts.write(true);
    }
    if mode.starts_with('a') {
        opts.append(true);
    }
    if !c.blocking() {
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = match robigo_inputs::open_with(&opts, &path, canread) {
        Ok(f) => f,
        Err(e) => {
            if e.raw_os_error() == Some(libc::ENXIO) {
                return Err(format!("fifo '{shown}' is not ready"));
            }
            return Err(format!("cannot open fifo '{shown}'"));
        }
    };
    if is_temp {
        let _ = robigo_inputs::remove_file(&path);
    }
    if let Imp::Fifo(f) = &mut c.imp {
        f.file = Some(file);
    }
    c.set_isopen(true);
    c.set_text(!(mode.len() >= 2 && mode.ends_with('b')));
    c.c.save = crate::rconn::NO_SAVE;
    Ok(())
}

#[cfg(not(unix))]
fn fifo_open(_c: &mut Conn) -> OpenResult {
    Err("fifo connections are not available on this system".to_string())
}

// R: connections.c:pipe_open
fn pipe_open(c: &mut Conn) -> OpenResult {
    use std::process::Stdio;
    let mode = c.mode();
    let canwrite = match mode.as_bytes().first() {
        Some(b'w') => true,
        Some(b'r') => false,
        _ => {
            let cmd_str = String::from_utf8_lossy(&c.description);
            return Err(format!("cannot open pipe() cmd '{cmd_str}': Invalid argument"));
        }
    };
    let canread = !canwrite;
    let cmd_str = String::from_utf8_lossy(&c.description).into_owned();
    #[cfg(unix)]
    let mut cmd = {
        let mut cmd = robigo_inputs::command(
            "/bin/sh",
            robigo_inputs::Why::blocks("pipe(): a child process read from or written to"),
        );
        cmd.arg("-c").arg(&cmd_str);
        cmd
    };
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let shell = robigo_inputs::var_os("COMSPEC").unwrap_or_else(|| std::ffi::OsString::from("cmd.exe"));
        let mut cmd = robigo_inputs::command(
            &shell,
            robigo_inputs::Why::blocks("pipe(): a child process read from or written to"),
        );
        // `cmd.exe /C` expects the command tail verbatim (matching `_popen`);
        // `.arg(&cmd_str)` would re-quote spaces and escape inner quotes as `\"`.
        cmd.raw_arg("/C").raw_arg(&cmd_str);
        cmd
    };
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (canread, Stdio::piped);
        let e = std::io::Error::from_raw_os_error(libc::ENOSYS);
        Err(format!("cannot open pipe() cmd '{cmd_str}': {}", strerror(&e)))
    }
    #[cfg(any(unix, windows))]
    {
        if canwrite {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdout(Stdio::piped());
        }
        let mut child = match cmd.spawn() {
            Ok(ch) => ch,
            Err(e) => return Err(format!("cannot open pipe() cmd '{cmd_str}': {}", strerror(&e))),
        };
        let stdin = if canwrite { child.stdin.take().map(std::io::BufWriter::new) } else { None };
        let stdout = if canread { child.stdout.take().map(std::io::BufReader::new) } else { None };
        if let Imp::Pipe(p) = &mut c.imp {
            p.child = Some(child);
            p.stdin = stdin;
            p.stdout = stdout;
        }
        c.set_isopen(true);
        c.set_canwrite(canwrite);
        c.set_canread(canread);
        c.set_text(!(mode.len() >= 2 && mode.ends_with('b')));
        c.c.save = crate::rconn::NO_SAVE;
        Ok(())
    }
}

// R: connections.c:do_fifo
pub fn do_fifo(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "fifo", 4, true)?;
    let desc = match args.get(cx, 0).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0) != cx.na_string() => {
            let s = robigo_rtbuiltins::coerce::text(v.get(0));
            robigo_rtbuiltins::text::to_native(s, cx.locale())
                .map(|b| b.into_owned())
                .unwrap_or_else(|_| v.get(0).bytes().to_vec())
        }
        _ => return Err(cx.error("invalid 'description' argument")),
    };
    let mut open = match args.get(cx, 1).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => return Err(cx.error("invalid 'open' argument")),
    };
    let block = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(2))?;
    let enc = match args.get(cx, 3).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0).bytes().len() <= 100 => {
            String::from_utf8_lossy(v.get(0).bytes()).into_owned()
        }
        _ => return Err(cx.error("invalid 'encoding' argument")),
    };
    if desc.is_empty() {
        if open.is_empty() {
            open = "w+".to_string();
        }
        if open != "w+" && open != "w+b" {
            open = "w+".to_string();
            cx.warning("fifo(\"\") only supports open = \"w+\" and open = \"w+b\": using the former")?;
        }
    }
    let ncon = next_connection(cx)?;
    let mode = if open.is_empty() { "r" } else { &open };
    let mut con = Conn::new("fifo", &desc, mode, Imp::Fifo(FifoConn { file: None }));
    con.set_blocking(block);
    con.set_encname(&enc);
    publish(cx, ncon, con, "fifo", out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
    }
    Ok(())
}

// R: connections.c:do_pipe
pub fn do_pipe(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "pipe", 3, true)?;
    let desc = match args.get(cx, 0).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0) != cx.na_string() => {
            let s = robigo_rtbuiltins::coerce::text(v.get(0));
            robigo_rtbuiltins::text::to_native(s, cx.locale())
                .map(|b| b.into_owned())
                .unwrap_or_else(|_| v.get(0).bytes().to_vec())
        }
        _ => return Err(cx.error("invalid 'description' argument")),
    };
    let open = match args.get(cx, 1).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => return Err(cx.error("invalid 'open' argument")),
    };
    let enc = match args.get(cx, 2).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0).bytes().len() <= 100 => {
            String::from_utf8_lossy(v.get(0).bytes()).into_owned()
        }
        _ => return Err(cx.error("invalid 'encoding' argument")),
    };
    let ncon = next_connection(cx)?;
    let mode = if open.is_empty() { "r" } else { &open };
    let mut con = Conn::new("pipe", &desc, mode, Imp::Pipe(PipeConn { child: None, stdout: None, stdin: None }));
    con.set_encname(&enc);
    publish(cx, ncon, con, "pipe", out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
    }
    Ok(())
}

// R: connections.c:do_textconvalue
pub fn do_textconvalue(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "textConnectionValue", 1, true)?;
    let i = conn_number_check(cx, args.root(0), "textConnection", "con")?;
    sync_outtext_slot(cx, i)?;
    let data_g = {
        let slots = table(cx).slots.borrow();
        match usize::try_from(i).ok().filter(|&idx| idx < NCONNECTIONS).and_then(|idx| slots[idx].as_deref()) {
            None => Err("invalid connection"),
            Some(c) if !c.canwrite() => Err("'con' is not an output textConnection"),
            Some(c) => match &c.imp {
                Imp::OutText(ot) => Ok(ot.data.as_ref().map(|g| cx.global(g.bind(cx)))),
                _ => Err("internal connection is not a textConnection"),
            },
        }
    }
    .map_err(|m| cx.error(m))?;
    if let Some(dg) = data_g {
        cx.scope(|cx, s| {
            let val = s.root(cx, dg.bind(cx));
            // Mark immutable so subsequent writes to `con` never mutate the
            // snapshot returned by `textConnectionValue()`.
            cx.mark_not_mutable(val);
            out.set(cx, val.bind(cx));
            Ok(())
        })?;
        cx.release_global(dg);
    } else {
        cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))?;
    }
    Ok(())
}

// R: connections.c:do_gzcon
pub fn do_gzcon(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "gzcon", 4, true)?;
    let icon = conn_number(cx, args.root(0))?;
    with_conn(cx, icon, |_| ())?;
    let level = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))?;
    if level == NA_INTEGER || !(0..=9).contains(&level) {
        return Err(cx.error("'level' must be one of 0 ... 9"));
    }
    let allow = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    if allow == NA_INTEGER {
        return Err(cx.error("'allowNonCompression' must be TRUE or FALSE"));
    }
    let text = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 3));
    if text == NA_INTEGER {
        return Err(cx.error("'text' must be TRUE or FALSE"));
    }
    let (is_gzcon, mode, class) = with_conn(cx, icon, |c| (c.is_gzcon(), c.mode().clone(), c.class))?;
    if is_gzcon {
        cx.warning("this is already a 'gzcon' connection")?;
        let x = args.get(cx, 0);
        out.set(cx, x);
        return Ok(());
    }
    let m = mode.as_str();
    let nmode = if m == "r" || m.starts_with("rb") {
        "rb"
    } else if m == "w" || m.starts_with("wb") {
        "wb"
    } else {
        return Err(cx.error("can only use read- or write- binary connections"));
    };
    if class == "file" && (m == "r" || m == "w") {
        cx.warning("using a text-mode 'file' connection may not work correctly")?;
    } else if class == "textConnection" && m == "w" {
        return Err(
            cx.error("cannot create a 'gzcon' connection from a writable textConnection; maybe use rawConnection")
        );
    }
    // R: connections.c:do_gzcon — R_PreserveObject(incon->ex_ptr) so the wrapped
    // connection's pointer stays alive while owned by the gzcon.
    let inner_pin = preserve_conn_ex_ptr(cx, icon);
    let mut inner = table(cx).slots.borrow_mut()[icon as usize].take().expect("checked above");
    if inner.ex_ptr.is_none() {
        inner.ex_ptr = inner_pin;
    } else if let Some(g) = inner_pin {
        cx.release_global(g);
    }
    let mut desc = b"gzcon(".to_vec();
    desc.extend_from_slice(&inner.description);
    desc.push(b')');
    desc.truncate(999);
    let inner_open = inner.isopen();
    let encname = inner.encname().clone();
    let mut con = Conn::new(
        "gzcon",
        &desc,
        nmode,
        Imp::Gzcon(Box::new(GzconConn {
            inner,
            level: level as u32,
            allow: allow != 0,
            io: None,
            held: Vec::new(),
            open_err: None,
        })),
    );
    con.set_text(text != 0);
    con.set_is_gzcon(true);
    con.set_encname(&encname);
    publish(cx, icon as usize, con, "gzcon", out)?;
    if inner_open {
        let ws = with_conn(cx, icon, |c| c.open_warnings())?;
        for w in ws {
            cx.warning(&w)?;
        }
        let allow_intr = !cx.interrupts_suspended();
        let temp_dir = cx.temp_dir();
        let utf8locale = cx.locale().utf8;
        let gz_pool = table(cx).gz_pool();
        let r = with_conn(cx, icon, |c| gzcon_open(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool)))?;
        finish_open(cx, icon)?;
        if let Err((w, true)) = r {
            cx.warning(&w)?;
        }
    }
    Ok(())
}

// R: connections.c:do_sumconnection
pub fn do_sumconnection(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "summary.connection", 1, true)?;
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let fields = with_conn(cx, n, |c| {
        let yn = |b: bool| if b { b"yes".to_vec() } else { b"no".to_vec() };
        [
            c.description.clone(),
            c.class_bytes().to_vec(),
            c.mode().as_bytes().to_vec(),
            if c.text() { b"text".to_vec() } else { b"binary".to_vec() },
            if c.isopen() { b"opened".to_vec() } else { b"closed".to_vec() },
            yn(c.canread()),
            yn(c.canwrite()),
        ]
    })?;
    let names: [&[u8]; 7] = [b"description", b"class", b"mode", b"text", b"opened", b"can read", b"can write"];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Ref<'_>>(7)?;
        let mut nm = cx.alloc_vector::<Char<'_>>(7)?;
        for i in 0..7 {
            ans.set(i, cx.mk_string(&fields[i], Encoding::Native)?);
            nm.set(i, cx.mk_char(names[i], Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

/// `con->open(con)` in the connection's own mode: false and the warning on
/// failure (do_parse's `if(!con->open(con)) error(...)`).
pub fn open(cx: &mut Cx, n: i32) -> RResult<bool> {
    let allow_intr = !cx.interrupts_suspended();
    let temp_dir = cx.temp_dir();
    let utf8locale = cx.locale().utf8;
    let gz_pool = table(cx).gz_pool();
    let r = run_open(cx, n, |c| open_conn(c, allow_intr, temp_dir.as_deref(), utf8locale, Some(&gz_pool)))?;
    match r {
        Ok(()) => Ok(true),
        Err(w) => {
            if let Some(msg) = w.strip_prefix(internet::REPRINTF_PREFIX) {
                cx.reprintf(msg.as_bytes());
            } else if !w.is_empty() {
                cx.warning(&w)?;
            }
            Ok(false)
        }
    }
}

/// Everything left to read on connection `n`, in two parts:
///
/// 1. what `Rconn_fgetc` gives before the stream (the pushback, then a held
///    character; all of a text connection, which has no stream), each byte
///    as `Rconn_fgetc` gives it, and
/// 2. the stream's bytes as they are: `Rconn_fgetc` would map their line
///    ends, the caller does ([`crate::source`]).
///
/// A read the system fails ends the input, as `fgetc`'s EOF does there;
/// robigo-rt's own refusals (a connection it cannot read yet) are errors.
// R: connections.c:Rconn_fgetc, file_fgetc_internal, source.c:R_ParseConn
pub fn read_to_end(cx: &mut Cx, n: i32) -> RResult<(Vec<u8>, Vec<u8>)> {
    let ours = our_fgetc(cx);
    let mut all = Vec::new();
    let before =
        |c: &mut Conn| c.pending_fgetc() || c.ready.is_some() || c.inconv.is_some() || matches!(c.imp, Imp::Text(_));
    let pre = with_conn(cx, n, |c| -> Option<Result<bool, FgetcErr>> {
        if c.needs_cx_read() {
            return None;
        }
        Some((|| {
            while before(c) {
                match conn_fgetc(c, ours)? {
                    R_EOF => return Ok(true),
                    ch => all.push(ch as u8),
                }
            }
            Ok(false)
        })())
    })?;
    match pre {
        Some(Ok(true)) => return Ok((all, Vec::new())),
        Some(Ok(false)) => {}
        Some(Err(FgetcErr::Msg(m))) => return Err(cx.error(&m)),
        Some(Err(FgetcErr::Warn(_))) => return Err(cx.error("robigo: an iconv warning with the connection borrowed")),
        Some(Err(FgetcErr::Need)) => return Err(cx.error("robigo: a gzip read with the connection borrowed")),
        None => {
            while with_conn(cx, n, before)? {
                match fgetc_cx_r(cx, n, |c| conn_fgetc(c, ours))? {
                    R_EOF => return Ok((all, Vec::new())),
                    ch => all.push(ch as u8),
                }
            }
        }
    }
    let mut raw = Vec::new();
    let (gz, buffered) = with_conn(cx, n, |c| (c.needs_cx_read(), !c.c.buff.is_null()))?;
    if gz && buffered {
        // Rconn_fgetc's: the buffer, filled again as it empties
        let mut buf = vec![0u8; RBUFFCON_LEN_DEFAULT];
        loop {
            let k = with_conn(cx, n, |c| from_buffer(c, &mut buf))?;
            raw.extend_from_slice(&buf[..k]);
            match buff_fill_cx(cx, n)? {
                Ok(0) => return Ok((all, raw)),
                Ok(_) => {}
                Err(m) => return Err(cx.error(&m)),
            }
        }
    }
    let mut buf = vec![0u8; 65536];
    loop {
        match conn_read_cx(cx, n, &mut buf)? {
            Ok(0) => return Ok((all, raw)),
            // a count past what was asked for, a negative int (a damaged
            // gzfile's -1): Rconn_fgetc's buff_fill error, or (unbuffered)
            // gzfile_fgetc_internal's R_EOF
            Ok(k) if k > buf.len() && buffered => return Err(cx.error("error reading from the connection")),
            Ok(k) if k > buf.len() => return Ok((all, raw)),
            Ok(k) => raw.extend_from_slice(&buf[..k]),
            Err(e) if e.raw_os_error().is_none() => return Err(cx.error(&e.to_string())),
            Err(_) => return Ok((all, raw)),
        }
    }
}

// R: sysutils.c:translateChar0
fn translate_char0<'a>(cx: &Cx, c: Char<'a>, use_bytes: bool) -> std::borrow::Cow<'a, [u8]> {
    if c == cx.na_string() {
        return std::borrow::Cow::Borrowed(b"NA");
    }
    if use_bytes {
        return std::borrow::Cow::Borrowed(c.bytes());
    }
    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
        .unwrap_or(std::borrow::Cow::Borrowed(c.bytes()))
}

// R: connections.c:do_writelines
pub fn do_writelines(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "writeLines", 4, true)?;
    if args.get(cx, 0).sexptype() != STRSXP {
        return Err(cx.error("invalid 'text' argument"));
    }
    let n = conn_number(cx, args.root(1))?;
    with_conn(cx, n, |_| ())?;
    if args.get(cx, 2).sexptype() != STRSXP {
        return Err(cx.error("invalid 'sep' argument"));
    }
    let use_bytes = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 3));
    if use_bytes == NA_INTEGER {
        return Err(cx.error("invalid 'useBytes' argument"));
    }
    let use_bytes = use_bytes != 0;
    let wasopen = flags(cx, n)?.isopen;
    if !wasopen && !open_with_mode(cx, n, "wt")? {
        return Err(cx.error("cannot open the connection"));
    }
    let r = (|| {
        if !flags(cx, n)?.canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        let altrep = |cx: &mut Cx| {
            robigo_rtbuiltins::util::not_yet(cx, Some(call), "writeLines() of a package ALTREP character vector")
        };
        let sep: Vec<u8> = {
            let Some(sep) = args.get(cx, 2).as_vector::<Char<'_>>() else { return Err(altrep(cx)) };
            // STRING_ELT(sep, 0) of an empty vector is R_NilValue, which
            // translateChar0 refuses (CHAR of it, with useBytes, reads past
            // the vector: the same error here)
            if sep.is_empty() {
                return Err(cx.error("'Rf_translateChar0' must be called on a CHARSXP, but got 'NULL'"));
            }
            translate_char0(cx, sep.get(0), use_bytes).into_owned()
        };
        if args.get(cx, 0).as_vector::<Char<'_>>().is_none() {
            return Err(altrep(cx));
        }
        if n == 1 || n == 2 {
            let mut buf = Vec::new();
            {
                let text = args.get(cx, 0).as_vector::<Char<'_>>().expect("checked");
                for i in 0..text.len() {
                    buf.extend_from_slice(&translate_char0(cx, text.get(i), use_bytes));
                    buf.extend_from_slice(&sep);
                }
            }
            if n == 1 {
                cx.rprintf(&buf)
            } else {
                cx.reprintf(&buf)
            }
            flush_dirty_outtext(cx)?;
            return Ok(());
        }
        if with_conn(cx, n, |c| c.is_custom())? {
            let nlines = args.get(cx, 0).as_vector::<Char<'_>>().expect("checked").len();
            for i in 0..nlines {
                let mut line = {
                    let text = args.get(cx, 0).as_vector::<Char<'_>>().expect("checked");
                    translate_char0(cx, text.get(i), use_bytes).into_owned()
                };
                line.extend_from_slice(&sep);
                custom_printf_bytes(cx, n, &line)?;
            }
            return Ok(());
        }
        // Rconn_printf(con, "%s%s", ...) for each string as it is
        // translated: the first that fails raises its error, the rest are
        // not written
        let allow_intr = !cx.interrupts_suspended();
        let r: Result<(), WriteErr> = {
            let cx: &Cx = cx;
            let text = args.get(cx, 0).as_vector::<Char<'_>>().expect("checked");
            let mut slots = table(cx).slots.borrow_mut();
            match usize::try_from(n).ok().and_then(|i| slots.get_mut(i)).and_then(|s| s.as_deref_mut()) {
                None => Err(WriteErr::Msg("invalid connection".to_string())),
                Some(c)
                    if matches!(
                        c.imp,
                        Imp::Sock(_)
                            | Imp::Pipe(_)
                            | Imp::Fifo(_)
                            | Imp::Gz(_)
                            | Imp::Bz(_)
                            | Imp::Xz(_)
                            | Imp::Gzcon(_)
                    ) || c.outconv.is_some() =>
                {
                    (|| -> Result<(), WriteErr> {
                        let mut buf = Vec::with_capacity(65536.min(text.len().saturating_mul(16).max(64)));
                        for i in 0..text.len() {
                            let line = translate_char0(cx, text.get(i), use_bytes);
                            if !buf.is_empty() && buf.len() + line.len() + sep.len() > 65536 {
                                rconn_printf(c, &[&buf], allow_intr)?;
                                buf.clear();
                            }
                            buf.extend_from_slice(&line);
                            buf.extend_from_slice(&sep);
                        }
                        if !buf.is_empty() {
                            rconn_printf(c, &[&buf], allow_intr)?;
                        }
                        Ok(())
                    })()
                }
                Some(c) => (0..text.len()).try_for_each(|i| {
                    rconn_printf(c, &[&translate_char0(cx, text.get(i), use_bytes), &sep], allow_intr)
                }),
            }
        };
        match r {
            Ok(()) => {}
            Err(WriteErr::Interrupted) => cx.check_user_interrupt()?,
            Err(WriteErr::Msg(m)) => return Err(cx.error(&m)),
        }
        sync_outtext_slot(cx, n)?;
        Ok(())
    })();
    if !wasopen {
        // checkClose (con_cleanup's, on an error)
        if with_conn(cx, n, |c| c.is_custom())? {
            close_only(cx, n)?;
        } else if let Some(w) = with_conn(cx, n, close_conn)? {
            cx.warning(&w)?;
        }
    }
    r?;
    out.set(cx, cx.nil());
    Ok(())
}

pub struct FileBuffSnap {
    pos: usize,
    stored: usize,
    saved: Vec<u8>,
}

pub fn snapshot_buff(cx: &mut Cx, n: i32) -> RResult<Option<FileBuffSnap>> {
    with_conn(cx, n, |c| {
        if matches!(c.imp, Imp::File(_)) && !c.c.buff.is_null() {
            let stored = c.c.buff_stored_len;
            Some(FileBuffSnap { pos: c.c.buff_pos, stored, saved: c.buff[..stored].to_vec() })
        } else {
            None
        }
    })
}

/// Give the last `k` bytes read from a file connection back, so the next
/// read starts there (what `R_ParseConn` leaves unread when it stops after
/// the `n`-th expression), and with `held` the character Rconn_fgetc holds
/// to give first (`con->save`: what it read after a CR, the newline a
/// second CR stands for, or [`R_EOF`]). `held` replaces only that one
/// character: input pushed back before it is not given back here. False
/// for any other connection.
///
/// When `snap` is `Some` (a buffered text file), restores the 4096-byte
/// read-ahead buffer to the exact chunk `buff_fgetc` would hold after
/// reading `raw.len() - k` bytes, matching GNU R's `seek()` positions.
pub fn unread(
    cx: &mut Cx,
    n: i32,
    k: usize,
    held: Option<c_int>,
    raw: &[u8],
    snap: Option<&FileBuffSnap>,
) -> RResult<bool> {
    with_conn(cx, n, |c| {
        let back = match &mut c.imp {
            Imp::File(f) => {
                if let Some(snap) = snap
                    && !c.c.buff.is_null()
                    && !f.last_was_write
                    && let Some(fp) = f.fp.as_mut()
                {
                    let behind = raw.len().saturating_sub(k);
                    let init_unread = snap.stored.saturating_sub(snap.pos);
                    if behind <= init_unread {
                        let seek_back = raw.len().saturating_sub(init_unread);
                        let ok = seek_back == 0 || fp.fseeko(-(seek_back as i64), stdio::Whence::Cur) == 0;
                        if ok {
                            c.buff[..snap.stored].copy_from_slice(&snap.saved);
                            c.c.buff_stored_len = snap.stored;
                            c.c.buff_pos = snap.pos + behind;
                        }
                        ok
                    } else {
                        let extra = behind - init_unread;
                        let chunk_start = ((extra - 1) / RBUFFCON_LEN_DEFAULT) * RBUFFCON_LEN_DEFAULT;
                        let raw_start = init_unread + chunk_start;
                        let raw_end = (raw_start + RBUFFCON_LEN_DEFAULT).min(raw.len());
                        let chunk_len = raw_end - raw_start;
                        let seek_back = raw.len() - raw_end;
                        let ok = seek_back == 0 || fp.fseeko(-(seek_back as i64), stdio::Whence::Cur) == 0;
                        if ok {
                            c.buff[..chunk_len].copy_from_slice(&raw[raw_start..raw_end]);
                            c.c.buff_stored_len = chunk_len;
                            c.c.buff_pos = extra - chunk_start;
                        }
                        ok
                    }
                } else {
                    match f.fp.as_mut() {
                        // nothing to give back but the held character: no seek (a
                        // fifo cannot)
                        Some(_) if k == 0 && !f.last_was_write => true,
                        Some(fp) if !f.last_was_write => fp.fseeko(-(k as i64), stdio::Whence::Cur) == 0,
                        _ => false,
                    }
                }
            }
            _ => false,
        };
        if back && let Some(h) = held {
            c.c.save = h;
        }
        back
    })
}

pub fn has_inconv(cx: &mut Cx, n: i32) -> RResult<bool> {
    with_conn(cx, n, |c| c.inconv.is_some())
}

// R: gram.y:con_getc
pub fn fgetc_demand(cx: &mut Cx, n: i32) -> RResult<Option<u8>> {
    let ours = our_fgetc(cx);
    let ch = fgetc_cx_r(cx, n, |c| conn_fgetc(c, ours))?;
    Ok((ch != R_EOF).then_some(ch as u8))
}

pub fn has_push_back(cx: &mut Cx, n: i32) -> RResult<bool> {
    with_conn(cx, n, |c| c.c.save2 != crate::rconn::NO_SAVE || c.push_back_len() > 0)
}

pub fn has_pending_fgetc(cx: &mut Cx, n: i32) -> RResult<bool> {
    with_conn(cx, n, |c| c.pending_fgetc())
}

/// Whether connection `n` is a seekable file connection (safe for the
/// `read_to_end` + rewind fast path in `parse()`). Non-seekable files such as
/// `file(path, raw = TRUE)` or PTYs/FIFOs return `false` and use streaming.
pub fn is_file(cx: &mut Cx, n: i32) -> RResult<bool> {
    with_conn(cx, n, |c| {
        if !c.canseek() {
            return false;
        }
        let Imp::File(f) = &mut c.imp else { return false };
        f.fp.as_mut().is_some_and(|fp| fp.ftello() >= 0)
    })
}

#[cfg(test)]
mod expand_tests {
    use super::{R_PATH_MAX, expand_file_name, expand_file_name_unix, tilde_expand_word};
    use robigo_rtcore::clib::passwd_home;

    #[test]
    fn names_without_a_tilde_or_a_known_user_stay() {
        for s in [&b"etc/x"[..], b"", b"a~b", b"/~root", b"~robigo-no-such-user/x", b"~robigo-no-such-user", b"~a\0b/x"]
        {
            assert_eq!(expand_file_name_unix(s), (s.to_vec(), None), "{s:?}");
        }
    }

    #[test]
    fn tilde_user_is_split_at_the_first_slash() {
        // (root's entry, where the password database has one)
        let Some(home) = passwd_home(Some(b"root")) else { return };
        let with = |tail: &[u8]| [&home[..], tail].concat();
        assert_eq!(expand_file_name_unix(b"~root"), (home.clone(), None));
        assert_eq!(expand_file_name_unix(b"~root/"), (with(b"/"), None));
        assert_eq!(expand_file_name_unix(b"~root/x/y"), (with(b"/x/y"), None));
        assert_eq!(expand_file_name_unix(b"~root//x"), (with(b"//x"), None));
    }

    #[test]
    fn tilde_alone_is_home_else_the_process_user() {
        let home = match robigo_inputs::var_os("HOME") {
            Some(h) if !h.is_empty() => Some(robigo_rtcore::clib::os_bytes(h.as_os_str()).to_vec()),
            _ => passwd_home(None),
        };
        let Some(home) = home else {
            assert_eq!(expand_file_name_unix(b"~/x"), (b"~/x".to_vec(), None));
            return;
        };
        assert_eq!(expand_file_name_unix(b"~"), (home.clone(), None));
        assert_eq!(expand_file_name_unix(b"~/x"), ([&home[..], b"/x"].concat(), None));
    }

    #[test]
    fn an_expansion_from_r_path_max_on_is_refused_with_the_warning() {
        let Some(home) = passwd_home(Some(b"root")) else { return };
        // home + "/" + tail: one byte under the limit fits, the limit does not
        let fits = R_PATH_MAX - 1 - home.len() - 1;
        let s = [&b"~root/"[..], &vec![b'a'; fits]].concat();
        let (v, w) = expand_file_name_unix(&s);
        assert_eq!((v.len(), w), (R_PATH_MAX - 1, None));
        let s = [&b"~root/"[..], &vec![b'a'; fits + 1]].concat();
        let msg = format!("expanded path length {R_PATH_MAX} would be too long for\n{}\n", String::from_utf8_lossy(&s));
        assert_eq!(expand_file_name_unix(&s), (s.clone(), Some(msg)));
    }

    #[test]
    fn readline_expansion_keeps_unknown_users_and_cuts_long_names() {
        for s in [&b"etc/x"[..], b"", b"a~b", b"/~root", b"~robigo-no-such-user/x", b"~robigo-no-such-user"] {
            assert_eq!(tilde_expand_word(s), s.to_vec(), "{s:?}");
            assert_eq!(expand_file_name(s), (s.to_vec(), vec![]), "{s:?}");
        }
        // any name of R_PATH_MAX bytes or more, with or without a tilde
        let s = vec![b'a'; R_PATH_MAX];
        let (v, w) = expand_file_name(&s);
        assert_eq!(v, s[..R_PATH_MAX - 1].to_vec());
        let msg = format!("expanded path length {R_PATH_MAX} would be too long for\n{}\n", String::from_utf8_lossy(&s));
        assert_eq!(w, vec![msg]);
        let s = vec![b'a'; R_PATH_MAX - 1];
        assert_eq!(expand_file_name(&s), (s.clone(), vec![]));
        let Some(home) = passwd_home(Some(b"root")) else { return };
        let s = [&b"~root/"[..], &vec![b'b'; R_PATH_MAX]].concat();
        let (v, w) = expand_file_name(&s);
        assert_eq!(v.len(), R_PATH_MAX - 1);
        assert!(v.starts_with(&home));
        assert_eq!(w.len(), 1);
        assert_eq!(expand_file_name(b"~root/x").0, [&home[..], b"/x"].concat());
    }
}

#[cfg(test)]
mod gz_reader_tests {
    use super::{Cont, GZ_INVALID, GZ_NEG, GzKind, GzReader, GzSrc, GzStep, Z_BUFSIZE, Zerr};
    use std::io::{Cursor, Write};

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn stored_then_bad(data: &[u8]) -> Vec<u8> {
        let mut v = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0];
        v.extend_from_slice(&(data.len() as u16).to_le_bytes());
        v.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
        v.extend_from_slice(data);
        v.push(0x07);
        v.extend_from_slice(&[0; 16]);
        v
    }

    fn bad_crc(data: &[u8]) -> Vec<u8> {
        let mut bytes = gz(data);
        let k = bytes.len() - 7;
        bytes[k] ^= 1;
        bytes
    }

    fn crc(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    type Reader = GzReader<Cursor<Vec<u8>>>;

    fn reader(bytes: Vec<u8>) -> Reader {
        GzReader::new(Cursor::new(bytes), GzKind::File, true)
    }

    fn gzcon(bytes: Vec<u8>) -> Reader {
        GzReader::new(Cursor::new(bytes), GzKind::Con, true)
    }

    fn read<R: GzSrc>(r: &mut GzReader<R>, n: usize) -> (usize, Vec<(String, Zerr)>) {
        let mut b = vec![0; n];
        let mut st = r.read(&mut b).unwrap();
        let mut said = Vec::new();
        loop {
            let k = match st {
                GzStep::Done(k) | GzStep::Whole(k) => return (k, said),
                GzStep::Warn(m, k) => {
                    said.push((format!("warning: {m}"), r.z_err()));
                    k
                }
                GzStep::WarnOwned(m, k) => {
                    said.push((format!("warning: {m}"), r.z_err()));
                    k
                }
                GzStep::Print(t, k) => {
                    said.push((format!("print: {t}"), r.z_err()));
                    k
                }
                GzStep::Again => {
                    said.push(("again".to_owned(), r.z_err()));
                    st = r.read_on(&mut b).unwrap();
                    continue;
                }
                GzStep::UrlError(m) => panic!("unexpected url error: {m}"),
                GzStep::Interrupted(n) => panic!("unexpected interrupt: {n}"),
            };
            st = r.resume(k);
        }
    }

    fn read_left<R: GzSrc>(r: &mut GzReader<R>, n: usize) -> (String, Cont) {
        let mut b = vec![0; n];
        match r.read(&mut b).unwrap() {
            GzStep::Warn(m, k) => (format!("warning: {m}"), k),
            GzStep::WarnOwned(m, k) => (format!("warning: {m}"), k),
            GzStep::Print(t, k) => (format!("print: {t}"), k),
            GzStep::Done(k) | GzStep::Whole(k) => panic!("the read ended with {k}"),
            GzStep::Again => panic!("the read stopped for its source"),
            GzStep::UrlError(m) => panic!("unexpected url error: {m}"),
            GzStep::Interrupted(n) => panic!("unexpected interrupt: {n}"),
        }
    }

    fn w(z: Zerr) -> (String, Zerr) {
        (format!("warning: {GZ_INVALID}"), z)
    }

    #[test]
    fn small_and_large_reads_give_the_data() {
        let data: Vec<u8> = (0..3 * Z_BUFSIZE as u32 + 17).map(|i| (i * 7 % 251) as u8).collect();
        for pattern in [&[1usize, 3, 4][..], &[4], &[Z_BUFSIZE], &[5, Z_BUFSIZE + 3, 2]] {
            for kind in [GzKind::File, GzKind::Con] {
                let mut r = GzReader::new(Cursor::new([gz(&data[..1000]), gz(&data[1000..])].concat()), kind, true);
                let mut got = Vec::new();
                let mut i = 0;
                loop {
                    let mut b = vec![0; pattern[i % pattern.len()]];
                    i += 1;
                    let n = match r.read(&mut b).unwrap() {
                        GzStep::Done(n) => n,
                        st => panic!("{st:?}"),
                    };
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&b[..n]);
                }
                assert_eq!(got, data, "{pattern:?} {kind:?}");
            }
        }
    }

    #[test]
    fn a_bad_crc_warns_with_the_bytes_then_every_read_warns_and_fails() {
        let mut r = reader(bad_crc(b"abcdef"));
        assert_eq!(read(&mut r, 4), (4, vec![]));
        assert_eq!(read(&mut r, 3), (2, vec![w(Zerr::StreamEnd)]));
        assert_eq!(r.z_err(), Zerr::DataError);
        assert_eq!(read(&mut r, 3), (GZ_NEG, vec![w(Zerr::DataError)]));
        assert_eq!(read(&mut r, 0), (GZ_NEG, vec![w(Zerr::DataError)]), "even an empty one");
        // the read of the last byte meets the trailer
        let mut r = reader(bad_crc(b"abcdef"));
        assert_eq!(read(&mut r, 6), (6, vec![w(Zerr::StreamEnd)]));
        // a read that makes nothing before the bad trailer warns twice
        let mut r = reader(bad_crc(b""));
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::StreamEnd), w(Zerr::DataError)]));
        // large reads (in place) the same
        let data = vec![5u8; 3 * Z_BUFSIZE];
        let mut r = reader(bad_crc(&data));
        assert_eq!(read(&mut r, 4 * Z_BUFSIZE), (3 * Z_BUFSIZE, vec![w(Zerr::StreamEnd)]));
        assert_eq!(read(&mut r, 4 * Z_BUFSIZE), (GZ_NEG, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn a_read_while_the_trailer_warns_finds_the_stream_at_its_end() {
        // (a calling handler's read, before the warning returns)
        let mut r = reader(bad_crc(b"abcdef"));
        let (_, k) = read_left(&mut r, 10);
        assert_eq!(read(&mut r, 10), (0, vec![]));
        assert_eq!(r.resume(k), GzStep::Done(6));
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn a_warning_that_leaves_the_read_leaves_the_state_it_had() {
        // the trailer's: the stream at its end
        let mut r = reader(bad_crc(b"abcdef"));
        read_left(&mut r, 10);
        assert_eq!(read(&mut r, 10), (0, vec![]));
        assert_eq!(read(&mut r, 10), (0, vec![]));
        // getLong's EOF set Z_DATA_ERROR before it: the error stays
        let mut bytes = gz(b"abcdef");
        bytes.truncate(bytes.len() - 6);
        let mut r = reader(bytes);
        assert_eq!(read_left(&mut r, 10).0, w(Zerr::DataError).0);
        assert_eq!(r.z_err(), Zerr::DataError);
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn a_bad_block_ends_the_read_reaching_it_without_a_warning() {
        let data = [9u8; 40];
        // before the boundary: fine
        let mut r = reader(stored_then_bad(&data));
        assert_eq!(read(&mut r, 39), (39, vec![]));
        assert_eq!(read(&mut r, 0), (0, vec![]), "an empty read meets nothing");
        // a read reaching it exactly, or past it: its bytes, no warning
        assert_eq!(read(&mut r, 1), (1, vec![]));
        assert_eq!(read(&mut r, 1), (GZ_NEG, vec![w(Zerr::DataError)]));
        let mut r = reader(stored_then_bad(&data));
        assert_eq!(read(&mut r, 100), (40, vec![]));
        assert_eq!(read(&mut r, 100), (GZ_NEG, vec![w(Zerr::DataError)]));
        // nothing made: the warning, and -1
        let mut r = reader(stored_then_bad(&[]));
        assert_eq!(read(&mut r, 100), (GZ_NEG, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn a_truncated_stream_ends_without_a_warning() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 13 % 256) as u8).collect();
        let mut bytes = stored_then_bad(&data);
        bytes.truncate(1000);
        let mut r = reader(bytes);
        assert_eq!(read(&mut r, 600), (600, vec![]));
        // (15 bytes of headers: 985 of data)
        assert_eq!(read(&mut r, 600), (985 - 600, vec![]));
        assert_eq!(read(&mut r, 600), (0, vec![]));
        assert_eq!(read(&mut r, 600), (0, vec![]));
    }

    #[test]
    fn a_trailer_cut_in_the_length_errs_at_the_next_read() {
        // getLong's last byte EOF: Z_DATA_ERROR, with every byte read
        let mut bytes = gz(b"abcdef");
        bytes.truncate(bytes.len() - 2);
        let mut r = reader(bytes);
        assert_eq!(read(&mut r, 10), (6, vec![]));
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::DataError)]));
        // cut in the CRC: the trailer's warning
        let mut bytes = gz(b"abcdef");
        bytes.truncate(bytes.len() - 6);
        let mut r = reader(bytes);
        assert_eq!(read(&mut r, 10), (6, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn a_bad_header_warns_at_the_first_read() {
        let mut bytes = gz(b"abcdef");
        bytes[2] = 7;
        let mut r = reader(bytes);
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::DataError)]));
        assert_eq!(read(&mut r, 10), (GZ_NEG, vec![w(Zerr::DataError)]));
    }

    #[test]
    fn gzcon_prints_a_bad_crc_and_reads_on() {
        let mut r = gzcon(bad_crc(b"abcdef"));
        let sum = crc(b"abcdef");
        let (n, said) = read(&mut r, 10);
        assert_eq!(n, 6);
        assert_eq!(said, vec![(format!("print: crc error {:x} {sum:x}\n", sum ^ 0x100), Zerr::DataError)]);
        // the next reads take the length, then EOFs, as the CRC
        assert_eq!(read(&mut r, 10), (0, vec![(format!("print: crc error 6 {sum:x}\n"), Zerr::DataError)]));
        let p = format!("print: crc error fffefefeff {sum:x}\n");
        assert_eq!(read(&mut r, 10), (0, vec![(p, Zerr::DataError)]));
        // a bad block: the bytes, then nothing, and no word of it
        let mut r = gzcon(stored_then_bad(&[9u8; 40]));
        assert_eq!(read(&mut r, 100), (40, vec![]));
        assert_eq!(read(&mut r, 100), (0, vec![]));
    }

    #[test]
    fn gzcon_warns_of_trailing_data_then_reads_it_as_it_is() {
        let msg = "warning: file stream has trailing content that appears not to be compressed by gzip".to_owned();
        let mut r = gzcon([gz(b"abcdef"), b"junk".to_vec()].concat());
        assert_eq!(read(&mut r, 10), (6, vec![(msg.clone(), Zerr::StreamEnd)]));
        let mut b = [0u8; 10];
        assert_eq!(r.read(&mut b).unwrap(), GzStep::Done(4));
        assert_eq!(&b[..4], b"junk");
        // a warning that leaves: the stream at its end
        let mut r = gzcon([gz(b"abcdef"), b"junk".to_vec()].concat());
        read_left(&mut r, 10);
        assert_eq!(read(&mut r, 10), (0, vec![]));
        // a gzfile stops there
        let mut r = reader([gz(b"abcdef"), b"junk".to_vec()].concat());
        assert_eq!(read(&mut r, 10), (6, vec![]));
        assert_eq!(read(&mut r, 10), (0, vec![]));
    }

    #[test]
    fn gzcon_keeps_the_error_of_a_bad_next_header() {
        let msg = "warning: file stream has trailing content that appears not to be compressed by gzip".to_owned();
        let bytes = [gz(&[1, 2, 3, 4, 5]), vec![31, 139, 7, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]].concat();
        let mut r = gzcon(bytes);
        assert_eq!(read_left(&mut r, 100).0, msg);
        assert_eq!(r.z_err(), Zerr::DataError);
        let sum = crc(&[1, 2, 3, 4, 5]);
        assert_eq!(read(&mut r, 100), (0, vec![(format!("print: crc error 4030201 {sum:x}\n"), Zerr::DataError)]));
    }

    struct ThenNeg(Vec<u8>, bool);

    impl GzSrc for ThenNeg {
        fn src_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.1 {
                return Ok(GZ_NEG);
            }
            self.1 = true;
            let k = self.0.len().min(buf.len());
            buf[..k].copy_from_slice(&self.0[..k]);
            Ok(k)
        }
    }

    #[test]
    fn gzcon_counts_a_wrapped_connections_failure_as_uint() {
        // transparent: the bytes held, then (uInt) -1: one byte short
        let mut r = GzReader::new(ThenNeg(b"plain".to_vec(), false), GzKind::Con, true);
        assert!(matches!(r.check_header().unwrap(), super::Header::Transparent));
        let mut b = [0u8; 100];
        assert_eq!(r.read(&mut b).unwrap(), GzStep::Done(4));
        assert_eq!(&b[..4], b"plai");
        // nothing left: len is (uInt) -1, which gzcon_read divides
        // (`(size_t) len/size`)
        assert_eq!(r.read(&mut b).unwrap(), GzStep::Done(u32::MAX as usize));
        // the main loop: (uInt) avail_in, returned as it is (not divided)
        let mut r = GzReader::new(ThenNeg(gz(b"abc")[..10].to_vec(), false), GzKind::Con, true);
        assert!(matches!(r.check_header().unwrap(), super::Header::Ok));
        assert_eq!(r.read(&mut b).unwrap(), GzStep::Whole(u32::MAX as usize));
    }

    #[test]
    fn pooled_decompress_handles_sequential_error_and_nested_reads() {
        let pool: super::GzDecompressPool = std::rc::Rc::new(std::cell::Cell::new(None));
        let drain = |r: &mut Reader| -> Vec<u8> {
            let mut out = Vec::new();
            let mut buf = [0u8; 257];
            loop {
                match r.read(&mut buf).unwrap() {
                    GzStep::Done(0) => break,
                    GzStep::Done(n) => out.extend_from_slice(&buf[..n]),
                    st => panic!("unexpected step: {st:?}"),
                }
            }
            out
        };
        let pool_has_cached = |p: &super::GzDecompressPool| -> bool {
            let v = p.take();
            let has = v.is_some();
            p.set(v);
            has
        };

        let payload_a: Vec<u8> = (0..40_000u32).map(|i| ((i * 13 + 5) % 251) as u8).collect();
        let payload_b: Vec<u8> = (0..25_000u32).map(|i| ((i * 31 + 17) % 241) as u8).collect();
        let payload_c: Vec<u8> = b"concatenated-gzip-member-test-payload-0123456789".repeat(200);

        // 1. First sequential read allocates and returns the decompressor to the pool on drop.
        assert!(!pool_has_cached(&pool));
        {
            let mut r = GzReader::new_pooled(Cursor::new(gz(&payload_a)), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool));
            assert_eq!(drain(&mut r), payload_a);
        }
        assert!(pool_has_cached(&pool), "dropping GzReader must return Decompress to pool");

        // 2. Second sequential read checks out the cached decompressor (emptying the pool)
        //    and resets EOF state cleanly, including across concatenated members.
        {
            let stream = [gz(&payload_c[..500]), gz(&payload_c[500..])].concat();
            let mut r = GzReader::new_pooled(Cursor::new(stream), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool), "sequential GzReader must reuse pooled Decompress");
            assert_eq!(r.inflate.total_in(), 0);
            assert_eq!(r.inflate.total_out(), 0);
            assert_eq!(drain(&mut r), payload_c);
        }
        assert!(pool_has_cached(&pool));

        // 3. Corrupted stream hitting Zerr::DataError returns an errored decompressor;
        //    subsequent reuse must reset error state cleanly.
        {
            let mut bad =
                GzReader::new_pooled(Cursor::new(stored_then_bad(b"prefix")), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool));
            let (_n, warns) = read(&mut bad, 1024);
            assert!(
                bad.z_err() == Zerr::DataError || warns.iter().any(|(_, z)| *z == Zerr::DataError),
                "expected DataError on corrupted deflate stream"
            );
        }
        assert!(pool_has_cached(&pool));
        {
            let mut r = GzReader::new_pooled(Cursor::new(gz(&payload_b)), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool));
            assert_eq!(drain(&mut r), payload_b);
        }
        assert!(pool_has_cached(&pool));

        // 4. Mid-stream abort (never reaching EOF) resets cleanly on reuse.
        {
            let mut partial = GzReader::new_pooled(Cursor::new(gz(&payload_a)), GzKind::File, true, Some(pool.clone()));
            let mut head = [0u8; 64];
            assert_eq!(partial.read(&mut head).unwrap(), GzStep::Done(64));
            assert_eq!(&head, &payload_a[..64]);
        }
        assert!(pool_has_cached(&pool));
        {
            let mut r = GzReader::new_pooled(Cursor::new(gz(&payload_a)), GzKind::File, true, Some(pool.clone()));
            assert_eq!(drain(&mut r), payload_a);
        }
        assert!(pool_has_cached(&pool));

        // 5. Nested / reentrant readers sharing one pool: outer checks out the pooled
        //    instance, inner allocates a fresh temporary without panicking or aliasing,
        //    and interleaved reads produce byte-identical outputs for both.
        {
            let mut outer = GzReader::new_pooled(Cursor::new(gz(&payload_a)), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool));
            let mut inner = GzReader::new_pooled(Cursor::new(gz(&payload_b)), GzKind::File, true, Some(pool.clone()));
            assert!(!pool_has_cached(&pool));

            let mut got_a = Vec::new();
            let mut got_b = Vec::new();
            let mut ba = [0u8; 509];
            let mut bb = [0u8; 313];
            let mut done_a = false;
            let mut done_b = false;
            while !done_a || !done_b {
                if !done_a {
                    match outer.read(&mut ba).unwrap() {
                        GzStep::Done(0) => done_a = true,
                        GzStep::Done(n) => got_a.extend_from_slice(&ba[..n]),
                        st => panic!("outer unexpected step: {st:?}"),
                    }
                }
                if !done_b {
                    match inner.read(&mut bb).unwrap() {
                        GzStep::Done(0) => done_b = true,
                        GzStep::Done(n) => got_b.extend_from_slice(&bb[..n]),
                        st => panic!("inner unexpected step: {st:?}"),
                    }
                }
            }
            assert_eq!(got_a, payload_a);
            assert_eq!(got_b, payload_b);
            drop(inner);
            assert!(pool_has_cached(&pool), "inner drop returns its Decompress to pool");
            // Backward reset_with_src reuses outer's Decompress in place.
            outer.reset_with_src(Cursor::new(gz(&payload_c)));
            assert_eq!(drain(&mut outer), payload_c);
        }
        assert!(pool_has_cached(&pool), "pool stays valid after nested drops");

        // 6. Clearing the pool releases the cached Decompress; subsequent reads
        //    allocate cleanly and repopulate it.
        pool.set(None);
        assert!(!pool_has_cached(&pool));
        {
            let mut r = GzReader::new_pooled(Cursor::new(gz(&payload_a)), GzKind::File, true, Some(pool.clone()));
            assert_eq!(drain(&mut r), payload_a);
        }
        assert!(pool_has_cached(&pool));
    }
}

#[cfg(test)]
mod gz_conn_tests {
    use super::{
        Conn, ConnReader, FgetcErr, GZ_INVALID, GzFile, GzIo, GzKind, GzReader, GzconConn, GzconIo, Held, Imp, R_EOF,
        Undo, Zerr, buff_fill_held, buff_init, conn_fgetc, conn_read_raw_held,
    };
    use std::io::Write;

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn bad_crc(data: &[u8]) -> Vec<u8> {
        let mut b = gz(data);
        let k = b.len() - 7;
        b[k] ^= 1;
        b
    }

    fn gzfile(bytes: &[u8], mode: &str) -> Conn {
        let p = robigo_inputs::temp_dir().join(format!(
            "robigo-gz-conn-{}-{:?}",
            robigo_inputs::pid(robigo_inputs::Why::blocks("test temp file")),
            std::thread::current().id()
        ));
        std::fs::write(&p, bytes).unwrap();
        let f = robigo_inputs::open(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        let r = GzReader::new(f, GzKind::File, true);
        let mut c = Conn::new("gzfile", b"x", mode, Imp::Gz(GzFile { compress: 6, io: Some(GzIo::Read(r)) }));
        c.set_isopen(true);
        c.set_canread(true);
        c.set_text(!mode.contains('b'));
        if c.text() {
            buff_init(&mut c);
        }
        c
    }

    fn gzcon(inner: Conn) -> Conn {
        let r = GzReader::new(ConnReader { con: std::ptr::null_mut(), held: Vec::new() }, GzKind::Con, true);
        let g = GzconConn {
            inner: Box::new(inner),
            level: 6,
            allow: true,
            io: Some(GzconIo::Read(r)),
            held: Vec::new(),
            open_err: None,
        };
        let mut c = Conn::new("gzcon", b"gzcon(x)", "rb", Imp::Gzcon(Box::new(g)));
        c.set_isopen(true);
        c.set_canread(true);
        let Imp::Gzcon(g) = &mut c.imp else { unreachable!() };
        g.reading(|r| r.check_header().unwrap()).unwrap();
        c
    }

    fn read(c: &mut Conn, n: usize) -> (std::io::Result<Vec<u8>>, Vec<Held>) {
        let mut b = vec![0; n];
        let mut held = c.take_held();
        let r = conn_read_raw_held(c, &mut b, 0, &mut held, false).map(|k| b[..k.min(n)].to_vec());
        (r, held)
    }

    fn inner_warn(z: Zerr, undo: Undo) -> Held {
        Held::Warn { msg: GZ_INVALID, z, depth: 1, undo }
    }

    #[test]
    fn a_gzcon_over_a_damaged_gzfile_errs_at_the_read_that_reaches_the_member_end() {
        // the gzfile's trailer warns as the gzcon's open reads its header
        let mut c = gzcon(gzfile(&bad_crc(&gz(b"inner data")), "rb"));
        assert_eq!(c.take_held(), vec![inner_warn(Zerr::StreamEnd, Undo::None)]);
        for want in [&b"inn"[..], b"er ", b"dat"] {
            let (r, held) = read(&mut c, 3);
            assert_eq!(r.unwrap(), want);
            assert!(held.is_empty());
        }
        let (r, held) = read(&mut c, 3);
        assert_eq!(r.unwrap_err().to_string(), "error reading from the connection");
        assert_eq!(held, vec![inner_warn(Zerr::DataError, Undo::GzconEnd)]);
        // the gzcon's stream at its end: later reads give nothing
        assert_eq!(c.gz_z_err(0), Some(Zerr::StreamEnd));
        let (r, held) = read(&mut c, 3);
        assert_eq!(r.unwrap(), b"");
        assert!(held.is_empty());
    }

    fn member(data: &[u8]) -> Vec<u8> {
        let mut v = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1];
        v.extend_from_slice(&(data.len() as u16).to_le_bytes());
        v.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
        v.extend_from_slice(data);
        let mut c = flate2::Crc::new();
        c.update(data);
        v.extend_from_slice(&c.sum().to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v
    }

    #[test]
    fn a_member_end_that_goes_on_keeps_what_its_read_held() {
        // member A fills the gzcon's input to its end: its end reads the
        // gzfile, which warns there, and member B goes on
        let a = member(&vec![7u8; 16361]);
        assert_eq!(a.len(), 16384);
        let mut c = gzcon(gzfile(&bad_crc(&[a, gz(b"second member")].concat()), "rb"));
        assert!(c.take_held().is_empty());
        let (r, held) = read(&mut c, 16361);
        assert_eq!(r.unwrap().len(), 16361);
        assert_eq!(held, vec![inner_warn(Zerr::StreamEnd, Undo::GzconEnd)]);
        assert_eq!(read(&mut c, 6).0.unwrap(), b"second");
    }

    #[test]
    fn a_warning_in_a_gzcon_fill_stops_the_read_before_its_bytes() {
        use super::{GzStep, conn_read_on, conn_read_raw};
        let data: Vec<u8> = (0..40000u32).map(|i| (i * 7 % 251) as u8).collect();
        let fresh = || gzcon(gzfile(&bad_crc(&member(&data)), "rb"));
        let mut c = fresh();
        let mut b = vec![0; 35000];
        let st = conn_read_raw(&mut c, &mut b, false).unwrap();
        assert_eq!(st, GzStep::Again);
        assert_eq!(c.take_held(), vec![inner_warn(Zerr::StreamEnd, Undo::GzconInput)]);
        // the warning returned: the read goes on with the bytes it got
        assert_eq!(conn_read_on(&mut c, &mut b).unwrap(), GzStep::Done(35000));
        assert_eq!(b, data[..35000]);
        let mut c = fresh();
        let mut b = vec![0; 35000];
        assert_eq!(conn_read_raw(&mut c, &mut b, false).unwrap(), GzStep::Again);
        c.take_held();
        c.gz_restore(1, Zerr::StreamEnd, Undo::GzconInput);
        let mut b = vec![0; 100];
        assert_eq!(conn_read_raw(&mut c, &mut b, false).unwrap(), GzStep::Done(0));
    }

    #[test]
    fn the_wrapped_readers_state_is_reached_and_restored_by_depth() {
        let mut c = gzcon(gzfile(&bad_crc(&gz(b"inner data")), "rb"));
        assert_eq!(c.gz_z_err(1), Some(Zerr::DataError));
        c.gz_restore(1, Zerr::StreamEnd, Undo::None);
        assert_eq!(c.gz_z_err(1), Some(Zerr::StreamEnd));
        assert_eq!(c.gz_z_err(0), Some(Zerr::Ok));
    }

    #[test]
    fn fgetc_asks_for_a_gzip_read_and_keeps_its_cr_across_it() {
        let mut c = gzfile(&gz(b"a\rb"), "rb");
        let next = |c: &mut Conn, v: u8| {
            assert!(matches!(conn_fgetc(c, None), Err(FgetcErr::Need)));
            c.ready = Some(v as i32);
        };
        next(&mut c, b'a');
        assert_eq!(conn_fgetc(&mut c, None).unwrap(), b'a' as i32);
        next(&mut c, b'\r');
        // the CR's next character needs a read too: the CR is kept for it
        assert!(matches!(conn_fgetc(&mut c, None), Err(FgetcErr::Need)));
        assert!(c.cr_pending);
        // (drive_need: the read made, the CR kept)
        c.ready = Some(b'b' as i32);
        assert_eq!(conn_fgetc(&mut c, None).unwrap(), b'\n' as i32);
        assert_eq!(conn_fgetc(&mut c, None).unwrap(), b'b' as i32, "the character after the CR, saved");
        assert!(matches!(conn_fgetc(&mut c, None), Err(FgetcErr::Need)));
        c.ready = Some(R_EOF);
        assert_eq!(conn_fgetc(&mut c, None).unwrap(), R_EOF);
    }

    #[test]
    fn a_text_fill_holds_its_warning_as_a_fills() {
        let mut c = gzfile(&bad_crc(b"a\nb\n"), "r");
        let mut held = Vec::new();
        assert_eq!(buff_fill_held(&mut c, &mut held, false).unwrap(), 4);
        assert_eq!(held, vec![Held::Warn { msg: GZ_INVALID, z: Zerr::StreamEnd, depth: 0, undo: Undo::Fill }]);
        assert_eq!(c.c.buff_stored_len, 4);
        let mut held = Vec::new();
        assert_eq!(
            buff_fill_held(&mut c, &mut held, false).unwrap_err().to_string(),
            "error reading from the connection"
        );
        assert_eq!(held, vec![Held::Warn { msg: GZ_INVALID, z: Zerr::DataError, depth: 0, undo: Undo::Fill }]);
    }
}

#[cfg(test)]
mod gz_cx_tests {
    use super::{
        Conn, Connections, GZ_INVALID, GzFile, GzIo, GzKind, GzReader, Imp, R_EOF, Zerr, buff_fill_cx, buff_init,
        drive_need, table, with_conn, with_conn_id,
    };
    use robigo_rtcore::{Cx, Hooks, OwnedIsolate, RResult, Root};
    use std::cell::{Cell, RefCell};
    use std::io::Write;

    #[derive(Clone, Copy, PartialEq)]
    enum Then {
        On,
        Leave,
    }

    type Seen = (String, Option<Zerr>, usize, bool);

    /// The hook's orders and record, in the isolate (no thread-locals in
    /// the runtime's crates, tests/isolate_state.rs).
    struct Probe {
        then: Cell<Then>,
        seen: RefCell<Vec<Seen>>,
    }
    robigo_rtcore::impl_rebuilt_ext!(Probe);

    const N: i32 = 3;

    fn warning(cx: &mut Cx, _call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        let seen = with_conn(cx, N, |c| (c.gz_z_err(0), c.c.buff_stored_len - c.c.buff_pos, c.cr_pending))?;
        let p = cx.ext::<Probe>().expect("the probe");
        p.seen.borrow_mut().push((String::from_utf8_lossy(msg).into_owned(), seen.0, seen.1, seen.2));
        match p.then.get() {
            Then::On => Ok(()),
            Then::Leave => Err(cx.error("left")),
        }
    }

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn bad_crc(data: &[u8]) -> Vec<u8> {
        let mut b = gz(data);
        let k = b.len() - 7;
        b[k] ^= 1;
        b
    }

    fn setup(bytes: &[u8], text: bool, id: usize, then: Then) -> OwnedIsolate {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.set_ext(Connections::new());
        cx.set_ext(Probe { then: Cell::new(then), seen: RefCell::new(Vec::new()) });
        cx.install_hooks(Hooks { warning, ..Hooks::default() });
        let p = robigo_inputs::temp_dir().join(format!(
            "robigo-gz-cx-{}-{:?}",
            robigo_inputs::pid(robigo_inputs::Why::blocks("test temp file")),
            std::thread::current().id()
        ));
        std::fs::write(&p, bytes).unwrap();
        let f = robigo_inputs::open(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        let r = GzReader::new(f, GzKind::File, true);
        let mode = if text { "r" } else { "rb" };
        let mut c = Conn::new("gzfile", b"x", mode, Imp::Gz(GzFile { compress: 6, io: Some(GzIo::Read(r)) }));
        c.set_isopen(true);
        c.set_canread(true);
        c.set_text(text);
        if text {
            buff_init(&mut c);
        }
        c.id = id;
        table(cx).slots.borrow_mut()[N as usize] = Some(Box::new(c));
        iso
    }

    fn seen(cx: &Cx) -> Vec<Seen> {
        cx.ext::<Probe>().expect("the probe").seen.borrow_mut().drain(..).collect()
    }

    #[test]
    fn with_conn_id_refuses_a_slot_another_connection_took() {
        let mut iso = setup(&gz(b"x"), false, 7, Then::On);
        let cx = iso.cx();
        assert_eq!(with_conn_id(cx, N, 7, |c| c.id).ok(), Some(7));
        assert!(with_conn_id(cx, N, 8, |c| c.id).is_err());
        table(cx).slots.borrow_mut()[N as usize] = None;
        assert!(with_conn_id(cx, N, 7, |c| c.id).is_err());
    }

    #[test]
    fn a_fills_warning_sees_an_empty_buffer_and_the_stream_before_its_error() {
        let mut iso = setup(&bad_crc(b"a\nb\n"), true, 7, Then::On);
        let cx = iso.cx();
        assert_eq!(buff_fill_cx(cx, N).unwrap(), Ok(4));
        assert_eq!(seen(cx), vec![(GZ_INVALID.to_owned(), Some(Zerr::StreamEnd), 0, false)]);
        assert_eq!(with_conn(cx, N, |c| (c.c.buff_stored_len, c.gz_z_err(0))).unwrap(), (4, Some(Zerr::DataError)));
        with_conn(cx, N, |c| c.c.buff_pos = 4).unwrap();
        assert_eq!(buff_fill_cx(cx, N).unwrap(), Err("error reading from the connection".to_owned()));
        assert_eq!(seen(cx), vec![(GZ_INVALID.to_owned(), Some(Zerr::DataError), 0, false)]);
    }

    #[test]
    fn a_fills_warning_that_leaves_stores_nothing_and_leaves_the_stream_at_its_end() {
        let mut iso = setup(&bad_crc(b"a\nb\n"), true, 7, Then::Leave);
        let cx = iso.cx();
        assert!(buff_fill_cx(cx, N).is_err());
        assert_eq!(seen(cx).len(), 1);
        assert_eq!(with_conn(cx, N, |c| (c.c.buff_stored_len, c.gz_z_err(0))).unwrap(), (0, Some(Zerr::StreamEnd)));
    }

    #[test]
    fn drive_need_hides_the_cr_from_a_handler_and_loses_it_if_the_read_is_left() {
        // an unbuffered gzfile: the read is gzfile_fgetc_internal's byte
        let mut iso = setup(&bad_crc(b"\r"), false, 7, Then::On);
        let cx = iso.cx();
        with_conn(cx, N, |c| c.cr_pending = true).unwrap();
        assert_eq!(drive_need(cx, N).unwrap(), Ok(()));
        assert_eq!(seen(cx), vec![(GZ_INVALID.to_owned(), Some(Zerr::StreamEnd), 0, false)]);
        assert_eq!(with_conn(cx, N, |c| (c.ready, c.cr_pending)).unwrap(), (Some(b'\r' as i32), true));
        // the next read: -1, R_EOF, the CR kept for it
        with_conn(cx, N, |c| c.ready = None).unwrap();
        assert_eq!(drive_need(cx, N).unwrap(), Ok(()));
        assert_eq!(with_conn(cx, N, |c| (c.ready, c.cr_pending)).unwrap(), (Some(R_EOF), true));
        let mut iso = setup(&bad_crc(b"\r"), false, 7, Then::Leave);
        let cx = iso.cx();
        with_conn(cx, N, |c| c.cr_pending = true).unwrap();
        assert!(drive_need(cx, N).is_err());
        assert_eq!(with_conn(cx, N, |c| (c.ready, c.cr_pending)).unwrap(), (None, false));
    }

    fn reference_sys_libz_deflate(input: &[u8], level: i32, mem_level: i32) -> Option<Vec<u8>> {
        #[cfg(not(unix))]
        {
            let _ = (input, level, mem_level);
            None
        }
        #[cfg(unix)]
        {
            use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
            #[repr(C)]
            struct ZStream {
                next_in: *const u8,
                avail_in: c_uint,
                total_in: c_ulong,
                next_out: *mut u8,
                avail_out: c_uint,
                total_out: c_ulong,
                msg: *const c_char,
                state: *mut c_void,
                zalloc: *const c_void,
                zfree: *const c_void,
                opaque: *mut c_void,
                data_type: c_int,
                adler: c_ulong,
                reserved: c_ulong,
            }
            // SAFETY: test-only independent `dlopen` of `libz.so.1` calling
            // standard `<zlib.h>` functions on an owned stack `ZStream`.
            #[allow(unsafe_code)]
            unsafe {
                let handle = libc::dlopen(c"libz.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if handle.is_null() {
                    return None;
                }
                macro_rules! sym {
                    ($s:literal) => {{
                        let p = libc::dlsym(handle, concat!($s, "\0").as_ptr().cast());
                        if p.is_null() {
                            return None;
                        }
                        #[allow(clippy::missing_transmute_annotations)]
                        std::mem::transmute::<*mut c_void, _>(p)
                    }};
                }
                let ver_fn: unsafe extern "C" fn() -> *const c_char = sym!("zlibVersion");
                let init_fn: unsafe extern "C" fn(
                    *mut ZStream,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    *const c_char,
                    c_int,
                ) -> c_int = sym!("deflateInit2_");
                let deflate_fn: unsafe extern "C" fn(*mut ZStream, c_int) -> c_int = sym!("deflate");
                let end_fn: unsafe extern "C" fn(*mut ZStream) -> c_int = sym!("deflateEnd");

                let mut strm: ZStream = std::mem::zeroed();
                let rc = init_fn(
                    &mut strm,
                    level,
                    8,   // Z_DEFLATED
                    -15, // raw deflate
                    mem_level,
                    0, // Z_DEFAULT_STRATEGY
                    ver_fn(),
                    std::mem::size_of::<ZStream>() as c_int,
                );
                assert_eq!(rc, 0, "reference deflateInit2_ failed");
                // Match GNU R's gzio.h R_gzwrite (Z_NO_FLUSH) + R_gzclose (Z_FINISH).
                let mut out = vec![0u8; input.len() + 65536];
                strm.next_in = input.as_ptr();
                strm.avail_in = input.len() as c_uint;
                strm.next_out = out.as_mut_ptr();
                strm.avail_out = out.len() as c_uint;
                let rc1 = deflate_fn(&mut strm, 0 /* Z_NO_FLUSH */);
                assert_eq!(rc1, 0 /* Z_OK */, "reference deflate(Z_NO_FLUSH) failed: {rc1}");
                let rc2 = deflate_fn(&mut strm, 4 /* Z_FINISH */);
                let n = strm.total_out as usize;
                end_fn(&mut strm);
                assert_eq!(rc2, 1 /* Z_STREAM_END */, "reference deflate(Z_FINISH) failed: {rc2}");
                out.truncate(n);
                Some(out)
            }
        }
    }

    #[test]
    fn gz_writer_matches_system_libz_across_levels_and_mem_levels() {
        use super::{GzWriter, OS_CODE};
        let mut text = Vec::new();
        for i in 1..=800 {
            text.extend_from_slice(format!("line {i} of some text\n").as_bytes());
        }
        let mut state = 0x1234_5678u32;
        let dense: Vec<u8> = (0..24_000)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 24) as u8
            })
            .collect();

        for payload in [&text[..], &dense[..]] {
            for level in 0..=9u32 {
                // GzWriter::new -> gzfile (10-byte header + mem_level 9 + 8-byte trailer)
                let mut gzfile_buf = Vec::new();
                let mut w = GzWriter::new(&mut gzfile_buf, level);
                w.write_data(payload).expect("gzfile write");
                w.finish().expect("gzfile finish");
                assert_eq!(&gzfile_buf[..10], &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, OS_CODE]);
                let gzfile_body = &gzfile_buf[10..gzfile_buf.len() - 8];

                // GzWriter::without_header -> gzcon (no header + mem_level 8 + 8-byte trailer)
                let mut gzcon_buf = Vec::new();
                let mut w = GzWriter::without_header(&mut gzcon_buf, level);
                w.write_data(payload).expect("gzcon write");
                w.finish().expect("gzcon finish");
                let gzcon_body = &gzcon_buf[..gzcon_buf.len() - 8];

                // Trailers must match each other (same CRC32 + ISIZE).
                assert_eq!(&gzfile_buf[gzfile_buf.len() - 8..], &gzcon_buf[gzcon_buf.len() - 8..]);

                if let Some(ref_m9) = reference_sys_libz_deflate(payload, level as i32, 9) {
                    assert_eq!(gzfile_body, ref_m9.as_slice(), "gzfile level {level} mismatch");
                }
                if let Some(ref_m8) = reference_sys_libz_deflate(payload, level as i32, 8) {
                    assert_eq!(gzcon_body, ref_m8.as_slice(), "gzcon level {level} mismatch");
                }
            }
        }
        // Confirm dense payload actually distinguishes mem_level 9 (gzfile) vs 8 (gzcon).
        if let (Some(ref_m9), Some(ref_m8)) =
            (reference_sys_libz_deflate(&dense, 6, 9), reference_sys_libz_deflate(&dense, 6, 8))
        {
            assert_ne!(ref_m9, ref_m8, "dense payload must distinguish mem_level 9 vs 8");
        }
    }

    fn make_xz_reader_from_bytes(xz_bytes: &[u8]) -> super::XzReader {
        use std::io::{Seek, Write};
        let mut f = tempfile_for_test("xz_read_buffered");
        f.write_all(xz_bytes).expect("write xz fixture");
        f.rewind().expect("rewind xz fixture");
        let stream =
            liblzma::stream::Stream::new_stream_decoder(536_870_912, liblzma::stream::CONCATENATED).expect("xz stream");
        super::XzReader {
            file: f,
            stream,
            buf: [0u8; 8192],
            pos: 0,
            len: 0,
            eof: false,
            done: false,
            obuf: Vec::new(),
            opos: 0,
            oend: 0,
            ahead_warn: None,
        }
    }

    fn tempfile_for_test(tag: &str) -> std::fs::File {
        #[cfg(target_os = "wasi")]
        let (dir, pid) = (std::path::PathBuf::from("/tmp"), 0u32);
        #[cfg(not(target_os = "wasi"))]
        let (dir, pid) = (std::env::temp_dir(), std::process::id());
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = dir.join(format!("robigo_{tag}_{pid}_{nanos}.tmp"));
        let f =
            std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("tmp");
        let _ = std::fs::remove_file(&path);
        f
    }

    fn xz_compress_bytes(payload: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut enc = liblzma::write::XzEncoder::new(Vec::new(), 1);
        enc.write_all(payload).expect("xz encode");
        enc.finish().expect("xz finish")
    }

    #[test]
    fn xz_read_buffered_preserves_bytes_across_done_warn_and_short_refill() {
        use super::{GzStep, Held};

        // 1. `0 < avail < need` with `self.done == true`: must fail short without
        //    clobbering `dst` or losing the remaining buffered bytes.
        let payload = b"abcdefghij0123456789";
        let mut r = make_xz_reader_from_bytes(&xz_compress_bytes(payload));
        let mut dst = b"PRE".to_vec();
        let mut held = Vec::new();
        let extra = r.read_buffered(4, &mut dst, &mut held).expect("first read");
        assert_eq!(&dst[3..7], b"abcd");
        assert_eq!(extra, payload.len() - 4);
        assert!(r.done);
        // Simulate caller consuming 4 bytes and returning the unread suffix.
        r.unread(extra);
        dst.truncate(7);
        assert!(r.read_buffered(extra + 5, &mut dst, &mut held).is_err());
        assert_eq!(dst, b"PREabcd");
        assert!(held.is_empty());
        let mut tail = vec![0u8; 64];
        match r.read(&mut tail).expect("tail read") {
            GzStep::Done(n) => assert_eq!(&tail[..n], &payload[4..]),
            other => panic!("expected Done, got {other:?}"),
        }

        // 2. `0 < avail < need` with `self.ahead_warn == Some(...)`: emits warning
        //    and fails short while keeping the remaining buffered bytes readable.
        let mut bad_xz = xz_compress_bytes(payload);
        bad_xz.extend_from_slice(&[0xFF; 16]);
        let mut r = make_xz_reader_from_bytes(&bad_xz);
        let mut dst = b"P".to_vec();
        let mut held = Vec::new();
        let extra = r.read_buffered(4, &mut dst, &mut held).expect("read before trailing garbage");
        assert_eq!(&dst[1..5], b"abcd");
        assert!(r.ahead_warn.is_some());
        r.unread(extra);
        dst.truncate(5);
        assert!(r.read_buffered(extra + 5, &mut dst, &mut held).is_err());
        assert_eq!(dst, b"Pabcd");
        assert!(matches!(held.as_slice(), [Held::Warn { .. }]));
        let mut tail = vec![0u8; extra];
        match r.read(&mut tail).expect("tail read after warn") {
            GzStep::Done(n) => assert_eq!(&tail[..n], &payload[4..]),
            other => panic!("expected Done, got {other:?}"),
        }

        // 3. Refill short-read when `0 < avail < need <= CHUNK` and `read_raw_into`
        //    decodes additional bytes before hitting EOF or corrupt trailing bytes.
        let big: Vec<u8> = (0..(40 * 1024)).map(|i| (i % 251) as u8).collect();
        let mut big_bad_xz = xz_compress_bytes(&big);
        big_bad_xz.extend_from_slice(&[0xFF; 16]);
        let mut r = make_xz_reader_from_bytes(&big_bad_xz);
        let mut dst = Vec::new();
        let mut held = Vec::new();
        let extra = r.read_buffered(32 * 1024 - 10, &mut dst, &mut held).expect("first 32K chunk");
        assert_eq!(extra, 10);
        r.unread(10); // leaves 10 bytes in `obuf` (`avail = 10`), `!done`, `ahead_warn = None`
        dst.clear();
        // Ask for more than the remaining 8 KiB + 10 B in the stream (still <= 32 KiB).
        assert!(r.read_buffered(16 * 1024, &mut dst, &mut held).is_err());
        assert!(dst.is_empty());
        assert!(matches!(held.as_slice(), [Held::Warn { .. }]));
        // Subsequent `read` must see BOTH the 10 prior bytes AND the 8 KiB decoded during refill.
        let mut got = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match r.read(&mut tmp).expect("drain after short refill") {
                GzStep::Done(0) | GzStep::Warn(_, super::Cont::Ret(0)) => break,
                GzStep::Done(n) => got.extend_from_slice(&tmp[..n]),
                GzStep::Warn(_, super::Cont::Ret(n)) => {
                    got.extend_from_slice(&tmp[..n]);
                    break;
                }
                other => panic!("unexpected step: {other:?}"),
            }
        }
        assert_eq!(got, &big[32 * 1024 - 10..]);

        // 4. `need > CHUNK` short-read with buffered + newly decoded bytes: must retain all bytes.
        let mut r = make_xz_reader_from_bytes(&xz_compress_bytes(&big));
        let mut dst = b"X".to_vec();
        let mut held = Vec::new();
        let extra = r.read_buffered(32 * 1024 - 12, &mut dst, &mut held).expect("first chunk");
        assert_eq!(extra, 12);
        r.unread(12);
        dst.truncate(1);
        assert!(r.read_buffered(64 * 1024, &mut dst, &mut held).is_err());
        assert_eq!(dst, b"X");
        let mut rest = vec![0u8; 16 * 1024];
        match r.read(&mut rest).expect("drain after large short read") {
            GzStep::Done(n) => assert_eq!(&rest[..n], &big[32 * 1024 - 12..]),
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn bz_read_buffered_preserves_bytes_across_warn_and_short_refill() {
        use std::io::{Seek, Write};
        let big: Vec<u8> = (0..(40 * 1024)).map(|i| (i % 251) as u8).collect();
        let mut enc = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        enc.write_all(&big).expect("bz encode");
        let mut bz_bytes = enc.finish().expect("bz finish");
        bz_bytes.extend_from_slice(b"NOT_BZIP2_TRAILING");

        let mut f = tempfile_for_test("bz_read_buffered");
        f.write_all(&bz_bytes).expect("write bz fixture");
        f.rewind().expect("rewind bz fixture");
        let mut r = super::bzread::BzRead::open(f);

        let mut dst = Vec::new();
        let (got, extra, warn) = r.read_buffered(32 * 1024 - 10, &mut dst).expect("first 32K chunk");
        assert_eq!((got, extra, warn), (32 * 1024 - 10, 10, false));
        r.unread(10);
        dst.clear();
        let (got2, extra2, warn2) = r.read_buffered(16 * 1024, &mut dst).expect("short refill");
        assert_eq!(got2, 8 * 1024 + 10);
        assert_eq!(extra2, 0);
        assert!(warn2);
        assert!(dst.is_empty());

        let mut rest = vec![0u8; 16 * 1024];
        let (n, _) = r.read(&mut rest);
        assert_eq!(&rest[..n], &big[32 * 1024 - 10..]);
    }
}
