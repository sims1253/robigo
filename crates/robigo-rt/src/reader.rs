use robigo_heap::types::{ENVSXP, LISTSXP, VECSXP};
use robigo_rtcore::{Char, Cx, Encoding, Out, RResult, Ref, Root};
use robigo_syntax::parse_data::ParseDataInput;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ParseStatus {
    Null = 0,
    Ok = 1,
    Incomplete = 2,
    Error = 3,
    Eof = 4,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseFailure {
    /// `R_ParseError`: the line of the error, gram.y's `int` as `#line`
    /// directives number it (1-based without one; zero or negative after
    /// one).
    pub line: i32,
    pub col: usize,
    pub message: String,
}

/// `R_ParseVector(text, n, &status, R_NilValue)`: parse the lines of the
/// character vector `text` (each element one line, `translateChar`ed) and
/// write to `out` an expression vector of the first `n` expressions (all of
/// them when `n < 0`), or `R_NilValue` when the status is not
/// [`ParseStatus::Ok`]. The lexer's warnings are signalled as GNU R's
/// parser signals them (`warning()`), before the result is known.
///
/// `text` must be a character vector (GNU R's callers check; this panics
/// on anything else).
// R: source.c:R_ParseVector, gram.y:R_Parse, R_TextBufferInit
pub fn parse_vector(cx: &mut Cx, text: Root<'_>, n: i32, out: Out<'_>) -> RResult<(ParseStatus, Option<ParseFailure>)> {
    // R_TextBufferInit: every element translated, followed by a newline
    let mut src = Vec::new();
    {
        let loc = cx.locale();
        let v = text.bind(cx).as_vector::<Char<'_>>().expect("robigo: R_ParseVector of a non-character vector");
        for i in 0..v.len() {
            let s = robigo_rtbuiltins::coerce::text(v.get(i));
            match robigo_rtbuiltins::text::to_native(s, loc) {
                Ok(b) => src.extend_from_slice(&b),
                // R: sysutils.c:translateChar
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
            src.push(b'\n');
        }
    }
    parse_bytes(cx, &src, n, out)
}

/// [`parse_vector`] of source bytes in the native (UTF-8) encoding.
///
/// The lexer's warnings are those of the tokens GNU R's parse reads: R_Parse
/// lexes on demand, expression by expression, so it stops after the `n`-th
/// expression's terminator, and a syntax error stops it at the token it
/// rejects (the warnings before it are still signalled).
// R: gram.y:R_Parse, R_Parse1
pub fn parse_bytes(cx: &mut Cx, src: &[u8], n: i32, out: Out<'_>) -> RResult<(ParseStatus, Option<ParseFailure>)> {
    let text = robigo_syntax::lexable(src);
    // known_to_be_utf8: the session's (mkString2's UTF-8 mark)
    let source = robigo_syntax::Source::new(&text, src).known_to_be_utf8(cx.locale().utf8);
    let arena = robigo_syntax::Arena::new();
    // every token's warnings with their positions (the lexer never fails:
    // a lexical error is a token the parser rejects)
    let mut parser = robigo_syntax::parser::Parser::new(&arena, source);
    let warnings = parser.as_mut().map(|p| std::mem::take(&mut p.warnings)).unwrap_or_default();
    let signal = |cx: &mut Cx, upto: usize| -> RResult<()> {
        for w in warnings.iter().filter(|w| (w.at as usize) <= upto) {
            cx.warning(&w.message)?;
        }
        Ok(())
    };
    // (how far the lexer had read at an error: an action's lookahead)
    let mut frontier = None;
    let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
    let parsed = parser.and_then(|p| {
        let mut p = p.with_stack_check(&stack_ok);
        p.program().inspect_err(|_| frontier = Some(p.error_frontier()))
    });
    let exprs = match parsed {
        Ok(r) => r,
        Err(e) => {
            if n >= 0 {
                // R_Parse stops after the n-th expression, so an error
                // after it is no error there; this parse does not stop.
                return Err(
                    cx.error("robigo: R_ParseVector with n >= 0 on text with a parse error is not implemented yet")
                );
            }
            check_non_ascii_locale(cx, src)?;
            // raiseParseError/raiseLexError signal from inside the parse
            if e.style == robigo_syntax::ErrorStyle::Condition {
                signal(cx, frontier.unwrap_or(e.offset))?;
                return Err(crate::parse_cond::signal(cx, source, &e, crate::parse_cond::NO_SRCFILE));
            }
            let (line, col) = robigo_syntax::error_line_col(source, &e);
            let status = if e.incomplete { ParseStatus::Incomplete } else { ParseStatus::Error };
            signal(cx, if e.incomplete { usize::MAX } else { frontier.unwrap_or(e.offset) })?;
            out.set(cx, cx.nil());
            return Ok((status, Some(ParseFailure { line, col, message: e.message })));
        }
    };
    let take = if n < 0 { exprs.len() } else { exprs.len().min(n as usize) };
    check_non_ascii_locale(cx, src)?;
    // the tokens up to the next expression's start (its terminator and
    // what separates them carry no warnings)
    signal(cx, if take < exprs.len() { (exprs[take].span().start as usize).saturating_sub(1) } else { usize::MAX })?;
    lower_all(cx, &exprs[..take], cx.locale().utf8, out)?;
    Ok((ParseStatus::Ok, None))
}

pub fn lower_all(cx: &mut Cx, exprs: &[robigo_syntax::Expr<'_>], known: bool, out: Out<'_>) -> RResult<()> {
    crate::lower::build_lower(cx, out, |cx| {
        let mut v = cx.alloc_expression(exprs.len())?;
        for (i, e) in exprs.iter().enumerate() {
            let x = crate::lower::lower_known(cx, e, known)?;
            // SAFETY: fresh, reachable from the expression vector from here;
            // nothing collects under `&Cx`.
            #[allow(unsafe_code)]
            v.set(i, unsafe { Ref::from_sexp(x, cx) });
        }
        Ok(v.finish().into())
    })
}

// R: gram.y:R_Parse, attachSrcrefs, setParseFilename
pub fn lower_all_src(
    cx: &mut Cx,
    src: &[u8],
    exprs: &[robigo_syntax::Expr<'_>],
    known: bool,
    srcfile: Root<'_>,
    in_string: &[bool],
    directives: &[robigo_syntax::LineDirective],
    out: Out<'_>,
) -> RResult<()> {
    lower_with_parse_data(cx, src, exprs, known, srcfile, in_string, directives, None, out)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_with_parse_data(
    cx: &mut Cx,
    src: &[u8],
    exprs: &[robigo_syntax::Expr<'_>],
    known: bool,
    srcfile: Root<'_>,
    in_string: &[bool],
    directives: &[robigo_syntax::LineDirective],
    parse_data: Option<ParseDataInput<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    let pos =
        crate::srcref::Positions::new(src, known, cx.locale().utf8, |i| in_string.get(i) == Some(&true), directives);
    cx.scope(|cx, s| {
        let class = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"srcref", Encoding::Native)))?;
        let files = src_files(cx, s, &pos, srcfile, known)?;
        crate::lower::build_lower(cx, out, |cx| {
            let ctx = crate::lower::SrcCtx {
                src,
                pos: &pos,
                files: files.iter().map(|(at, f)| (*at, f.bind(cx).sexp())).collect(),
                class: class.bind(cx).sexp(),
                attached: std::cell::Cell::new(false),
            };
            let mut v = cx.alloc_expression(exprs.len())?;
            // SAFETY: fresh objects reachable from the vectors made here;
            // nothing collects under `&Cx`.
            #[allow(unsafe_code)]
            unsafe {
                let refs = cx.alloc_vector_raw(VECSXP, exprs.len())?;
                for (i, e) in exprs.iter().enumerate() {
                    let x = crate::lower::lower_in(cx, e, known, &ctx)?;
                    v.set(i, Ref::from_sexp(x, cx));
                    refs.set_elt(i, ctx.srcref(cx, e.span())?);
                }
                let v: Ref<'_> = v.finish().into();
                let last = src.len().saturating_sub(1);
                ctx.attach(cx, v.sexp(), refs, pos.end(), last)?;
                Ok(v)
            }
        })?;
        attach_parse_data(cx, s, src, known, srcfile, parse_data, false)
    })
}

/// R: gram.y:finalizeData — attach `parseData` matrix to `srcfile` when
/// `getOption("keep.parse.data")` is TRUE so `utils::getParseData` works.
pub(crate) fn attach_parse_data(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'_>,
    src: &[u8],
    known_utf8: bool,
    srcfile: Root<'_>,
    parse_data: Option<ParseDataInput<'_>>,
    partial: bool,
) -> RResult<()> {
    if srcfile.bind(cx).sexptype() != ENVSXP {
        return Ok(());
    }
    let opt = robigo_rtbuiltins::options::get_option(cx, s, b"keep.parse.data")?;
    if robigo_rtbuiltins::util::as_logical(cx, opt.bind(cx)) != 1 {
        return Ok(());
    }
    let res = if let Some(input) = parse_data {
        input.record(partial)
    } else if partial {
        robigo_syntax::parse_data::record_parse_data_partial_bytes(src, known_utf8, cx.locale().utf8)
    } else {
        robigo_syntax::parse_data::record_parse_data_bytes(src, known_utf8, cx.locale().utf8)
    };
    let Ok(records) = res else {
        return Ok(());
    };
    let n = records.len();
    let data = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<i32>(n * 8)?;
            let dim = cx.alloc_copy(&[8i32, n as i32])?.finish();
            let mut tokens = cx.alloc_vector::<Char<'_>>(n)?;
            let mut text = cx.alloc_vector::<Char<'_>>(n)?;
            // Keep handles local to this allocation attempt. A GC retry
            // creates a new cache with the new heap addresses.
            let mut names = [None; robigo_syntax::parse_data::TOKEN_COUNT];
            let empty = cx.blank_string();
            for (i, (column, rec)) in v.as_mut_slice().chunks_exact_mut(8).zip(&records).enumerate() {
                column.copy_from_slice(&[
                    rec.line1 as i32,
                    rec.col1 as i32,
                    rec.line2 as i32,
                    rec.col2 as i32,
                    i32::from(rec.terminal()),
                    rec.token as i32,
                    rec.id as i32,
                    rec.parent,
                ]);
                let name = &mut names[rec.token as usize];
                let token = match *name {
                    Some(c) => c,
                    None => {
                        let tn = rec.token_name().as_bytes();
                        let enc = if tn.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
                        *name.insert(cx.mk_char(tn, enc)?)
                    }
                };
                tokens.set(i, token);
                let tb = &rec.text;
                let enc = if !known_utf8 || tb.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
                text.set(i, if tb.is_empty() { empty } else { cx.mk_char(tb, enc)? });
            }
            let tokens = tokens.finish();
            let text = text.finish();
            let cls = cx.mk_string(b"parseData", Encoding::Native)?;
            let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
            attrs.install(robigo_rtbuiltins::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Dim), value: dim.into() });
            attrs.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"tokens")?, value: tokens.into() });
            attrs.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"text")?, value: text.into() });
            attrs.install(robigo_rtbuiltins::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Class), value: cls });
            attrs.apply(cx, &mut v)?;
            v.set_object(true);
            Ok(v.finish().into())
        })
    })?;
    let sym = cx.install_rooted(s, b"parseData")?;
    cx.define_var(sym, data, srcfile)?;
    Ok(())
}

// R: gram.y:setParseFilename
fn src_files<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    pos: &crate::srcref::Positions,
    srcfile: Root<'_>,
    known: bool,
) -> RResult<Vec<(usize, Root<'s>)>> {
    let first = s.root(cx, srcfile.bind(cx));
    let mut files: Vec<(usize, Root<'s>)> = vec![(0, first)];
    for a in &pos.aliases {
        let cur = files.last().unwrap().1;
        if filename_is(cx, cur, &a.filename) {
            continue;
        }
        let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), false, 0)))?;
        // mkString2: a non-ASCII name of a parse known to be UTF-8 is marked so
        let fenc = if known && !a.filename.is_ascii() { Encoding::Utf8 } else { Encoding::Native };
        let name = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(&a.filename, fenc)))?;
        let fsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"filename")?.into())))?;
        let osym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"original")?.into())))?;
        cx.define_var(fsym, name, env)?;
        cx.define_var(osym, srcfile, env)?;
        let klass = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<Char<'_>>(2)?;
                v.set(0, cx.mk_char(b"srcfilealias", Encoding::Native)?);
                v.set(1, cx.mk_char(b"srcfile", Encoding::Native)?);
                Ok(v.finish().into())
            })
        })?;
        set_class(cx, env, klass);
        files.push((a.from, env));
    }
    Ok(files)
}

/// The bytes inside the string tokens of `toks` (strings, raw strings,
/// backquoted names): where StringValue double-counts a multibyte
/// character's bytes and a `#line` is no directive. From the tokens, so a
/// parse that fails has them up to its error too.
pub(crate) fn string_bytes(toks: &[robigo_syntax::lexer::Token<'_>], src: &[u8], utf8_locale: bool) -> Vec<bool> {
    use robigo_syntax::lexer::Tok;
    // Positions consults this mask only for multibyte string characters.
    if !utf8_locale || src.is_ascii() {
        return Vec::new();
    }
    let mut m = vec![false; src.len()];
    for t in toks {
        let quoted = match &t.tok {
            Tok::Str(_) => true,
            Tok::Sym(_) => src.get(t.span.start as usize) == Some(&b'`'),
            _ => false,
        };
        if quoted {
            for b in m.iter_mut().take(t.span.end as usize).skip(t.span.start as usize) {
                *b = true;
            }
        }
    }
    m
}

/// Srcfile `f`'s `filename` (`R_findVar`: `f` and its enclosures, no
/// promise forced) when it is a character vector of positive length.
// R: gram.y:setParseFilename, getFilename (their R_findVar of "filename")
pub(crate) fn srcfile_filename(cx: &mut Cx, f: Root<'_>) -> Option<Vec<u8>> {
    if f.bind(cx).sexptype() != ENVSXP {
        return None;
    }
    cx.scope(|cx, s| {
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"filename")?.into()))).ok()?;
        let v = s.capture(cx, |cx, o| cx.find_var(sym, f, o)).ok()?;
        let c = v.bind(cx).as_vector::<Char<'_>>()?;
        (!c.is_empty()).then(|| c.get(0).bytes().to_vec())
    })
}

fn filename_is(cx: &mut Cx, f: Root<'_>, name: &[u8]) -> bool {
    srcfile_filename(cx, f).is_some_and(|n| n == name)
}

/// The `filename` of a parse error at byte `at` of `src` (gram.y's
/// getFilename): that of the srcfile in effect there, the parse's or a
/// `#line` alias read before `at` (setParseFilename makes an alias only
/// under an environment srcfile; else PS_SRCFILE is a string and the name
/// "<input>"), "<input>" when it is not a non-empty string.
// R: gram.y:getFilename, setParseFilename, processLineDirective
pub(crate) fn error_filename(
    cx: &mut Cx,
    src: &[u8],
    known: bool,
    srcfile: Option<Root<'_>>,
    in_string: &[bool],
    directives: &[robigo_syntax::LineDirective],
    at: usize,
) -> Vec<u8> {
    let Some(f) = srcfile.filter(|f| f.bind(cx).sexptype() == ENVSXP) else {
        return crate::parse_cond::NO_SRCFILE.as_bytes().to_vec();
    };
    let pos =
        crate::srcref::Positions::new(src, known, cx.locale().utf8, |i| in_string.get(i) == Some(&true), directives);
    // the last alias read before `at` names the file (an alias's filename
    // is its directive's string; one equal to the current name makes none,
    // and the name is the same)
    let name = match pos.aliases.iter().rev().find(|a| a.from <= at) {
        Some(a) => Some(a.filename.clone()),
        None => srcfile_filename(cx, f),
    };
    match name {
        Some(n) if !n.is_empty() => n,
        _ => crate::parse_cond::NO_SRCFILE.as_bytes().to_vec(),
    }
}

fn set_class(cx: &mut Cx, x: Root<'_>, klass: Root<'_>) {
    // SAFETY: rooted objects of this heap; the attribute list is fresh.
    #[allow(unsafe_code)]
    let _ = cx.retry_alloc(|cx| unsafe {
        let csym = cx.install(b"class")?.as_ref().sexp();
        let a = cx.alloc_node_raw(LISTSXP, klass.bind(cx).sexp(), cx.nil().sexp(), csym)?;
        let xs = x.bind(cx).sexp();
        xs.set_attrib(a);
        xs.set_object(true);
        Ok(())
    });
}

/// The console's statement `e`, parsed from the console buffer `src`,
/// lowered into `out` as R_Parse1Buffer's code-generating parse makes it:
/// with source references when `getOption("keep.source")` is TRUE (read
/// once per statement, as GNU R does). Its srcfile is a new environment;
/// when a srcref was attached (a `function`'s or a `{`'s), it becomes a
/// "srcfilecopy" with `filename` "" and `lines`, the buffer as one string.
// R: gram.y:R_Parse1Buffer
pub fn lower_console(cx: &mut Cx, src: &[u8], e: &robigo_syntax::Expr<'_>, out: Out<'_>) -> RResult<()> {
    let keep = cx.scope(|cx, s| {
        let o = robigo_rtbuiltins::options::get_option(cx, s, b"keep.source")?;
        robigo_rtbuiltins::util::as_bool(cx, o)
    })?;
    if !keep {
        return lower_one(cx, e, out);
    }
    // known_to_be_utf8: the session's (mkString2's UTF-8 mark)
    let known = cx.locale().utf8;
    let text = robigo_syntax::lexable(src);
    let source = robigo_syntax::Source::new(&text, src).known_to_be_utf8(known);
    let (in_string, directives) = match robigo_syntax::lexer::Lexer::new(source).lex() {
        Ok(l) => (string_bytes(&l.toks, src, known), l.line_directives),
        Err(_) => (vec![false; src.len()], Vec::new()),
    };
    let pos =
        crate::srcref::Positions::new(src, known, cx.locale().utf8, |i| in_string.get(i) == Some(&true), &directives);
    cx.scope(|cx, s| {
        let class = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"srcref", Encoding::Native)))?;
        let srcfile = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), false, 0)))?;
        let files = src_files(cx, s, &pos, srcfile, known)?;
        let mut attached = false;
        let x = s.capture(cx, |cx, o| {
            crate::lower::build_lower(cx, o, |cx| {
                let ctx = crate::lower::SrcCtx {
                    src,
                    pos: &pos,
                    files: files.iter().map(|(at, f)| (*at, f.bind(cx).sexp())).collect(),
                    class: class.bind(cx).sexp(),
                    attached: std::cell::Cell::new(false),
                };
                let x = crate::lower::lower_in(cx, e, known, &ctx)?;
                attached = ctx.attached.get();
                // SAFETY: fresh; nothing collects under `&Cx`.
                #[allow(unsafe_code)]
                Ok(unsafe { Ref::from_sexp(x, cx) })
            })
        })?;
        if attached {
            let fsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"filename")?.into())))?;
            let empty = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"", Encoding::Native)))?;
            cx.define_var(fsym, empty, srcfile)?;
            let lsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"lines")?.into())))?;
            // mkChar2: UTF-8 marked when the parse is known to be UTF-8
            let enc = if known && !src.is_ascii() { Encoding::Utf8 } else { Encoding::Native };
            let lines = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(src, enc)))?;
            cx.define_var(lsym, lines, srcfile)?;
            let klass = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(2)?;
                    v.set(0, cx.mk_char(b"srcfilecopy", Encoding::Native)?);
                    v.set(1, cx.mk_char(b"srcfile", Encoding::Native)?);
                    Ok(v.finish().into())
                })
            })?;
            set_class(cx, srcfile, klass);
        }
        let x = x.bind(cx);
        out.set(cx, x);
        Ok(())
    })
}

pub fn lower_one(cx: &mut Cx, e: &robigo_syntax::Expr<'_>, out: Out<'_>) -> RResult<()> {
    crate::lower::build_lower(cx, out, |cx| {
        let x = crate::lower::lower(cx, e)?;
        // SAFETY: fresh; nothing collects under `&Cx`.
        #[allow(unsafe_code)]
        Ok(unsafe { Ref::from_sexp(x, cx) })
    })
}

/// In a locale that is not UTF-8, GNU R's lexer reads bytes with the C
/// library's single-byte classes (`isalpha`, `isspace`: a non-ASCII byte
/// starts no name and is no white space), where robigo-syntax's classifies
/// Unicode characters. So a non-ASCII byte outside a string literal, a
/// backquoted name and a comment is refused, anywhere in the input: R_Parse
/// may stop after the requested expressions, but where its lexer stops is
/// past white space the expressions' spans do not show, so all of it is
/// checked (refusing more than GNU R rejects, never accepting what it does).
// R: gram.y:token, SkipSpace, SymbolValue (mbcslocale FALSE)
pub(crate) fn check_non_ascii_locale(cx: &mut Cx, src: &[u8]) -> RResult<()> {
    if non_ascii_refused(cx, src) {
        return Err(cx.error(NON_ASCII_REFUSED));
    }
    Ok(())
}

pub(crate) const NON_ASCII_REFUSED: &str =
    "robigo: non-ASCII characters outside strings and comments in a non-UTF-8 locale are not implemented yet";

pub(crate) fn non_ascii_refused(cx: &Cx, src: &[u8]) -> bool {
    let upto = src.len();
    if cx.locale().utf8 || src.is_ascii() {
        return false;
    }
    let text = robigo_syntax::lexable(src);
    let source = robigo_syntax::Source::new(&text, src).known_to_be_utf8(false).utf8_locale(false);
    let Ok(lexed) = robigo_syntax::lexer::Lexer::new(source).lex() else { return true };
    let mut toks = lexed.toks.iter().map(|t| (t.span.start as usize, t.span.end as usize, &t.tok)).peekable();
    let mut i = 0;
    while i < upto {
        while toks.peek().is_some_and(|&(_, e, _)| e <= i) {
            toks.next();
        }
        if let Some(&(st, e, tok)) = toks.peek()
            && st <= i
        {
            // a string's or a backquoted name's bytes are read as GNU R reads
            // them; any other token with a non-ASCII byte is not
            let quoted = matches!(tok, robigo_syntax::lexer::Tok::Str(_))
                || (matches!(tok, robigo_syntax::lexer::Tok::Sym(_)) && src.get(st) == Some(&b'`'));
            if !quoted && !src[i..e.min(upto)].is_ascii() {
                return true;
            }
            i = e;
            continue;
        }
        match src[i] {
            // a comment, to the end of the line
            b'#' => {
                while i < upto && src[i] != b'\n' {
                    i += 1;
                }
            }
            b if b >= 0x80 => return true,
            _ => i += 1,
        }
    }
    false
}
