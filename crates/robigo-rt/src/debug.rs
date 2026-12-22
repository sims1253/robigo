//! GNU R's debugger, `browser()`, and AST-stepping evaluator (`RDEBUG`/`RSTEP`).
//!
//! Ported from GNU R 4.6.2 `src/main/main.c` (`do_browser`, `ParseBrowser`,
//! `printwhere`, `printBrowserHelp`, `PrintCall`, `R_ReplConsole` browser
//! mode) and `src/main/eval.c` (`SrcrefPrompt`, `do_begin`, `do_if`, `do_for`,
//! `do_while`, `do_repeat` stepping hooks, `RTRACE` printing).
//!
//! All stepping paths here are `#[cold]` and only entered when `RDEBUG(rho)`,
//! `RDEBUG(op)`, `RSTEP(op)`, or `RTRACE(op)` is set, keeping non-debugged
//! hot paths untouched.

use crate::print::print_value_env;
use crate::repl::{Input, Read, StdinBuf, print_warnings, read_browser_console};
use robigo_heap::types::*;
use robigo_rtbuiltins::coerce::vector::as_integer_warn;
use robigo_rtbuiltins::util::{as_logical, match_args};
use robigo_rtcore::{Args, Char, Cx, Encoding, Left, Lgl, Out, RResult, Ref, Root, ctxt};

/// GNU R's `StringTrue(s)` (`util.c:120, 473`): `"T"`, `"True"`, `"TRUE"`, `"true"`.
#[cold]
#[inline(never)]
fn string_true(s: &str) -> bool {
    matches!(s, "T" | "True" | "TRUE" | "true")
}

/// GNU R's `BodyHasBraces(body)` (`eval.c`): `TYPEOF(body) == LANGSXP && CAR(body) == R_BraceSymbol`.
#[cold]
#[inline(never)]
pub(crate) fn body_has_braces(cx: &Cx, body: Ref<'_>) -> bool {
    body.sexptype() == LANGSXP && body.as_cons().is_some_and(|c| c.car().sexp() == crate::prims::state(cx).syms.brace)
}

/// GNU R's `PrintCall(call, rho)` (`main.c:1338`), honoring
/// `getOption("deparse.max.lines")`.
// R: main.c:PrintCall
#[cold]
#[inline(never)]
pub(crate) fn print_call(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<()> {
    let blines = cx.scope(|cx, s| {
        let Ok(v) = robigo_rtbuiltins::options::get_option(cx, s, b"deparse.max.lines") else {
            return -1i32;
        };
        let n = as_integer_warn(cx, v).unwrap_or(i32::MIN);
        if n != i32::MIN && n > 0 { n } else { -1 }
    });
    if blines > 0 && call.bind(cx).sexptype() == LANGSXP {
        let opts = crate::deparse::SHOWATTRIBUTES | crate::deparse::DEFAULTDEPARSE;
        let d = crate::deparse::deparse1_with_cutoff_forcing(cx, call, false, 60, true, opts, blines + 1)?;
        let d = d.map_err(|m| cx.error(&m))?;
        let mut out = Vec::new();
        let limit = blines as usize;
        for l in d.lines.iter().take(limit) {
            out.extend_from_slice(l);
            out.push(b'\n');
        }
        if d.lines.len() > limit {
            out.extend_from_slice(b"  ...\n");
        }
        cx.rprintf(&out);
        return Ok(());
    }
    print_value_env(cx, call, rho)
}

/// GNU R's `SrcrefPrompt(prefix, srcref)` (`eval.c:1299`).
// R: eval.c:SrcrefPrompt
#[cold]
#[inline(never)]
pub(crate) fn srcref_prompt(cx: &mut Cx, prefix: &str, srcref: Root<'_>) {
    let formatted: Option<String> = cx.scope(|cx, s| {
        let sr = srcref.bind(cx);
        if sr.sexptype() == NILSXP {
            return None;
        }
        let elem = if sr.sexptype() == VECSXP {
            sr.as_vector::<Ref<'_>>().and_then(|v| (!v.is_empty()).then(|| v.get(0)))
        } else {
            Some(sr)
        }?;
        let line = elem.as_ints().and_then(|sl| sl.first().copied()).unwrap_or(0);
        let sf = {
            let mut found = None;
            if let Some(attrs) = elem.attrib() {
                let mut cur = attrs.as_cons();
                while let Some(cell) = cur {
                    if cell.tag().as_sym().is_some_and(|sym| sym.name_bytes() == b"srcfile") {
                        let srcfile = cell.car();
                        if srcfile.sexptype() == ENVSXP {
                            found = Some(s.root(cx, srcfile));
                        }
                        break;
                    }
                    cur = cell.cdr().as_cons();
                }
            }
            found?
        };
        let sym = cx.install_rooted(s, b"filename").ok()?;
        let v = s.capture(cx, |cx, o| cx.find_var_in_frame3(sf, sym, false, o)).ok()?;
        let r = v.bind(cx);
        if r.sexptype() == STRSXP {
            let fname = r
                .as_vector::<Char<'_>>()
                .and_then(|v| (!v.is_empty()).then(|| String::from_utf8_lossy(v.get(0).bytes()).into_owned()))?;
            Some(format!("{prefix} at {fname}#{line}: "))
        } else {
            None
        }
    });
    if let Some(s) = formatted {
        cx.rprintf(s.as_bytes());
    } else {
        cx.rprintf(format!("{prefix}: ").as_bytes());
    }
}

/// GNU R's `printwhere()` (`main.c:1250`), spliced with any active Tier 1
/// native JIT leaf closure frames from [`crate::framestate`] (`#1330`).
// R: main.c:printwhere
#[cold]
#[inline(never)]
pub(crate) fn print_where(cx: &mut Cx) -> RResult<()> {
    let native_frames = crate::framestate::active_native_frames(cx);
    let mut lct = 1;
    for nf in &native_frames {
        if nf.kind != crate::framestate::LogicalFrameKind::NativeJitClosure {
            continue;
        }
        let line = if let Some(ref fname) = nf.filename
            && nf.span.line != 0
        {
            format!("where {lct} at {fname}#{}: {}()\n", nf.span.line, nf.name)
        } else {
            format!("where {lct}: {}()\n", nf.name)
        };
        cx.rprintf(line.as_bytes());
        lct += 1;
    }
    let mut entries: Vec<(robigo_rtcore::ContextId, i32)> = Vec::new();
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        if (c.callflag() & (ctxt::FUNCTION | ctxt::BUILTIN)) != 0 && c.call().sexptype() == LANGSXP {
            entries.push((c.id(), lct));
            lct += 1;
        }
        cur = c.next();
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        for (id, idx) in entries {
            let Some(c) = cx.context(id) else { continue };
            let call = s.root(cx, c.call());
            let sref = s.root(cx, c.srcref());
            cx.rprintf(format!("where {idx}").as_bytes());
            srcref_prompt(cx, "", sref);
            print_value_env(cx, call, base)?;
        }
        Ok(())
    })?;
    cx.rprintf(b"\n");
    Ok(())
}

/// GNU R's `printBrowserHelp()` (`main.c:1271`).
// R: main.c:printBrowserHelp
#[cold]
#[inline(never)]
fn print_browser_help(cx: &Cx) {
    cx.rprintf(
        b"n          next\n\
          s          step into\n\
          f          finish\n\
          c or cont  continue\n\
          Q          quit\n\
          where      show stack\n\
          help       show help\n\
          <expr>     evaluate expression\n",
    );
}

/// GNU R's `Rprintf("trace: "); PrintValue(shown)` (`eval.c:1224`, `7908`).
// R: eval.c:1224, eval.c:7908
#[cold]
#[inline(never)]
pub(crate) fn print_trace(cx: &mut Cx, shown: Root<'_>, rho: Root<'_>) -> RResult<()> {
    cx.rprintf(b"trace: ");
    print_value_env(cx, shown, rho)
}

/// Result of `ParseBrowser(expr, rho)` (`main.c:1283`).
enum BrowserCmd {
    /// Normal R expression to evaluate.
    Eval,
    /// Exit browser (`c`, `cont`, `f`, `n`, `s`).
    Exit,
    /// Handled without exiting (`help`, `where`).
    Continue,
}

/// GNU R's `ParseBrowser(CExpr, rho)` (`main.c:1283`).
// R: main.c:ParseBrowser
#[cold]
#[inline(never)]
fn parse_browser(cx: &mut Cx, expr: Root<'_>, rho: Root<'_>) -> RResult<BrowserCmd> {
    let Some(sym) = expr.bind(cx).as_sym() else {
        return Ok(BrowserCmd::Eval);
    };
    let name = sym.name_bytes().to_vec();
    match name.as_slice() {
        b"c" | b"cont" => {
            cx.set_rdebug(rho.bind(cx), false);
            Ok(BrowserCmd::Exit)
        }
        b"f" => {
            cx.set_browserfinish_enclosing();
            cx.set_rdebug(rho.bind(cx), true);
            cx.set_browser_last_command(b'f');
            Ok(BrowserCmd::Exit)
        }
        b"help" => {
            print_browser_help(cx);
            Ok(BrowserCmd::Continue)
        }
        b"n" => {
            cx.set_rdebug(rho.bind(cx), true);
            cx.set_browser_last_command(b'n');
            Ok(BrowserCmd::Exit)
        }
        b"Q" => {
            cx.set_rdebug(rho.bind(cx), false);
            let top = cx.toplevel_context().id();
            Err(cx.jump_to(top, ctxt::TOPLEVEL, None))
        }
        b"s" => {
            cx.set_rdebug(rho.bind(cx), true);
            cx.set_browser_last_command(b's');
            Ok(BrowserCmd::Exit)
        }
        b"where" => {
            print_where(cx)?;
            Ok(BrowserCmd::Continue)
        }
        b"r" => {
            let ran = cx.scope(|cx, s| {
                let sym = cx.install_rooted(s, b".tryResumeInterrupt")?;
                let base = s.root(cx, cx.base_env());
                let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, false, o))?;
                if val.bind(cx) != cx.unbound() {
                    let hcall = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(sym.bind(cx))))?;
                    let out = s.out(cx);
                    crate::eval::eval(cx, hcall, base, out)?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            let _ = ran;
            Ok(BrowserCmd::Eval)
        }
        _ => Ok(BrowserCmd::Eval),
    }
}

/// Whether `options(browserNLdisabled)` is TRUE.
#[cold]
#[inline(never)]
fn browser_nl_disabled(cx: &mut Cx) -> bool {
    cx.scope(|cx, s| {
        let Ok(v) = robigo_rtbuiltins::options::get_option(cx, s, b"browserNLdisabled") else {
            return false;
        };
        as_logical(cx, v.bind(cx)) == 1
    })
}

/// Browser REPL loop (`R_ReplConsole` with `browselevel > 0`).
// R: main.c:R_ReplConsole, Rf_ReplIteration (browselevel > 0)
#[cold]
#[inline(never)]
fn browser_repl(cx: &mut Cx, rho: Root<'_>, browselevel: i32) -> RResult<()> {
    let mut fallback = Input::Stdin(StdinBuf::new());
    let arena = robigo_syntax::Arena::new();
    let mut iob: Vec<u8> = Vec::new();
    let mut incomplete = false;
    let mut prompt_type = 1;

    loop {
        let line = match read_browser_console(cx, &mut fallback, prompt_type, browselevel)? {
            Read::Line(line) => line,
            Read::End => {
                if incomplete {
                    return Err(cx.error("unexpected end of input"));
                }
                return Ok(());
            }
            Read::Reset => {
                iob.clear();
                incomplete = false;
                prompt_type = 1;
                continue;
            }
        };
        let mut bufp = 0;
        let mut fresh = true;
        while fresh || bufp < line.len() {
            fresh = false;
            while bufp < line.len() {
                let c = line[bufp];
                bufp += 1;
                iob.push(c);
                if c == b';' || c == b'\n' {
                    break;
                }
            }
            let text = robigo_syntax::lexable(&iob);
            let source = robigo_syntax::Source::new(&text, &iob).known_to_be_utf8(cx.locale().utf8);
            let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
            let status = robigo_syntax::parse_console_checked(&arena, source, &stack_ok);
            incomplete = false;
            prompt_type = 1;

            enum Action {
                Next,
                Exit,
                Incomplete,
                Error(String),
            }

            let action = match status {
                robigo_syntax::ConsoleStatus::Null => {
                    if !browser_nl_disabled(cx) && line == b"\n" {
                        Action::Exit
                    } else {
                        Action::Next
                    }
                }
                robigo_syntax::ConsoleStatus::Eof => {
                    prompt_type = 2;
                    Action::Incomplete
                }
                robigo_syntax::ConsoleStatus::Incomplete(warnings) => {
                    for w in &warnings {
                        cx.warning(w)?;
                    }
                    if !warnings.is_empty() {
                        print_warnings(cx);
                    }
                    incomplete = true;
                    prompt_type = 2;
                    Action::Incomplete
                }
                robigo_syntax::ConsoleStatus::Error(e, warnings) => {
                    for w in &warnings {
                        cx.warning(w)?;
                    }
                    let msg = crate::repl::parse_error_message(source, &e);
                    Action::Error(msg)
                }
                robigo_syntax::ConsoleStatus::Ok(exprs, warnings) => {
                    for w in &warnings {
                        cx.warning(w)?;
                    }
                    let expr_res = cx.scope(|cx, s| {
                        let e = s.capture(cx, |cx, o| crate::reader::lower_console(cx, &iob, &exprs[0], o))?;
                        match parse_browser(cx, e, rho)? {
                            BrowserCmd::Exit => return Ok(true),
                            BrowserCmd::Continue => return Ok(false),
                            BrowserCmd::Eval => {}
                        }
                        // PR#15770 + PR#18885: don't step into expressions typed at prompt;
                        // on non-local exit (e.g. `return()`), `RDEBUG(rho)` stays 0 as in
                        // main.c:256-278.
                        let saved_dbg = rho.bind(cx).rdebug();
                        cx.set_rdebug(rho.bind(cx), false);
                        cx.set_visible(false);
                        cx.r_busy(1)?;
                        let val = s.capture(cx, |cx, o| crate::eval::eval(cx, e, rho, o))?;
                        cx.set_last_value(val)?;
                        if cx.visible() {
                            print_value_env(cx, val, rho)?;
                        }
                        print_warnings(cx);
                        if saved_dbg {
                            cx.set_rdebug(rho.bind(cx), true);
                        }
                        Ok(false)
                    });
                    drop(text);
                    iob.clear();
                    if expr_res? {
                        return Ok(());
                    }
                    continue;
                }
            };
            drop(text);
            match action {
                Action::Next => iob.clear(),
                Action::Exit => return Ok(()),
                Action::Incomplete => continue,
                Action::Error(msg) => {
                    iob.clear();
                    return Err(cx.error_call(None, &msg));
                }
            }
        }
    }
}

/// `RTRACE` call trace helper: prints `"trace: <call>\n"` (AST / `Eval`
/// profile, gated by `tracing_state()`) or `"trace: <symbol>\n"` (`Bc`
/// profile).
// R: eval.c:1223-1226, eval.c:7907-7955
#[cold]
#[inline(never)]
pub(crate) fn trace_call(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, bc: bool) -> RResult<()> {
    if !bc && !cx.tracing_state() {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let shown = if bc {
            call.bind(cx).as_cons().map(|c| s.root(cx, c.car())).unwrap_or_else(|| s.root(cx, call.bind(cx)))
        } else {
            s.root(cx, call.bind(cx))
        };
        print_trace(cx, shown, rho)
    })
}

/// Closure entry debugging hook (`eval.c:2359-2374`). Called on the cold path
/// once the trigger condition (`(RDEBUG(op) && debuggingState) || RSTEP(op) ||
/// (RDEBUG(rho) && last_cmd == 's')`) holds. Evaluates the closure's source
/// body into `out`.
// R: eval.c:applyClosure (debugging)
#[cold]
#[inline(never)]
pub(crate) fn debug_enter_closure(
    cx: &mut Cx,
    ctx_id: robigo_rtcore::ContextId,
    call: Root<'_>,
    op: Root<'_>,
    rho: Root<'_>,
    newrho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let f = op.bind(cx);
    cx.set_rstep(f, false);
    cx.set_rdebug(newrho.bind(cx), true);
    cx.set_context_browserfinish(ctx_id, 0);

    cx.scope(|cx, s| {
        let old_srcref = s.root(cx, cx.srcref());
        let clo_srcref = robigo_rtbuiltins::attrib::get_value(op.bind(cx), b"srcref").unwrap_or_else(|| cx.nil());
        cx.set_srcref(clo_srcref);

        let raw_body = match op.bind(cx).view() {
            robigo_rtcore::View::Closure(c) => c.body(),
            _ => unreachable!("CLOSXP"),
        };
        let body = if raw_body.sexptype() == BCODESXP {
            s.root(cx, robigo_rtbuiltins::bytecode::expr(cx, raw_body))
        } else {
            s.root(cx, raw_body)
        };
        let res = (|| -> RResult<()> {
            cx.rprintf(b"debugging in: ");
            print_call(cx, call, rho)?;
            let sref = s.root(cx, cx.srcref());
            srcref_prompt(cx, "debug", sref);
            print_value_env(cx, body, newrho)?;
            enter_browser(cx, call, newrho)?;
            crate::eval::eval(cx, body, newrho, out)
        })();
        cx.set_srcref(old_srcref.bind(cx));
        res
    })
}

/// Closure exit debugging hook (`eval.c:2394-2397`).
#[cold]
#[inline(never)]
pub(crate) fn debug_exit_closure(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<()> {
    cx.rprintf(b"exiting from: ");
    print_call(cx, call, rho)
}

/// `.Primitive("browser")`: `browser(text = "", condition = NULL, expr = TRUE, skipCalls = 0L)`.
// R: main.c:do_browser
#[cold]
#[inline(never)]
pub fn do_browser(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let matched = match_args(cx, call, &["text", "condition", "expr", "skipCalls"], args)?;

    cx.scope(|cx, s| {
        let text = match matched.formals[0].filter(|&i| args.get(cx, i) != cx.missing_arg()) {
            Some(i) => args.root(i),
            None => s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let ch = cx.mk_char(b"", Encoding::Native)?;
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, ch);
                    Ok(v.finish().into())
                })
            })?,
        };
        let cond = match matched.formals[1].filter(|&i| args.get(cx, i) != cx.missing_arg()) {
            Some(i) => args.root(i),
            None => s.root(cx, cx.nil()),
        };
        let expr = match matched.formals[2].filter(|&i| args.get(cx, i) != cx.missing_arg()) {
            Some(i) => args.root(i),
            None => s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(1)))?,
        };
        let skip_root = match matched.formals[3].filter(|&i| args.get(cx, i) != cx.missing_arg()) {
            Some(i) => args.root(i),
            None => s.capture(cx, |cx, o| cx.build_scalar(o, 0i32))?,
        };

        // Return if 'expr' is not TRUE (i.e. asLogical(expr) == 0).
        if as_logical(cx, expr.bind(cx)) == 0 {
            out.set(cx, cx.nil());
            return Ok(());
        }

        let arg_list = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let l4 = cx.cons(skip_root.bind(cx), cx.nil())?;
                let l3 = cx.cons(expr.bind(cx), l4)?;
                let l2 = cx.cons(cond.bind(cx), l3)?;
                cx.cons(text.bind(cx), l2)
            })
        })?;

        let ret = s.out(cx);
        let ret_r = ret.root();
        let res = run_browser_core_inner(cx, call, rho, arg_list, Some(skip_root), ret)?;
        if res {
            out.set(cx, ret_r.bind(cx));
        } else {
            out.set(cx, cx.nil());
        }
        Ok(())
    })
}

/// Returns `Ok(true)` if `return(val)` landed on `CTXT_BROWSER` (writing `ret`),
/// `Ok(false)` if `browser_repl` exited normally (`c`/`n`/`s`/`f`/empty/EOF).
#[cold]
#[inline(never)]
fn run_browser_core_inner(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    arg_list: Root<'_>,
    skip_root: Option<Root<'_>>,
    ret: Out<'_>,
) -> RResult<bool> {
    if !robigo_rtbuiltins::sysutils::interactive(cx) {
        if let Ok(p) = robigo_inputs::var("_R_CHECK_BROWSER_NONINTERACTIVE_") {
            if string_true(&p) {
                return Err(cx.error("non-interactive browser() -- left over from debugging?"));
            }
        }
    }

    let browselevel = cx.count_contexts(ctxt::BROWSER, false);

    if !rho.bind(cx).rdebug() {
        let mut skip = match skip_root {
            Some(sr) => as_integer_warn(cx, sr)?,
            None => 0,
        };
        let top = cx.toplevel_context().id();
        let found = {
            let mut cptr = cx.global_context();
            while ((cptr.callflag() & ctxt::FUNCTION) == 0 || {
                let s = skip;
                skip = skip.wrapping_sub(1);
                s != 0
            }) && cptr.callflag() != 0
            {
                match cptr.next() {
                    Some(n) => cptr = n,
                    None => break,
                }
            }
            if cptr.id() != top { Some(cptr.id()) } else { None }
        };
        cx.rprintf(b"Called from: ");
        if let Some(id) = found {
            cx.scope(|cx, s| {
                let c = cx.context(id).expect("live context");
                let c_call = s.root(cx, c.call());
                let c_env = s.root(cx, c.cloenv());
                print_call(cx, c_call, rho)?;
                cx.set_rdebug(c_env.bind(cx), true);
                Ok(())
            })?;
        } else {
            cx.rprintf(b"top level \n");
        }
    }

    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let res = cx.with_browser_context(call, rho, base, arg_list, Some(ret), |cx, _bid| {
            cx.with_restart_loop(rho, base, |cx, rid| {
                crate::conditions::insert_restart_handlers(cx, rid, b"browser")?;
                browser_repl(cx, rho, browselevel + 1)
            })
        });
        match res {
            Ok(()) => Ok(false),
            Err(Left::Landed(_)) => Ok(true),
            Err(Left::Exit(e)) => Err(e),
        }
    })
}

/// Internal entry point for `do_browser(call, op, R_NilValue, rho)` called from
/// `eval.c` stepping hooks (`applyClosure`, `do_begin`, `do_if`, `do_for`, `do_while`).
#[cold]
#[inline(never)]
pub(crate) fn enter_browser(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let arg_list = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let text = {
                    let ch = cx.mk_char(b"", Encoding::Native)?;
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, ch);
                    v.finish().into()
                };
                let expr = cx.alloc_copy(&[Lgl(1)])?.finish().into();
                let skip = cx.alloc_copy(&[0i32])?.finish().into();
                let l4 = cx.cons(skip, cx.nil())?;
                let l3 = cx.cons(expr, l4)?;
                let l2 = cx.cons(cx.nil(), l3)?;
                cx.cons(text, l2)
            })
        })?;
        let ret = s.out(cx);
        let _ = run_browser_core_inner(cx, call, rho, arg_list, None, ret)?;
        Ok(())
    })
}

/// Stepping helper: print `debug: <stmt>` (with srcref if available) and enter
/// the browser.
#[cold]
#[inline(never)]
pub(crate) fn debug_step(
    cx: &mut Cx,
    call: Root<'_>,
    stmt: Root<'_>,
    rho: Root<'_>,
    prefix_while: bool,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let sref = s.root(cx, cx.srcref());
        srcref_prompt(cx, "debug", sref);
        if prefix_while {
            cx.rprintf(b"(while) ");
        }
        print_value_env(cx, stmt, rho)?;
        enter_browser(cx, call, rho)
    })
}

/// `asLogicalNoNA(cond, call)` for `eval_debug_call`'s `if` and `while`.
#[cold]
#[inline(never)]
fn as_logical_no_na(cx: &mut Cx, cond: Root<'_>, call: Root<'_>) -> RResult<bool> {
    let r = cond.bind(cx);
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Err(cx.error_call(Some(call), "argument is of length zero"));
    }
    if n > 1 {
        return Err(cx.error_call(Some(call), "the condition has length > 1"));
    }
    let v = as_logical(cx, r);
    if v == i32::MIN {
        let msg = if r.sexptype() == LGLSXP {
            "missing value where TRUE/FALSE needed"
        } else {
            "argument is not interpretable as logical"
        };
        return Err(cx.error_call(Some(call), msg));
    }
    Ok(v != 0)
}

/// AST-stepping evaluator for `{`, `if`, `for`, `while`, `repeat` when
/// `RDEBUG(rho)` is set in `Profile::Eval`. Returns `Ok(None)` if `e` was
/// one of those 5 base control-flow specials and was executed here;
/// `Ok(Some(out))` if the caller should evaluate `e` normally.
// R: eval.c:do_begin, do_if, do_for, do_while, do_repeat
#[cold]
#[inline(never)]
pub(crate) fn try_eval_debug_special<'o>(
    cx: &mut Cx,
    e: Root<'_>,
    rho: Root<'_>,
    out: Out<'o>,
) -> RResult<Option<Out<'o>>> {
    let h = match e.bind(cx).as_cons() {
        Some(c) => c.car().sexp(),
        None => return Ok(Some(out)),
    };
    let syms = crate::prims::state(cx).syms;
    let is_paren = e.bind(cx).as_cons().unwrap().car().as_sym().is_some_and(|s| s.name(cx).bytes() == b"(");
    let want = if h == syms.brace {
        Some(crate::prims::Special::Brace)
    } else if h == syms.if_ {
        Some(crate::prims::Special::If)
    } else if h == syms.for_ {
        Some(crate::prims::Special::For)
    } else if h == syms.while_ {
        Some(crate::prims::Special::While)
    } else if h == syms.repeat {
        Some(crate::prims::Special::Repeat)
    } else if is_paren {
        None
    } else {
        return Ok(Some(out));
    };
    // Verify the symbol resolves to the exact base special (or `(`); if it
    // resolves to something else (e.g. an active binding returning `quote` or
    // a shadowed function), apply that already-resolved function once without
    // re-invoking the lookup.
    let depthsave = cx.eval_depth_enter()?;
    let r = cx.scope(|cx, s| {
        let sym = s.root(cx, e.bind(cx).as_cons().unwrap().car());
        let fun = s.capture(cx, |cx, o| cx.find_fun3(sym, rho, Some(e), o))?;
        if let Some(want) = want {
            if !crate::prims::is_special(cx, fun.bind(cx), want) {
                return crate::apply::apply_resolved(cx, e, fun, rho, out);
            }
            if fun.bind(cx).rtrace() {
                trace_call(cx, e, rho, false)?;
            }
            match want {
                crate::prims::Special::Brace => debug_begin(cx, e, rho, out),
                crate::prims::Special::If => debug_if(cx, e, rho, out),
                crate::prims::Special::For => debug_for(cx, e, rho, out),
                crate::prims::Special::While => debug_while(cx, e, rho, out),
                crate::prims::Special::Repeat => debug_repeat(cx, e, rho, out),
                _ => unreachable!(),
            }
        } else {
            // `(` is a builtin whose argument is evaluated via `eval` (which
            // dispatches inner debugged control-flow forms through us).
            let exact = crate::prims::prim_name(cx, fun.bind(cx)) == Some("(");
            let one_arg = e
                .bind(cx)
                .as_cons()
                .and_then(|c| c.cdr().as_cons())
                .is_some_and(|a| a.cdr().sexptype() == NILSXP && a.car().sexp() != cx.missing_arg().sexp());
            if !exact || !one_arg {
                return crate::apply::apply_resolved(cx, e, fun, rho, out);
            }
            if fun.bind(cx).rtrace() {
                trace_call(cx, e, rho, false)?;
            }
            let arg = s.root(cx, e.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().car());
            crate::eval::eval(cx, arg, rho, out)?;
            cx.set_visible(true);
            Ok(())
        }
    });
    cx.eval_depth_leave(depthsave);
    r?;
    Ok(None)
}

/// R: eval.c:do_begin
#[cold]
#[inline(never)]
fn debug_begin(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let cell = s.root(cx, e.bind(cx).as_cons().expect("LANGSXP").cdr());
        if cell.bind(cx).sexptype() == NILSXP {
            out.set(cx, cx.nil());
            return Ok(());
        }
        let srcrefs =
            s.root(cx, robigo_rtbuiltins::attrib::get_value(e.bind(cx), b"srcref").unwrap_or_else(|| cx.nil()));
        let saved_srcref = s.root(cx, cx.srcref());
        let last = s.out(cx);
        let last_r = last.root();
        last.set(cx, cx.nil());
        let mut idx = 1usize;
        let res = (|| -> RResult<()> {
            while let Some(c) = cell.bind(cx).as_cons() {
                let stmt = s.root(cx, c.car());
                let next = s.root(cx, c.cdr());
                let stmt_srcref = srcrefs
                    .bind(cx)
                    .as_vector::<Ref<'_>>()
                    .and_then(|v| (idx < v.len()).then(|| v.get(idx)))
                    .unwrap_or_else(|| cx.nil());
                cx.set_srcref(stmt_srcref);
                idx += 1;
                if rho.bind(cx).rdebug() && !cx.current_browserfinish() {
                    debug_step(cx, e, stmt, rho, false)?;
                }
                let o = last_r.reset(cx);
                crate::eval::eval(cx, stmt, rho, o)?;
                cell.reset(cx).set(cx, next.bind(cx));
            }
            Ok(())
        })();
        cx.set_srcref(saved_srcref.bind(cx));
        res?;
        out.set(cx, last_r.bind(cx));
        Ok(())
    })
}

/// R: eval.c:do_if
#[cold]
#[inline(never)]
fn debug_if(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let Some((cond_expr, then_expr, else_expr)) = (|| {
            let args = e.bind(cx).as_cons()?.cdr();
            let c1 = args.as_cons()?;
            let c2 = c1.cdr().as_cons()?;
            let cond_expr = s.root(cx, c1.car());
            let then_expr = s.root(cx, c2.car());
            let else_expr = c2.cdr().as_cons().map(|c3| s.root(cx, c3.car()));
            Some((cond_expr, then_expr, else_expr))
        })() else {
            return Err(cx.error_call(Some(e), "invalid 'if' call"));
        };

        let cond = s.capture(cx, |cx, o| crate::eval::eval(cx, cond_expr, rho, o))?;
        let stmt = if as_logical_no_na(cx, cond, e)? { Some(then_expr) } else { else_expr };
        let Some(stmt) = stmt else {
            cx.set_visible(false);
            out.set(cx, cx.nil());
            return Ok(());
        };
        if rho.bind(cx).rdebug() && !body_has_braces(cx, stmt.bind(cx)) && !cx.current_browserfinish() {
            debug_step(cx, e, stmt, rho, false)?;
        }
        crate::eval::eval(cx, stmt, rho, out)
    })
}

/// R: eval.c:do_for
#[cold]
#[inline(never)]
fn debug_for(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let Some((sym, seq_expr, body)) = (|| {
            let args = e.bind(cx).as_cons()?.cdr();
            let c1 = args.as_cons()?;
            let c2 = c1.cdr().as_cons()?;
            let c3 = c2.cdr().as_cons()?;
            Some((s.root(cx, c1.car()), s.root(cx, c2.car()), s.root(cx, c3.car())))
        })() else {
            return Err(cx.error_call(Some(e), "3 arguments passed to 'for' which requires 3"));
        };
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error_call(Some(e), "non-symbol loop variable"));
        }

        let dbg = rho.bind(cx).rdebug();
        let raw_val = s.capture(cx, |cx, o| crate::eval::eval(cx, seq_expr, rho, o))?;
        // R: eval.c:2787: if (inherits(val, "factor")) val = asCharacterFactor(val)
        let val = if crate::vm::inherits(cx, raw_val.bind(cx), b"factor") {
            s.capture(cx, |cx, o| {
                cx.build_with(o, |cx| {
                    Ok(match robigo_rtbuiltins::coerce::vector::as_character_factor(cx, raw_val.bind(cx))? {
                        Ok(v) => robigo_rtcore::Built::done(v),
                        Err(m) => robigo_rtcore::Built::fail(robigo_rtcore::Diag::error(m)),
                    })
                })
            })?
        } else {
            raw_val
        };
        let bgn = body_has_braces(cx, body.bind(cx));
        let nil = s.root(cx, cx.nil());
        cx.define_var(sym, nil, rho)?;

        let n = match val.bind(cx).sexptype() {
            NILSXP => 0usize,
            LISTSXP => {
                let mut count = 0usize;
                let mut cur = val.bind(cx).as_cons();
                while let Some(c) = cur {
                    count += 1;
                    cur = c.cdr().as_cons();
                }
                count
            }
            t if robigo_heap::is_vector_type(t) => val.bind(cx).len().unwrap_or(0),
            // R: eval.c:2864: non-vector/non-list raises "invalid for() loop sequence"
            _ => 1,
        };

        let base = s.root(cx, cx.base_env());
        let mut i = 0usize;
        let list_cur = s.root(cx, val.bind(cx));
        let loop_res = cx.with_loop_context(rho, base, |cx, _id| {
            if i >= n {
                return Ok(false);
            }
            let idx = i;
            i += 1;
            cx.scope(|cx, s| {
                let elem = match val.bind(cx).sexptype() {
                    VECSXP | EXPRSXP => {
                        let v = val.bind(cx).as_vector::<Ref<'_>>().expect("list");
                        s.root(cx, v.get(idx))
                    }
                    LISTSXP => {
                        let c = list_cur.bind(cx).as_cons().expect("cons");
                        let car = s.root(cx, c.car());
                        let cdr = s.root(cx, c.cdr());
                        list_cur.reset(cx).set(cx, cdr.bind(cx));
                        car
                    }
                    LGLSXP => {
                        let v = val.bind(cx).as_vector::<Lgl>().expect("lgl").get(idx);
                        s.capture(cx, |cx, o| cx.build_scalar(o, v))?
                    }
                    INTSXP => {
                        let v = val.bind(cx).as_vector::<i32>().expect("int").get(idx);
                        s.capture(cx, |cx, o| cx.build_scalar(o, v))?
                    }
                    REALSXP => {
                        let v = val.bind(cx).as_vector::<f64>().expect("real").get(idx);
                        s.capture(cx, |cx, o| cx.build_scalar(o, v))?
                    }
                    CPLXSXP => {
                        let v = val.bind(cx).as_vector::<robigo_rtcore::Rcomplex>().expect("cplx").get(idx);
                        s.capture(cx, |cx, o| cx.build_scalar(o, v))?
                    }
                    RAWSXP => {
                        let v = val.bind(cx).as_vector::<u8>().expect("raw").get(idx);
                        s.capture(cx, |cx, o| cx.build_scalar(o, v))?
                    }
                    STRSXP => {
                        let ch = s.root(cx, val.bind(cx).as_vector::<Char<'_>>().expect("str").get(idx).as_ref());
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                                v.set(0, ch.bind(cx).as_char().unwrap());
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    _ => return Err(cx.error_call(Some(e), "invalid for() loop sequence")),
                };
                cx.define_var(sym, elem, rho)?;
                if !bgn && rho.bind(cx).rdebug() && !cx.current_browserfinish() {
                    debug_step(cx, e, body, rho, false)?;
                }
                let bo = s.out(cx);
                crate::eval::eval(cx, body, rho, bo)?;
                Ok(true)
            })
        });
        cx.set_rdebug(rho.bind(cx), dbg);
        loop_res?;
        cx.set_visible(false);
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// R: eval.c:do_while
#[cold]
#[inline(never)]
fn debug_while(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let Some((cond_expr, body)) = (|| {
            let args = e.bind(cx).as_cons()?.cdr();
            let c1 = args.as_cons()?;
            let c2 = c1.cdr().as_cons()?;
            Some((s.root(cx, c1.car()), s.root(cx, c2.car())))
        })() else {
            return Err(cx.error_call(Some(e), "2 arguments passed to 'while' which requires 2"));
        };

        let dbg = rho.bind(cx).rdebug();
        let bgn = body_has_braces(cx, body.bind(cx));
        let base = s.root(cx, cx.base_env());
        let loop_res = cx.with_loop_context(rho, base, |cx, _id| {
            cx.scope(|cx, s| {
                let cond = s.capture(cx, |cx, o| crate::eval::eval(cx, cond_expr, rho, o))?;
                if !as_logical_no_na(cx, cond, e)? {
                    return Ok(false);
                }
                if rho.bind(cx).rdebug() && !bgn && !cx.current_browserfinish() {
                    debug_step(cx, e, body, rho, false)?;
                }
                let bo = s.out(cx);
                crate::eval::eval(cx, body, rho, bo)?;
                if rho.bind(cx).rdebug() && !cx.current_browserfinish() {
                    debug_step(cx, e, cond_expr, rho, true)?;
                }
                Ok(true)
            })
        });
        cx.set_rdebug(rho.bind(cx), dbg);
        loop_res?;
        cx.set_visible(false);
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// R: eval.c:do_repeat
#[cold]
#[inline(never)]
fn debug_repeat(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let Some(body) = (|| {
            let args = e.bind(cx).as_cons()?.cdr();
            Some(s.root(cx, args.as_cons()?.car()))
        })() else {
            return Err(cx.error_call(Some(e), "1 argument passed to 'repeat' which requires 1"));
        };

        let dbg = rho.bind(cx).rdebug();
        let base = s.root(cx, cx.base_env());
        let loop_res = cx.with_loop_context(rho, base, |cx, _id| {
            cx.scope(|cx, s| {
                let bo = s.out(cx);
                crate::eval::eval(cx, body, rho, bo)?;
                Ok(true)
            })
        });
        cx.set_rdebug(rho.bind(cx), dbg);
        loop_res?;
        cx.set_visible(false);
        out.set(cx, cx.nil());
        Ok(())
    })
}
