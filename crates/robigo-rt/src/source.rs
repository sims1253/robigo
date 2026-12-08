//! source.c's `parse()` (L2): `.Internal(parse(file, n, text, prompt,
//! srcfile, encoding))` over robigo-syntax, from text or a connection.
//!
//! Not yet, each an error saying so: parsing from the console, `n` on an
//! open connection that is not a file or has pushed-back input, and
//! `encoding = "latin1"` in a single-byte locale.

use crate::connections::R_EOF;
use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Ref, Root, View};
use std::ffi::c_int;

/// `getParseFilename`: the srcfile's name, a string's first element or an
/// environment's `filename` (keep.source = TRUE: srcfilecopy's), "" when
/// there is none. (A `#line` directive's file is not taken here yet.)
// R: source.c:getParseFilename
fn parse_filename(cx: &mut Cx, srcfile: Root<'_>) -> String {
    if srcfile.bind(cx).sexptype() == ENVSXP {
        // its `filename`, found as R_findVar finds it
        return crate::reader::srcfile_filename(cx, srcfile)
            .map_or_else(String::new, |n| String::from_utf8_lossy(&n).into_owned());
    }
    match srcfile.bind(cx).view() {
        View::Str(v) if !v.is_empty() => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => String::new(),
    }
}

/// `parse(file, n, text, prompt, srcfile, encoding)`.
// R: source.c:do_parse
pub fn do_parse(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "parse", 6, true)?;
    if !robigo_rtbuiltins::attrib::inherits(args.get(cx, 0), b"connection") {
        return Err(cx.error("'file' must be a character string or connection"));
    }
    let ifile = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let wasopen = crate::connections::flags(cx, ifile)?.isopen;
    let num = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))?;
    if num == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_expression(0)?.finish().into()));
    }
    cx.scope(|cx, s| {
        let t = args.root(2);
        let had = t.bind(cx).len().unwrap_or(0) > 0;
        let text = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, t, STRSXP, o))?;
        let tlen = text.bind(cx).len().unwrap_or(0);
        if had && tlen == 0 {
            return Err(cx.error("coercion of 'text' to character was unsuccessful"));
        }
        let source = args.root(4);
        let enc = match args.get(cx, 5).view() {
            View::Str(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
            _ => return Err(cx.error("invalid 'encoding' value")),
        };
        let utf8 = cx.locale().utf8;
        // known_to_be_utf8 for this parse: the session's (a UTF-8 locale's),
        // cleared unless every non-ASCII element of text has a known
        // encoding; encoding = "UTF-8" sets it, "latin1" is ignored in a
        // multibyte locale
        let mut all_known = true;
        let mut known_utf8 = false;
        match &enc[..] {
            b"latin1" => {
                if utf8 {
                    cx.warning("argument encoding=\"latin1\" is ignored in MBCS locales")?;
                } else {
                    return Err(
                        cx.error("robigo: parse(encoding = \"latin1\") in a single-byte locale is not implemented yet")
                    );
                }
            }
            b"UTF-8" => {
                known_utf8 = true;
                all_known = false;
            }
            b"unknown" | b"native.enc" => {}
            e => {
                let e = String::from_utf8_lossy(e).into_owned();
                cx.warning(&format!("argument 'encoding = \"{e}\"' will be ignored"))?;
            }
        }
        // an environment srcfile: source references (gram.y's keepSrcRefs)
        // R: source.c:do_parse, gram.y:R_Parse
        let srcfile = (source.bind(cx).sexptype() == ENVSXP).then_some(source);
        let srcname = parse_filename(cx, source);
        if tlen == 0 {
            if ifile < 3 {
                return Err(cx.error("robigo: parse() from the console is not implemented yet"));
            }
            // R_ParseConn over the connection: opened in its own mode if it
            // was not open, closed again after
            // with n, R_ParseConn reads no further than the n-th expression,
            // and a syntax error no further than its token: what this read
            // takes past that is given back (a file's)
            if !wasopen && !crate::connections::open(cx, ifile)? {
                return Err(cx.error("cannot open the connection"));
            }
            let r = (|| {
                if !crate::connections::flags(cx, ifile)?.canread {
                    return Err(cx.error("cannot read from this connection"));
                }
                let is_file = crate::connections::is_file(cx, ifile)?;
                let has_inconv = crate::connections::has_inconv(cx, ifile)?;
                let has_pb = crate::connections::has_push_back(cx, ifile)?;
                if has_inconv || has_pb || !is_file {
                    let num = if num == i32::MIN { -1 } else { num };
                    return parse_conn_demand(cx, ifile, wasopen, known_utf8, num, &srcname, srcfile, out);
                }
                let give_back = wasopen;
                let snap = if give_back { crate::connections::snapshot_buff(cx, ifile)? } else { None };
                // what Rconn_fgetc gives before the stream (a held
                // character), then the stream with its line ends mapped
                let (given, raw) = crate::connections::read_to_end(cx, ifile)?;
                let raw_saved = if snap.is_some() { raw.clone() } else { Vec::new() };
                let raw_len = raw.len();
                let (mapped, line_ends) = map_line_ends(raw);
                let given_len = given.len();
                let mut src = if given.is_empty() {
                    mapped
                } else if mapped.is_empty() {
                    given
                } else {
                    [given, mapped].concat()
                };
                let read = src.len();
                debug_assert!(line_ends.as_ref().is_none_or(|m| m.behind.len() == read - given_len));
                // con_getc: a final newline for an incomplete last line
                if !src.is_empty() && !src.ends_with(b"\n") {
                    src.push(b'\n');
                }
                let num = if num == i32::MIN { -1 } else { num };
                let conn = give_back.then_some(ConnRead {
                    ifile,
                    read,
                    given: given_len,
                    raw_len,
                    line_ends,
                    raw: raw_saved,
                    snap,
                    demand: false,
                    demand_raw_offsets: Vec::new(),
                });
                parse_text(cx, &src, known_utf8, num, &srcname, srcfile, conn, out)
            })();
            if !wasopen {
                crate::connections::close_only(cx, ifile)?;
            }
            return r;
        }
        let num = if num == i32::MIN { -1 } else { num };
        // R_TextBufferInit: every element translated, followed by a newline
        let mut src = Vec::new();
        {
            let v = text.bind(cx).as_vector::<Char<'_>>().unwrap();
            for i in 0..v.len() {
                let c = v.get(i);
                if all_known && !c.is_ascii() && c.enc() == robigo_rtcore::Encoding::Native && c != cx.na_string() {
                    all_known = false;
                }
                let st = robigo_rtbuiltins::coerce::text(c);
                match robigo_rtbuiltins::text::to_native(st, cx.locale()) {
                    Ok(b) => src.extend_from_slice(&b),
                    Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
                }
                src.push(b'\n');
            }
        }
        let known = if all_known { utf8 } else { known_utf8 };
        parse_text(cx, &src, known, num, &srcname, srcfile, None, out)
    })
}

#[derive(Default)]
enum RawPrefix {
    #[default]
    None,
    /// Saw `r` or `R` not immediately preceded by an identifier character.
    R,
    /// Saw `r"` / `R'` followed by `dashes` `-` bytes; waiting for delimiter.
    Dashes { quote: u8, dashes: usize },
}

struct RawStr {
    quote: u8,
    close: u8,
    dashes: usize,
    /// Matching progress against `close`, `dashes` x `-`, `quote`.
    match_stage: usize,
}

/// Lightweight incremental scanner tracking whether the lines accumulated for
/// the current expression in [`parse_conn_demand`] can complete an expression
/// or hit a delimiter mismatch, so complete expressions stop before reading the
/// next line while long multi-line expressions stay O(N).
#[derive(Default)]
struct ExprScan {
    quote: u8,
    escape: bool,
    in_comment: bool,
    prev_ident: bool,
    raw_prefix: RawPrefix,
    raw_str: Option<RawStr>,
    delims: Vec<u8>,
    mismatch: bool,
    last_non_ws: u8,
}

impl ExprScan {
    fn reset(&mut self) {
        self.quote = 0;
        self.escape = false;
        self.in_comment = false;
        self.prev_ident = false;
        self.raw_prefix = RawPrefix::None;
        self.raw_str = None;
        self.delims.clear();
        self.mismatch = false;
        self.last_non_ws = 0;
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.in_comment {
                if b == b'\n' {
                    self.in_comment = false;
                }
                continue;
            }
            if let Some(rs) = &mut self.raw_str {
                if rs.match_stage == 0 {
                    if b == rs.close {
                        rs.match_stage = 1;
                    }
                } else if rs.match_stage <= rs.dashes {
                    if b == b'-' {
                        rs.match_stage += 1;
                    } else if b == rs.close {
                        rs.match_stage = 1;
                    } else {
                        rs.match_stage = 0;
                    }
                } else if b == rs.quote {
                    self.raw_str = None;
                    self.last_non_ws = b;
                    self.prev_ident = false;
                } else if b == rs.close {
                    rs.match_stage = 1;
                } else {
                    rs.match_stage = 0;
                }
                continue;
            }
            if let RawPrefix::Dashes { quote, dashes } = self.raw_prefix {
                if b == b'-' {
                    self.raw_prefix = RawPrefix::Dashes { quote, dashes: dashes + 1 };
                    continue;
                }
                self.raw_prefix = RawPrefix::None;
                let close = match b {
                    b'(' => Some(b')'),
                    b'[' => Some(b']'),
                    b'{' => Some(b'}'),
                    b'|' => Some(b'|'),
                    _ => None,
                };
                if let Some(close) = close {
                    self.raw_str = Some(RawStr { quote, close, dashes, match_stage: 0 });
                } else {
                    // Malformed raw string literal: check immediately.
                    self.mismatch = true;
                }
                continue;
            }
            if self.quote != 0 {
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == self.quote {
                    self.quote = 0;
                    self.last_non_ws = b;
                }
                continue;
            }
            if matches!(self.raw_prefix, RawPrefix::R) && matches!(b, b'\'' | b'"') {
                self.raw_prefix = RawPrefix::Dashes { quote: b, dashes: 0 };
                self.last_non_ws = b;
                self.prev_ident = false;
                continue;
            }
            let is_ident = b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b >= 0x80;
            self.raw_prefix = if !self.prev_ident && matches!(b, b'r' | b'R') { RawPrefix::R } else { RawPrefix::None };
            self.prev_ident = is_ident;
            match b {
                b'\'' | b'"' | b'`' => {
                    self.quote = b;
                    self.last_non_ws = b;
                }
                b'#' => self.in_comment = true,
                b'(' => {
                    self.delims.push(b')');
                    self.last_non_ws = b;
                }
                b'[' => {
                    self.delims.push(b']');
                    self.last_non_ws = b;
                }
                b'{' => {
                    self.delims.push(b'}');
                    self.last_non_ws = b;
                }
                b')' | b']' | b'}' => {
                    if self.delims.pop() != Some(b) {
                        self.mismatch = true;
                    }
                    self.last_non_ws = b;
                }
                _ if !b.is_ascii_whitespace() => {
                    self.last_non_ws = b;
                }
                _ => {}
            }
        }
    }

    fn should_check_now(&self) -> bool {
        if self.mismatch {
            return true;
        }
        if self.quote != 0
            || self.raw_str.is_some()
            || matches!(self.raw_prefix, RawPrefix::Dashes { .. })
            || !self.delims.is_empty()
        {
            return false;
        }
        !matches!(
            self.last_non_ws,
            b',' | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'^'
                | b'='
                | b'<'
                | b'>'
                | b'&'
                | b'|'
                | b'~'
                | b':'
                | b'$'
                | b'@'
                | b'%'
                | b'!'
                | b'?'
        )
    }
}

/// Read a connection on demand (line by line through `conn_fgetc`) for
/// non-file, encoded, or pushed-back connections, stopping as soon as `num`
/// expressions are complete or a syntax error is reached.
// R: gram.y:R_ParseConn, con_getc
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn parse_conn_demand(
    cx: &mut Cx,
    ifile: i32,
    wasopen: bool,
    known_utf8: bool,
    num: i32,
    srcname: &str,
    srcfile: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    let limit = if num < 0 { usize::MAX } else { num as usize };
    if limit == 0 {
        return parse_text(cx, b"", known_utf8, 0, srcname, srcfile, None, out);
    }
    let stop_semi = limit != usize::MAX || wasopen;
    let mut src = Vec::new();
    let mut raw_all = Vec::new();
    let mut raw_offsets = Vec::new();
    let mut read = 0usize;
    let mut expr_start = 0usize;
    let mut n_done = 0usize;
    let mut lines_in_expr = 0usize;
    let mut next_check = 1usize;
    let mut scan = ExprScan::default();
    loop {
        let at_expr_start = expr_start == src.len();
        match crate::connections::read_line_demand(cx, ifile, stop_semi, at_expr_start, wasopen)? {
            Some(line) => {
                if wasopen {
                    let base = raw_all.len();
                    raw_all.extend_from_slice(&line.raw);
                    raw_offsets.extend(line.raw_offsets.into_iter().map(|o| base + o));
                }
                scan.feed(&line.mapped);
                src.extend_from_slice(&line.mapped);
                read = src.len();
                lines_in_expr += 1;
                // Check every line while the current expression is small (so
                // syntax errors inside open delimiters stop immediately) and
                // whenever delimiters balance / mismatch (so complete
                // expressions never read past their closing line). Beyond the
                // small threshold, use exponential backoff inside long
                // multi-line expressions to keep total work O(N).
                let small_expr = lines_in_expr <= 64 && src.len() - expr_start <= 4096;
                if !small_expr && !scan.should_check_now() && lines_in_expr < next_check {
                    continue;
                }
                let tail = &src[expr_start..];
                let text = robigo_syntax::lexable(tail);
                let source = robigo_syntax::Source::new(&text, tail).known_to_be_utf8(known_utf8);
                let arena = robigo_syntax::Arena::new();
                let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
                let rem = if limit == usize::MAX { usize::MAX } else { limit.saturating_sub(n_done) };
                match robigo_syntax::parser::Parser::new(&arena, source)
                    .and_then(|p| p.with_stack_check(&stack_ok).program_n(rem))
                {
                    Ok(exprs) => {
                        // If we stopped at `;` (not `\n`), only accept if `;` was an actual
                        // statement-terminating token (not inside a `# ...;` comment).
                        let terminated = src.ends_with(b"\n")
                            || robigo_syntax::lexer::Lexer::new(source).lex().ok().is_some_and(|l| {
                                l.toks
                                    .iter()
                                    .rev()
                                    .find(|t| !matches!(t.tok, robigo_syntax::lexer::Tok::Eof))
                                    .is_some_and(|t| matches!(t.tok, robigo_syntax::lexer::Tok::Semi))
                            });
                        if terminated {
                            n_done += exprs.len();
                            expr_start = src.len();
                            lines_in_expr = 0;
                            next_check = 1;
                            scan.reset();
                            if n_done >= limit {
                                break;
                            }
                        } else {
                            next_check = next_check.saturating_mul(2);
                        }
                    }
                    Err(e) if !e.incomplete => break,
                    _ => {
                        next_check = next_check.saturating_mul(2);
                    }
                }
            }
            None => {
                if !src.is_empty() && !src.ends_with(b"\n") {
                    src.push(b'\n');
                }
                break;
            }
        }
    }
    let conn = wasopen.then_some(ConnRead {
        ifile,
        read,
        given: 0,
        raw_len: 0,
        line_ends: None,
        raw: raw_all,
        snap: None,
        demand: true,
        demand_raw_offsets: raw_offsets,
    });
    parse_text(cx, &src, known_utf8, num, srcname, srcfile, conn, out)
}

/// What a parse read from an open file connection: the first `read` bytes
/// of its text, of which the first `given` are what Rconn_fgetc gave
/// before the stream (a held character) and the rest came from the
/// stream's next `raw_len` bytes, with their line ends mapped as
/// `line_ends` records ([`map_line_ends`]) when they had a CR.
struct ConnRead {
    ifile: i32,
    read: usize,
    given: usize,
    raw_len: usize,
    line_ends: Option<LineEnds>,
    raw: Vec<u8>,
    snap: Option<crate::connections::FileBuffSnap>,
    demand: bool,
    demand_raw_offsets: Vec<usize>,
}

/// [`map_line_ends`]'s record of each byte of its result: `behind[i]`
/// stream bytes had been read when it gave its first `i + 1` bytes, and
/// after those in `held` (ascending) it held a character (`con->save`).
struct LineEnds {
    behind: Vec<usize>,
    held: Vec<(usize, c_int)>,
}

impl ConnRead {
    /// The stream bytes to give back when the parse read the text's first
    /// `consumed` bytes, and the character Rconn_fgetc then holds; None
    /// when that cannot be given back: the parse stopped inside pushed-back
    /// input (with `n`, refused before; without, an error inside it).
    fn rest(&self, text: &[u8], consumed: usize) -> Option<(usize, Option<c_int>)> {
        // (past the text: the newline con_getc adds at the end)
        if consumed > self.read {
            return Some((0, None));
        }
        if consumed < self.given {
            // inside what was held before the stream: the stream unread and
            // the held character again, when that is all it was (one byte)
            return (self.given == 1).then(|| (self.raw_len, Some(text[consumed] as c_int)));
        }
        let (behind, held) = match (&self.line_ends, consumed - self.given) {
            (_, 0) => (0, None),
            (Some(m), k) => {
                let held = m.held.binary_search_by_key(&(k - 1), |h| h.0).ok().map(|j| m.held[j].1);
                (m.behind[k - 1], held)
            }
            (None, k) => (k, None),
        };
        Some((self.raw_len - behind, held))
    }
}

/// `Rconn_fgetc`'s line ends over the stream bytes `raw`, as `con_getc`
/// (R_ParseConn's) reads them: a CR is a newline, and Rconn_fgetc reads
/// the character after it at once. A LF is taken with it (CR LF is one
/// newline); anything else is held (`con->save`) and given next as it is:
/// a second CR as a newline, the end of input as the end. With a CR in
/// `raw`, also how many stream bytes are behind each byte of the result
/// and what is held after it.
// R: connections.c:Rconn_fgetc
fn map_line_ends(raw: Vec<u8>) -> (Vec<u8>, Option<LineEnds>) {
    if !raw.contains(&b'\r') {
        return (raw, None);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut behind = Vec::with_capacity(raw.len());
    let mut held = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i];
        i += 1;
        if c != b'\r' {
            out.push(c);
            behind.push(i);
            continue;
        }
        let next = raw.get(i).copied();
        if next == Some(b'\n') {
            i += 1;
            out.push(b'\n');
            behind.push(i);
            continue;
        }
        // the newline, with the next character read and held
        let h = match next {
            Some(b'\r') => b'\n' as c_int,
            Some(b) => b as c_int,
            None => R_EOF,
        };
        if next.is_some() {
            i += 1;
        }
        held.push((out.len(), h));
        out.push(b'\n');
        behind.push(i);
        // and the held character, given next as it is
        if next.is_some() {
            out.push(h as u8);
            behind.push(i);
        }
    }
    (out, Some(LineEnds { behind, held }))
}

/// `.Internal(str2lang(s))`: the one expression the string `s` parses to.
// R: coerce.c:do_str2lang (op 0)
pub fn do_str2lang(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "str2lang", 1, true)?;
    str2lang(cx, call, args.root(0), true, out)
}

/// `.Internal(str2expression(text))`: the expression vector `text` parses
/// to.
// R: coerce.c:do_str2lang (op 1)
pub fn do_str2expression(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "str2expression", 1, true)?;
    str2lang(cx, call, args.root(0), false, out)
}

/// `do_str2lang`: `R_ParseVector(args, -1, &status, "<text>")` of the
/// character vector `text` (each element a line), its parse errors those
/// of `parse(text = )` against the closure's call (gram.y's conditions
/// signalled from inside the parse); `to_lang`: str2lang's one expression.
/// The encoding is known (UTF-8 in a UTF-8 session) only when every
/// non-ASCII element's is (do_parse's rule).
// R: coerce.c:do_str2lang
fn str2lang(cx: &mut Cx, call: Root<'_>, text: Root<'_>, to_lang: bool, out: Out<'_>) -> RResult<()> {
    if text.bind(cx).sexptype() != STRSXP {
        return Err(cx.error_call(Some(call), "argument must be character"));
    }
    let n = text.bind(cx).len().unwrap_or(0);
    if to_lang && n != 1 {
        return Err(cx.error_call(Some(call), "argument must be a character string"));
    }
    if !to_lang && n == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_expression(0)?.finish().into()));
    }
    let mut all_known = true;
    // R_TextBufferInit: every element translated, followed by a newline
    let mut src = Vec::new();
    {
        let v = text.bind(cx).as_vector::<Char<'_>>().unwrap();
        for i in 0..v.len() {
            let c = v.get(i);
            if all_known && c.enc() == robigo_rtcore::Encoding::Native && !c.is_ascii() {
                all_known = false;
            }
            match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale()) {
                Ok(b) => src.extend_from_slice(&b),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
            src.push(b'\n');
        }
    }
    let known = all_known && cx.locale().utf8;
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let res = o.root();
        parse_text(cx, &src, known, -1, "<text>", None, None, o)?;
        let ans = res.bind(cx);
        if !to_lang {
            out.set(cx, ans);
            return Ok(());
        }
        let k = ans.len().unwrap_or(0);
        if k != 1 {
            return Err(cx.error_call(Some(call), &format!("parsing result not of length one, but {k}")));
        }
        let e = ans.as_vector::<Ref<'_>>().unwrap().get(0);
        out.set(cx, e);
        Ok(())
    })
}

/// `R_ParseVector`'s parse of `src` with `parseError`'s messages. With
/// `conn`, what lies past the end of what R_Parse reads (the n-th
/// expression's terminator, the offending token, or all of `src`) is given
/// back to that connection.
// R: gram.y:R_Parse, source.c:parseError
fn parse_text(
    cx: &mut Cx,
    src: &[u8],
    known_utf8: bool,
    num: i32,
    srcname: &str,
    srcfile: Option<Root<'_>>,
    conn: Option<ConnRead>,
    out: Out<'_>,
) -> RResult<()> {
    let text = robigo_syntax::lexable(src);
    let source = robigo_syntax::Source::new(&text, src).known_to_be_utf8(known_utf8);
    let arena = robigo_syntax::Arena::new();
    let (warnings, in_string, directives) = match robigo_syntax::lexer::Lexer::new(source).lex() {
        // the string bytes only for source references (their positions and
        // the error's srcfile)
        Ok(l) => {
            let m = if srcfile.is_some() { crate::reader::string_bytes(&l.toks, src) } else { Vec::new() };
            (l.warnings, m, l.line_directives)
        }
        Err(_) => (Vec::new(), vec![false; if srcfile.is_some() { src.len() } else { 0 }], Vec::new()),
    };
    // `conn`: the open file connection the text came from ([`ConnRead`]).
    // R_ParseConn reads it through con_getc, so whatever the parse signals
    // (a lexer warning, the error, a classed condition) finds the
    // connection where the parse stopped reading: the rest is given back
    // first. (A lexer warning is raised in GNU R
    // while the lexer is at its token, before the rest of the statement is
    // read; here it comes after the statement, so a handler that reads the
    // connection finds it at the statement's end.) False when the rest
    // could not be given back: that is reported after the lexer's warnings,
    // in place of the parse error ([`lost_rest`]).
    // R: gram.y:R_ParseConn, con_getc
    let give_back = |cx: &mut Cx, consumed: usize| -> RResult<bool> {
        match &conn {
            Some(c) if c.demand => {
                let unread_mapped = if consumed < c.read { &src[consumed..c.read] } else { &[] };
                let (unread_raw, raw_lens) = if let Some(&base_off) = c.demand_raw_offsets.get(consumed)
                    && let Some(raw_slice) = c.raw.get(base_off..)
                {
                    let end = c.demand_raw_offsets.len().min(c.read);
                    let mut lens = Vec::with_capacity(end.saturating_sub(consumed));
                    for i in consumed..end {
                        let cur = c.demand_raw_offsets[i];
                        let next = c.demand_raw_offsets.get(i + 1).copied().unwrap_or(c.raw.len());
                        lens.push(next.saturating_sub(cur).min(u16::MAX as usize) as u16);
                    }
                    (raw_slice, lens)
                } else {
                    (&[][..], Vec::new())
                };
                crate::connections::push_unread_bytes(cx, c.ifile, unread_mapped, unread_raw, &raw_lens)?;
                Ok(true)
            }
            Some(c) => match c.rest(src, consumed) {
                Some((0, None)) if c.snap.is_none() => Ok(true),
                Some((k, held)) => crate::connections::unread(cx, c.ifile, k, held, &c.raw, c.snap.as_ref()),
                None => Ok(false),
            },
            None => Ok(true),
        }
    };
    let lost_rest = |cx: &mut Cx| cx.error("robigo: parse() could not leave the rest of the connection unread");
    let signal = |cx: &mut Cx, upto: usize| -> RResult<()> {
        for w in warnings.iter().filter(|w| (w.at as usize) <= upto) {
            cx.warning(&w.message)?;
        }
        Ok(())
    };
    // R_Parse stops after the n-th expression: what follows is not parsed
    // (how far the lexer had read at an error: an action's lookahead)
    let mut frontier = None;
    let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
    let parsed = robigo_syntax::parser::Parser::new(&arena, source).and_then(|p| {
        let mut p = p.with_stack_check(&stack_ok);
        match p.program_n(if num < 0 { usize::MAX } else { num as usize }) {
            Ok(exprs) => Ok((exprs, p.consumed_end())),
            Err(e) => {
                frontier = Some((p.error_frontier(), p.error_read_to(&e)));
                Err(e)
            }
        }
    });
    let (exprs, end) = match parsed {
        Ok(r) => r,
        Err(e) => {
            crate::reader::check_non_ascii_locale(cx, src)?;
            let mut gave = true;
            if !e.incomplete {
                // where the lexer stopped: through the error token and what
                // it looked at past it, an action's lookahead, or the
                // character an escape rejected. (`frontier` is always set:
                // the lexer folds its errors into invalid tokens, so
                // Parser::new does not fail; the fallback is the error's
                // end.)
                // (past the text when the lexer fetched the end of input,
                // and a held end with it: nothing to give back)
                let consumed = frontier.map_or(e.end.max(e.offset).min(src.len()), |f| f.1);
                gave = give_back(cx, consumed)?;
            }
            signal(cx, if e.incomplete { usize::MAX } else { frontier.map_or(e.offset, |f| f.0) })?;
            // (raised in place of the parse error: raising that signals it,
            // and an exiting handler is on its way)
            if !gave {
                return Err(lost_rest(cx));
            }
            return Err(match e.style {
                robigo_syntax::ErrorStyle::Grammar => cx.error(&robigo_syntax::format_parse_error(source, srcname, &e)),
                robigo_syntax::ErrorStyle::RError => cx.error(&e.message),
                robigo_syntax::ErrorStyle::Condition => {
                    // getFilename at the raise: where the lexer has read to
                    let at = frontier.map_or(e.offset, |f| f.0).max(e.offset);
                    let f = crate::reader::error_filename(cx, src, known_utf8, srcfile, &in_string, &directives, at);
                    crate::parse_cond::signal(cx, source, &e, &String::from_utf8_lossy(&f))
                }
            });
        }
    };
    crate::reader::check_non_ascii_locale(cx, src)?;
    // the lexer's warnings up to the last expression's terminator
    let consumed = if num < 0 { src.len() } else { end };
    // with fewer than `n` expressions (or no `n`), R_Parse read on to the
    // end of input: a held end (a final CR's) was read too, and nothing is
    // left to give back
    let ran_out = num < 0 || exprs.len() < num as usize;
    let gave = give_back(cx, if ran_out { usize::MAX } else { consumed })?;
    signal(cx, if num < 0 { usize::MAX } else { end.saturating_sub(1) })?;
    if !gave {
        return Err(lost_rest(cx));
    }
    match srcfile {
        // what the parse read, no further: R_Parse stops after the n-th
        // expression, so its wholeSrcref ends there and a later `#line` is
        // unread
        Some(f) => {
            let read = &src[..consumed];
            let dirs = &directives[..directives.partition_point(|d| d.at <= read.len())];
            crate::reader::lower_all_src(cx, read, &exprs, known_utf8, f, &in_string[..read.len()], dirs, out)?;
            attach_parse_data(cx, read, f)?;
            Ok(())
        }
        None => crate::reader::lower_all(cx, &exprs, known_utf8, out),
    }
}

/// R: gram.y:finalizeData — attach `parseData` to `srcfile` when
/// `getOption("keep.parse.data")` is TRUE.
#[cold]
#[inline(never)]
fn attach_parse_data(cx: &mut Cx, read: &[u8], srcfile: Root<'_>) -> RResult<()> {
    if srcfile.bind(cx).sexptype() != ENVSXP {
        return Ok(());
    }
    let keep = cx.scope(|cx, s| -> RResult<i32> {
        let opt = robigo_rtbuiltins::options::get_option(cx, s, b"keep.parse.data")?;
        Ok(robigo_rtbuiltins::coerce::vector::as_logical(cx, opt.bind(cx)))
    })?;
    if keep != 1 {
        return Ok(());
    }
    let src_str = String::from_utf8_lossy(read);
    let records = match robigo_syntax::parse_data::record_parse_data(&src_str) {
        Ok(r) => r,
        Err(msg) => return Err(cx.error(&msg)),
    };
    let n = records.len();
    let mut data = Vec::with_capacity(n * 8);
    for r in &records {
        data.extend([
            r.line1 as i32,
            r.col1 as i32,
            r.line2 as i32,
            r.col2 as i32,
            i32::from(r.terminal()),
            r.token as i32,
            r.id as i32,
            r.parent,
        ]);
    }
    cx.scope(|cx, s| {
        let obj = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_copy(&data)?;
                let dim = cx.alloc_copy(&[8i32, n as i32])?.finish();
                let mut toks = cx.alloc_vector::<Char<'_>>(n)?;
                let mut texts = cx.alloc_vector::<Char<'_>>(n)?;
                let enc =
                    if cx.locale().utf8 { robigo_rtcore::Encoding::Utf8 } else { robigo_rtcore::Encoding::Native };
                for (i, r) in records.iter().enumerate() {
                    toks.set(i, cx.mk_char(r.token_name().as_bytes(), robigo_rtcore::Encoding::Native)?);
                    let t_enc = if r.text.is_ascii() { robigo_rtcore::Encoding::Native } else { enc };
                    texts.set(i, cx.mk_char(r.text.as_bytes(), t_enc)?);
                }
                let mut cls = cx.alloc_vector::<Char<'_>>(1)?;
                cls.set(0, cx.mk_char(b"parseData", robigo_rtcore::Encoding::Native)?);
                let mut a = robigo_rtbuiltins::attrib::Attrs::new();
                a.install(robigo_rtbuiltins::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Dim), value: dim.into() });
                a.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"tokens")?, value: toks.finish().into() });
                a.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"text")?, value: texts.finish().into() });
                a.install(robigo_rtbuiltins::attrib::Attr {
                    tag: cx.sym(robigo_rtcore::RSym::Class),
                    value: cls.finish().into(),
                });
                a.apply(cx, &mut v)?;
                v.set_object(true);
                Ok(v.finish().into())
            })
        })?;
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"parseData")?.into())))?;
        cx.define_var(sym, obj, srcfile)
    })
}

/// `do_edit(call, op, args, rho)` (`src/main/edit.c`; called via `.External2(C_edit, ...)`).
// R: edit.c:do_edit
#[cold]
#[inline(never)]
pub fn do_edit(cx: &mut Cx, call: Root<'_>, args: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        // Unpack pairlist (x, fn, title, ed) — checkArity == 4
        let mut items = Vec::with_capacity(4);
        {
            let mut cur = args.bind(cx);
            while let Some(c) = cur.as_cons() {
                items.push(s.root(cx, c.car()));
                cur = c.cdr();
            }
        }
        do_edit_args(cx, call, &items, out)
    })
}

/// Pure-Rust entry point for `utils:::C_edit` (`.External2(C_edit, x, fn, title, ed)`).
// R: edit.c:do_edit
#[cold]
#[inline(never)]
pub fn do_edit_args(cx: &mut Cx, call: Root<'_>, items: &[Root<'_>], out: Out<'_>) -> RResult<()> {
    use std::io::Write as _;
    cx.scope(|cx, s| {
        if items.len() != 4 {
            return Err(
                cx.error_call(Some(call), &format!("{} arguments passed to 'edit' which requires 4", items.len()))
            );
        }
        let (x, fn_arg, _title, ed_arg) = (items[0], items[1], items[2], items[3]);
        let envir = {
            let xv = x.bind(cx);
            if xv.sexptype() == CLOSXP {
                match xv.view() {
                    robigo_rtcore::View::Closure(cl) => s.root(cx, cl.env()),
                    _ => s.root(cx, cx.nil()),
                }
            } else {
                s.root(cx, cx.nil())
            }
        };
        let fn_str = {
            let fv = fn_arg.bind(cx);
            if fv.sexptype() != STRSXP || fv.len().unwrap_or(0) == 0 {
                return Err(cx.error("invalid argument to edit()"));
            }
            let c = fv.as_vector::<Char<'_>>().unwrap().get(0);
            String::from_utf8_lossy(c.bytes()).into_owned()
        };
        let filename = if !fn_str.is_empty() {
            fn_str
        } else {
            let td = cx
                .temp_dir()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());
            format!("{td}/Redit.R")
        };
        let expanded = expand_tilde_path(&filename);
        if x.bind(cx) != cx.nil() {
            let mut f =
                std::fs::File::create(&expanded).map_err(|_| cx.error_call(Some(call), "unable to open file"))?;
            // R: edit.c:124: deparse1(x, 0, FORSOURCING) where FORSOURCING = 95
            const FORSOURCING: i32 = 95;
            let dep = crate::deparse::deparse1(cx, x.bind(cx), false, FORSOURCING)
                .map_err(|e| cx.error_call(Some(call), &e))?;
            for line in dep.lines {
                f.write_all(&line)
                    .and_then(|()| f.write_all(b"\n"))
                    .map_err(|_| cx.error_call(Some(call), "unable to open file"))?;
            }
        }
        let cmd = {
            let ev = ed_arg.bind(cx);
            if ev.sexptype() != STRSXP || ev.len().unwrap_or(0) == 0 {
                return Err(cx.error_call(Some(call), "argument 'editor' type not valid"));
            }
            let c = ev.as_vector::<Char<'_>>().unwrap().get(0);
            String::from_utf8_lossy(c.bytes()).into_owned()
        };
        if cmd.is_empty() {
            return Err(cx.error_call(Some(call), "argument 'editor' is not set"));
        }
        let editcmd = format!("'{cmd}' '{filename}'");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(&editcmd)
            .status()
            .map_err(|_| cx.error_call(Some(call), &format!("problem with running editor {cmd}")))?;
        if !status.success() {
            return Err(cx.error_call(Some(call), &format!("problem with running editor {cmd}")));
        }
        // R: edit.c:176-186
        let keep_source = robigo_rtbuiltins::options::get_option(cx, s, b"keep.source")
            .map(|opt| robigo_rtbuiltins::coerce::vector::as_logical(cx, opt.bind(cx)))
            .unwrap_or(0);
        let srcfile = if keep_source == 1 {
            let base = s.root(cx, cx.base_env());
            let read_lines_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"readLines")?.into())))?;
            let path_s = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, cx.mk_char(expanded.as_bytes(), robigo_rtcore::Encoding::Native)?);
                    Ok(v.finish().into())
                })
            })?;
            let rl_call = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let tail = cx.cons(path_s.bind(cx), cx.nil())?;
                    cx.lcons(read_lines_sym.bind(cx), tail)
                })
            })?;
            let lines = s.capture(cx, |cx, o| crate::eval::eval(cx, rl_call, base, o))?;
            let sfc_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"srcfilecopy")?.into())))?;
            let tmp_s = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, cx.mk_char(b"<tmp>", robigo_rtcore::Encoding::Native)?);
                    Ok(v.finish().into())
                })
            })?;
            let sfc_call = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let t2 = cx.cons(lines.bind(cx), cx.nil())?;
                    let t1 = cx.cons(tmp_s.bind(cx), t2)?;
                    cx.lcons(sfc_sym.bind(cx), t1)
                })
            })?;
            Some(s.capture(cx, |cx, o| crate::eval::eval(cx, sfc_call, base, o))?)
        } else {
            None
        };
        let bytes = std::fs::read(&expanded).map_err(|_| cx.error_call(Some(call), "unable to open file to read"))?;
        let (mut src, _) = map_line_ends(bytes);
        if !src.is_empty() && !src.ends_with(b"\n") {
            src.push(b'\n');
        }
        let known_utf8 = cx.locale().utf8;
        let text = robigo_syntax::lexable(&src);
        let source = robigo_syntax::Source::new(&text, &src).known_to_be_utf8(known_utf8);
        let arena = robigo_syntax::Arena::new();
        let (warnings, in_string, directives) = match robigo_syntax::lexer::Lexer::new(source).lex() {
            Ok(l) => {
                let m = if srcfile.is_some() { crate::reader::string_bytes(&l.toks, &src) } else { Vec::new() };
                (l.warnings, m, l.line_directives)
            }
            Err(_) => (Vec::new(), vec![false; if srcfile.is_some() { src.len() } else { 0 }], Vec::new()),
        };
        let mut frontier = None;
        let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
        let parsed = robigo_syntax::parser::Parser::new(&arena, source).and_then(|p| {
            let mut p = p.with_stack_check(&stack_ok);
            match p.program_n(usize::MAX) {
                Ok(exprs) => Ok(exprs),
                Err(e) => {
                    frontier = Some(p.error_frontier());
                    Err(e)
                }
            }
        });
        let exprs = match parsed {
            Ok(exprs) => {
                for w in &warnings {
                    cx.warning(&w.message)?;
                }
                exprs
            }
            Err(e) => {
                let upto = if e.incomplete { usize::MAX } else { frontier.unwrap_or(e.offset) };
                for w in warnings.iter().filter(|w| (w.at as usize) <= upto) {
                    cx.warning(&w.message)?;
                }
                if matches!(e.style, robigo_syntax::ErrorStyle::Condition) {
                    let at = frontier.unwrap_or(e.offset).max(e.offset);
                    let f = crate::reader::error_filename(cx, &src, known_utf8, srcfile, &in_string, &directives, at);
                    return Err(crate::parse_cond::signal(cx, source, &e, &String::from_utf8_lossy(&f)));
                }
                let line = src[..e.offset.min(src.len())].iter().filter(|&&b| b == b'\n').count() + 1;
                return Err(cx.error_call(
                    Some(call),
                    &format!("{} occurred on line {}\n use a command like\n x <- edit()\n to recover", e.message, line),
                ));
            }
        };
        let parsed_exprs = s.capture(cx, |cx, o| match srcfile {
            Some(f) => {
                let dirs = &directives[..directives.partition_point(|d| d.at <= src.len())];
                crate::reader::lower_all_src(cx, &src, &exprs, known_utf8, f, &in_string[..src.len()], dirs, o)?;
                attach_parse_data(cx, &src, f)
            }
            None => crate::reader::lower_all(cx, &exprs, known_utf8, o),
        })?;
        // R: edit.c:200-208: evaluate each expression in R_GlobalEnv
        let global = s.root(cx, cx.global_env());
        let n = parsed_exprs.bind(cx).len().unwrap_or(0);
        let result = s.root(cx, cx.nil());
        for j in 0..n {
            let ej = match parsed_exprs.bind(cx).view() {
                robigo_rtcore::View::Expr(v) => s.root(cx, v.get(j)),
                _ => unreachable!("robigo: expression vector"),
            };
            let val = s.capture(cx, |cx, o| crate::eval::eval(cx, ej, global, o))?;
            result.replace_from(cx, val);
        }
        // R: edit.c:209-210: if (TYPEOF(x) == CLOSXP && envir != R_NilValue) SET_CLOENV(x, envir)
        if result.bind(cx).sexptype() == CLOSXP && envir.bind(cx) != cx.nil() {
            let f = result.bind(cx).sexp();
            // SAFETY: `f` is a rooted CLOSXP, `envir` is a rooted ENVSXP.
            #[allow(unsafe_code)]
            unsafe {
                crate::jit::decompile(cx, f);
                f.set_tag(envir.bind(cx).sexp());
            }
        }
        out.set(cx, result.bind(cx));
        Ok(())
    })
}

fn expand_tilde_path(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    p.to_string()
}
