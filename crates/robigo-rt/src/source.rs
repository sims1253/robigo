//! source.c's `parse()` (L2): `.Internal(parse(file, n, text, prompt,
//! srcfile, encoding))` over robigo-syntax, from text or a connection.
//!
//! Not yet, each an error saying so: parsing from the console, `n` on an
//! open connection that is not a file or has pushed-back input, and
//! `encoding = "latin1"` in a single-byte locale.

use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Ref, Root, View};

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
                let fl = crate::connections::flags(cx, ifile)?;
                if !fl.canread {
                    return Err(cx.error("cannot read from this connection"));
                }
                let num = if num == i32::MIN { -1 } else { num };
                // Single-pass fast path for seekable, text-mode regular files
                // parsed to EOF (`num < 0`): avoids byte-by-byte `Rconn_fgetc`
                // on `source()` / `parse(file)`. For an already-open file
                // (`wasopen`), snapshot the read-ahead buffer first; if the
                // parse hits an error or lexer warning (or non-ASCII in a
                // non-UTF-8 locale), rewind to the exact pre-read position and
                // fall through to `parse_conn_demand` so the stream cursor and
                // warning timing match GNU R byte-for-byte.
                if num < 0
                    && fl.text
                    && crate::connections::is_file(cx, ifile)?
                    && !crate::connections::has_inconv(cx, ifile)?
                    && !crate::connections::has_push_back(cx, ifile)?
                    && (!wasopen || !crate::connections::has_pending_fgetc(cx, ifile)?)
                {
                    let snap = if wasopen { crate::connections::snapshot_buff(cx, ifile)? } else { None };
                    let (given, raw) = crate::connections::read_to_end(cx, ifile)?;
                    let mut owned: Option<Vec<u8>> = None;
                    let src: &[u8] = if given.is_empty() && !raw.contains(&b'\r') {
                        if !raw.is_empty() && !raw.ends_with(b"\n") {
                            let mut v = Vec::with_capacity(raw.len() + 1);
                            v.extend_from_slice(&raw);
                            v.push(b'\n');
                            owned.insert(v)
                        } else {
                            &raw
                        }
                    } else {
                        let mapped = map_line_ends(raw.clone());
                        let mut v = if given.is_empty() {
                            mapped
                        } else if mapped.is_empty() {
                            given
                        } else {
                            [given, mapped].concat()
                        };
                        if !v.is_empty() && !v.ends_with(b"\n") {
                            v.push(b'\n');
                        }
                        owned.insert(v)
                    };
                    if let Some(remaining_out) =
                        parse_text_inner(cx, src, known_utf8, num, &srcname, srcfile, false, wasopen, out)?
                    {
                        // `wasopen` and the fast path declined (syntax error,
                        // lexer warning, or non-UTF-8 non-ASCII): rewind and
                        // run the byte-exact streaming parser.
                        let _ = crate::connections::unread(cx, ifile, raw.len(), None, &raw, snap.as_ref())?;
                        return parse_conn_demand(cx, ifile, known_utf8, num, &srcname, srcfile, remaining_out);
                    }
                    return Ok(());
                }
                parse_conn_demand(cx, ifile, known_utf8, num, &srcname, srcfile, out)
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
        parse_text(cx, &src, known, num, &srcname, srcfile, false, out)
    })
}

/// Read a connection on demand (byte by byte through `Rconn_fgetc`) for
/// non-file, encoded, or pushed-back connections, stopping at the exact byte
/// where `num` expressions finish, EOF is reached, or the first lexical/syntax
/// error occurs.
// R: gram.y:R_ParseConn, con_getc
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn parse_conn_demand(
    cx: &mut Cx,
    ifile: i32,
    known_utf8: bool,
    num: i32,
    srcname: &str,
    srcfile: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    let limit = if num < 0 { usize::MAX } else { num as usize };
    if limit == 0 {
        return parse_text(cx, b"", known_utf8, 0, srcname, srcfile, false, out);
    }
    let arena = robigo_syntax::Arena::new();
    let utf8_locale = cx.locale().utf8;
    let stack_ok = cx.c_stack_headroom_checker(crate::lower::PARSE_STACK_HEADROOM);
    let mut on_event = |ev: robigo_syntax::StreamEvent<'_>| match ev {
        robigo_syntax::StreamEvent::Getc => crate::connections::fgetc_demand(cx, ifile),
        robigo_syntax::StreamEvent::Warn(msg) => {
            cx.warning(msg)?;
            Ok(None)
        }
    };
    let (mut src, hit_eof) =
        robigo_syntax::stream_program_n(&arena, limit, known_utf8, utf8_locale, &stack_ok, &mut on_event)?;
    if hit_eof && !src.is_empty() && !src.ends_with(b"\n") {
        src.push(b'\n');
    }
    parse_text(cx, &src, known_utf8, num, srcname, srcfile, true, out)
}

/// `Rconn_fgetc`'s line ends over the stream bytes `raw`: CR or CRLF -> LF.
// R: connections.c:Rconn_fgetc
fn map_line_ends(raw: Vec<u8>) -> Vec<u8> {
    if !raw.contains(&b'\r') {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\r' {
            out.push(b'\n');
            i += 1;
            if i < raw.len() && raw[i] == b'\n' {
                i += 1;
            }
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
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
        parse_text(cx, &src, known, -1, "<text>", None, false, o)?;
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
#[allow(clippy::too_many_arguments)]
fn parse_text(
    cx: &mut Cx,
    src: &[u8],
    known_utf8: bool,
    num: i32,
    srcname: &str,
    srcfile: Option<Root<'_>>,
    warnings_already_signaled: bool,
    out: Out<'_>,
) -> RResult<()> {
    let _ = parse_text_inner(cx, src, known_utf8, num, srcname, srcfile, warnings_already_signaled, false, out)?;
    Ok(())
}

/// Inner implementation of [`parse_text`]. When `defer_on_issue` is true,
/// returns `Ok(Some(out))` without signaling any error or warning if lexing or
/// parsing produces an error, any lexer warning, or non-ASCII bytes in a
/// non-UTF-8 locale, letting the caller rewind an open file connection and
/// fall back to [`parse_conn_demand`]. Returns `Ok(None)` when `out` was filled.
#[allow(clippy::too_many_arguments)]
fn parse_text_inner<'s>(
    cx: &mut Cx,
    src: &[u8],
    known_utf8: bool,
    num: i32,
    srcname: &str,
    srcfile: Option<Root<'_>>,
    warnings_already_signaled: bool,
    defer_on_issue: bool,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    if defer_on_issue && !cx.locale().utf8 && !src.is_ascii() {
        return Ok(Some(out));
    }
    let text = robigo_syntax::lexable(src);
    let source = robigo_syntax::Source::new(&text, src).known_to_be_utf8(known_utf8).utf8_locale(cx.locale().utf8);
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
    let signal = |cx: &mut Cx, upto: usize| -> RResult<()> {
        if warnings_already_signaled {
            return Ok(());
        }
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
        Ok(r) => {
            if defer_on_issue && !warnings.is_empty() {
                return Ok(Some(out));
            }
            r
        }
        Err(e) => {
            if defer_on_issue {
                return Ok(Some(out));
            }
            if !matches!(e.style, robigo_syntax::ErrorStyle::RError | robigo_syntax::ErrorStyle::Condition) {
                crate::reader::check_non_ascii_locale(cx, src)?;
            }
            if let Some(f) = srcfile {
                cx.scope(|cx, s| crate::reader::attach_parse_data(cx, s, src, known_utf8, f, true))?;
            }
            signal(cx, if e.incomplete { usize::MAX } else { frontier.map_or(e.offset, |f| f.0) })?;
            return Err(match e.style {
                robigo_syntax::ErrorStyle::Grammar => cx.error(&robigo_syntax::format_parse_error(source, srcname, &e)),
                robigo_syntax::ErrorStyle::RError => {
                    if matches!(e.subclass, "embeddedNul" | "embeddedNulBytes")
                        && let robigo_syntax::ConditionValue::Str(ref bytes) = e.value
                    {
                        let enc = if e.subclass == "embeddedNulBytes" || !known_utf8 {
                            robigo_rtcore::Encoding::Native
                        } else {
                            robigo_rtcore::Encoding::Utf8
                        };
                        // R: envir.c:mkCharLenCE marks ASCII strings CE_NATIVE, while
                        // printutils.c:EncodeString converts non-ASCII CE_UTF8 in a
                        // non-UTF-8 locale via utf8towcs, which stops at the first NUL.
                        let slice = if enc == robigo_rtcore::Encoding::Utf8 && !cx.locale().utf8 && !bytes.is_ascii() {
                            &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
                        } else {
                            bytes.as_slice()
                        };
                        cx.error(&format!("embedded nul in string: '{}'", cx.encode_char(slice, enc)))
                    } else {
                        cx.error(&e.message)
                    }
                }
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
    signal(cx, if num < 0 { usize::MAX } else { end.saturating_sub(1) })?;
    match srcfile {
        // what the parse read, no further: R_Parse stops after the n-th
        // expression, so its wholeSrcref ends there and a later `#line` is
        // unread
        Some(f) => {
            let read = &src[..consumed];
            let dirs = &directives[..directives.partition_point(|d| d.at <= read.len())];
            crate::reader::lower_all_src(cx, read, &exprs, known_utf8, f, &in_string[..read.len()], dirs, out)?;
        }
        None => crate::reader::lower_all(cx, &exprs, known_utf8, out)?,
    }
    Ok(None)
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
                .unwrap_or_else(|| robigo_inputs::temp_dir().to_string_lossy().into_owned());
            format!("{td}/Redit.R")
        };
        let expanded = expand_tilde_path(&filename);
        if x.bind(cx) != cx.nil() {
            let mut f =
                robigo_inputs::create(&expanded).map_err(|_| cx.error_call(Some(call), "unable to open file"))?;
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
        // (ptr_R_EditFile, when an embedding application set it: not called)
        cx.check_front_end(robigo_rtcore::Unhonoured::EditFile)?;
        let editcmd = format!("'{cmd}' '{filename}'");
        let status = robigo_inputs::command("sh", robigo_inputs::Why::blocks("edit(): the editor"))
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
        let bytes =
            robigo_inputs::read(&expanded).map_err(|_| cx.error_call(Some(call), "unable to open file to read"))?;
        let mut src = map_line_ends(bytes);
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
                crate::reader::lower_all_src(cx, &src, &exprs, known_utf8, f, &in_string[..src.len()], dirs, o)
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
        && let Ok(home) = robigo_inputs::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    p.to_string()
}
