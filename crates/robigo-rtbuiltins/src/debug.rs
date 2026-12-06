//! Debugging and memory-tracing builtins (GNU R 4.6.2's `src/main/debug.c`):
//! `debug`, `undebug`, `isdebugged`, `debugonce`, `.primTrace`, `.primUntrace`,
//! `traceOnOff`, `debugOnOff`, `tracemem`, `untracemem`, `retracemem`.

use crate::util::{as_logical, check1arg, match_args};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, Ref, Root};

/// GNU R's `isValidString(x)` (`Defn.h`): a non-empty `STRSXP` whose first
/// element is not `NULL`.
#[cold]
#[inline(never)]
fn is_valid_string(x: Ref<'_>) -> bool {
    x.sexptype() == STRSXP && x.len().is_some_and(|n| n > 0)
}

/// GNU R's `find_char_fun` macro (`debug.c:34`): if `arg0` is a valid string,
/// look up the function it names in `env` via `findFun(installTrChar(...), rho)`.
// R: debug.c:find_char_fun
#[cold]
#[inline(never)]
fn find_char_fun(cx: &mut Cx, arg0: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if is_valid_string(arg0.bind(cx)) {
        cx.scope(|cx, s| {
            let sym = crate::text::install_tr_char(cx, s, arg0, 0)?;
            cx.find_fun3(sym, env, None, out)
        })
    } else {
        out.set(cx, arg0.bind(cx));
        Ok(())
    }
}

/// `.Internal(debug(fun, text, condition))` (0), `.Internal(undebug(fun))` (1),
/// `.Internal(isdebugged(fun))` (2), `.Internal(debugonce(fun, text, condition))` (3).
// R: debug.c:do_debug
#[cold]
#[inline(never)]
pub fn do_debug<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = match CODE {
        0 => crate::row!("debug", true),
        1 => crate::row!("undebug", true),
        2 => crate::row!("isdebugged", true),
        3 => crate::row!("debugonce", true),
        _ => unreachable!("robigo: do_debug has codes 0..=3"),
    };
    row.check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let fun = s.capture(cx, |cx, o| find_char_fun(cx, args.root(0), env, o))?;
        let f = fun.bind(cx);
        if !matches!(f.sexptype(), CLOSXP | SPECIALSXP | BUILTINSXP) {
            return Err(cx.error("argument must be a function"));
        }
        match CODE {
            0 => {
                cx.set_rdebug(f, true);
                out.set(cx, cx.nil());
                Ok(())
            }
            1 => {
                if !f.rdebug() {
                    cx.warning("argument is not being debugged")?;
                }
                cx.set_rdebug(fun.bind(cx), false);
                out.set(cx, cx.nil());
                Ok(())
            }
            2 => cx.build_scalar(out, Lgl(f.rdebug() as i32)),
            3 => {
                cx.set_rstep(f, true);
                out.set(cx, cx.nil());
                Ok(())
            }
            _ => unreachable!(),
        }
    })
}

/// `.Primitive(".primTrace")` (0) and `.Primitive(".primUntrace")` (1).
// R: debug.c:do_trace
#[cold]
#[inline(never)]
pub fn do_trace<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = if CODE == 0 { crate::row!(".primTrace", false) } else { crate::row!(".primUntrace", false) };
    row.check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let fun = s.capture(cx, |cx, o| find_char_fun(cx, args.root(0), env, o))?;
        let f = fun.bind(cx);
        if !matches!(f.sexptype(), CLOSXP | SPECIALSXP | BUILTINSXP) {
            return Err(cx.error_call(Some(call), "argument must be a function"));
        }
        cx.set_rtrace(f, CODE == 0);
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// `.Internal(traceOnOff(on))` (0) and `.Internal(debugOnOff(on))` (1).
// R: debug.c:do_traceOnOff
#[cold]
#[inline(never)]
pub fn do_trace_on_off<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let trace = CODE == 0;
    let row = if trace { crate::row!("traceOnOff", true) } else { crate::row!("debugOnOff", true) };
    row.check_arity(cx, call, args)?;
    let prev = if trace { cx.tracing_state() } else { cx.debugging_state() };
    let on_off = args.root(0);
    // R: debug.c:do_traceOnOff: Rf_length(s) > 0 (NILSXP, 0-length vectors,
    // and empty environments return the current state; non-empty objects and
    // closures/symbols have length > 0 and fail the TRUE/FALSE check).
    let is_empty = crate::builtin::length_mut(cx, on_off)? == Some(0);
    if !is_empty {
        let new_val = as_logical(cx, on_off.bind(cx));
        if new_val == 1 || new_val == 0 {
            if trace {
                cx.set_tracing_state(new_val != 0);
            } else {
                cx.set_debugging_state(new_val != 0);
            }
        } else {
            let label = if trace { "tracingState" } else { "debuggingState" };
            return Err(cx.error(&format!("Value for '{label}' must be TRUE or FALSE")));
        }
    }
    cx.build_scalar(out, Lgl(prev as i32))
}

/// Format an object's address as `<0x...>` (`snprintf(buffer, 21, "<%p>", obj)`).
#[cold]
#[inline(never)]
fn build_addr_string(cx: &mut Cx, ptr: *const (), out: Out<'_>) -> RResult<()> {
    let s = format!("<{ptr:p}>");
    cx.build(out, |cx| {
        let ch = cx.mk_char(s.as_bytes(), Encoding::Native)?;
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, ch);
        Ok(v.finish().into())
    })
}

/// `.Primitive("tracemem")` (`R_MEMORY_PROFILING`).
// R: debug.c:do_tracemem
#[cold]
#[inline(never)]
pub fn do_tracemem(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("tracemem", false).check_arity(cx, call, args)?;
    check1arg(cx, args, call, "x")?;
    let obj = args.get(cx, 0);
    match obj.sexptype() {
        CLOSXP | BUILTINSXP | SPECIALSXP => {
            return Err(cx.error_call(Some(call), "argument must not be a function"));
        }
        NILSXP => {
            return Err(cx.error_call(Some(call), "cannot trace NULL"));
        }
        ENVSXP | PROMSXP => {
            return Err(cx.error_call(Some(call), "'tracemem' is not useful for promise and environment objects"));
        }
        EXTPTRSXP | WEAKREFSXP => {
            return Err(
                cx.error_call(Some(call), "'tracemem' is not useful for weak reference or external pointer objects")
            );
        }
        _ => {}
    }
    cx.set_rtrace(obj, true);
    let ptr = obj.addr_ptr();
    build_addr_string(cx, ptr, out)
}

/// `.Primitive("untracemem")` (`R_MEMORY_PROFILING`).
// R: debug.c:do_untracemem
#[cold]
#[inline(never)]
pub fn do_untracemem(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("untracemem", false).check_arity(cx, call, args)?;
    check1arg(cx, args, call, "x")?;
    let obj = args.get(cx, 0);
    if matches!(obj.sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
        return Err(cx.error_call(Some(call), "argument must not be a function"));
    }
    if cx.rtrace(obj) {
        cx.set_rtrace(obj, false);
    }
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Primitive("retracemem")` (`R_MEMORY_PROFILING`).
// R: debug.c:do_retracemem
#[cold]
#[inline(never)]
pub fn do_retracemem(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let matched = match_args(cx, call, &["x", "previous"], args)?;
    let missing = cx.missing_arg();
    let obj_idx = matched.formals[0].filter(|&i| args.get(cx, i) != missing);
    let prev_idx = matched.formals[1].filter(|&i| args.get(cx, i) != missing);

    let obj = obj_idx.map_or_else(|| cx.nil(), |i| args.get(cx, i));
    if matches!(obj.sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
        return Err(cx.error_call(Some(call), "argument must not be a function"));
    }
    let prev = prev_idx.map_or_else(|| cx.nil(), |i| args.get(cx, i));
    if prev.sexptype() != NILSXP {
        let ok = prev.sexptype() == STRSXP && prev.len() == Some(1);
        if !ok {
            return Err(cx.error_call(Some(call), "invalid 'previous' argument"));
        }
    }

    let traced = cx.rtrace(obj);
    let visible = traced;
    let has_prev = prev.sexptype() != NILSXP;
    if has_prev {
        // R: debug.c:do_retracemem: SET_RTRACE(obj, 1) before translateChar,
        // so a translation error on a "bytes" string still leaves `obj` marked.
        cx.set_rtrace(obj, true);
        if cx.tracing_state() {
            let prev_root = args.root(prev_idx.expect("prev_idx"));
            let prev_b = crate::text::native_elt(cx, prev_root, 0)?;
            let obj_ref = obj_idx.map_or_else(|| cx.nil(), |i| args.get(cx, i));
            cx.memtrace_report_prev(&prev_b, obj_ref);
        }
    }

    if traced {
        let obj_ref = obj_idx.map_or_else(|| cx.nil(), |i| args.get(cx, i));
        let ptr = obj_ref.addr_ptr();
        build_addr_string(cx, ptr, out)?;
    } else {
        out.set(cx, cx.nil());
    }
    cx.set_visible(visible);
    Ok(())
}
