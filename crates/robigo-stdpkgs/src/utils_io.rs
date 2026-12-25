use crate::host::{ConnHandle, StdPkgsHost, host};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, Out, RResult, Rcomplex, Ref, Root, View};
use robigo_text::num::{
    encode_complex, encode_integer, encode_logical, encode_raw, encode_real0, format_complex, format_integer,
    format_logical, format_real,
};
use robigo_text::string::{Justify, encode_string, format_string};
use std::cell::RefCell;

#[derive(Default)]
struct UtilsConsoleState {
    buf: Vec<u8>,
    pos: usize,
    prompt: Vec<u8>,
}

#[derive(Default)]
struct UtilsState {
    console: RefCell<UtilsConsoleState>,
}
robigo_rtcore::impl_rebuilt_ext!(UtilsState);

#[cold]
fn ensure_utils_state(cx: &mut Cx) -> &UtilsState {
    if cx.ext::<UtilsState>().is_none() {
        cx.set_ext(UtilsState::default());
    }
    cx.ext::<UtilsState>().unwrap()
}

fn translate_str_elt(cx: &mut Cx, x: Root<'_>, idx: usize) -> RResult<Vec<u8>> {
    if let Some(sv) = x.bind(cx).as_vector::<Char<'_>>() {
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(idx)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| cx.error(&e.to_string()))
    } else {
        cx.scope(|cx, s| {
            let ch_r = s.capture(cx, |cx, o| cx.altstring_elt_root(x, idx, o))?;
            let c = ch_r.bind(cx).as_char().expect("ALTSTRING Elt must return CHARSXP");
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|e| cx.error(&e.to_string()))
        })
    }
}

// ---- io.c helpers (menu, countfields, readtablehead, typeconvert, writetable) ----

const R_EOF: i32 = -1;
const NO_COMCHAR: i32 = 100_000;
const CONSOLE_BUFFER_SIZE: usize = 4096;

#[inline]
fn r_space(c: i32, is_latin1_locale: bool) -> bool {
    c == b' ' as i32 || c == b'\t' as i32 || c == b'\n' as i32 || c == b'\r' as i32 || (is_latin1_locale && c == 0xa0)
}

fn console_getchar(cx: &mut Cx) -> RResult<i32> {
    let prompt = {
        let st = ensure_utils_state(cx);
        let mut c = st.console.borrow_mut();
        if c.pos < c.buf.len() {
            let b = c.buf[c.pos];
            c.pos += 1;
            return Ok(i32::from(b));
        }
        c.prompt.clone()
    };
    let prompt_bytes = if robigo_rtbuiltins::sysutils::interactive(cx) { &prompt[..] } else { b"" };
    let Some(line) = host(cx).read_console_bytes(cx, prompt_bytes, CONSOLE_BUFFER_SIZE)? else {
        return Ok(R_EOF);
    };
    if line.is_empty() {
        return Ok(R_EOF);
    }
    let first = i32::from(line[0]);
    let st = ensure_utils_state(cx);
    let mut c = st.console.borrow_mut();
    c.buf = line;
    c.pos = 1;
    Ok(first)
}

#[derive(Clone, Copy)]
struct ScanFlags {
    ttyflag: bool,
    wasopen: bool,
    skip_nul: bool,
    /// When `true`, reads normalized `Rconn_fgetc` bytes in 16 KiB chunks via
    /// [`ScanData::fill_buf`]. Only safe for readers that consume the
    /// connection to EOF (such as `count.fields`); callers that stop after
    /// `nlines` (such as `readTableHead`) must pass `false`.
    buffered: bool,
}

struct ScanData {
    h: &'static dyn StdPkgsHost,
    sepchar: i32,
    quoteset: Vec<u8>,
    comchar: i32,
    ttyflag: bool,
    con: ConnHandle,
    wasopen: bool,
    save: i32,
    skip_nul: bool,
    buffered: bool,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
}

impl ScanData {
    fn new(
        h: &'static dyn StdPkgsHost,
        sepchar: i32,
        quoteset: Vec<u8>,
        comchar: i32,
        con: ConnHandle,
        flags: ScanFlags,
    ) -> Self {
        Self {
            h,
            sepchar,
            quoteset,
            comchar,
            ttyflag: flags.ttyflag,
            con,
            wasopen: flags.wasopen,
            save: 0,
            skip_nul: flags.skip_nul,
            buffered: flags.buffered,
            buf: Vec::new(),
            pos: 0,
            len: 0,
            eof: false,
        }
    }

    /// Refill the local 16 KiB read-ahead buffer via `conn_read_fgetc`.
    ///
    /// # Invariant
    /// Only valid when `self.buffered` is `true` for EOF-consuming readers
    /// (e.g. `count.fields`): buffered tail bytes are not pushed back into the
    /// connection on early exit, so `readTableHead` must never call this.
    #[inline]
    fn fill_buf(&mut self, cx: &mut Cx) -> RResult<bool> {
        debug_assert!(self.buffered, "fill_buf requires EOF-consuming buffered mode");
        if self.eof {
            return Ok(false);
        }
        if self.buf.is_empty() {
            self.buf.resize(16384, 0);
        }
        let n = self.h.conn_read_fgetc(cx, self.con, &mut self.buf)?;
        self.pos = 0;
        self.len = n;
        if n == 0 {
            self.eof = true;
            return Ok(false);
        }
        Ok(true)
    }

    #[inline]
    fn scanchar_raw(&mut self, cx: &mut Cx) -> RResult<i32> {
        if self.buffered {
            loop {
                if self.pos < self.len {
                    let b = self.buf[self.pos];
                    self.pos += 1;
                    if b == 0 && self.skip_nul {
                        continue;
                    }
                    return Ok(i32::from(b));
                }
                if !self.fill_buf(cx)? {
                    return Ok(R_EOF);
                }
            }
        }
        let mut c = if self.ttyflag { console_getchar(cx)? } else { self.h.conn_fgetc(cx, self.con)? };
        if c == 0 && self.skip_nul {
            while c == 0 {
                c = if self.ttyflag { console_getchar(cx)? } else { self.h.conn_fgetc(cx, self.con)? };
            }
        }
        Ok(c)
    }

    fn unscanchar(&mut self, c: i32) {
        self.save = c;
    }

    fn scanchar(&mut self, cx: &mut Cx, in_quote: bool) -> RResult<i32> {
        let mut next = if self.save != 0 {
            let s = self.save;
            self.save = 0;
            s
        } else {
            self.scanchar_raw(cx)?
        };
        if next == self.comchar && !in_quote {
            loop {
                next = self.scanchar_raw(cx)?;
                if next == b'\n' as i32 || next == R_EOF {
                    break;
                }
            }
        }
        Ok(next)
    }

    fn in_quoteset(&self, c: i32) -> bool {
        (0..=255).contains(&c) && self.quoteset.contains(&(c as u8))
    }
}

fn set_conn_mode(cx: &mut Cx, con: ConnHandle, mode: &[u8]) {
    host(cx).conn_set_mode(cx, con, mode);
}

// R: io.c:menu
#[cold]
pub fn menu(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let choices_r = args[0].bind(cx);
    let Some(sv) = choices_r.as_vector::<Char<'_>>() else {
        return Err(cx.error("invalid 'choices' argument"));
    };
    let nchoices = sv.len();
    {
        let st = ensure_utils_state(cx);
        st.console.borrow_mut().prompt = b"Selection: ".to_vec();
    }
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let c = console_getchar(cx)?;
        if c == b'\n' as i32 || c == R_EOF {
            break;
        }
        if buf.len() < 8190 {
            buf.push(c as u8);
        }
    }
    ensure_utils_state(cx).console.borrow_mut().prompt.clear();

    let trimmed = buf.iter().position(|&b| !r_space(i32::from(b), false)).map(|i| &buf[i..]).unwrap_or(&[]);
    let mut first = (nchoices + 1) as f64;
    if trimmed.first().is_some_and(u8::is_ascii_digit) {
        let (val, _, _) = robigo_text::strtod::r_strtod5_checked(&buf, b'.', true, 0);
        first = val;
    } else {
        for j in 0..nchoices {
            if translate_str_elt(cx, args[0], j)? == buf {
                first = (j + 1) as f64;
                break;
            }
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&[first as i32])?.finish().into()))
}

// R: io.c:countfields
#[cold]
pub fn countfields(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let file_arg = args[0];
    let sep_arg = args[1];
    let quotes_arg = args[2];
    let mut nskip = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[3])?;
    let mut blskip = robigo_rtbuiltins::util::as_logical(cx, args[4].bind(cx));
    let comstr_arg = args[5];

    let comchar = {
        let len = match comstr_arg.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) => sv.len(),
            None => return Err(cx.error("invalid 'comment.char' argument")),
        };
        if len != 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        }
        let b = translate_str_elt(cx, comstr_arg, 0)?;
        if b.len() > 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        } else if b.len() == 1 {
            i32::from(b[0])
        } else {
            NO_COMCHAR
        }
    };
    if nskip < 0 || nskip == robigo_heap::NA_INTEGER {
        nskip = 0;
    }
    if blskip == robigo_heap::NA_LOGICAL {
        blskip = 1;
    }
    let sepchar = {
        let ty = sep_arg.bind(cx).sexptype();
        if ty == NILSXP {
            0
        } else if let Some(sv) = sep_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() {
                0
            } else {
                let b = translate_str_elt(cx, sep_arg, 0)?;
                b.first().map_or(0, |&c| i32::from(c))
            }
        } else {
            return Err(cx.error("invalid 'sep' argument"));
        }
    };
    let quoteset = {
        let ty = quotes_arg.bind(cx).sexptype();
        if ty == NILSXP {
            Vec::new()
        } else if let Some(sv) = quotes_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() { Vec::new() } else { translate_str_elt(cx, quotes_arg, 0)? }
        } else {
            return Err(cx.error("invalid quote symbol set"));
        }
    };

    let h = host(cx);
    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = h.conn_get(cx, con_idx)?;
    let wasopen = h.conn_info(cx, con).is_open;
    let ttyflag = con_idx == 0;
    let mut data = ScanData::new(
        h,
        sepchar,
        quoteset,
        comchar,
        con,
        ScanFlags { ttyflag, wasopen, skip_nul: false, buffered: !ttyflag },
    );

    if !ttyflag {
        if !wasopen {
            set_conn_mode(cx, con, b"r");
            if !host(cx).conn_open(cx, con)? {
                return Err(cx.error("cannot open the connection"));
            }
            if !host(cx).conn_info(cx, con).can_read {
                let _ = host(cx).conn_close(cx, con);
                return Err(cx.error("cannot read from this connection"));
            }
        } else {
            if !host(cx).conn_info(cx, con).can_read {
                return Err(cx.error("cannot read from this connection"));
            }
        }
        for _ in 0..nskip {
            loop {
                let c = data.scanchar(cx, false)?;
                if c == b'\n' as i32 || c == R_EOF {
                    break;
                }
            }
        }
    }

    let is_latin1 = false;
    let mut ans: Vec<i32> = Vec::with_capacity(64);
    let mut nfields: i32 = 0;
    let mut inquote: i32 = 0;
    let mut quote: i32 = 0;

    if data.buffered && data.sepchar != 0 && data.comchar != b'\n' as i32 {
        let mut state = SepFastState::new(data.sepchar as u8, &data.quoteset, data.comchar, blskip);
        loop {
            if data.pos >= data.len && !data.fill_buf(cx)? {
                state.finish(&mut ans);
                break;
            }
            let slice = &data.buf[data.pos..data.len];
            state.feed(slice, &mut ans);
            data.pos = data.len;
        }
    } else {
        loop {
            let c = data.scanchar(cx, inquote > 0)?;
            if c == R_EOF {
                if nfields != 0 {
                    ans.push(nfields);
                }
                break;
            } else if c == b'\n' as i32 {
                if inquote != 0 {
                    ans.push(robigo_heap::NA_INTEGER);
                } else if nfields != 0 || blskip == 0 {
                    ans.push(nfields);
                    nfields = 0;
                    inquote = 0;
                }
            } else if data.sepchar != 0 {
                if nfields == 0 {
                    nfields += 1;
                }
                if inquote != 0 && c == quote {
                    inquote = 0;
                } else if data.in_quoteset(c) {
                    inquote = (ans.len() as i32) + 1;
                    quote = c;
                }
                if c == data.sepchar && inquote == 0 {
                    nfields += 1;
                }
            } else if !r_space(c, is_latin1) {
                if data.in_quoteset(c) {
                    quote = c;
                    inquote = (ans.len() as i32) + 1;
                    loop {
                        let c2 = data.scanchar(cx, inquote > 0)?;
                        if c2 == quote {
                            break;
                        }
                        if c2 == R_EOF {
                            if !data.wasopen {
                                let _ = host(cx).conn_close(cx, data.con);
                            }
                            return Err(cx.error(&format!("quoted string on line {inquote} terminated by EOF")));
                        } else if c2 == b'\n' as i32 {
                            ans.push(robigo_heap::NA_INTEGER);
                        }
                    }
                    inquote = 0;
                } else {
                    let mut c2;
                    loop {
                        c2 = data.scanchar(cx, false)?;
                        if r_space(c2, is_latin1) || c2 == R_EOF {
                            break;
                        }
                    }
                    if c2 == R_EOF {
                        c2 = b'\n' as i32;
                    }
                    data.unscanchar(c2);
                }
                nfields += 1;
            }
        }
    }

    if data.save != 0 && !data.ttyflag && data.wasopen {
        let b = [data.save as u8];
        host(cx).conn_push_back(cx, data.con, false, &b)?;
    }
    if !data.wasopen {
        host(cx).conn_close(cx, data.con)?;
    }
    if ans.is_empty() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

// R: io.c:readtablehead
#[cold]
pub fn readtablehead(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let file_arg = args[0];
    let nlines_i = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[1])?;
    let comstr_arg = args[2];
    let mut blskip = robigo_rtbuiltins::util::as_logical(cx, args[3].bind(cx));
    let quotes_arg = args[4];
    let sep_arg = args[5];
    let skip_nul = robigo_rtbuiltins::util::as_logical(cx, args[6].bind(cx));

    if nlines_i <= 0 || nlines_i == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nlines' argument"));
    }
    let nlines = nlines_i as usize;
    if blskip == robigo_heap::NA_LOGICAL {
        blskip = 1;
    }
    let quoteset = {
        let ty = quotes_arg.bind(cx).sexptype();
        if ty == NILSXP {
            Vec::new()
        } else if let Some(sv) = quotes_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() { Vec::new() } else { translate_str_elt(cx, quotes_arg, 0)? }
        } else {
            return Err(cx.error("invalid quote symbol set"));
        }
    };
    let comchar = {
        let len = match comstr_arg.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) => sv.len(),
            None => return Err(cx.error("invalid 'comment.char' argument")),
        };
        if len != 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        }
        let b = translate_str_elt(cx, comstr_arg, 0)?;
        if b.len() > 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        } else if b.len() == 1 {
            i32::from(b[0] as i8)
        } else {
            NO_COMCHAR
        }
    };
    let sepchar = {
        let ty = sep_arg.bind(cx).sexptype();
        if ty == NILSXP {
            0
        } else if let Some(sv) = sep_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() {
                0
            } else {
                let b = translate_str_elt(cx, sep_arg, 0)?;
                b.first().map_or(0, |&c| i32::from(c))
            }
        } else {
            return Err(cx.error("invalid 'sep' argument"));
        }
    };
    if skip_nul == robigo_heap::NA_LOGICAL {
        return Err(cx.error("invalid 'skipNul' argument"));
    }

    let h = host(cx);
    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = h.conn_get(cx, con_idx)?;
    let wasopen = h.conn_info(cx, con).is_open;
    let ttyflag = con_idx == 0;
    // `readTableHead` reads only `nlines` lines (often from an already-open
    // connection), so it must never buffer ahead past `nlines`.
    let mut data = ScanData::new(
        h,
        sepchar,
        quoteset,
        comchar,
        con,
        ScanFlags { ttyflag, wasopen, skip_nul: skip_nul != 0, buffered: false },
    );

    if !wasopen {
        set_conn_mode(cx, con, b"r");
        if !host(cx).conn_open(cx, con)? {
            return Err(cx.error("cannot open the connection"));
        }
    } else {
        let ci = host(cx).conn_info(cx, con);
        let nonblocking_seek = ci.can_seek && !ci.blocking;
        if nonblocking_seek {
            let pos = host(cx).conn_seek(cx, con, -1.0, 1, 1)?;
            let _ = host(cx).conn_seek(cx, con, pos, 1, 1)?;
        }
    }

    let is_latin1 = false;
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(nlines);
    let mut quote: i32 = 0;
    let mut incomplete = false;
    let mut buf: Vec<u8> = Vec::with_capacity(1000);

    while lines.len() < nlines {
        buf.clear();
        let mut empty = true;
        let mut skip = false;
        let mut firstnonwhite = true;
        if data.ttyflag {
            ensure_utils_state(cx).console.borrow_mut().prompt = format!("{}: ", lines.len()).into_bytes();
        }
        let mut last_c;
        loop {
            let c = data.scanchar(cx, true)?;
            last_c = c;
            if c == R_EOF {
                break;
            }
            if quote != 0 {
                if data.sepchar == 0 && c == b'\\' as i32 {
                    buf.push(c as u8);
                    let c2 = data.scanchar(cx, true)?;
                    if c2 == R_EOF {
                        if !data.wasopen {
                            let _ = host(cx).conn_close(cx, data.con);
                        }
                        return Err(cx.error("\\ followed by EOF"));
                    }
                    buf.push(c2 as u8);
                    continue;
                } else if c == quote {
                    if data.sepchar == 0 {
                        quote = 0;
                    } else {
                        let c2 = data.scanchar(cx, true)?;
                        if c2 == quote {
                            buf.push(c as u8);
                        } else {
                            data.unscanchar(c2);
                            quote = 0;
                        }
                    }
                }
            } else if !skip && (firstnonwhite || data.sepchar != 0) && data.in_quoteset(c) {
                quote = c;
            } else if !skip && data.sepchar == 0 && r_space(c, is_latin1) {
                firstnonwhite = true;
            } else if c != b' ' as i32 && c != b'\t' as i32 {
                firstnonwhite = false;
            }

            if empty && !skip && c != b'\n' as i32 && c != data.comchar {
                empty = false;
            }
            if quote == 0 && !skip && c == data.comchar {
                skip = true;
            }
            if quote != 0 || c != b'\n' as i32 {
                buf.push(c as u8);
            } else {
                break;
            }
        }
        if data.ttyflag && empty {
            incomplete = !buf.is_empty();
            break;
        }
        if !empty || (last_c != R_EOF && blskip == 0) {
            let nul_pos = buf.iter().position(|&b| b == 0);
            let slice = match nul_pos {
                Some(p) => &buf[..p],
                None => &buf[..],
            };
            lines.push(slice.to_vec());
            if nul_pos.is_some() {
                cx.warning(&format!("line {} appears to contain embedded nulls", lines.len()))?;
            }
        }
        if last_c == R_EOF {
            incomplete = !buf.is_empty();
            break;
        }
    }

    if !data.wasopen {
        host(cx).conn_close(cx, data.con)?;
    }
    if incomplete {
        let ci = host(cx).conn_info(cx, data.con);
        if ci.text && ci.blocking {
            cx.warning(&format!("incomplete final line found by readTableHeader on '{}'", ci.description))?;
        } else {
            return Err(cx.error(&format!("incomplete final line found by readTableHeader on '{}'", ci.description)));
        }
    }

    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(lines.len())?;
        for (i, line) in lines.iter().enumerate() {
            v.set(i, cx.mk_char(line, Encoding::Native)?);
        }
        Ok(v.finish().into())
    })
}

// ---- typeconvert (io.c:typeconvert) --------------------------------------

fn is_na_string(s: &[u8], na_strings: &[Vec<u8>]) -> bool {
    na_strings.iter().any(|na| na.as_slice() == s)
}

fn strtoi_base10(s: &[u8]) -> i32 {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    if i >= s.len() {
        return robigo_heap::NA_INTEGER;
    }
    let neg = if s[i] == b'-' {
        i += 1;
        true
    } else if s[i] == b'+' {
        i += 1;
        false
    } else {
        false
    };
    if i >= s.len() || !s[i].is_ascii_digit() {
        return robigo_heap::NA_INTEGER;
    }
    let mut acc: i64 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        acc = acc.saturating_mul(10).saturating_add(i64::from(s[i] - b'0'));
        if acc > i64::from(i32::MAX) + 1 {
            return robigo_heap::NA_INTEGER;
        }
        i += 1;
    }
    if i != s.len() {
        return robigo_heap::NA_INTEGER;
    }
    let val = if neg { -acc } else { acc };
    // Note: i32::MIN is NA_INTEGER in R.
    if val > i64::from(i32::MAX) || val <= i64::from(i32::MIN) { robigo_heap::NA_INTEGER } else { val as i32 }
}

fn strtoc_bytes(
    s: &[u8],
    dec: u8,
    na: bool,
    exact: i32,
    loc: robigo_text::Locale,
    mut warnings: Option<&mut Vec<Vec<u8>>>,
) -> Result<(Rcomplex, usize), Vec<u8>> {
    let (x, c1, w1) = robigo_text::strtod::r_strtod5_checked(s, dec, na, exact);
    if w1 && let Some(ws) = warnings.as_deref_mut() {
        ws.push(s.to_vec());
    }
    let rest1 = &s[c1..];
    if robigo_text::strtod::is_blank_string(rest1, loc)? {
        return Ok((Rcomplex { r: x, i: 0.0 }, s.len()));
    }
    if rest1.first() == Some(&b'i') {
        if c1 == 0 {
            return Ok((Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL }, c1));
        }
        return Ok((Rcomplex { r: 0.0, i: x }, c1 + 1));
    }
    let (y, c2, w2) = robigo_text::strtod::r_strtod5_checked(rest1, dec, na, exact);
    if w2 && let Some(ws) = warnings {
        ws.push(rest1.to_vec());
    }
    let rest2 = &rest1[c2..];
    if rest2.first() == Some(&b'i') {
        Ok((Rcomplex { r: x, i: y }, c1 + c2 + 1))
    } else {
        Ok((Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL }, 0))
    }
}

fn emit_accuracy_loss_warning(cx: &mut Cx, raw: &[u8]) -> RResult<()> {
    let mut msg = Vec::with_capacity(45 + raw.len());
    msg.extend_from_slice(b"accuracy loss in conversion from \"");
    msg.extend_from_slice(raw);
    msg.extend_from_slice(b"\" to numeric");
    cx.warning_bytes(&msg)
}

struct TypeCvtInfo {
    is_logical: bool,
    is_integer: bool,
    is_real: bool,
    is_complex: bool,
}

fn ruleout_types(
    s: &[u8],
    info: &mut TypeCvtInfo,
    dec: u8,
    exact: bool,
    loc: robigo_text::Locale,
) -> Result<(), Vec<u8>> {
    if info.is_logical {
        if s == b"F" || s == b"T" || s == b"FALSE" || s == b"TRUE" {
            info.is_integer = false;
            info.is_real = false;
            info.is_complex = false;
            return Ok(());
        }
        info.is_logical = false;
    }
    if info.is_integer && strtoi_base10(s) == robigo_heap::NA_INTEGER {
        info.is_integer = false;
    }
    if info.is_real {
        let (_, consumed, _) = robigo_text::strtod::r_strtod5_checked(s, dec, true, exact as i32);
        if !robigo_text::strtod::is_blank_string(&s[consumed..], loc)? {
            info.is_real = false;
        }
    }
    if info.is_complex {
        let (_, consumed) = strtoc_bytes(s, dec, true, exact as i32, loc, None)?;
        if !robigo_text::strtod::is_blank_string(&s[consumed..], loc)? {
            info.is_complex = false;
        }
    }
    Ok(())
}

// R: io.c:typeconvert
#[cold]
pub fn typeconvert(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let cvec = args[0];
    if cvec.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("the first argument must be of mode character"));
    }
    let na_strings: Vec<Vec<u8>> = {
        let r = args[1].bind(cx);
        let Some(sv) = r.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'na.strings' argument"));
        };
        (0..sv.len()).map(|i| sv.get(i).bytes().to_vec()).collect()
    };
    let as_is = {
        let v = robigo_rtbuiltins::util::as_logical(cx, args[2].bind(cx));
        v != 0 && v != robigo_heap::NA_LOGICAL
    };
    let dec: u8 = {
        let is_nonempty_str = args[3].bind(cx).as_vector::<Char<'_>>().is_some_and(|sv| !sv.is_empty());
        if is_nonempty_str {
            let b = translate_str_elt(cx, args[3], 0)?;
            b.first().copied().unwrap_or(0)
        } else {
            b'.'
        }
    };
    let (i_exact, exact) = {
        let r = args[4].bind(cx);
        if let Some(sv) = r.as_vector::<Char<'_>>()
            && !sv.is_empty()
        {
            let b = sv.get(0).bytes();
            if b == b"allow.loss" {
                (0i32, false)
            } else if b == b"warn.loss" {
                (robigo_heap::NA_INTEGER, false)
            } else if b == b"no.loss" {
                (1i32, true)
            } else {
                let s = String::from_utf8_lossy(b);
                return Err(cx.error(&format!("invalid 'numerals' string: \"{s}\"")));
            }
        } else {
            (0i32, false)
        }
    };
    let try_logical = {
        let v = robigo_rtbuiltins::util::as_logical(cx, args[5].bind(cx));
        v != 0 && v != robigo_heap::NA_LOGICAL
    };

    let mut info = TypeCvtInfo { is_logical: try_logical, is_integer: true, is_real: true, is_complex: true };

    cx.scope(|cx, s| {
        let dims = match robigo_rtbuiltins::attrib::get_value(cvec.bind(cx), b"dim") {
            Some(d) => s.root(cx, d),
            None => s.root(cx, cx.nil()),
        };
        let is_arr = dims.bind(cx).sexptype() != NILSXP && dims.bind(cx).len().unwrap_or(0) > 0;
        let names_attr_key = if is_arr { b"dimnames".as_slice() } else { b"names".as_slice() };
        let names = match robigo_rtbuiltins::attrib::get_value(cvec.bind(cx), names_attr_key) {
            Some(n) => s.root(cx, n),
            None => s.root(cx, cx.nil()),
        };

        let len = cvec.bind(cx).as_vector::<Char<'_>>().unwrap().len();
        let na_sexp = cx.na_string().as_ref().sexp();
        let loc = if cx.locale().utf8 { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C };

        // Screen on first non-NA entry.
        let screen_err: Result<(), Vec<u8>> = (|| {
            let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
            for i in 0..len {
                let c = sv.get(i);
                let b = c.bytes();
                if c.as_ref().sexp() != na_sexp
                    && !b.is_empty()
                    && !is_na_string(b, &na_strings)
                    && !robigo_text::strtod::is_blank_string(b, loc)?
                {
                    ruleout_types(b, &mut info, dec, exact, loc)?;
                    break;
                }
            }
            Ok(())
        })();
        if let Err(m) = screen_err {
            return Err(cx.error_bytes(&m));
        }

        let mut result: Option<Root<'_>> = None;

        if info.is_logical {
            let mut v = Vec::with_capacity(len);
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(Lgl(robigo_heap::NA_LOGICAL));
                    } else if b == b"F" || b == b"FALSE" {
                        v.push(Lgl(0));
                    } else if b == b"T" || b == b"TRUE" {
                        v.push(Lgl(1));
                    } else {
                        info.is_logical = false;
                        ruleout_types(b, &mut info, dec, exact, loc)?;
                        break;
                    }
                }
                Ok(())
            })();
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_logical {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_integer {
            let mut v = Vec::with_capacity(len);
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(robigo_heap::NA_INTEGER);
                    } else {
                        let parsed = strtoi_base10(b);
                        if parsed == robigo_heap::NA_INTEGER {
                            info.is_integer = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        v.push(parsed);
                    }
                }
                Ok(())
            })();
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_integer {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_real {
            let mut v = Vec::with_capacity(len);
            let mut warnings: Vec<Vec<u8>> = Vec::new();
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                let mut last: Option<(_, f64)> = None;
                for i in 0..len {
                    let c = sv.get(i);
                    let c_sexp = c.as_ref().sexp();
                    // Pointer equality is byte equality: CHARSXP bytes never
                    // change and stay pinned for `'g`, so the cached value is
                    // exactly what a re-parse would yield. `warn_loss` and
                    // NA/blank elements stay uncached so their warnings and
                    // classification are still recomputed per occurrence.
                    if let Some((_, val)) = last.filter(|(s, _)| *s == c_sexp) {
                        v.push(val);
                        continue;
                    }
                    let b = c.bytes();
                    if c_sexp == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(robigo_heap::NA_REAL);
                    } else {
                        let (val, consumed, warn_loss) = robigo_text::strtod::r_strtod5_checked(b, dec, false, i_exact);
                        if warn_loss {
                            warnings.push(b.to_vec());
                        }
                        if consumed < b.len() && !robigo_text::strtod::is_blank_string(&b[consumed..], loc)? {
                            info.is_real = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        if !warn_loss {
                            last = Some((c_sexp, val));
                        }
                        v.push(val);
                    }
                }
                Ok(())
            })();
            for w in &warnings {
                emit_accuracy_loss_warning(cx, w)?;
            }
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_real {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_complex {
            let mut v = Vec::with_capacity(len);
            let mut warnings: Vec<Vec<u8>> = Vec::new();
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL });
                    } else {
                        let (z, consumed) = strtoc_bytes(b, dec, false, i_exact, loc, Some(&mut warnings))?;
                        if consumed < b.len() && !robigo_text::strtod::is_blank_string(&b[consumed..], loc)? {
                            info.is_complex = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        v.push(z);
                    }
                }
                Ok(())
            })();
            for w in &warnings {
                emit_accuracy_loss_warning(cx, w)?;
            }
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_complex {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        let rval = match result {
            Some(r) => r,
            None if as_is => {
                let dup = s.capture(cx, |cx, o| cx.duplicate(cvec, o))?;
                let na_root = s.root(cx, cx.na_string().as_ref());
                for i in 0..len {
                    let is_na = {
                        let sv = dup.bind(cx).as_vector::<Char<'_>>().unwrap();
                        is_na_string(sv.get(i).bytes(), &na_strings)
                    };
                    if is_na {
                        cx.owned_list(dup)?.set(i, na_root);
                    }
                }
                dup
            }
            None => {
                // Build a factor with sorted unique non-NA levels.
                let dup = s.capture(cx, |cx, o| robigo_rtbuiltins::unique::duplicated(cx, cvec, false, o))?;
                let mut lev_indices: Vec<usize> = Vec::new();
                {
                    let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let dv = dup.bind(cx).as_vector::<Lgl>().unwrap();
                    for i in 0..len {
                        let c = sv.get(i);
                        if c.as_ref().sexp() == na_sexp {
                            continue;
                        }
                        if dv.get(i).0 == 0 && !is_na_string(c.bytes(), &na_strings) {
                            lev_indices.push(i);
                        }
                    }
                }
                let levs = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                        let mut lv = cx.alloc_vector::<Char<'_>>(lev_indices.len())?;
                        for (j, &idx) in lev_indices.iter().enumerate() {
                            lv.set(j, sv.get(idx));
                        }
                        Ok(lv.finish().into())
                    })
                })?;
                host(cx).sort_vector_in_place(cx, levs, false)?;
                let nil = s.root(cx, cx.nil());
                let nm_root = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[robigo_heap::NA_INTEGER])?.finish().into()))
                })?;
                let match_args = s.args(cx, &[cvec.bind(cx), levs.bind(cx), nm_root.bind(cx), nil.bind(cx)], None);
                let codes = s.capture(cx, |cx, o| robigo_rtbuiltins::unique::do_match(cx, nil, match_args, env, o))?;
                let fac_str = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"factor", Encoding::Native)))?;
                robigo_rtbuiltins::attrib::set_attrib(cx, codes, b"levels", levs)?;
                robigo_rtbuiltins::attrib::set_attrib(cx, codes, b"class", fac_str)?;
                codes
            }
        };

        robigo_rtbuiltins::attrib::set_attrib(cx, rval, b"dim", dims)?;
        robigo_rtbuiltins::attrib::set_attrib(cx, rval, if is_arr { b"dimnames" } else { b"names" }, names)?;
        out.set(cx, rval.bind(cx));
        Ok(())
    })
}

// ---- writetable (io.c:writetable) ----------------------------------------

#[inline]
fn is_na_elem(cx: &Cx, x: Ref<'_>, idx: usize) -> bool {
    match x.view() {
        View::Lgl(v) => v.get(idx).0 == robigo_heap::NA_LOGICAL,
        View::Int(v) => v.get(idx) == robigo_heap::NA_INTEGER,
        View::Real(v) => v.get(idx).is_nan(),
        View::Str(v) => v.get(idx) == cx.na_string(),
        View::Cplx(v) => {
            let z = v.get(idx);
            z.r.is_nan() || z.i.is_nan()
        }
        _ => false,
    }
}

#[inline]
fn append_quoted_bytes(bytes: &[u8], quote: bool, qmethod: bool, out: &mut Vec<u8>) {
    if !quote {
        out.extend_from_slice(bytes);
        return;
    }
    out.push(b'"');
    if !bytes.contains(&b'"') {
        out.extend_from_slice(bytes);
    } else {
        for &b in bytes {
            if b == b'"' {
                out.push(if qmethod { b'\\' } else { b'"' });
            }
            out.push(b);
        }
    }
    out.push(b'"');
}

/// `EncodeElement0(x, i, quote, dec)` in pure Rust (R: `printutils.c:EncodeElement0`).
#[inline]
fn encode_element0_into(
    cx: &Cx,
    x: Ref<'_>,
    i: usize,
    quote: u8,
    dec: &[u8],
    pp: &robigo_text::PrintParams<'_>,
    out: &mut Vec<u8>,
) {
    match x.view() {
        View::Lgl(v) => {
            let e = [v.get(i).0];
            let w = format_logical(&e, pp);
            encode_logical(out, e[0], w, pp);
        }
        View::Int(v) => {
            let e = [v.get(i)];
            let w = format_integer(&e, pp);
            encode_integer(out, e[0], w, pp);
        }
        View::Real(v) => {
            let e = [v.get(i)];
            let f = format_real(&e, 0, pp);
            encode_real0(out, e[0], f, dec, pp);
        }
        View::Str(v) => {
            let c = v.get(i);
            let s: Option<robigo_text::Str<'_>> = (c != cx.na_string()).then(|| robigo_rtbuiltins::coerce::text(c));
            let w = format_string([s], quote, pp);
            encode_string(out, s, w, quote, Justify::Left, false, pp);
        }
        View::Cplx(v) => {
            let z = v.get(i);
            let (fr, fi) = format_complex(&[(z.r, z.i)], 0, pp);
            encode_complex(out, (z.r, z.i), fr, fi, dec, pp);
        }
        View::Raw(v) => encode_raw(out, v.get(i), b""),
        _ => panic!("robigo: EncodeElement of a non-atomic vector"),
    }
}

#[inline]
fn encode_element2_into(
    cx: &mut Cx,
    x_root: Root<'_>,
    idx: isize,
    quote: bool,
    qmethod: bool,
    dec: &[u8],
    pp: &robigo_text::PrintParams<'_>,
    out: &mut Vec<u8>,
) -> RResult<()> {
    let n = {
        let x = x_root.bind(cx);
        if x.needs_rooted_altrep() { cx.altrep_length(x_root)? } else { x.len().unwrap_or(0) }
    } as isize;
    if idx < 0 || idx >= n {
        return Err(cx.error("index out of range"));
    }
    let idx = idx as usize;
    let x = x_root.bind(cx);
    if x.sexptype() == STRSXP {
        if let Some(sv) = x.as_vector::<Char<'_>>() {
            match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(idx)), cx.locale()) {
                Ok(native) => {
                    append_quoted_bytes(&native, quote, qmethod, out);
                    return Ok(());
                }
                Err(e) => {
                    let msg = e.to_string();
                    return Err(cx.error(&msg));
                }
            }
        }
        let p0 = translate_str_elt(cx, x_root, idx)?;
        append_quoted_bytes(&p0, quote, qmethod, out);
        return Ok(());
    }
    encode_element0_into(cx, x, idx, if quote { b'"' } else { 0 }, dec, pp, out);
    Ok(())
}

// R: io.c:writetable
#[cold]
pub fn writetable(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let x = args[0];
    let file_arg = args[1];
    if !robigo_rtbuiltins::attrib::inherits(file_arg.bind(cx), b"connection") {
        return Err(cx.error("'file' is not a connection"));
    }
    let h = host(cx);
    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = h.conn_get(cx, con_idx)?;
    if !h.conn_info(cx, con).can_write {
        return Err(cx.error("cannot write to this connection"));
    }
    let wasopen = h.conn_info(cx, con).is_open;
    if !wasopen {
        set_conn_mode(cx, con, b"wt");
        if !h.conn_open(cx, con)? {
            return Err(cx.error("cannot open the connection"));
        }
    }

    let res = writetable_body(cx, h, x, con, args);
    if !wasopen {
        let _ = h.conn_close(cx, con);
    }
    res?;
    out.set(cx, cx.nil());
    Ok(())
}

fn writetable_body(
    cx: &mut Cx,
    h: &'static dyn StdPkgsHost,
    x: Root<'_>,
    con: ConnHandle,
    args: &[Root<'_>],
) -> RResult<()> {
    const FLUSH_THRESHOLD: usize = 16 * 1024;
    let nr = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[2])?;
    let nc = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[3])?;
    let rnames = args[4];
    let sep = args[5];
    let eol = args[6];
    let na = args[7];
    let dec = args[8];
    let quote = args[9];
    let qmethod0 = robigo_rtbuiltins::util::as_logical(cx, args[10].bind(cx));

    if nr == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nr' argument"));
    }
    if nc == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nc' argument"));
    }
    if rnames.bind(cx).sexptype() != NILSXP && rnames.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'rnames' argument"));
    }
    if qmethod0 == robigo_heap::NA_LOGICAL {
        return Err(cx.error("invalid 'qmethod' argument"));
    }
    let qmethod = qmethod0 != 0;
    let first_str = |cx: &mut Cx, r: Root<'_>, what: &str| -> RResult<Vec<u8>> {
        let ok = r.bind(cx).as_vector::<Char<'_>>().is_some_and(|sv| !sv.is_empty());
        if !ok {
            return Err(cx.error(&format!("invalid '{what}' argument")));
        }
        translate_str_elt(cx, r, 0)
    };
    let csep = first_str(cx, sep, "sep")?;
    let ceol = first_str(cx, eol, "eol")?;
    let cna = first_str(cx, na, "na")?;
    let sdec = first_str(cx, dec, "dec")?;
    if sdec.len() != 1 {
        return Err(cx.error("'dec' must be a single character"));
    }

    let nr_u = nr.max(0) as usize;
    let nc_u = nc.max(0) as usize;
    let mut quote_rn = false;
    let mut quote_col = vec![false; nc_u];
    if let Some(qv) = quote.bind(cx).as_vector::<i32>() {
        for i in 0..qv.len() {
            let v = qv.get(i);
            if v == 0 {
                quote_rn = true;
            } else if v > 0 && (v as usize) <= nc_u {
                quote_col[(v - 1) as usize] = true;
            }
        }
    }

    let scipen: i32 = cx.scope(|cx, s| {
        let v = robigo_rtbuiltins::options::get_option(cx, s, b"scipen")?;
        Ok(match v.bind(cx).view() {
            View::Int(iv) if !iv.is_empty() && iv.get(0) != robigo_heap::NA_INTEGER => iv.get(0),
            View::Real(rv) if !rv.is_empty() && rv.get(0).is_finite() => rv.get(0) as i32,
            _ => 0,
        })
    })?;

    // R: DBL_DIG = 15 (MAX precision)
    let pp = robigo_text::PrintParams {
        digits: 15,
        scipen,
        na_string: robigo_text::Str::new(b"NA", robigo_text::Enc::Native),
        na_string_noquote: robigo_text::Str::new(b"<NA>", robigo_text::Enc::Native),
        na_width: 2,
        na_width_noquote: 4,
        locale: robigo_rtbuiltins::text::ctype(cx.locale()),
    };

    let has_rnames = rnames.bind(cx).sexptype() != NILSXP;
    let mut out_buf: Vec<u8> = Vec::with_capacity(FLUSH_THRESHOLD + 1024);

    let flush_buf = |cx: &mut Cx, buf: &mut Vec<u8>| -> RResult<()> {
        if !buf.is_empty() {
            h.conn_write_bytes(cx, con, buf)?;
            buf.clear();
        }
        Ok(())
    };

    if x.bind(cx).sexptype() == VECSXP {
        // Data frame
        cx.scope(|cx, s| {
            let mut cols: Vec<Root<'_>> = Vec::with_capacity(nc_u);
            let mut levels: Vec<Option<Root<'_>>> = Vec::with_capacity(nc_u);
            for j in 0..nc_u {
                let xj = s.root(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(j));
                if xj.bind(cx).len().unwrap_or(0) != nr_u {
                    return Err(
                        cx.error(&format!("corrupt data frame -- length of column {} does not match nrows", j + 1))
                    );
                }
                let lev = if robigo_rtbuiltins::attrib::inherits(xj.bind(cx), b"factor") {
                    robigo_rtbuiltins::attrib::get_value(xj.bind(cx), b"levels").map(|l| s.root(cx, l))
                } else {
                    None
                };
                cols.push(xj);
                levels.push(lev);
            }

            for i in 0..nr_u {
                if i % 1000 == 999 {
                    flush_buf(cx, &mut out_buf)?;
                    cx.check_user_interrupt()?;
                }
                let row_start = out_buf.len();
                let row_res: RResult<()> = (|| {
                    if has_rnames {
                        encode_element2_into(cx, rnames, i as isize, quote_rn, qmethod, &sdec, &pp, &mut out_buf)?;
                        out_buf.extend_from_slice(&csep);
                    }
                    for j in 0..nc_u {
                        if j > 0 {
                            out_buf.extend_from_slice(&csep);
                        }
                        let col_ref = cols[j].bind(cx);
                        if is_na_elem(cx, col_ref, i) {
                            out_buf.extend_from_slice(&cna);
                        } else if let Some(lev_r) = levels[j] {
                            let lev_idx: isize = match col_ref.view() {
                                View::Int(iv) => (iv.get(i) as isize) - 1,
                                View::Real(rv) => (rv.get(i) as isize) - 1,
                                _ => {
                                    return Err(cx.error(&format!(
                                        "column {} claims to be a factor but does not have numeric codes",
                                        j + 1
                                    )));
                                }
                            };
                            encode_element2_into(cx, lev_r, lev_idx, quote_col[j], qmethod, &sdec, &pp, &mut out_buf)?;
                        } else {
                            encode_element2_into(
                                cx,
                                cols[j],
                                i as isize,
                                quote_col[j],
                                qmethod,
                                &sdec,
                                &pp,
                                &mut out_buf,
                            )?;
                        }
                    }
                    out_buf.extend_from_slice(&ceol);
                    Ok(())
                })();
                if let Err(e) = row_res {
                    out_buf.truncate(row_start);
                    let _ = flush_buf(cx, &mut out_buf);
                    return Err(e);
                }
                if out_buf.len() >= FLUSH_THRESHOLD {
                    flush_buf(cx, &mut out_buf)?;
                }
            }
            flush_buf(cx, &mut out_buf)
        })
    } else {
        // Matrix
        let x_ref = x.bind(cx);
        if !robigo_rtbuiltins::util::is_vector_atomic(x_ref) {
            let t = robigo_rtbuiltins::util::sexptype2char(x_ref.sexptype());
            return Err(cx.error(&format!("unimplemented type '{t}' in 'write.table, matrix method'")));
        }
        if x_ref.len().unwrap_or(0) != nr_u.saturating_mul(nc_u) {
            return Err(cx.error("corrupt matrix -- dims do not match length"));
        }
        for i in 0..nr_u {
            if i % 1000 == 999 {
                flush_buf(cx, &mut out_buf)?;
                cx.check_user_interrupt()?;
            }
            let row_start = out_buf.len();
            let row_res: RResult<()> = (|| {
                if has_rnames {
                    encode_element2_into(cx, rnames, i as isize, quote_rn, qmethod, &sdec, &pp, &mut out_buf)?;
                    out_buf.extend_from_slice(&csep);
                }
                for j in 0..nc_u {
                    if j > 0 {
                        out_buf.extend_from_slice(&csep);
                    }
                    let idx = i + j * nr_u;
                    if is_na_elem(cx, x.bind(cx), idx) {
                        out_buf.extend_from_slice(&cna);
                    } else {
                        encode_element2_into(cx, x, idx as isize, quote_col[j], qmethod, &sdec, &pp, &mut out_buf)?;
                    }
                }
                out_buf.extend_from_slice(&ceol);
                Ok(())
            })();
            if let Err(e) = row_res {
                out_buf.truncate(row_start);
                let _ = flush_buf(cx, &mut out_buf);
                return Err(e);
            }
            if out_buf.len() >= FLUSH_THRESHOLD {
                flush_buf(cx, &mut out_buf)?;
            }
        }
        flush_buf(cx, &mut out_buf)
    }
}

/// Fast byte-slice state machine for `count.fields(..., sep != "")` (with
/// `comment.char != "\n"`). Mirrors `io.c:countfields` byte for byte across
/// arbitrary chunk boundaries.
struct SepFastState {
    sep: u8,
    com: i32,
    blskip: i32,
    special: [u8; 256],
    is_quote: [bool; 256],
    nfields: i32,
    inquote: i32,
    quote_b: u8,
    in_comment: bool,
}

impl SepFastState {
    fn new(sep: u8, quoteset: &[u8], com: i32, blskip: i32) -> Self {
        let mut special = [0u8; 256];
        special[b'\n' as usize] = 1;
        special[sep as usize] = 1;
        if (0..=255).contains(&com) {
            special[com as usize] = 1;
        }
        let mut is_quote = [false; 256];
        for &q in quoteset {
            special[q as usize] = 1;
            is_quote[q as usize] = true;
        }
        Self { sep, com, blskip, special, is_quote, nfields: 0, inquote: 0, quote_b: 0, in_comment: false }
    }

    fn feed(&mut self, slice: &[u8], ans: &mut Vec<i32>) {
        let mut p = 0usize;
        while p < slice.len() {
            if self.in_comment {
                while p < slice.len() && slice[p] != b'\n' {
                    p += 1;
                }
                if p >= slice.len() {
                    break;
                }
                self.in_comment = false;
                p += 1;
                if self.nfields != 0 || self.blskip == 0 {
                    ans.push(self.nfields);
                    self.nfields = 0;
                }
                continue;
            }
            if self.inquote == 0 {
                let start = p;
                while p < slice.len() && self.special[slice[p] as usize] == 0 {
                    p += 1;
                }
                if p > start && self.nfields == 0 {
                    self.nfields = 1;
                }
                if p >= slice.len() {
                    break;
                }
                let b = slice[p];
                p += 1;
                if i32::from(b) == self.com {
                    self.in_comment = true;
                } else if b == b'\n' {
                    if self.nfields != 0 || self.blskip == 0 {
                        ans.push(self.nfields);
                        self.nfields = 0;
                    }
                } else {
                    if self.nfields == 0 {
                        self.nfields = 1;
                    }
                    if self.is_quote[b as usize] {
                        self.inquote = (ans.len() as i32) + 1;
                        self.quote_b = b;
                    }
                    if b == self.sep && self.inquote == 0 {
                        self.nfields += 1;
                    }
                }
            } else {
                // `inquote` is only entered after `nfields` is set to at least 1,
                // and `nfields` is never reset while inside a quote.
                debug_assert!(self.nfields > 0);
                while p < slice.len() && slice[p] != b'\n' && !self.is_quote[slice[p] as usize] {
                    p += 1;
                }
                if p >= slice.len() {
                    break;
                }
                let b = slice[p];
                p += 1;
                if b == b'\n' {
                    ans.push(robigo_heap::NA_INTEGER);
                } else {
                    if b == self.quote_b {
                        self.inquote = 0;
                    } else {
                        self.inquote = (ans.len() as i32) + 1;
                        self.quote_b = b;
                    }
                    if b == self.sep && self.inquote == 0 {
                        self.nfields += 1;
                    }
                }
            }
        }
    }

    fn finish(&mut self, ans: &mut Vec<i32>) {
        if self.nfields != 0 {
            ans.push(self.nfields);
            self.nfields = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact byte-by-byte scalar reference matching the `else` branch of
    /// `countfields` for `sep != 0`.
    fn countfields_sep_scalar(input: &[u8], sep: u8, quoteset: &[u8], comchar: i32, blskip: i32) -> Vec<i32> {
        let mut idx = 0usize;
        let next_char = |idx: &mut usize, in_quote: bool| -> i32 {
            let mut c = if *idx < input.len() {
                let b = input[*idx];
                *idx += 1;
                i32::from(b)
            } else {
                R_EOF
            };
            if c == comchar && !in_quote {
                loop {
                    c = if *idx < input.len() {
                        let b = input[*idx];
                        *idx += 1;
                        i32::from(b)
                    } else {
                        R_EOF
                    };
                    if c == b'\n' as i32 || c == R_EOF {
                        break;
                    }
                }
            }
            c
        };
        let mut ans = Vec::new();
        let mut nfields = 0i32;
        let mut inquote = 0i32;
        let mut quote = 0i32;
        loop {
            let c = next_char(&mut idx, inquote > 0);
            if c == R_EOF {
                if nfields != 0 {
                    ans.push(nfields);
                }
                break;
            } else if c == b'\n' as i32 {
                if inquote != 0 {
                    ans.push(robigo_heap::NA_INTEGER);
                } else if nfields != 0 || blskip == 0 {
                    ans.push(nfields);
                    nfields = 0;
                    inquote = 0;
                }
            } else {
                if nfields == 0 {
                    nfields += 1;
                }
                if inquote != 0 && c == quote {
                    inquote = 0;
                } else if (0..=255).contains(&c) && quoteset.contains(&(c as u8)) {
                    inquote = (ans.len() as i32) + 1;
                    quote = c;
                }
                if c == i32::from(sep) && inquote == 0 {
                    nfields += 1;
                }
            }
        }
        ans
    }

    #[test]
    fn countfields_fast_matches_scalar_across_chunk_sizes() {
        let cases: &[(&[u8], u8, &[u8], i32)] = &[
            (b"", b',', b"\"'", i32::from(b'#')),
            (b"\n\n\n", b',', b"\"'", i32::from(b'#')),
            (b"a,b,c\n1,2,3\n", b',', b"\"'", i32::from(b'#')),
            (b",a,b,\n,\n", b',', b"\"'", i32::from(b'#')),
            (b"# comment\n\na,b#inline,comm\n#eof_comment", b',', b"\"'", i32::from(b'#')),
            (b"\"a\nb\nc\",2,3\nx,\"#not_comment\",z\n", b',', b"\"'", i32::from(b'#')),
            (b"\"a'b,c\"d,e\n'x\"y,z',1\n", b',', b"\"'", i32::from(b'#')),
            (b"no_trailing_nl,2,3", b',', b"\"'", i32::from(b'#')),
            (b"\"unterminated,quote\nstill_in", b',', b"\"'", i32::from(b'#')),
            (b"a,b,c\n", b',', b"", NO_COMCHAR),
            // Pathological: quote char equals separator, or comment char equals separator.
            (b"a,b,c\n,,\n", b',', b",", i32::from(b'#')),
            (b"a#b#c\n1#2\n", b'#', b"\"", i32::from(b'#')),
        ];
        for &(input, sep, quoteset, comchar) in cases {
            for blskip in [0, 1] {
                let want = countfields_sep_scalar(input, sep, quoteset, comchar, blskip);
                for chunk_size in [1, 2, 3, 7, 16, 1024] {
                    let mut st = SepFastState::new(sep, quoteset, comchar, blskip);
                    let mut got = Vec::new();
                    for chunk in input.chunks(chunk_size) {
                        st.feed(chunk, &mut got);
                    }
                    st.finish(&mut got);
                    assert_eq!(
                        got,
                        want,
                        "mismatch for input={:?}, sep={}, blskip={}, chunk_size={}",
                        String::from_utf8_lossy(input),
                        sep as char,
                        blskip,
                        chunk_size
                    );
                }
            }
        }
    }
}
