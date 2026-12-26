//! scan.c's `scan()` for character data (L4): `scanchar` (comments,
//! escapes), `fillBuffer` (white space or a separator, quotes, stripping),
//! `scanVector` and `scanFrame` (fill, flush, multi.line), and `do_scan`'s
//! arguments. `what` is an atomic vector (logical, integer, double,
//! complex, character or raw) or a list of them and NULLs.
//!
//! The reading runs with the connection borrowed (`Rconn_fgetc` per
//! character), scan's own warnings given after it in the order they arose,
//! then its error if it stopped at one; or, for a gzip stream, whose fills
//! may warn, borrowed per character ([`super::Shared`]), scan's warnings
//! given as they arise.
use super::{Direct, Getc, IoErr, NA_INTEGER, R_EOF, Shared, close_conn, close_quiet, flags, our_fgetc, with_conn};
use robigo_heap::types::{LGLSXP, NILSXP, STRSXP, VECSXP};
use robigo_rtbuiltins::util::as_logical;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, Ref, Root, View};
use std::ffi::c_int;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Str,
    Real,
    Int,
    Lgl,
    Cplx,
    Raw,
    Nil,
}

/// Flat byte arena for scanned character columns (`len == u32::MAX` means NA).
struct StrCol {
    data: Vec<u8>,
    spans: Vec<(usize, u32)>,
}

impl StrCol {
    fn new() -> Self {
        Self { data: Vec::new(), spans: Vec::new() }
    }

    fn len(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    fn push(&mut self, b: Option<&[u8]>) -> Result<(), IoErr> {
        match b {
            Some(s) => {
                let len = u32::try_from(s.len())
                    .ok()
                    .filter(|&l| l != u32::MAX)
                    .ok_or_else(|| IoErr::Msg("a scanned item is too long".to_owned()))?;
                let start = self.data.len();
                self.data.extend_from_slice(s);
                self.spans.push((start, len));
            }
            None => self.spans.push((0, u32::MAX)),
        }
        Ok(())
    }
}

enum ColData {
    Str(StrCol),
    Real(Vec<f64>),
    Int(Vec<i32>),
    Lgl(Vec<robigo_rtcore::Lgl>),
    Cplx(Vec<robigo_rtcore::Rcomplex>),
    Raw(Vec<u8>),
    Nil,
}

impl ColData {
    fn new(ty: Ty) -> Self {
        match ty {
            Ty::Str => ColData::Str(StrCol::new()),
            Ty::Real => ColData::Real(Vec::new()),
            Ty::Int => ColData::Int(Vec::new()),
            Ty::Lgl => ColData::Lgl(Vec::new()),
            Ty::Cplx => ColData::Cplx(Vec::new()),
            Ty::Raw => ColData::Raw(Vec::new()),
            Ty::Nil => ColData::Nil,
        }
    }

    fn len(&self) -> usize {
        match self {
            ColData::Str(v) => v.len(),
            ColData::Real(v) => v.len(),
            ColData::Int(v) => v.len(),
            ColData::Lgl(v) => v.len(),
            ColData::Cplx(v) => v.len(),
            ColData::Raw(v) => v.len(),
            ColData::Nil => 0,
        }
    }

    fn push(&mut self, d: &Local<'_>, b: &[u8]) -> Result<(), IoErr> {
        #[cold]
        #[inline(never)]
        fn expected(what: &str, b: &[u8]) -> IoErr {
            // R: scan.c:expected — preserves raw bytes in the error message.
            let mut m = Vec::with_capacity(28 + what.len() + b.len());
            m.extend_from_slice(b"scan() expected '");
            m.extend_from_slice(what.as_bytes());
            m.extend_from_slice(b"', got '");
            m.extend_from_slice(b);
            m.push(b'\'');
            IoErr::MsgBytes(m)
        }
        match self {
            ColData::Str(v) => v.push(if d.is_na_string(b) { None } else { Some(b) }),
            ColData::Real(v) => {
                // R: scan.c:extractItem(REALSXP) — check isNAstring before R_strtod/isBlankString.
                if b.is_empty() || d.na_strings.iter().any(|n| n.as_slice() == b) {
                    v.push(robigo_text::NA_REAL);
                    return Ok(());
                }
                let loc = if d.utf8locale { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C };
                let (val, used) = robigo_text::strtod::r_strtod5(b, d.dec, false, 0);
                if used < b.len() && !robigo_text::strtod::is_blank_string(&b[used..], loc).map_err(IoErr::MsgBytes)? {
                    return Err(expected("a real", b));
                }
                v.push(val);
                Ok(())
            }
            ColData::Int(v) => {
                if b.is_empty() || d.na_strings.iter().any(|n| n.as_slice() == b) {
                    v.push(NA_INTEGER);
                    return Ok(());
                }
                // R: scan.c:Strtoi — strtol skips leading C isspace() and requires *endp == '\0'.
                let start =
                    b.iter().position(|&c| !matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)).unwrap_or(b.len());
                if let Ok(s) = std::str::from_utf8(&b[start..])
                    && let Ok(n) = s.parse::<i32>()
                    && n != NA_INTEGER
                {
                    v.push(n);
                    return Ok(());
                }
                Err(expected("an integer", b))
            }
            ColData::Lgl(v) => {
                if b.is_empty() || d.na_strings.iter().any(|n| n.as_slice() == b) {
                    v.push(robigo_rtcore::Lgl(NA_INTEGER));
                    return Ok(());
                }
                let t = b.iter().position(|&c| !c.is_ascii_whitespace()).map_or(&b""[..], |i| {
                    let e = b.iter().rposition(|&c| !c.is_ascii_whitespace()).map_or(i, |j| j + 1);
                    &b[i..e]
                });
                let l = match t {
                    b"T" | b"TRUE" | b"True" | b"true" => 1,
                    b"F" | b"FALSE" | b"False" | b"false" => 0,
                    _ => return Err(expected("a logical", b)),
                };
                v.push(robigo_rtcore::Lgl(l));
                Ok(())
            }
            ColData::Cplx(v) => {
                // R: scan.c:strtoc + extractItem(CPLXSXP)
                if b.is_empty() || d.na_strings.iter().any(|n| n.as_slice() == b) {
                    v.push(robigo_rtcore::Rcomplex { r: robigo_text::NA_REAL, i: robigo_text::NA_REAL });
                    return Ok(());
                }
                let loc = if d.utf8locale { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C };
                let (x, used) = robigo_text::strtod::r_strtod5(b, d.dec, false, 0);
                let rest = &b[used..];
                let (z, tail) = if robigo_text::strtod::is_blank_string(rest, loc).map_err(IoErr::MsgBytes)? {
                    (robigo_rtcore::Rcomplex { r: x, i: 0.0 }, rest)
                } else if rest.first() == Some(&b'i') {
                    (robigo_rtcore::Rcomplex { r: 0.0, i: x }, &rest[1..])
                } else {
                    let (y, used2) = robigo_text::strtod::r_strtod5(rest, d.dec, false, 0);
                    let rest2 = &rest[used2..];
                    if rest2.first() == Some(&b'i') {
                        (robigo_rtcore::Rcomplex { r: x, i: y }, &rest2[1..])
                    } else {
                        return Err(expected("a complex", b));
                    }
                };
                if !robigo_text::strtod::is_blank_string(tail, loc).map_err(IoErr::MsgBytes)? {
                    return Err(expected("a complex", b));
                }
                v.push(z);
                Ok(())
            }
            ColData::Raw(v) => {
                // R: scan.c:extractItem(RAWSXP)
                if b.is_empty() || d.is_na_string(b) {
                    v.push(0);
                    return Ok(());
                }
                let loc = if d.utf8locale { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C };
                let (val, used) = strtoraw(b);
                if used < b.len() && !robigo_text::strtod::is_blank_string(&b[used..], loc).map_err(IoErr::MsgBytes)? {
                    return Err(expected("a raw", b));
                }
                v.push(val);
                Ok(())
            }
            ColData::Nil => Ok(()),
        }
    }
}

struct Local<'a> {
    na_strings: &'a [Vec<u8>],
    sepchar: c_int,
    dec: u8,
    ttyflag: bool,
    quoteset: Vec<u8>,
    /// `NO_COMCHAR` is `None`.
    comchar: Option<c_int>,
    escapes: bool,
    /// an unscanchar-ed character (0: none)
    save: c_int,
    at_start: bool,
    embed_warn: bool,
    skip_nul: bool,
    utf8locale: bool,
    warnings: Vec<&'static str>,
    scratch: Vec<u8>,
    stop_sep: [bool; 256],
    stop_ws: [bool; 256],
}

/// `strchr(quoteset, c)`: C converts `c` to a char, and the terminator
/// matches 0.
fn in_set(set: &[u8], c: c_int) -> bool {
    let b = c as u8;
    b == 0 || set.contains(&b)
}

/// `Rspace(c)` (not a Latin-1 locale: robigo has none).
fn rspace(c: c_int) -> bool {
    c == b' ' as c_int || c == b'\t' as c_int || c == b'\n' as c_int || c == b'\r' as c_int
}

/// White space and then exactly two hex digits: the byte and the bytes
/// used (the value 0 at the first byte that is not a hex digit).
// R: scan.c:strtoraw
fn strtoraw(b: &[u8]) -> (u8, usize) {
    let mut p = b.iter().position(|&c| !rspace(c as c_int)).unwrap_or(b.len());
    let mut val: u32 = 0;
    for _ in 0..2 {
        val *= 16;
        match b.get(p) {
            Some(&c @ b'0'..=b'9') => val += (c - b'0') as u32,
            Some(&c @ b'A'..=b'F') => val += (c - b'A' + 10) as u32,
            Some(&c @ b'a'..=b'f') => val += (c - b'a' + 10) as u32,
            _ => {
                val = 0;
                break;
            }
        }
        p += 1;
    }
    (val as u8, p)
}

fn strlen(b: &[u8]) -> usize {
    memchr::memchr(0, b).unwrap_or(b.len())
}

impl Local<'_> {
    /// scan.c's `warning(msg)`: in the read where the connection is not
    /// borrowed ([`Getc::warning`]), else after it, in order.
    fn warn(&mut self, con: &mut impl Getc, msg: &'static str) -> Result<(), IoErr> {
        if !con.warning(msg)? {
            self.warnings.push(msg);
        }
        Ok(())
    }

    // R: scan.c:scanchar_raw (not the console)
    #[inline(always)]
    fn raw(&mut self, con: &mut impl Getc) -> Result<c_int, IoErr> {
        let mut c = con.getc()?;
        if c == 0 {
            if self.skip_nul {
                while c == 0 {
                    c = con.getc()?;
                }
            } else {
                self.embed_warn = true;
            }
        }
        Ok(c)
    }

    // R: scan.c:scanchar
    #[inline(always)]
    fn scanchar(&mut self, in_quote: bool, con: &mut impl Getc) -> Result<c_int, IoErr> {
        let mut next = if self.save != 0 {
            let s = self.save;
            self.save = 0;
            s
        } else {
            self.raw(con)?
        };
        if Some(next) == self.comchar && !in_quote {
            loop {
                next = self.raw(con)?;
                if next == b'\n' as c_int || next == R_EOF {
                    break;
                }
            }
        }
        if next == b'\\' as c_int && self.escapes {
            next = self.raw(con)?;
            let oct = |c: c_int| (b'0' as c_int..=b'8' as c_int).contains(&c);
            if oct(next) {
                let mut octal = next - b'0' as c_int;
                next = self.raw(con)?;
                if oct(next) {
                    octal = 8 * octal + next - b'0' as c_int;
                    next = self.raw(con)?;
                    if oct(next) {
                        octal = 8 * octal + next - b'0' as c_int;
                    } else {
                        self.save = next;
                    }
                } else {
                    self.save = next;
                }
                next = octal;
            } else {
                next = match u8::try_from(next).ok() {
                    Some(b'a') => 0x07,
                    Some(b'b') => 0x08,
                    Some(b'f') => 0x0c,
                    Some(b'n') => b'\n' as c_int,
                    Some(b'r') => b'\r' as c_int,
                    Some(b't') => b'\t' as c_int,
                    Some(b'v') => 0x0b,
                    Some(b'x') => {
                        let mut val = 0;
                        for _ in 0..2 {
                            let c = self.raw(con)?;
                            let ext = match u8::try_from(c).ok() {
                                Some(d @ b'0'..=b'9') => (d - b'0') as c_int,
                                Some(d @ b'A'..=b'F') => (d - b'A' + 10) as c_int,
                                Some(d @ b'a'..=b'f') => (d - b'a' + 10) as c_int,
                                _ => {
                                    self.save = c;
                                    break;
                                }
                            };
                            val = 16 * val + ext;
                        }
                        val
                    }
                    // any other character, and even EOF, escapes to itself,
                    // but \" etc. inside quotes are kept
                    _ => {
                        if in_quote && in_set(&self.quoteset, next) {
                            self.save = next;
                            b'\\' as c_int
                        } else {
                            next
                        }
                    }
                };
            }
        }
        Ok(next)
    }

    /// `fillBuffer(type, strip, &bch, d, buffer)`: fills `self.scratch` with
    /// the next item's bytes (up to the first NUL, as C reads them later) and
    /// returns `bch`.
    // R: scan.c:fillBuffer
    fn fill_buffer(&mut self, ty: Ty, strip: bool, con: &mut impl Getc) -> Result<c_int, IoErr> {
        let mut buf = std::mem::take(&mut self.scratch);
        let res = self.fill_buffer_into(&mut buf, ty, strip, con);
        self.scratch = buf;
        res
    }

    fn fill_buffer_into(
        &mut self,
        buf: &mut Vec<u8>,
        ty: Ty,
        mut strip: bool,
        con: &mut impl Getc,
    ) -> Result<c_int, IoErr> {
        buf.clear();
        let mut mm = 0;
        let mut filled: c_int = 1;
        let nl = b'\n' as c_int;
        let cr = b'\r' as c_int;
        let blank = |c: c_int| c == b' ' as c_int || c == b'\t' as c_int;
        'done: {
            if self.sepchar == 0 {
                // skip all space or tabs
                strip = false;
                // Bulk fast path for plain unquoted whitespace-delimited items.
                // Preserves exact `self.save` semantics so `pushBackLength()` after
                // `scan(con, nmax = ...)` matches GNU R 4.6.2.
                let mut fast_started = false;
                if self.save != 0
                    && let Ok(sb) = u8::try_from(self.save)
                    && !self.stop_ws[sb as usize]
                    && !(matches!(ty, Ty::Str | Ty::Nil) && in_set(&self.quoteset, self.save))
                {
                    buf.push(sb);
                    self.save = 0;
                    fast_started = true;
                }
                if self.save == 0 {
                    'ws_fast: loop {
                        let Some((avail, is_text_ff)) = con.peek_avail() else {
                            break 'ws_fast;
                        };
                        if avail.is_empty() {
                            if !fast_started {
                                filled = R_EOF;
                                break 'done;
                            }
                            break 'ws_fast;
                        }
                        let stop = &self.stop_ws;
                        let mut i = 0usize;
                        if !fast_started {
                            while i < avail.len()
                                && (avail[i] == b' ' || avail[i] == b'\t')
                                && Some(avail[i] as c_int) != self.comchar
                            {
                                i += 1;
                            }
                            if i == avail.len() {
                                con.consume(i);
                                continue 'ws_fast;
                            }
                            let b0 = avail[i];
                            if b0 == b'\n' && Some(b'\n' as c_int) != self.comchar {
                                con.consume(i + 1);
                                filled = nl;
                                break 'done;
                            }
                            if stop[b0 as usize]
                                || (is_text_ff && b0 == 0xFF)
                                || (matches!(ty, Ty::Str | Ty::Nil) && in_set(&self.quoteset, b0 as c_int))
                            {
                                if i > 0 {
                                    con.consume(i);
                                }
                                break 'ws_fast;
                            }
                            fast_started = true;
                        }
                        let mut j = i;
                        while j < avail.len() {
                            let b = avail[j];
                            if stop[b as usize] || (is_text_ff && b == 0xFF) {
                                break;
                            }
                            j += 1;
                        }
                        if j > i {
                            buf.extend_from_slice(&avail[i..j]);
                        }
                        if j == avail.len() {
                            con.consume(j);
                            continue 'ws_fast;
                        }
                        let term = avail[j];
                        if term == b'\n' && Some(b'\n' as c_int) != self.comchar {
                            con.consume(j + 1);
                            filled = nl;
                            break 'done;
                        }
                        if (term == b' ' || term == b'\t') && Some(term as c_int) != self.comchar {
                            let mut k = j + 1;
                            while k < avail.len()
                                && (avail[k] == b' ' || avail[k] == b'\t')
                                && Some(avail[k] as c_int) != self.comchar
                            {
                                k += 1;
                            }
                            if k < avail.len() {
                                let next = avail[k];
                                if next == b'\n' && Some(b'\n' as c_int) != self.comchar {
                                    con.consume(k + 1);
                                    filled = nl;
                                    break 'done;
                                }
                                if !stop[next as usize] && !(is_text_ff && next == 0xFF) {
                                    con.consume(k + 1);
                                    self.save = next as c_int;
                                    break 'done;
                                }
                            }
                            con.consume(k);
                            let mut c = self.scanchar(false, con)?;
                            while blank(c) {
                                c = self.scanchar(false, con)?;
                            }
                            if c == nl || c == cr || c == R_EOF {
                                filled = c;
                            } else {
                                self.save = c;
                            }
                            break 'done;
                        }
                        con.consume(j);
                        break 'ws_fast;
                    }
                }
                let mut c = if fast_started {
                    let mut c = self.scanchar(false, con)?;
                    while !rspace(c) && c != R_EOF {
                        buf.push(c as u8);
                        c = self.scanchar(false, con)?;
                    }
                    c
                } else {
                    let mut c = self.scanchar(false, con)?;
                    while blank(c) {
                        c = self.scanchar(false, con)?;
                    }
                    if c == nl || c == cr || c == R_EOF {
                        filled = c;
                        break 'done;
                    }
                    if matches!(ty, Ty::Str | Ty::Nil) && in_set(&self.quoteset, c) {
                        let quote = c;
                        loop {
                            c = self.scanchar(true, con)?;
                            if c == R_EOF || c == quote {
                                break;
                            }
                            if c == b'\\' as c_int {
                                c = self.scanchar(true, con)?;
                                if c == R_EOF {
                                    break;
                                }
                                if c != quote {
                                    buf.push(b'\\');
                                }
                            }
                            buf.push(c as u8);
                        }
                        if c == R_EOF {
                            self.warn(con, "EOF within quoted string")?;
                        }
                        c = self.scanchar(false, con)?;
                        mm = buf.len();
                        c
                    } else {
                        // not a quoted string
                        loop {
                            buf.push(c as u8);
                            c = self.scanchar(false, con)?;
                            if rspace(c) || c == R_EOF {
                                break;
                            }
                        }
                        c
                    }
                };
                while blank(c) {
                    c = self.scanchar(false, con)?;
                }
                if c == nl || c == cr || c == R_EOF {
                    filled = c;
                } else {
                    self.save = c;
                }
            } else {
                // a separator
                let mut c;
                loop {
                    if self.save == 0
                        && (!strip || !buf.is_empty())
                        && let Some((avail, is_text_ff)) = con.peek_avail()
                    {
                        if avail.is_empty() {
                            filled = R_EOF;
                            break 'done;
                        }
                        let stop = &self.stop_sep;
                        let eat_blank = ty != Ty::Str;
                        let mut k = 0usize;
                        while k < avail.len() {
                            let b = avail[k];
                            if stop[b as usize] || (is_text_ff && b == 0xFF) || (eat_blank && (b == b' ' || b == b'\t'))
                            {
                                break;
                            }
                            k += 1;
                        }
                        let next = avail.get(k).copied();
                        let reached_end = k == avail.len();
                        if k > 0 {
                            buf.extend_from_slice(&avail[..k]);
                            con.consume(k);
                        }
                        if reached_end {
                            continue;
                        }
                        if let Some(next) = next
                            && (next as c_int == self.sepchar || next == b'\n')
                            && !(is_text_ff && next >= 0x80)
                            && Some(next as c_int) != self.comchar
                            && !(self.escapes && next == b'\\')
                        {
                            con.consume(1);
                            filled = next as c_int;
                            break 'done;
                        }
                    }
                    c = self.scanchar(false, con)?;
                    if c == self.sepchar || c == nl || c == cr || c == R_EOF {
                        break;
                    }
                    // eat white space
                    if ty != Ty::Str {
                        while blank(c) {
                            c = self.scanchar(false, con)?;
                            if c == self.sepchar || c == nl || c == cr || c == R_EOF {
                                filled = c;
                                break 'done;
                            }
                        }
                    }
                    // CSV style quoted string handling
                    if matches!(ty, Ty::Str | Ty::Nil) && c != 0 && in_set(&self.quoteset, c) {
                        let quote = c;
                        loop {
                            // inquote:
                            loop {
                                c = self.scanchar(true, con)?;
                                if c == R_EOF || c == quote {
                                    break;
                                }
                                buf.push(c as u8);
                            }
                            if c == R_EOF {
                                self.warn(con, "EOF within quoted string")?;
                            }
                            c = self.scanchar(true, con)?;
                            if c == quote {
                                buf.push(quote as u8);
                                continue;
                            }
                            break;
                        }
                        mm = buf.len();
                        if c == self.sepchar || c == nl || c == cr || c == R_EOF {
                            filled = c;
                            break 'done;
                        }
                        self.save = c;
                        continue;
                    }
                    if !strip || !buf.is_empty() || !rspace(c) {
                        buf.push(c as u8);
                    }
                }
                filled = c;
            }
        }
        // strip trailing white space, if desired and if the item is not null
        let mut end = buf.len();
        if strip && buf.len() > mm {
            let mut m = buf.len() as isize;
            let mut p = buf.len() as isize;
            loop {
                p -= 1;
                let c = if p >= 0 { buf[p as usize] as c_int } else { 0 };
                let more = m > mm as isize;
                m -= 1;
                if !(more && rspace(c)) {
                    break;
                }
            }
            end = (p + 1).max(0) as usize;
        }
        buf.truncate(end);
        let len = strlen(buf);
        buf.truncate(len);
        // Remove UTF-8 BOM
        if self.at_start && self.utf8locale && buf.starts_with(b"\xef\xbb\xbf") {
            buf.drain(..3);
        }
        self.at_start = false;
        Ok(filled)
    }

    // R: scan.c:extractItem, isNAstring (mode 1)
    #[inline]
    fn is_na_string(&self, b: &[u8]) -> bool {
        self.na_strings.iter().any(|n| n.as_slice() == b)
    }
}

enum Read {
    Vector(ColData),
    Frame(Vec<ColData>, i64),
}

// R: scan.c:scanVector
#[allow(clippy::too_many_arguments)]
fn scan_vector(
    d: &mut Local<'_>,
    con: &mut impl Getc,
    ty: Ty,
    maxitems: i64,
    maxlines: i64,
    flush: bool,
    strip: bool,
    blskip: bool,
) -> Result<ColData, IoErr> {
    let mut ans = ColData::new(ty);
    let (mut nprev, mut linesread) = (0usize, 0i64);
    let mut bch: c_int = 1;
    let nl = b'\n' as c_int;
    loop {
        if bch == R_EOF {
            break;
        } else if bch == nl {
            linesread += 1;
            if linesread == maxlines {
                break;
            }
            nprev = ans.len();
        }
        bch = d.fill_buffer(ty, strip, con)?;
        if nprev == ans.len() && d.scratch.is_empty() && ((blskip && bch == nl) || bch == R_EOF) {
            if d.ttyflag || bch == R_EOF {
                break;
            }
        } else {
            if let Err(e) = ans.push(d, &d.scratch) {
                // R: scan.c:expected (tty skip is best-effort; preserve `e`)
                if d.ttyflag {
                    loop {
                        match d.scanchar(false, con) {
                            Ok(c) if c == nl || c == R_EOF => break,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                }
                return Err(e);
            }
            if ans.len() as i64 == maxitems {
                if d.ttyflag && bch != nl && bch != R_EOF {
                    loop {
                        let c = d.scanchar(false, con)?;
                        if c == nl || c == R_EOF {
                            break;
                        }
                    }
                }
                break;
            }
        }
        if flush && bch != nl && bch != R_EOF {
            let mut c;
            loop {
                c = d.scanchar(false, con)?;
                if c == nl || c == R_EOF {
                    break;
                }
            }
            bch = c;
        }
    }
    Ok(ans)
}

// R: scan.c:scanFrame
#[allow(clippy::too_many_arguments)]
fn scan_frame(
    d: &mut Local<'_>,
    con: &mut impl Getc,
    cols: &[Ty],
    maxitems: i64,
    maxlines: i64,
    flush: bool,
    fill: bool,
    lstrip: &[i32],
    blskip: bool,
    multiline: bool,
) -> Result<(Vec<ColData>, i64), IoErr> {
    let nc = cols.len();
    let mut ans: Vec<ColData> = cols.iter().map(|&t| ColData::new(t)).collect();
    let (mut n, mut linesread, mut colsread, mut ii) = (0i64, 0i64, 0usize, 0usize);
    let mut badline = 0i64;
    let mut bch: c_int = 1;
    let nl = b'\n' as c_int;
    let vec_strip = lstrip.len() == nc;
    let mut strip = lstrip[0] != 0;
    loop {
        if bch == R_EOF {
            break;
        } else if bch == nl {
            linesread += 1;
            if colsread != 0 {
                if fill {
                    for k in colsread..nc {
                        ans[k].push(d, b"")?;
                    }
                    n += 1;
                    ii = 0;
                    colsread = 0;
                } else if badline == 0 && !multiline {
                    badline = linesread;
                }
                if badline != 0 && !multiline {
                    return Err(format!("line {badline} did not have {nc} elements").into());
                }
            }
            if maxitems > 0 && n >= maxitems {
                break;
            }
            if maxlines > 0 && linesread == maxlines {
                break;
            }
        }
        if vec_strip {
            strip = lstrip[colsread] != 0;
        }
        bch = d.fill_buffer(cols[ii], strip, con)?;
        if colsread == 0 && d.scratch.is_empty() && ((blskip && bch == nl) || bch == R_EOF) {
            if d.ttyflag || bch == R_EOF {
                break;
            }
        } else {
            if let Err(e) = ans[ii].push(d, &d.scratch) {
                // R: scan.c:expected (tty skip is best-effort; preserve `e`)
                if d.ttyflag {
                    loop {
                        match d.scanchar(false, con) {
                            Ok(c) if c == nl || c == R_EOF => break,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                }
                return Err(e);
            }
            ii += 1;
            colsread += 1;
            // a row filled: the next
            if colsread == nc {
                n += 1;
                ii = 0;
                colsread = 0;
                if flush && bch != nl && bch != R_EOF {
                    let mut c;
                    loop {
                        c = d.scanchar(false, con)?;
                        if c == nl || c == R_EOF {
                            break;
                        }
                    }
                    bch = c;
                }
            }
        }
    }
    // done:
    if colsread != 0 {
        if !fill {
            d.warn(con, "number of items read is not a multiple of the number of columns")?;
        }
        // (an empty item: NA only if na.strings has "")
        for k in colsread..nc {
            ans[k].push(d, b"")?;
        }
        n += 1;
    }
    Ok((ans, n))
}

struct Params<'a> {
    nskip: i64,
    vec_ty: Ty,
    frame_cols: Option<&'a [Ty]>,
    nmax: i64,
    nlines: i64,
    flush: bool,
    fill: bool,
    lstrip: &'a [i32],
    blskip: bool,
    multiline: bool,
}

// R: scan.c:do_scan
fn scan_all(d: &mut Local<'_>, con: &mut impl Getc, p: &Params<'_>) -> Result<Read, IoErr> {
    for _ in 0..p.nskip {
        loop {
            let c = d.scanchar(false, con)?;
            if c == b'\n' as c_int || c == R_EOF {
                break;
            }
        }
    }
    d.save = 0;
    Ok(match p.frame_cols {
        None => Read::Vector(scan_vector(
            d,
            con,
            p.vec_ty,
            p.nmax,
            p.nlines,
            p.flush,
            p.lstrip.first().is_some_and(|&s| s != 0),
            p.blskip,
        )?),
        Some(cols) => {
            let (f, n) = scan_frame(d, con, cols, p.nmax, p.nlines, p.flush, p.fill, p.lstrip, p.blskip, p.multiline)?;
            Read::Frame(f, n)
        }
    })
}

/// `asXLength(x)`: -999 for what is not a length.
// R: coerce.c:asXLength
fn as_xlength(cx: &mut Cx, x: Root<'_>) -> RResult<i64> {
    let r = x.bind(cx);
    let atomic = robigo_rtbuiltins::util::is_vector_atomic(r) && r.len().unwrap_or(0) >= 1;
    if !atomic {
        return Ok(-999);
    }
    if let View::Int(v) = r.view() {
        let i = v.get(0);
        return Ok(if i == NA_INTEGER { -999 } else { i as i64 });
    }
    if !matches!(r.view(), View::Lgl(_) | View::Real(_) | View::Cplx(_) | View::Str(_)) {
        return Err(cx.error("robigo: scan()'s count of a raw vector is not implemented yet"));
    }
    let d = robigo_rtbuiltins::coerce::vector::as_real_warn(cx, x)?;
    Ok(if !d.is_finite() || d > (1u64 << 52) as f64 || d < 0.0 { -999 } else { d as i64 })
}

/// A string argument's first element translated to the native encoding
/// (`translateChar(STRING_ELT(x, 0))`), the vector's length checked by
/// the caller.
fn first_native(cx: &Cx, x: Ref<'_>) -> Option<Vec<u8>> {
    let v = x.as_vector::<Char<'_>>()?;
    let c = v.get(0);
    if c == cx.na_string() {
        return Some(b"NA".to_vec());
    }
    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale()).ok().map(|b| b.into_owned())
}

fn strings(x: Ref<'_>) -> Vec<Vec<u8>> {
    match x.as_vector::<Char<'_>>() {
        Some(v) => (0..v.len()).map(|i| v.get(i).bytes().to_vec()).collect(),
        None => Vec::new(),
    }
}

// R: scan.c:do_scan
pub fn do_scan(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "scan", 19, true)?;
    let nmax = as_xlength(cx, args.root(2))?;
    let nskip = as_xlength(cx, args.root(6))?;
    let nlines = as_xlength(cx, args.root(7))?;
    let lg = |cx: &Cx, i: usize| as_logical(cx, args.get(cx, i));
    let flush = lg(cx, 9);
    let fill = lg(cx, 10);
    let mut quiet = lg(cx, 12);
    let mut blskip = lg(cx, 13);
    let mut multiline = lg(cx, 14);
    let escapes = lg(cx, 16);
    let encoding = match args.get(cx, 17).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
        _ => return Err(cx.error("invalid 'encoding' argument")),
    };
    let is_latin1 = encoding == b"latin1";
    let is_utf8 = encoding == b"UTF-8";
    let skip_nul = lg(cx, 18);
    if quiet == NA_INTEGER {
        quiet = 0;
    }
    if blskip == NA_INTEGER {
        blskip = 1;
    }
    if multiline == NA_INTEGER {
        multiline = 1;
    }
    let nskip = nskip.max(0);
    let nlines = nlines.max(0);
    let nmax = nmax.max(0);
    let what = args.get(cx, 1);
    let stripwhite = args.get(cx, 11);
    if stripwhite.sexptype() != LGLSXP {
        return Err(cx.error("invalid 'strip.white' argument"));
    }
    let nstrip = stripwhite.len().unwrap_or(0);
    if nstrip != 1 && nstrip != what.len().unwrap_or(0) {
        return Err(cx.error("invalid 'strip.white' length"));
    }
    let lstrip: Vec<i32> = match stripwhite.view() {
        View::Lgl(v) => (0..v.len()).map(|i| v.get(i).0).collect(),
        _ => Vec::new(),
    };
    if args.get(cx, 8).sexptype() != STRSXP {
        return Err(cx.error("invalid 'na.strings' argument"));
    }
    let comstr = args.get(cx, 15);
    if comstr.sexptype() != STRSXP || comstr.len() != Some(1) {
        return Err(cx.error("invalid 'comment.char' argument"));
    }
    let sep = args.get(cx, 3);
    let sepchar: c_int = if matches!(sep.sexptype(), STRSXP | NILSXP) {
        if sep.len().unwrap_or(0) == 0 {
            0
        } else {
            let sc = first_native(cx, sep).unwrap_or_default();
            if strlen(&sc) > 1 {
                return Err(cx.error("invalid 'sep' value: must be one byte"));
            }
            sc.first().copied().unwrap_or(0) as c_int
        }
    } else {
        return Err(cx.error("invalid 'sep' argument"));
    };
    let dec = args.get(cx, 4);
    let decchar: u8 = if matches!(dec.sexptype(), STRSXP | NILSXP) {
        if dec.len().unwrap_or(0) == 0 {
            b'.'
        } else {
            let dc = first_native(cx, dec).unwrap_or_default();
            if strlen(&dc) != 1 {
                return Err(cx.error("invalid decimal separator: must be one byte"));
            }
            dc[0]
        }
    } else {
        return Err(cx.error("invalid decimal separator"));
    };
    let quotes = args.get(cx, 5);
    let quoteset = match quotes.sexptype() {
        STRSXP if quotes.len().unwrap_or(0) > 0 => {
            let q = first_native(cx, quotes).unwrap_or_default();
            q[..strlen(&q)].to_vec()
        }
        // (STRING_ELT of an empty vector: robigo reads it as "")
        STRSXP | NILSXP => Vec::new(),
        _ => return Err(cx.error("invalid quote symbol set")),
    };
    let p = first_native(cx, comstr).unwrap_or_default();
    let comchar = match strlen(&p) {
        0 => None,
        1 => Some(p[0] as c_int),
        _ => return Err(cx.error("invalid 'comment.char' argument")),
    };
    if escapes == NA_INTEGER {
        return Err(cx.error("invalid 'allowEscapes' argument"));
    }
    if skip_nul == NA_INTEGER {
        return Err(cx.error("invalid 'skipNul' argument"));
    }
    let not_yet = |cx: &mut Cx, t: u8| {
        let ty = robigo_rtbuiltins::util::type2char(t);
        robigo_rtbuiltins::util::not_yet(cx, Some(call), &format!("scan() of a '{ty}' 'what'"))
    };
    let (vec_ty, frame_cols) = match what.sexptype() {
        STRSXP => (Ty::Str, None),
        robigo_heap::types::REALSXP => (Ty::Real, None),
        robigo_heap::types::INTSXP => (Ty::Int, None),
        LGLSXP => (Ty::Lgl, None),
        robigo_heap::types::CPLXSXP => (Ty::Cplx, None),
        robigo_heap::types::RAWSXP => (Ty::Raw, None),
        VECSXP => {
            let v = what.as_vector::<Ref<'_>>().unwrap();
            if v.is_empty() {
                return Err(cx.error("empty 'what' specified"));
            }
            let mut cols = Vec::new();
            for i in 0..v.len() {
                let w = v.get(i);
                match w.sexptype() {
                    NILSXP => cols.push(Ty::Nil),
                    STRSXP => cols.push(Ty::Str),
                    robigo_heap::types::REALSXP => cols.push(Ty::Real),
                    robigo_heap::types::INTSXP => cols.push(Ty::Int),
                    LGLSXP => cols.push(Ty::Lgl),
                    robigo_heap::types::CPLXSXP => cols.push(Ty::Cplx),
                    robigo_heap::types::RAWSXP => cols.push(Ty::Raw),
                    t if robigo_rtbuiltins::attrib::is_vector(w) => return Err(not_yet(cx, t)),
                    _ => return Err(cx.error("invalid 'what' argument")),
                }
            }
            (Ty::Str, Some(cols))
        }
        _ => return Err(cx.error("invalid 'what' argument")),
    };
    let na_strings = strings(args.get(cx, 8));

    let ii = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    with_conn(cx, ii, |_| ())?;
    let wasopen = flags(cx, ii)?.isopen;
    if !wasopen {
        // UTF8out: a request; the mode "r" (kept, as strcpy keeps it)
        let id = with_conn(cx, ii, |c| {
            c.c.utf8out = 1;
            c.set_mode("r");
            c.id
        })?;
        // scan's context is set before the open: scan_cleanup closes the
        // connection when the open is left or refused
        // R: scan.c:do_scan
        match super::open(cx, ii) {
            Ok(true) => {}
            Ok(false) => {
                let e = cx.error("cannot open the connection");
                close_quiet(cx, ii, id);
                return Err(e);
            }
            Err(e) => {
                close_quiet(cx, ii, id);
                return Err(e);
            }
        }
        if !flags(cx, ii)?.canread {
            with_conn(cx, ii, close_conn)?;
            return Err(cx.error("cannot read from this connection"));
        }
    } else if !flags(cx, ii)?.canread {
        return Err(cx.error("cannot read from this connection"));
    }
    let ours = our_fgetc(cx);
    let utf8locale = cx.locale().utf8;
    let mut stop_sep = [false; 256];
    stop_sep[0] = true;
    stop_sep[b'\n' as usize] = true;
    stop_sep[b'\r' as usize] = true;
    if let Ok(b) = u8::try_from(sepchar) {
        stop_sep[b as usize] = true;
    }
    if let Some(cc) = comchar
        && let Ok(b) = u8::try_from(cc)
    {
        stop_sep[b as usize] = true;
    }
    if escapes != 0 {
        stop_sep[b'\\' as usize] = true;
    }
    for &q in &quoteset {
        stop_sep[q as usize] = true;
    }
    let mut stop_ws = [false; 256];
    stop_ws[0] = true;
    stop_ws[b' ' as usize] = true;
    stop_ws[b'\t' as usize] = true;
    stop_ws[b'\n' as usize] = true;
    stop_ws[b'\r' as usize] = true;
    if let Some(cc) = comchar
        && let Ok(b) = u8::try_from(cc)
    {
        stop_ws[b as usize] = true;
    }
    if escapes != 0 {
        stop_ws[b'\\' as usize] = true;
    }
    let mut d = Local {
        na_strings: &na_strings,
        sepchar,
        dec: decchar,
        ttyflag: ii == 0,
        quoteset,
        comchar,
        escapes: escapes != 0,
        save: 0,
        at_start: nskip == 0,
        embed_warn: false,
        skip_nul: skip_nul != 0,
        utf8locale,
        warnings: Vec::new(),
        scratch: Vec::with_capacity(64),
        stop_sep,
        stop_ws,
    };
    let p = Params {
        nskip,
        vec_ty,
        frame_cols: frame_cols.as_deref(),
        nmax,
        nlines,
        flush: flush != 0,
        fill: fill != 0,
        lstrip: &lstrip,
        blskip: blskip != 0,
        multiline: multiline != 0,
    };
    let (shared_read, id) = with_conn(cx, ii, |c| (c.needs_cx_read(), c.id))?;
    let r = if shared_read {
        scan_all(&mut d, &mut Shared::new(&mut *cx, ii, ours), &p)
    } else {
        with_conn(cx, ii, |c| scan_all(&mut d, &mut Direct { c, ours }, &p))?
    };
    // the warnings as they arose, then the error; a connection scan opened
    // is closed (scan_cleanup)
    // (scan_cleanup: an error from here on, a warning made one included,
    // closes a connection scan opened)
    let close_on_error = |cx: &mut Cx, e: robigo_rtcore::RError| -> robigo_rtcore::RError {
        if !wasopen {
            close_quiet(cx, ii, id);
        }
        e
    };
    // (a gzip stream's warning a handler made a jump: it left the read)
    if let Err(IoErr::R(e)) = r {
        return Err(close_on_error(cx, e));
    }
    for w in std::mem::take(&mut d.warnings) {
        if let Err(e) = cx.warning(w) {
            return Err(close_on_error(cx, e));
        }
    }
    let read = match r {
        Ok(v) => v,
        Err(IoErr::R(e)) => return Err(close_on_error(cx, e)),
        Err(IoErr::Msg(m)) => {
            let e = cx.error(&m);
            return Err(close_on_error(cx, e));
        }
        Err(IoErr::MsgBytes(m)) => {
            let e = cx.error_bytes(&m);
            return Err(close_on_error(cx, e));
        }
    };
    let utf8out = with_conn(cx, ii, |c| c.c.utf8out != 0)?;
    if quiet == 0 {
        let msg = match &read {
            Read::Vector(v) => format!("Read {} item{}\n", v.len(), if v.len() == 1 { "" } else { "s" }),
            &Read::Frame(_, n) => {
                format!("Read {n} record{}\n", if n == 1 { "" } else { "s" })
            }
        };
        cx.reprintf(msg.as_bytes());
    }
    // an unscanchar-ed character goes back on a connection left open
    // (not on the console stdin(), where GNU R's ttyflag has con == NULL)
    if d.save != 0 && wasopen && ii != 0 {
        let line = [d.save as u8];
        let r = with_conn(cx, ii, |c| c.push_back_line(&line, false))?;
        r.map_err(|m| cx.error(&m))?;
    }
    if !wasopen {
        with_conn(cx, ii, close_conn)?;
    }
    if skip_nul == 0 && d.embed_warn {
        cx.warning("embedded nul(s) found in input")?;
    }
    // insertString's mark
    let enc = if utf8out || is_utf8 {
        Encoding::Utf8
    } else if is_latin1 {
        Encoding::Latin1
    } else {
        Encoding::Native
    };
    match &read {
        Read::Vector(ColData::Str(items)) => fill_strvec(cx, out, items, enc),
        Read::Vector(col) => cx.build(out, |cx| colvec(cx, col)),
        Read::Frame(cols, _) => cx.scope(|cx, s| {
            let mut built = Vec::with_capacity(cols.len());
            for c in cols {
                let r = s.capture(cx, |cx, o| match c {
                    ColData::Str(items) => fill_strvec(cx, o, items, enc),
                    _ => cx.build(o, |cx| colvec(cx, c)),
                })?;
                built.push(r);
            }
            cx.build(out, |cx| {
                let mut l = cx.alloc_vector::<Ref<'_>>(built.len())?;
                for (i, r) in built.iter().enumerate() {
                    l.set(i, r.bind(cx));
                }
                // setAttrib(ans, R_NamesSymbol, getAttrib(what, R_NamesSymbol))
                if let Some(nm) = robigo_rtbuiltins::attrib::names(args.get(cx, 1)) {
                    let mut a = robigo_rtbuiltins::attrib::Attrs::new();
                    a.install(robigo_rtbuiltins::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: nm });
                    a.apply(cx, &mut l)?;
                }
                Ok(l.finish().into())
            })
        }),
    }
}

/// Fill a character vector of `items` (`len == u32::MAX`: NA), marked `enc`,
/// via `cx.fill_strings` so GC pauses resume in place instead of restarting.
fn fill_strvec(cx: &mut Cx, out: Out<'_>, col: &StrCol, enc: Encoding) -> RResult<()> {
    cx.fill_strings(out, col.spans.len(), |cx, fill| {
        let mut last_slice: &[u8] = &[];
        let mut last_char: Option<Char<'_>> = None;
        for i in fill.start()..col.spans.len() {
            let (start, len) = col.spans[i];
            let res = if len == u32::MAX {
                Ok(cx.na_string())
            } else {
                let s = &col.data[start..start + len as usize];
                if let Some(prev) = last_char
                    && s == last_slice
                {
                    Ok(prev)
                } else {
                    match cx.mk_char(s, enc) {
                        Ok(c) => {
                            last_slice = s;
                            last_char = Some(c);
                            Ok(c)
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            if fill.put(i, res)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })
}

fn colvec<'g>(cx: &'g Cx, col: &ColData) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    match col {
        ColData::Str(_) => unreachable!("handled by fill_strvec"),
        ColData::Real(v) => Ok(cx.alloc_copy(v)?.finish().into()),
        ColData::Int(v) => Ok(cx.alloc_copy(v)?.finish().into()),
        ColData::Lgl(v) => Ok(cx.alloc_copy(v)?.finish().into()),
        ColData::Cplx(v) => Ok(cx.alloc_copy(v)?.finish().into()),
        ColData::Raw(v) => Ok(cx.alloc_copy(v)?.finish().into()),
        ColData::Nil => Ok(cx.nil()),
    }
}
