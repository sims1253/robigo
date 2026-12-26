//! serialize.c's streams: the three formats' encodings of integers, reals,
//! bytes and strings (`OutInteger`, `OutReal`, `OutString`, `InInteger`,
//! `InReal`, `InString`, `InWord`, ...), over an output buffer and an
//! input that is memory or a connection read on demand.
//!
//! The input keeps what it has read while a look-ahead is open
//! ([`InStream::mark`]): the reader peeks at an environment's contents
//! before it makes the environment (`read.rs`), and rewinds.
use super::Format;
use crate::connections::Held;
use robigo_rtcore::{Cx, Out, RError, RResult, Root};

pub type InErr = String;
pub type InResult<T> = Result<T, InErr>;

const NA_INTEGER: i32 = i32::MIN;

/// A C API stream's read exited with an error: the stream keeps the error,
/// which [`InStream::error`] gives in place of this message.
const NATIVE_READ_FAILED: &str = "robigo: the stream's read failed";

pub trait NativeOut {
    /// One `stream->OutBytes(stream, buf, len)` (binary formats), or the
    /// bytes by `OutChar` (ascii). Runs C code: it may collect, or exit by
    /// an error.
    fn write(&mut self, cx: &mut Cx, bytes: &[u8]) -> RResult<()>;

    fn has_hook(&self) -> bool;

    /// The hook's value for `x` (`GetPersistentName`'s call). The hook may
    /// write to the stream itself (nanonext's): the writer has handed the
    /// stream every byte before this one.
    fn persist(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()>;
}

/// The output: everything is buffered, and the caller hands the bytes to
/// their sink (a raw vector, a connection) at the end; a C API stream's
/// ([`NativeOut`]) gets them before each call of its hook as well.
pub struct OutStream {
    pub fmt: Format,
    pub version: i32,
    pub buf: Vec<u8>,
    /// Optional per-write chunk lengths recorded for `R_Serialize` `OutBytes`
    /// callback fidelity (e.g. `digest`'s `OutBytesSpooky`).
    pub chunks: Option<Vec<usize>>,
}

struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    #[inline]
    fn new() -> Self {
        Self { buf: [0u8; N], len: 0 }
    }

    #[inline]
    fn push(&mut self, b: u8) {
        self.buf[self.len] = b;
        self.len += 1;
    }

    #[inline]
    fn push_bytes(&mut self, b: &[u8]) {
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: only valid ASCII/UTF-8 bytes are pushed via `fmt::Write` and ASCII helpers.
        std::str::from_utf8(self.as_bytes()).expect("ASCII")
    }
}

impl<const N: usize> std::fmt::Write for StackBuf<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > N {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

#[inline]
fn fmt_i32_nl(i: i32, buf: &mut [u8; 16]) -> &[u8] {
    buf[15] = b'\n';
    if i == 0 {
        buf[14] = b'0';
        return &buf[14..16];
    }
    let neg = i < 0;
    let mut v = i.unsigned_abs();
    let mut p = 15usize;
    while v > 0 {
        p -= 1;
        buf[p] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    if neg {
        p -= 1;
        buf[p] = b'-';
    }
    &buf[p..16]
}

#[inline(never)]
fn fmt_g_into(d: f64, prec: usize, out: &mut StackBuf<96>, nl: bool) {
    use std::fmt::Write as _;
    if d == 0.0 {
        out.push_bytes(if d.is_sign_negative() { b"-0" } else { b"0" });
        if nl {
            out.push(b'\n');
        }
        return;
    }
    let p = prec.max(1);
    let mut tmp = StackBuf::<96>::new();
    let _ = write!(&mut tmp, "{:.*e}", p - 1, d);
    let e = tmp.as_str();
    let (mant, exp) = e.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    if x < -4 || x >= p as i32 {
        let mant = strip_zeros(mant);
        out.push_bytes(mant.as_bytes());
        out.push(b'e');
        out.push(if x < 0 { b'-' } else { b'+' });
        let _ = write!(out, "{:02}", x.abs());
    } else {
        let decimals = (p as i32 - 1 - x).max(0) as usize;
        let mut tmp2 = StackBuf::<96>::new();
        let _ = write!(&mut tmp2, "{:.*}", decimals, d);
        out.push_bytes(strip_zeros(tmp2.as_str()).as_bytes());
    }
    if nl {
        out.push(b'\n');
    }
}

pub fn fmt_g(d: f64, prec: usize) -> String {
    if prec <= 40 {
        let mut out = StackBuf::<96>::new();
        fmt_g_into(d, prec, &mut out, false);
        return out.as_str().to_owned();
    }
    if d == 0.0 {
        return if d.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let p = prec.max(1);
    let e = format!("{:.*e}", p - 1, d);
    let (mant, exp) = e.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    if x < -4 || x >= p as i32 {
        let mant = strip_zeros(mant);
        let sign = if x < 0 { '-' } else { '+' };
        format!("{mant}e{sign}{:02}", x.abs())
    } else {
        let decimals = (p as i32 - 1 - x).max(0) as usize;
        strip_zeros(&format!("{:.*}", decimals, d)).to_string()
    }
}

fn strip_zeros(s: &str) -> &str {
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s }
}

#[inline(never)]
fn fmt_a_into(d: f64, buf: &mut [u8; 32], nl: bool) -> &[u8] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bits = d.to_bits();
    let mut n = 0usize;
    if bits >> 63 != 0 {
        buf[n] = b'-';
        n += 1;
    }
    let exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    if exp == 0 && frac == 0 {
        buf[n..n + 6].copy_from_slice(b"0x0p+0");
        n += 6;
    } else {
        let (lead, e) = if exp == 0 { (b'0', -1022i64) } else { (b'1', exp - 1023) };
        buf[n] = b'0';
        buf[n + 1] = b'x';
        buf[n + 2] = lead;
        n += 3;
        if frac != 0 {
            buf[n] = b'.';
            n += 1;
            let mut digits = [0u8; 13];
            let mut f = frac;
            for i in (0..13).rev() {
                digits[i] = HEX[(f & 0xf) as usize];
                f >>= 4;
            }
            let mut end = 13;
            while end > 0 && digits[end - 1] == b'0' {
                end -= 1;
            }
            buf[n..n + end].copy_from_slice(&digits[..end]);
            n += end;
        }
        buf[n] = b'p';
        n += 1;
        let abs_e = if e < 0 {
            buf[n] = b'-';
            n += 1;
            (-e) as u32
        } else {
            buf[n] = b'+';
            n += 1;
            e as u32
        };
        let mut edig = [0u8; 6];
        let mut k = 6;
        let mut v = abs_e;
        loop {
            k -= 1;
            edig[k] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let elen = 6 - k;
        buf[n..n + elen].copy_from_slice(&edig[k..]);
        n += elen;
    }
    if nl {
        buf[n] = b'\n';
        n += 1;
    }
    &buf[..n]
}

pub fn fmt_a(d: f64) -> String {
    let mut buf = [0u8; 32];
    std::str::from_utf8(fmt_a_into(d, &mut buf, false)).expect("ASCII").to_owned()
}

impl OutStream {
    pub fn new(fmt: Format, version: i32) -> OutStream {
        OutStream { fmt, version, buf: Vec::with_capacity(256), chunks: None }
    }

    pub fn new_chunked(fmt: Format, version: i32) -> OutStream {
        OutStream { fmt, version, buf: Vec::with_capacity(256), chunks: Some(Vec::with_capacity(32)) }
    }

    #[inline]
    pub fn bytes(&mut self, b: &[u8]) {
        if !b.is_empty() {
            self.buf.extend_from_slice(b);
            if let Some(c) = &mut self.chunks {
                c.push(b.len());
            }
        }
    }

    // R: serialize.c:OutInteger
    #[inline]
    pub fn integer(&mut self, i: i32) {
        match self.fmt {
            Format::Ascii | Format::AsciiHex => {
                if i == NA_INTEGER {
                    self.bytes(b"NA\n");
                } else {
                    let mut buf = [0u8; 16];
                    self.bytes(fmt_i32_nl(i, &mut buf));
                }
            }
            Format::Binary => self.bytes(&i.to_ne_bytes()),
            _ => self.bytes(&i.to_be_bytes()),
        }
    }

    fn ascii_nonfinite(&mut self, d: f64) -> bool {
        if d.is_finite() {
            return false;
        }
        if robigo_text::is_na(d) {
            self.bytes(b"NA\n");
        } else if d.is_nan() {
            self.bytes(b"NaN\n");
        } else if d < 0.0 {
            self.bytes(b"-Inf\n");
        } else {
            self.bytes(b"Inf\n");
        }
        true
    }

    // R: serialize.c:OutReal
    #[inline]
    pub fn real(&mut self, d: f64) {
        match self.fmt {
            Format::Ascii => {
                if !self.ascii_nonfinite(d) {
                    let mut out = StackBuf::<96>::new();
                    fmt_g_into(d, 16, &mut out, true);
                    self.bytes(out.as_bytes());
                }
            }
            Format::AsciiHex => {
                if !self.ascii_nonfinite(d) {
                    let mut buf = [0u8; 32];
                    self.bytes(fmt_a_into(d, &mut buf, true));
                }
            }
            Format::Binary => self.bytes(&d.to_ne_bytes()),
            _ => self.bytes(&d.to_be_bytes()),
        }
    }

    // R: serialize.c:OutByte
    #[inline]
    pub fn byte(&mut self, b: u8) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        match self.fmt {
            Format::Ascii | Format::AsciiHex => {
                let buf = [HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize], b'\n'];
                self.bytes(&buf);
            }
            // (by `bytes`: a C stream's chunk is recorded with every write)
            _ => self.bytes(&[b]),
        }
    }

    // R: serialize.c:OutString
    pub fn string(&mut self, s: &[u8]) {
        if matches!(self.fmt, Format::Ascii | Format::AsciiHex) {
            if self.chunks.is_none() {
                self.buf.reserve(s.len() + 1);
                let mut i = 0;
                while i < s.len() {
                    let start = i;
                    while i < s.len() {
                        let c = s[i];
                        if c <= 32 || c > 126 || matches!(c, b'\\' | b'?' | b'\'' | b'"') {
                            break;
                        }
                        i += 1;
                    }
                    if i > start {
                        self.buf.extend_from_slice(&s[start..i]);
                    }
                    if i < s.len() {
                        let c = s[i];
                        i += 1;
                        match c {
                            b'\n' => self.buf.extend_from_slice(b"\\n"),
                            b'\t' => self.buf.extend_from_slice(b"\\t"),
                            0x0b => self.buf.extend_from_slice(b"\\v"),
                            0x08 => self.buf.extend_from_slice(b"\\b"),
                            b'\r' => self.buf.extend_from_slice(b"\\r"),
                            0x0c => self.buf.extend_from_slice(b"\\f"),
                            0x07 => self.buf.extend_from_slice(b"\\a"),
                            b'\\' => self.buf.extend_from_slice(b"\\\\"),
                            b'?' => self.buf.extend_from_slice(b"\\?"),
                            b'\'' => self.buf.extend_from_slice(b"\\'"),
                            b'"' => self.buf.extend_from_slice(b"\\\""),
                            _ => self.buf.extend_from_slice(&[
                                b'\\',
                                b'0' + (c >> 6),
                                b'0' + ((c >> 3) & 7),
                                b'0' + (c & 7),
                            ]),
                        }
                    }
                }
                self.buf.push(b'\n');
                return;
            }
            for &c in s {
                match c {
                    b'\n' => self.bytes(b"\\n"),
                    b'\t' => self.bytes(b"\\t"),
                    0x0b => self.bytes(b"\\v"),
                    0x08 => self.bytes(b"\\b"),
                    b'\r' => self.bytes(b"\\r"),
                    0x0c => self.bytes(b"\\f"),
                    0x07 => self.bytes(b"\\a"),
                    b'\\' => self.bytes(b"\\\\"),
                    b'?' => self.bytes(b"\\?"),
                    b'\'' => self.bytes(b"\\'"),
                    b'"' => self.bytes(b"\\\""),
                    // (a signed char: bytes past 126 are negative, so <= 32)
                    _ if c <= 32 || c > 126 => {
                        let oct = [b'\\', b'0' + (c >> 6), b'0' + ((c >> 3) & 7), b'0' + (c & 7)];
                        self.bytes(&oct);
                    }
                    _ => self.bytes(&[c]),
                }
            }
            self.bytes(b"\n");
        } else if s.is_empty() {
            // (OutBytes of no bytes: a write all the same)
            if let Some(c) = &mut self.chunks {
                c.push(0);
            }
        } else {
            self.bytes(s);
        }
    }

    pub fn ints(&mut self, xs: &[i32]) {
        // R: serialize.c:OutIntegerVec — MAXELTSIZE = 8192 (blocks of 8096)
        const BLOCK: usize = 8096;
        match self.fmt {
            Format::Binary => {
                self.buf.reserve(xs.len() * 4);
                for block in xs.chunks(BLOCK) {
                    for &x in block {
                        self.buf.extend_from_slice(&x.to_ne_bytes());
                    }
                    if let Some(c) = &mut self.chunks {
                        c.push(block.len() * 4);
                    }
                }
            }
            Format::Xdr => {
                self.buf.reserve(xs.len() * 4);
                for block in xs.chunks(BLOCK) {
                    for &x in block {
                        self.buf.extend_from_slice(&x.to_be_bytes());
                    }
                    if let Some(c) = &mut self.chunks {
                        c.push(block.len() * 4);
                    }
                }
            }
            _ => {
                for &x in xs {
                    self.integer(x);
                }
            }
        }
    }

    pub fn reals(&mut self, xs: &[f64]) {
        self.reals_blocked(xs, 8096);
    }

    pub fn complexes(&mut self, xs: &[f64]) {
        // R: serialize.c:OutComplexVec — 8096 complex elements (16192 doubles) per block
        self.reals_blocked(xs, 8096 * 2);
    }

    fn reals_blocked(&mut self, xs: &[f64], block: usize) {
        match self.fmt {
            Format::Binary => {
                self.buf.reserve(xs.len() * 8);
                for chunk in xs.chunks(block) {
                    for &x in chunk {
                        self.buf.extend_from_slice(&x.to_ne_bytes());
                    }
                    if let Some(c) = &mut self.chunks {
                        c.push(chunk.len() * 8);
                    }
                }
            }
            Format::Xdr => {
                self.buf.reserve(xs.len() * 8);
                for chunk in xs.chunks(block) {
                    for &x in chunk {
                        self.buf.extend_from_slice(&x.to_be_bytes());
                    }
                    if let Some(c) = &mut self.chunks {
                        c.push(chunk.len() * 8);
                    }
                }
            }
            _ => {
                for &x in xs {
                    self.real(x);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Memory,
    File,
    /// A connection, read as needed: its number, and whether it is in text
    /// mode (`con->text`: `Rconn_fgetc` per byte, here a read of each).
    Conn(i32, bool),
    /// A C API stream (`R_InitInPStream`'s), read as needed: exactly the
    /// bytes each read takes, through the stream's own `InBytes`, or
    /// `InChar` where GNU R reads by it ([`NativeIn`]), so the stream's
    /// persistent-name hook, which reads the stream itself (nanonext's),
    /// finds the bytes after the ones the reader has taken.
    Native,
}

pub trait NativeIn {
    /// `stream->InBytes(stream, buf, len)`: exactly `buf.len()` bytes.
    /// Runs C code: it may collect, or exit by an error.
    fn read(&mut self, cx: &mut Cx, buf: &mut [u8]) -> RResult<()>;

    fn read_char(&mut self, cx: &mut Cx) -> RResult<Option<u8>>;

    fn set_format(&mut self, fmt: Format);

    fn has_hook(&self) -> bool;

    /// `PersistentRestore(stream, x)`: the hook's value for the names `x`.
    /// The hook reads the stream itself, from the bytes after the ones the
    /// reader has taken.
    fn restore(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()>;
}

struct NativeState {
    io: Box<dyn NativeIn>,
    /// The error the stream's read exited with: every later read fails
    /// with it, and [`InStream::error`] gives it (GNU R's longjmp has left
    /// the reader at the failed read).
    error: Option<RError>,
    offset_base: usize,
}

pub struct InStream {
    pub fmt: Format,
    data: Vec<u8>,
    pos: usize,
    src: Source,
    marks: usize,
    /// A connection's stream's state: `Some` exactly when `src` is
    /// `Source::Conn` (`InStream::conn`, the only maker of a connection's
    /// stream, sets both; `fill`, `sync_slow` and `raise` rely on it). None
    /// for memory, which keeps the stream small: the lazy-load database
    /// makes one per value.
    conn: Option<Box<ConnState>>,
    /// A C API stream's state: `Some` exactly when `src` is
    /// `Source::Native`.
    native: Option<Box<NativeState>>,
}

#[derive(Default)]
struct ConnState {
    /// What the connection's read failed with (a message of the
    /// connection layer, given instead of the stream's own): every later
    /// read fails with it, without reading again (a look-ahead's failed
    /// read is the one the read after it would make).
    error: Option<String>,
    /// What the connection's reads warned or printed, held (no R code runs
    /// in a read: the reader fills objects nothing has rooted yet), each
    /// with where the read's bytes start in `data`: the reader gives it
    /// once it reads past there ([`InStream::sync`]), as GNU R gives it in
    /// the read that delivers those bytes. The offsets ascend: `fill`
    /// appends at the end of `data`, and a drain lowers every offset by the
    /// same amount; `sync`'s fast path and `raise`'s prefix count rely on it.
    pending: Vec<(usize, Held)>,
    scratch: Vec<Held>,
    /// Extra bytes borrowed from a connection's buffer at the tail of
    /// `InStream::data` (to be rewound via [`InStream::return_buffered`] when
    /// the stream finishes or before R hooks).
    gz_borrowed: usize,
    offset_base: usize,
}

#[inline]
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

impl InStream {
    pub fn memory(data: Vec<u8>) -> InStream {
        InStream { fmt: Format::Any, data, pos: 0, src: Source::Memory, marks: 0, conn: None, native: None }
    }

    pub fn file(data: Vec<u8>) -> InStream {
        InStream { fmt: Format::Any, data, pos: 0, src: Source::File, marks: 0, conn: None, native: None }
    }

    pub fn conn(n: i32, text: bool) -> InStream {
        InStream {
            fmt: Format::Any,
            data: Vec::new(),
            pos: 0,
            src: Source::Conn(n, text),
            marks: 0,
            conn: Some(Box::default()),
            native: None,
        }
    }

    pub fn native(io: Box<dyn NativeIn>) -> InStream {
        InStream {
            fmt: Format::Any,
            data: Vec::new(),
            pos: 0,
            src: Source::Native,
            marks: 0,
            conn: None,
            native: Some(Box::new(NativeState { io, error: None, offset_base: 0 })),
        }
    }

    #[inline]
    pub fn abs_pos(&self) -> usize {
        let base = if let Some(st) = &self.conn {
            st.offset_base
        } else if let Some(st) = &self.native {
            st.offset_base
        } else {
            0
        };
        base + self.pos
    }

    pub fn is_native(&self) -> bool {
        matches!(self.src, Source::Native)
    }

    pub fn native_has_hook(&self) -> bool {
        self.native.as_ref().is_some_and(|st| st.io.has_hook())
    }

    /// The C API stream's `PersistentRestore(stream, x)` ([`NativeIn::restore`]).
    /// The reader's look-ahead stops before a hooked object
    /// (`Reader::skip_item`), so it has consumed every byte it took when
    /// the hook reads the stream.
    pub fn native_restore(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        if self.pos < self.data.len() {
            return Err(
                cx.error("robigo: a stream's hook reading after the reader's look-ahead is not implemented yet")
            );
        }
        let st = self.native.as_mut().expect("a C API stream");
        if self.marks == 0 {
            st.offset_base += self.pos;
            self.data.clear();
            self.pos = 0;
        }
        st.io.restore(cx, x, out)
    }

    pub fn native_set_format(&mut self, fmt: Format) {
        if let Some(st) = self.native.as_mut() {
            st.io.set_format(fmt);
        }
    }

    /// `stream->InChar(stream)` of a C API stream, into the buffer: GNU R
    /// reads an ascii stream's words and strings by it. False for its EOF,
    /// which [`InStream::in_char`] gives as GNU R's callers take it.
    #[cold]
    fn native_fill_char(&mut self, cx: &mut Cx) -> InResult<bool> {
        let st = self.native.as_mut().expect("a C API stream");
        if st.error.is_some() {
            return Err(NATIVE_READ_FAILED.into());
        }
        if self.marks == 0 && self.pos > 0 {
            self.data.drain(..self.pos);
            st.offset_base += self.pos;
            self.pos = 0;
        }
        match st.io.read_char(cx) {
            Ok(Some(b)) => {
                self.data.push(b);
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(e) => {
                st.error = Some(e);
                Err(NATIVE_READ_FAILED.into())
            }
        }
    }

    /// Have the next `n` bytes in hand: a C API stream's read runs C code,
    /// which may collect, so the reader takes a vector's bytes before it
    /// fills an object nothing roots yet. Nothing for the other sources.
    pub fn prefetch(&mut self, cx: &mut Cx, n: usize) -> InResult<()> {
        if self.is_native() { self.fill(cx, n) } else { Ok(()) }
    }

    #[inline(always)]
    fn fill(&mut self, cx: &mut Cx, n: usize) -> InResult<()> {
        if self.pos + n <= self.data.len() {
            return Ok(());
        }
        self.fill_slow(cx, n)
    }

    #[cold]
    #[inline(never)]
    fn fill_slow(&mut self, cx: &mut Cx, n: usize) -> InResult<()> {
        match self.src {
            Source::Memory => Err("read error".into()),
            Source::File => Err("read failed".into()),
            Source::Native => {
                let st = self.native.as_mut().expect("a C API stream");
                if st.error.is_some() {
                    return Err(NATIVE_READ_FAILED.into());
                }
                if self.marks == 0 && self.pos > 0 {
                    self.data.drain(..self.pos);
                    self.pos = 0;
                }
                let need = self.pos + n - self.data.len();
                let start = self.data.len();
                if self.data.try_reserve(need).is_err() {
                    return Err("cannot allocate memory to read from the stream".into());
                }
                self.data.resize(start + need, 0);
                match st.io.read(cx, &mut self.data[start..]) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        self.data.truncate(start);
                        st.error = Some(e);
                        Err(NATIVE_READ_FAILED.into())
                    }
                }
            }
            Source::Conn(c, text) => {
                if let Some(m) = &self.conn.as_ref().expect("a connection's stream").error {
                    return Err(m.clone());
                }
                // Return any unconsumed gz read-ahead tail before draining or
                // reading further so `need` re-reads it cleanly and an error or
                // active mark never strands untracked borrowed bytes.
                self.return_buffered(cx);
                let st = self.conn.as_mut().expect("a connection's stream");
                if self.marks == 0 && self.pos > 0 {
                    if self.pos == self.data.len() {
                        self.data.clear();
                    } else {
                        self.data.drain(..self.pos);
                    }
                    for (at, _) in &mut st.pending {
                        *at = at.saturating_sub(self.pos);
                    }
                    st.offset_base += self.pos;
                    self.pos = 0;
                }
                let need = self.pos + n - self.data.len();
                let start = self.data.len();
                if st.pending.is_empty() {
                    let r = super::conn_read_raw_buffered(cx, c, need, &mut self.data, &mut st.scratch);
                    if !st.scratch.is_empty() {
                        let ConnState { pending, scratch, .. } = &mut **st;
                        pending.extend(scratch.drain(..).map(|h| (start, h)));
                    }
                    return match r {
                        Ok(extra) => {
                            st.gz_borrowed = extra;
                            Ok(())
                        }
                        Err(m) => {
                            self.data.truncate(start);
                            st.error = Some(m.clone());
                            Err(m)
                        }
                    };
                }
                let _ = text;
                if self.data.try_reserve(need).is_err() {
                    let m = "cannot allocate memory to read from connection".to_string();
                    st.error = Some(m.clone());
                    return Err(m);
                }
                self.data.resize(start + need, 0);
                let r = super::conn_read_raw(cx, c, &mut self.data[start..], &mut st.scratch);
                if !st.scratch.is_empty() {
                    let ConnState { pending, scratch, .. } = &mut **st;
                    pending.extend(scratch.drain(..).map(|h| (start, h)));
                }
                match r {
                    Ok(()) => Ok(()),
                    Err(m) => {
                        self.data.truncate(start);
                        st.error = Some(m.clone());
                        Err(m)
                    }
                }
            }
        }
    }

    /// Return any unconsumed extra bytes borrowed from a `gzfile` connection's
    /// inflated block so the connection's position stays exact.
    #[inline]
    pub fn return_buffered(&mut self, cx: &mut Cx) {
        if let Source::Conn(c, _) = self.src
            && let Some(st) = self.conn.as_mut()
            && st.gz_borrowed > 0
        {
            let rem = (self.data.len() - self.pos).min(st.gz_borrowed);
            if rem > 0 {
                super::conn_unread_gz(cx, c, rem);
                self.data.truncate(self.data.len() - rem);
            }
            st.gz_borrowed = 0;
        }
    }

    /// Give R what the connection's reads held for the bytes read so far
    /// (`pos` past where their reads' bytes start): the reader calls it
    /// after each read, where it may run R code.
    #[inline]
    pub fn sync(&mut self, cx: &mut Cx) -> RResult<()> {
        match &self.conn {
            Some(st) if !st.pending.is_empty() => self.sync_slow(cx),
            _ => Ok(()),
        }
    }

    #[cold]
    #[inline(never)]
    fn sync_slow(&mut self, cx: &mut Cx) -> RResult<()> {
        if self.conn.as_ref().is_none_or(|st| st.pending[0].0 >= self.pos) {
            return Ok(());
        }
        self.raise(cx, false)
    }

    #[cold]
    #[inline(never)]
    fn raise(&mut self, cx: &mut Cx, all: bool) -> RResult<()> {
        // R warning/message handlers may run below and inspect the connection,
        // so rewind any borrowed gz read-ahead first.
        self.return_buffered(cx);
        let Source::Conn(n, _) = self.src else { return Ok(()) };
        let pos = self.pos;
        let Some(st) = self.conn.as_mut() else { return Ok(()) };
        let k = if all { st.pending.len() } else { st.pending.iter().take_while(|(at, _)| *at < pos).count() };
        let due: Vec<Held> = st.pending.drain(..k).map(|(_, h)| h).collect();
        super::conn_raise_pending(cx, n, due)
    }

    pub fn raise_pending(&mut self, cx: &mut Cx) -> RResult<()> {
        if self.conn.as_ref().is_none_or(|st| st.pending.is_empty()) {
            return Ok(());
        }
        self.raise(cx, true)
    }

    /// The stream's error `m` (`error(m)`), after returning any buffered
    /// read-ahead and giving what its reads held ([`InStream::raise_pending`]).
    #[cold]
    #[inline(never)]
    pub fn error(&mut self, cx: &mut Cx, m: &str) -> RError {
        if let Some(e) = self.native.as_mut().and_then(|st| st.error.take()) {
            return e;
        }
        self.return_buffered(cx);
        match self.raise_pending(cx) {
            Ok(()) => cx.error(m),
            Err(e) => e,
        }
    }

    pub fn is_conn(&self) -> bool {
        matches!(self.src, Source::Conn(..))
    }

    pub fn mark(&mut self) -> usize {
        self.marks += 1;
        self.pos
    }

    pub fn reset(&mut self, at: usize) {
        self.marks -= 1;
        self.pos = at;
    }

    #[inline(always)]
    pub fn in_bytes(&mut self, cx: &mut Cx, n: usize) -> InResult<&[u8]> {
        self.fill(cx, n)?;
        let p = self.pos;
        self.pos = p + n;
        Ok(&self.data[p..p + n])
    }

    /// `stream->InChar(stream)`: a byte, or None at the end of a memory
    /// stream for GNU R's EOF.
    #[inline]
    pub fn in_char(&mut self, cx: &mut Cx) -> InResult<Option<u8>> {
        if self.pos >= self.data.len() && matches!(self.src, Source::Native) && !self.native_fill_char(cx)? {
            return Ok(None);
        }
        match self.fill(cx, 1) {
            Ok(()) => {
                self.pos += 1;
                Ok(Some(self.data[self.pos - 1]))
            }
            Err(e) => match self.src {
                // InCharMem: "read error" past the end; InCharFile: EOF -> None
                Source::Memory => Err(e),
                Source::File => Ok(None),
                Source::Conn(..) | Source::Native => Err(e),
            },
        }
    }

    // R: serialize.c:InWord — stack-buffered with direct slice fast path
    #[inline(never)]
    fn in_word_buf(&mut self, cx: &mut Cx, buf: &mut [u8; 128]) -> InResult<usize> {
        let len = self.data.len();
        let mut p = self.pos;
        while p < len && is_space(self.data[p]) {
            p += 1;
        }
        if p < len {
            let start = p;
            while p < len && !is_space(self.data[p]) {
                p += 1;
            }
            if p < len {
                let wlen = p - start;
                if wlen >= 128 {
                    self.pos = start + 128;
                    return Err("read error".into());
                }
                buf[..wlen].copy_from_slice(&self.data[start..p]);
                // Consume the single trailing whitespace byte, matching InWord.
                self.pos = p + 1;
                return Ok(wlen);
            }
            let wlen = p - start;
            if wlen >= 128 {
                self.pos = start + 128;
                return Err("read error".into());
            }
            buf[..wlen].copy_from_slice(&self.data[start..p]);
            self.pos = p;
            return self.in_word_rest(cx, buf, wlen);
        }
        self.pos = p;
        self.in_word_slow(cx, buf)
    }

    #[cold]
    #[inline(never)]
    fn in_word_rest(&mut self, cx: &mut Cx, buf: &mut [u8; 128], mut n: usize) -> InResult<usize> {
        while let Some(c) = self.in_char(cx)? {
            if is_space(c) {
                break;
            }
            if n == 128 {
                return Err("read error".into());
            }
            buf[n] = c;
            n += 1;
        }
        if n == 128 {
            return Err("read error".into());
        }
        Ok(n)
    }

    #[cold]
    #[inline(never)]
    fn in_word_slow(&mut self, cx: &mut Cx, buf: &mut [u8; 128]) -> InResult<usize> {
        let mut c;
        loop {
            c = self.in_char(cx)?.ok_or("read error")?;
            if !is_space(c) {
                break;
            }
        }
        let mut n = 0usize;
        while !is_space(c) && n < 128 {
            buf[n] = c;
            n += 1;
            c = match self.in_char(cx)? {
                Some(c) => c,
                None => break,
            };
        }
        if n == 128 {
            return Err("read error".into());
        }
        Ok(n)
    }

    // R: serialize.c:InInteger
    #[inline(always)]
    pub fn integer(&mut self, cx: &mut Cx) -> InResult<i32> {
        if self.fmt == Format::Xdr && self.pos + 4 <= self.data.len() {
            let p = self.pos;
            self.pos = p + 4;
            let b = &self.data[p..p + 4];
            return Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        }
        self.integer_slow(cx)
    }

    #[cold]
    #[inline(never)]
    fn integer_slow(&mut self, cx: &mut Cx) -> InResult<i32> {
        match self.fmt {
            Format::Ascii | Format::AsciiHex => {
                let mut buf = [0u8; 128];
                let n = self.in_word_buf(cx, &mut buf)?;
                let w = &buf[..n];
                if w == b"NA" {
                    return Ok(NA_INTEGER);
                }
                scan_int(w).ok_or_else(|| "read error".into())
            }
            Format::Binary => {
                if self.pos + 4 <= self.data.len() {
                    let p = self.pos;
                    self.pos = p + 4;
                    let b = &self.data[p..p + 4];
                    return Ok(i32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
                }
                let b = self.in_bytes(cx, 4)?;
                Ok(i32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            }
            Format::Xdr => {
                let b = self.in_bytes(cx, 4)?;
                Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            }
            Format::Any => Ok(NA_INTEGER),
        }
    }

    // R: serialize.c:InReal
    pub fn real(&mut self, cx: &mut Cx) -> InResult<f64> {
        match self.fmt {
            Format::Ascii | Format::AsciiHex => {
                let mut buf = [0u8; 128];
                let n = self.in_word_buf(cx, &mut buf)?;
                let w = &buf[..n];
                match w {
                    b"NA" => Ok(robigo_heap::NA_REAL),
                    b"NaN" => Ok(f64::NAN),
                    b"Inf" => Ok(f64::INFINITY),
                    b"-Inf" => Ok(f64::NEG_INFINITY),
                    _ => scan_real(w).ok_or_else(|| "read error".into()),
                }
            }
            Format::Binary => {
                let b = self.in_bytes(cx, 8)?;
                Ok(f64::from_ne_bytes(b.try_into().unwrap()))
            }
            Format::Xdr => {
                let b = self.in_bytes(cx, 8)?;
                Ok(f64::from_be_bytes(b.try_into().unwrap()))
            }
            Format::Any => Ok(robigo_heap::NA_REAL),
        }
    }

    // R: serialize.c:InString
    pub fn string(&mut self, cx: &mut Cx, length: usize) -> InResult<Vec<u8>> {
        if self.fmt == Format::Ascii || self.fmt == Format::AsciiHex {
            self.string_ascii(cx, length)
        } else {
            Ok(self.in_bytes(cx, length)?.to_vec())
        }
    }

    /// Skip `length` serialized string bytes without heap-allocating.
    pub fn skip_string(&mut self, cx: &mut Cx, length: usize) -> InResult<()> {
        if self.fmt == Format::Ascii || self.fmt == Format::AsciiHex {
            self.skip_string_ascii(cx, length)
        } else {
            self.in_bytes(cx, length)?;
            Ok(())
        }
    }

    #[inline]
    pub fn string_cow(&mut self, cx: &mut Cx, length: usize) -> InResult<(std::borrow::Cow<'_, [u8]>, bool)> {
        if self.fmt == Format::Ascii || self.fmt == Format::AsciiHex {
            let v = self.string_ascii(cx, length)?;
            let pending = self.has_pending();
            Ok((std::borrow::Cow::Owned(v), pending))
        } else {
            self.fill(cx, length)?;
            let p = self.pos;
            self.pos = p + length;
            let pending = self.conn.as_ref().is_some_and(|st| !st.pending.is_empty());
            Ok((std::borrow::Cow::Borrowed(&self.data[p..p + length]), pending))
        }
    }

    #[inline(always)]
    pub fn has_pending(&self) -> bool {
        self.conn.as_ref().is_some_and(|st| !st.pending.is_empty())
    }

    #[cold]
    #[inline(never)]
    fn string_ascii(&mut self, cx: &mut Cx, length: usize) -> InResult<Vec<u8>> {
        let mut buf = Vec::with_capacity(length);
        if length > 0 {
            // GetChar/UngetChar over one pending character
            let mut last: Option<u8> = None;
            fn get(s: &mut InStream, cx: &mut Cx, last: &mut Option<u8>) -> InResult<u8> {
                if let Some(c) = last.take() {
                    return Ok(c);
                }
                // (EOF is GNU R's -1, which no escape matches)
                Ok(s.in_char(cx)?.unwrap_or(0xff))
            }
            let mut c;
            loop {
                c = get(self, cx, &mut last)?;
                if !is_space(c) {
                    break;
                }
            }
            last = Some(c);
            for _ in 0..length {
                c = get(self, cx, &mut last)?;
                if c == b'\\' {
                    c = get(self, cx, &mut last)?;
                    let b = match c {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'v' => 0x0b,
                        b'b' => 0x08,
                        b'r' => b'\r',
                        b'f' => 0x0c,
                        b'a' => 0x07,
                        b'\\' => b'\\',
                        b'?' => b'?',
                        b'\'' => b'\'',
                        b'"' => b'"',
                        b'0'..=b'7' => {
                            let mut d: u32 = 0;
                            let mut j = 0;
                            while (b'0'..b'8').contains(&c) && j < 3 {
                                d = d * 8 + (c - b'0') as u32;
                                c = get(self, cx, &mut last)?;
                                j += 1;
                            }
                            last = Some(c);
                            d as u8
                        }
                        _ => c,
                    };
                    buf.push(b);
                } else {
                    buf.push(c);
                }
            }
        }
        Ok(buf)
    }

    #[cold]
    #[inline(never)]
    fn skip_string_ascii(&mut self, cx: &mut Cx, length: usize) -> InResult<()> {
        if length > 0 {
            let mut last: Option<u8> = None;
            fn get(s: &mut InStream, cx: &mut Cx, last: &mut Option<u8>) -> InResult<u8> {
                if let Some(c) = last.take() {
                    return Ok(c);
                }
                Ok(s.in_char(cx)?.unwrap_or(0xff))
            }
            let mut c;
            loop {
                c = get(self, cx, &mut last)?;
                if !is_space(c) {
                    break;
                }
            }
            last = Some(c);
            for _ in 0..length {
                c = get(self, cx, &mut last)?;
                if c == b'\\' {
                    c = get(self, cx, &mut last)?;
                    if (b'0'..=b'7').contains(&c) {
                        let mut j = 0;
                        while (b'0'..b'8').contains(&c) && j < 3 {
                            c = get(self, cx, &mut last)?;
                            j += 1;
                        }
                        last = Some(c);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn hex_byte(&mut self, cx: &mut Cx) -> InResult<u8> {
        #[inline]
        fn hex_nibble(c: u8) -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        }
        let mut buf = [0u8; 128];
        let n = self.in_word_buf(cx, &mut buf)?;
        let w = &buf[..n];
        let Some(hi) = w.first().copied().and_then(hex_nibble) else {
            return Err("read error".into());
        };
        if let Some(lo) = w.get(1).copied().and_then(hex_nibble) { Ok((hi << 4) | lo) } else { Ok(hi) }
    }

    pub fn ints_into(&mut self, cx: &mut Cx, out: &mut [i32]) -> InResult<()> {
        match self.fmt {
            Format::Binary => {
                let b = self.in_bytes(cx, out.len() * 4)?;
                for (o, c) in out.iter_mut().zip(b.chunks_exact(4)) {
                    *o = i32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
                }
            }
            Format::Xdr => {
                let b = self.in_bytes(cx, out.len() * 4)?;
                for (o, c) in out.iter_mut().zip(b.chunks_exact(4)) {
                    *o = i32::from_be_bytes([c[0], c[1], c[2], c[3]]);
                }
            }
            _ => {
                for o in out.iter_mut() {
                    *o = self.integer(cx)?;
                }
            }
        }
        Ok(())
    }

    pub fn reals_into(&mut self, cx: &mut Cx, out: &mut [f64]) -> InResult<()> {
        match self.fmt {
            Format::Binary => {
                let b = self.in_bytes(cx, out.len() * 8)?;
                for (o, c) in out.iter_mut().zip(b.chunks_exact(8)) {
                    *o = f64::from_ne_bytes(c.try_into().unwrap());
                }
            }
            Format::Xdr => {
                let b = self.in_bytes(cx, out.len() * 8)?;
                for (o, c) in out.iter_mut().zip(b.chunks_exact(8)) {
                    *o = f64::from_be_bytes(c.try_into().unwrap());
                }
            }
            _ => {
                for o in out.iter_mut() {
                    *o = self.real(cx)?;
                }
            }
        }
        Ok(())
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
}

fn scan_int(w: &[u8]) -> Option<i32> {
    let mut i = 0;
    let neg = match w.first() {
        Some(b'-') => {
            i = 1;
            true
        }
        Some(b'+') => {
            i = 1;
            false
        }
        _ => false,
    };
    let start = i;
    let mut v: i64 = 0;
    while i < w.len() && w[i].is_ascii_digit() {
        v = (v * 10 + (w[i] - b'0') as i64).min(1 << 40);
        i += 1;
    }
    if i == start {
        return None;
    }
    let v = if neg { -v } else { v };
    // (glibc's %d of an out-of-range value wraps as strtol's result cast)
    Some(v.clamp(i64::MIN, i64::MAX) as i32)
}

/// `sscanf(word, "%lg", &d)`: strtod's longest prefix (decimal, hex,
/// infinity, nan).
pub fn scan_real(w: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(w).ok()?;
    let (sign, body) = match s.as_bytes().first() {
        Some(b'-') => (-1.0, &s[1..]),
        Some(b'+') => (1.0, &s[1..]),
        _ => (1.0, s),
    };
    let b = body.as_bytes();
    if b.len() >= 3 && b[..3].eq_ignore_ascii_case(b"inf") {
        return Some(sign * f64::INFINITY);
    }
    if b.len() >= 3 && b[..3].eq_ignore_ascii_case(b"nan") {
        return Some(f64::NAN);
    }
    if b.len() >= 2 && b[..2].eq_ignore_ascii_case(b"0x") {
        return parse_hex(&body[2..]).map(|v| sign * v);
    }
    // the longest decimal prefix
    let mut i = 0;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    let mut end = i;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let k = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > k {
            end = j;
        }
    }
    body[..end].parse::<f64>().ok().map(|v| sign * v)
}

fn parse_hex(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut mant: u64 = 0;
    let mut exp: i64 = 0;
    let mut any = false;
    let mut dropped = false;
    while i < b.len() && b[i].is_ascii_hexdigit() {
        let d = (b[i] as char).to_digit(16).unwrap() as u64;
        if mant >> 56 == 0 {
            mant = mant << 4 | d;
        } else {
            exp += 4;
            dropped |= d != 0;
        }
        i += 1;
        any = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_hexdigit() {
            let d = (b[i] as char).to_digit(16).unwrap() as u64;
            if mant >> 56 == 0 {
                mant = mant << 4 | d;
                exp -= 4;
            } else {
                dropped |= d != 0;
            }
            i += 1;
            any = true;
        }
    }
    if !any {
        return None;
    }
    if i < b.len() && (b[i] == b'p' || b[i] == b'P') {
        let mut j = i + 1;
        let neg = j < b.len() && b[j] == b'-';
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let mut e: i64 = 0;
        let k = j;
        while j < b.len() && b[j].is_ascii_digit() {
            e = (e * 10 + (b[j] - b'0') as i64).min(100_000);
            j += 1;
        }
        if j > k {
            exp += if neg { -e } else { e };
        }
    }
    let _ = dropped;
    // an exact value when the mantissa fits in 53 bits (what %a writes)
    Some(ldexp(mant as f64, exp))
}

/// `x * 2^e`, in steps that keep the partial products normal.
fn ldexp(mut x: f64, mut e: i64) -> f64 {
    while e > 1000 {
        x *= 2f64.powi(1000);
        e -= 1000;
    }
    while e < -1000 {
        x *= 2f64.powi(-1000);
        e += 1000;
    }
    x * 2f64.powi(e as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g16_matches_printf() {
        assert_eq!(fmt_g(1.0, 16), "1");
        assert_eq!(fmt_g(0.1, 16), "0.1");
        assert_eq!(fmt_g(1.0 / 3.0, 16), "0.3333333333333333");
        assert_eq!(fmt_g(1e-5, 16), "1e-05");
        assert_eq!(fmt_g(123456789012345678.0, 16), "1.234567890123457e+17");
        assert_eq!(fmt_g(-2.5, 16), "-2.5");
        assert_eq!(fmt_g(1e16, 16), "1e+16");
        assert_eq!(fmt_g(1e15, 16), "1000000000000000");
    }

    #[test]
    fn a_matches_glibc() {
        assert_eq!(fmt_a(1.0), "0x1p+0");
        assert_eq!(fmt_a(3.0), "0x1.8p+1");
        assert_eq!(fmt_a(0.1), "0x1.999999999999ap-4");
        assert_eq!(fmt_a(-0.0), "-0x0p+0");
        assert_eq!(fmt_a(f64::MIN_POSITIVE / 2.0), "0x0.8p-1022");
        for d in [1.0, 3.0, 0.1, 1e300, 5e-324, 123.456] {
            assert_eq!(scan_real(fmt_a(d).as_bytes()), Some(d));
        }
    }
}
