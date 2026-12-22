//! envir.c's `.Internal`s over the isolate's environments (N1a's entry
//! points on `Cx`): `assign`, `get`, `get0`, `exists` (`do_get`, one
//! function for the three) and `mget`.
//!
//! Not here yet, each an error that says so: a frame number as `envir`
//! (`R_sysframe` needs C2's contexts) and environments that are S4
//! objects (`R_getS4DataSlot`).

use crate::attrib::{Attr, Attrs};
use crate::text::to_native;
use crate::util::{as_logical, not_yet, str2type};
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RError, RResult, Ref, Root, Scope, View};

/// GNU R's `FUNSXP`: the mode "function" (closures and primitives).
const FUNSXP: u8 = 99;

/// The `mode` of a lookup (`str2mode`): any value, or values of a type
/// (`FUNSXP` for functions), an S4 object being `OBJSXP` with `s4`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Mode {
    ty: u8,
    s4: bool,
}

impl Mode {
    const ANY: Mode = Mode { ty: ANYSXP, s4: false };
}

/// `str2mode(modestr, &wants_S4)`: None for a name `str2type` does not
/// know.
// R: envir.c:str2mode
fn str2mode(s: &[u8]) -> Option<Mode> {
    match s {
        b"function" => Some(Mode { ty: FUNSXP, s4: false }),
        b"S4" => Some(Mode { ty: OBJSXP, s4: true }),
        _ => str2type(s).map(|ty| Mode { ty, s4: false }),
    }
}

/// `findVar1mode`'s type classes: integer counts as double, every function
/// as a closure.
fn mode_class(t: u8) -> u8 {
    match t {
        INTSXP => REALSXP,
        FUNSXP | BUILTINSXP | SPECIALSXP => CLOSXP,
        t => t,
    }
}

/// `.Internal(assign(x, value, envir, inherits))`.
// R: envir.c:do_assign
pub fn do_assign(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let def = crate::row!("assign", true);
    def.check_arity(cx, call, args)?;
    let x = args.root(0);
    let n = match x.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => 0,
    };
    if n == 0 {
        return Err(cx.error("invalid first argument"));
    }
    if n > 1 {
        cx.warning("only the first element is used as variable name")?;
    }
    cx.scope(|cx, s| {
        let name = crate::text::install_tr_char(cx, s, x, 0)?;
        let (val, aenv) = (args.root(1), args.root(2));
        let aenv = match aenv.bind(cx).sexptype() {
            NILSXP => return Err(cx.error("use of NULL environment is defunct")),
            ENVSXP => aenv,
            _ => match crate::attrib::simple_as_environment(aenv.bind(cx)) {
                Some(e) => s.root(cx, e),
                None => return Err(cx.error("invalid 'envir' argument")),
            },
        };
        let inherits = as_logical(cx, args.get(cx, 3));
        if inherits == i32::MIN {
            return Err(cx.error("invalid 'inherits' argument"));
        }
        if inherits != 0 {
            cx.set_var(name, val, aenv)?;
        } else {
            cx.define_var(name, val, aenv)?;
        }
        if cx.has_frame_event_hook() {
            cx.emit_frame_event(robigo_rtcore::FrameEvent::FrameReflect {
                env: aenv.bind(cx),
                op: robigo_rtcore::FrameReflectOp::Assign,
            });
            cx.emit_frame_event(robigo_rtcore::FrameEvent::SideEffect);
        }
        if crate::util::a4_plant_case(cx, call)
            && val.bind(cx).len() == Some(3)
            && val.bind(cx).sexptype() != ENVSXP
            && ![cx.global_env(), cx.base_env(), cx.empty_env()].contains(&aenv.bind(cx))
            && !cx.environment_is_locked(aenv)?
        {
            // PLANT(A4, env): a second binding GNU R does not make, only in
            // an environment that takes it (so never an error) and that is
            // neither the global one (the globals field) nor the value; and
            // only a new one (an existing `a4plant` could be locked, or
            // active and run its setter)
            let k = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"a4plant")?.into())))?;
            if !cx.exists_var_in_frame(aenv, k)? {
                cx.define_var(k, val, aenv)?;
            }
        }
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// `.Internal(delayedAssign(x, value, eval.env, assign.env))`: `x` bound
/// in `assign.env` to a promise of the expression `value` in `eval.env`.
// R: builtin.c:do_delayed
pub fn do_delayed(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let def = crate::row!("delayedAssign", true);
    def.check_arity(cx, call, args)?;
    let x = args.root(0);
    let n = match x.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => 0,
    };
    if n == 0 {
        return Err(cx.error("invalid first argument"));
    }
    cx.scope(|cx, s| {
        let name = crate::text::install_tr_char(cx, s, x, 0)?;
        let (expr, eenv, aenv) = (args.root(1), args.root(2), args.root(3));
        for (e, what) in [(eenv, "eval.env"), (aenv, "assign.env")] {
            match e.bind(cx).sexptype() {
                NILSXP => return Err(cx.error("use of NULL environment is defunct")),
                ENVSXP => {}
                _ => return Err(cx.error(&format!("invalid '{what}' argument"))),
            }
        }
        let p = s.out(cx);
        let prom = p.root();
        cx.build(p, |cx| cx.mk_promise(expr.bind(cx), eenv.bind(cx)))?;
        cx.define_var(name, prom, aenv)?;
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// `findVar1mode(symbol, rho, mode, wants_S4, inherits, doGet)`: the value
/// of the first binding of `sym` from `rho` (outwards if `inherits`) whose
/// value has the mode, forcing promises to tell; R_UnboundValue if none.
/// With mode "any" a promise is returned unforced.
// R: envir.c:findVar1mode
fn find_var1_mode(
    cx: &mut Cx,
    sym: Root<'_>,
    rho: Root<'_>,
    mode: Mode,
    inherits: bool,
    do_get: bool,
    out: Out<'_>,
) -> RResult<()> {
    let want = mode_class(mode.ty);
    cx.scope(|cx, s| {
        // (one root each for the walk: no slot per frame)
        let at = s.root(cx, rho.bind(cx));
        let vl = s.out(cx).root();
        let p = s.out(cx).root();
        loop {
            if at.bind(cx) == cx.empty_env() {
                break;
            }
            let o = vl.reset(cx);
            let is_base = at.bind(cx) == cx.base_env() || at.bind(cx) == cx.base_namespace();
            if is_base && sym.bind(cx) == cx.missing_arg() {
                // R: envir.c:findVarInFrame3(R_BaseEnv, R_MissingArg) returns
                // SYMBOL_BINDING_VALUE(R_MissingArg) == R_MissingArg.
                o.set(cx, if !do_get && mode == Mode::ANY { cx.nil() } else { cx.missing_arg() });
            } else if !do_get && mode == Mode::ANY {
                let found = cx.exists_var_in_frame(at, sym)?;
                o.set(cx, if found { cx.nil() } else { cx.unbound() });
            } else {
                cx.find_var_in_frame3(at, sym, do_get, o)?;
            }
            if vl.bind(cx) != cx.unbound() {
                if mode == Mode::ANY {
                    out.set(cx, vl.bind(cx));
                    return Ok(());
                }
                if vl.bind(cx).sexptype() == PROMSXP {
                    p.replace_with(cx, |cx| Ok(vl.bind(cx)))?;
                    let o = vl.reset(cx);
                    // R: vl = eval(vl, rho)
                    cx.eval_promise(p, o)?;
                }
                let v = vl.bind(cx);
                if mode_class(v.sexptype()) == want && (want != OBJSXP || v.is_s4() == mode.s4) {
                    out.set(cx, v);
                    return Ok(());
                }
            }
            if !inherits {
                break;
            }
            at.replace_with(cx, |cx| match at.bind(cx).view() {
                View::Env(e) => Ok(e.enclos()),
                _ => unreachable!("robigo: a lookup walks environments"),
            })?;
        }
        out.set(cx, cx.unbound());
        Ok(())
    })
}

/// The mode argument of `get`/`exists` (`CADDR(args)`), checked.
fn mode_arg(cx: &mut Cx, m: Root<'_>) -> RResult<Mode> {
    let s: Option<Vec<u8>> = m
        .bind(cx)
        .as_vector::<Char<'_>>()
        .and_then(|v| v.as_slice())
        .and_then(|s| s.first())
        .map(|c| c.bytes().to_vec());
    let Some(s) = s else {
        return Err(cx.error("invalid 'mode' argument"));
    };
    match str2mode(&s) {
        Some(m) => Ok(m),
        None => Err(bad_mode(cx, &s)),
    }
}

/// str2mode's "invalid 'mode' argument '%s'" of `CHAR(mode)`: the string's
/// bytes as they are.
// R: envir.c:str2mode
fn bad_mode(cx: &mut Cx, mode: &[u8]) -> RError {
    let mut m = b"invalid 'mode' argument '".to_vec();
    m.extend_from_slice(mode);
    m.push(b'\'');
    cx.error_bytes(&m)
}

/// `.Internal(exists(x, envir, mode, inherits))` (`CODE` 0),
/// `.Internal(get(x, envir, mode, inherits))` (1) and
/// `.Internal(get0(x, envir, mode, inherits, value_if_not_exists))` (2).
// R: envir.c:do_get
pub fn do_get<const CODE: u8>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = match CODE {
        0 => crate::row!("exists", true),
        1 => crate::row!("get", true),
        _ => crate::row!("get0", true),
    };
    row.check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        // the name: a symbol, or a string
        let x = args.root(0);
        let t1 = match x.bind(cx).view() {
            View::Sym(_) => x,
            View::Str(v) if !v.is_empty() && !v.get(0).bytes().is_empty() => {
                if v.len() > 1 {
                    return Err(cx.error("first argument has length > 1"));
                }
                crate::text::install_tr_char(cx, s, x, 0)?
            }
            _ => return Err(cx.error("invalid first argument")),
        };
        let genv = args.root(1);
        let genv = match genv.bind(cx).sexptype() {
            ENVSXP => genv,
            REALSXP | INTSXP => {
                let n = crate::coerce::vector::as_integer_warn(cx, genv)?;
                let res = cx.sys_frame(n, cx.global_context()).map(|f| {
                    let fref = match f {
                        robigo_rtcore::Frame::Global => cx.global_env(),
                        robigo_rtcore::Frame::Env(e) => e,
                    };
                    s.root(cx, fref)
                });
                match res {
                    Ok(r) => r,
                    Err(e) => return Err(cx.walk_error(e)),
                }
            }
            NILSXP => return Err(cx.error("use of NULL environment is defunct")),
            _ => match crate::attrib::simple_as_environment(genv.bind(cx)) {
                Some(e) => s.root(cx, e),
                None => return Err(cx.error("invalid 'envir' argument")),
            },
        };
        let mode = mode_arg(cx, args.root(2))?;
        let inherits = as_logical(cx, args.get(cx, 3));
        if inherits == i32::MIN {
            return Err(cx.error("invalid 'inherits' argument"));
        }
        if cx.has_frame_event_hook() {
            cx.emit_frame_event(robigo_rtcore::FrameEvent::FrameReflect {
                env: genv.bind(cx),
                op: if CODE == 0 { robigo_rtcore::FrameReflectOp::Exists } else { robigo_rtcore::FrameReflectOp::Get },
            });
        }
        let rv = s.out(cx);
        let rval = rv.root();
        find_var1_mode(cx, t1, genv, mode, inherits != 0, CODE != 0, rv)?;
        if rval.bind(cx) == cx.missing_arg() {
            // signal a *classed* error: R_MissingArgError(t1, call, "getMissingError")
            let sym = t1.bind(cx).as_sym().unwrap().name_bytes().to_vec();
            return Err(cx.missing_arg_error(&String::from_utf8_lossy(&sym), Some(call), "getMissingError"));
        }
        let unbound = rval.bind(cx) == cx.unbound();
        match CODE {
            0 => cx.build_scalar(out, robigo_rtcore::Lgl(!unbound as i32)),
            _ if unbound && CODE == 2 => {
                out.set(cx, args.get(cx, 4));
                Ok(())
            }
            _ if unbound => {
                let msg = if mode == Mode::ANY {
                    // R: EncodeChar(PRINTNAME(t1))
                    let nm = cx.encode_sym_name(t1.bind(cx).as_sym().unwrap());
                    cx.tr_r_fmt("object '%s' not found", &[nm.as_bytes()])
                } else {
                    // R: CHAR(PRINTNAME(t1)), not encoded
                    let nm = t1.bind(cx).as_sym().unwrap().name_bytes().to_vec();
                    let m = args.get(cx, 2).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
                    cx.tr_r_fmt("object '%s' of mode '%s' was not found", &[&nm, &m])
                };
                Err(cx.error_bytes(&msg))
            }
            _ => get_value(cx, rval, out),
        }
    })
}

/// `GET_VALUE`: a promise is evaluated (`eval(rval, genv)`).
fn get_value(cx: &mut Cx, rval: Root<'_>, out: Out<'_>) -> RResult<()> {
    if rval.bind(cx).sexptype() == PROMSXP {
        return cx.eval_promise(rval, out);
    }
    out.set(cx, rval.bind(cx));
    Ok(())
}

/// `.Internal(mget(x, envir, mode, ifnotfound, inherits))`: a list of the
/// values, named by `x`.
// R: envir.c:do_mget, envir.c:gfind
pub fn do_mget(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("mget", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    let nvals = match x.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => return Err(cx.error("invalid first argument")),
    };
    // GNU R tests element 0's text for every position
    if nvals > 0 && x.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().is_empty() {
        return Err(cx.error("invalid name in position 1"));
    }
    let envr = args.root(1);
    match envr.bind(cx).sexptype() {
        NILSXP => return Err(cx.error("use of NULL environment is defunct")),
        ENVSXP => {}
        _ => return Err(cx.error("second argument must be an environment")),
    }
    let mode = args.root(2);
    let nmode = match mode.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => return Err(cx.error("invalid 'mode' argument")),
    };
    if nmode != nvals && nmode != 1 {
        return Err(cx.error("wrong length for 'mode' argument"));
    }
    let inherits = as_logical(cx, args.get(cx, 4));
    if inherits == i32::MIN {
        return Err(cx.error("invalid 'inherits' argument"));
    }
    cx.scope(|cx, s| {
        let ifnf_raw = args.root(3);
        let ifnf = if ifnf_raw.bind(cx).sexptype() == VECSXP {
            ifnf_raw
        } else {
            s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, ifnf_raw, VECSXP, o))?
        };
        let nifnfnd = ifnf.bind(cx).as_vector::<Ref<'_>>().map_or(0, |v| v.len());
        if nifnfnd != nvals && nifnfnd != 1 {
            return Err(cx.error("wrong length for 'ifnotfound' argument"));
        }
        // each value stored as it comes (SET_VECTOR_ELT's link: code a later
        // lookup runs, an active binding, a promise or an ifnotfound
        // function, copies a value it writes)
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nvals)?.finish().into())))?;
        for i in 0..nvals {
            let m = mode.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % nmode).bytes().to_vec();
            let Some(gmode) = str2mode(&m) else {
                return Err(bad_mode(cx, &m));
            };
            cx.scope(|cx, t| {
                let nf = t.root(cx, ifnf.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i % nifnfnd));
                let r = gfind(cx, t, x, i, envr, gmode, nf, inherits != 0, env)?;
                cx.owned_list(ans)?.set(i, r);
                Ok(())
            })?;
        }
        let tag = s.root(cx, cx.sym(RSym::Names));
        cx.install_attrib(ans, tag, x)?;
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `gfind(name, env, mode, wants_S4, ifnotfound, inherits, enclos)`: the
/// value, `ifnotfound` (called with the name when it is a function) if
/// there is none; a promise is forced.
// R: envir.c:gfind
#[allow(clippy::too_many_arguments)]
fn gfind<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    x: Root<'_>,
    i: usize,
    env: Root<'_>,
    mode: Mode,
    ifnotfound: Root<'_>,
    inherits: bool,
    enclos: Root<'_>,
) -> RResult<Root<'s>> {
    let t1 = crate::text::install_tr_char(cx, s, x, i)?;
    let o = s.out(cx);
    let rval = o.root();
    find_var1_mode(cx, t1, env, mode, inherits, true, o)?;
    if rval.bind(cx) == cx.unbound() {
        let is_fun = matches!(ifnotfound.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP);
        let o = rval.reset(cx);
        if is_fun {
            // LCONS(ifnotfound, LCONS(mkString(name), R_NilValue))
            let c = s.out(cx);
            let fcall = c.root();
            cx.build(c, |cx| {
                let ch = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
                let name = to_native(crate::coerce::text(ch), cx.locale()).expect("robigo: installed above");
                // mkString(name): a native string
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, cx.mk_char(&name, Encoding::Native)?);
                let arg = cx.lcons(v.finish().into(), cx.nil())?;
                cx.lcons(ifnotfound.bind(cx), arg)
            })?;
            cx.eval(fcall, enclos, o)?;
        } else {
            o.set(cx, ifnotfound.bind(cx));
        }
    }
    if rval.bind(cx).sexptype() == PROMSXP {
        let p = s.root(cx, rval.bind(cx));
        let o = rval.reset(cx);
        // R: rval = eval(rval, env)
        cx.eval_promise(p, o)?;
    }
    Ok(rval)
}

/// `.Internal(ls(envir, all.names, sorted))`: the names `envir` binds,
/// in listing order or sorted (`sortVector`, the string collation).
// R: envir.c:do_ls, R_lsInternal3
pub fn do_ls(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("ls", true).check_arity(cx, call, args)?;
    // (IS_USER_DATABASE: robigo has no user databases)
    let flag = |cx: &Cx, i: usize| {
        let v = as_logical(cx, args.get(cx, i));
        v != i32::MIN && v != 0
    };
    let (all, sorted) = (flag(cx, 1), flag(cx, 2));
    ls_internal3(cx, args.root(0), all, sorted, Some(call), out)
}

/// `R_lsInternal3(env, all, sorted)`: binding names of `env`, optionally
/// including dot-names and sorted with `sortVector` collation.
// R: envir.c:R_lsInternal3
pub fn ls_internal3(
    cx: &mut Cx,
    env: Root<'_>,
    all: bool,
    sorted: bool,
    call: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    if !sorted {
        return cx.ls_internal(env, all, out);
    }
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let names = o.root();
        cx.ls_internal(env, all, o)?;
        let mut held: Vec<(Vec<u8>, Encoding)> = {
            let v = names.bind(cx).as_vector::<Char<'_>>().unwrap();
            (0..v.len()).map(|i| (v.get(i).bytes().to_vec(), v.get(i).enc())).collect()
        };
        sort_vector_str(cx, call, &mut held)?;
        cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Char<'_>>(held.len())?;
            for (i, (b, e)) in held.iter().enumerate() {
                ans.set(i, cx.mk_char(b, *e)?);
            }
            Ok(ans.finish().into())
        })
    })
}

/// GNU R's `sortVector(x, FALSE)` of a character vector with no NA (an
/// environment's names), held as text: `isUnsorted`'s check, then Shell
/// sort (`ssort2`) by `scmp` (`Scollate`). Scollate's first error is
/// raised once the sort is done (nothing GNU R does between its
/// comparisons is observable).
// R: sort.c:sortVector, isUnsorted, ssort2, scmp
fn sort_vector_str(cx: &mut Cx, call: Option<Root<'_>>, x: &mut [(Vec<u8>, Encoding)]) -> RResult<()> {
    // (the long vector increments, LONG_VECTOR_SUPPORT)
    const INCS: &[usize] = &[
        #[cfg(target_pointer_width = "64")]
        274878693377,
        #[cfg(target_pointer_width = "64")]
        68719869953,
        #[cfg(target_pointer_width = "64")]
        17180065793,
        #[cfg(target_pointer_width = "64")]
        4295065601,
        1073790977,
        268460033,
        67121153,
        16783361,
        4197377,
        1050113,
        262913,
        65921,
        16577,
        4193,
        1073,
        281,
        77,
        23,
        8,
        1,
        0,
    ];
    let n = x.len();
    if n < 2 {
        return Ok(());
    }
    let coll = crate::text::Scollator::new(cx);
    let mut err = None;
    let mut cmp = |a: &(Vec<u8>, Encoding), b: &(Vec<u8>, Encoding)| {
        // (`x == y`: the same CHARSXP in the cache)
        if a == b {
            return std::cmp::Ordering::Equal;
        }
        match coll.cmp(crate::coerce::text_held(a), crate::coerce::text_held(b)) {
            Ok(o) => o,
            Err(e) => {
                err.get_or_insert(e);
                std::cmp::Ordering::Equal
            }
        }
    };
    if (0..n - 1).any(|i| cmp(&x[i], &x[i + 1]) == std::cmp::Ordering::Greater) {
        let mut t = 0;
        while INCS[t] > n {
            t += 1;
        }
        while t < INCS.len() - 1 {
            let h = INCS[t];
            for i in h..n {
                let mut j = i;
                while j >= h && cmp(&x[j - h], &x[j]) == std::cmp::Ordering::Greater {
                    x.swap(j, j - h);
                    j -= h;
                }
            }
            t += 1;
        }
    }
    match err {
        Some(e) => Err(e.raise(cx, call)),
        None => Ok(()),
    }
}

/// `.Internal(env2list(x, all.names, sorted))`: `as.list.environment`, the
/// values of `x`'s bindings (a promise forced, an active binding called)
/// named in listing order, or ordered by name (`orderVector1`).
// R: envir.c:do_env2list, FrameValues
pub fn do_env2list(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("env2list", true).check_arity(cx, call, args)?;
    let env = args.root(0);
    match env.bind(cx).sexptype() {
        NILSXP => return Err(cx.error("use of NULL environment is defunct")),
        ENVSXP => {}
        OBJSXP if env.bind(cx).is_s4() => {
            return Err(not_yet(cx, Some(call), "as.list() of an S4 object's environment"));
        }
        _ => return Err(cx.error("argument must be an environment")),
    }
    let flag = |cx: &Cx, i: usize| {
        let v = as_logical(cx, args.get(cx, i));
        v != i32::MIN && v != 0
    };
    let (all, sorted) = (flag(cx, 1), flag(cx, 2));
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let syms = o.root();
        cx.env_symbols(env, o)?;
        // the symbols listed (names starting with '.' only with all.names)
        let list: Vec<Root<'_>> = {
            let v = syms.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (0..v.len())
                .map(|i| v.get(i))
                .filter(|y| all || y.as_sym().is_some_and(|y| y.name_bytes().first() != Some(&b'.')))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|y| s.root(cx, y))
                .collect()
        };
        // FrameValues: each value, a promise forced (`eval(value,
        // R_GlobalEnv)`), stored in `ans` as it comes (SET_VECTOR_ELT's link:
        // code a later promise or active binding runs copies a value it
        // writes), before the names are read
        let k = list.len();
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(k)?.finish().into())))?;
        for (i, &y) in list.iter().enumerate() {
            cx.scope(|cx, t| {
                let o = t.out(cx);
                let v = o.root();
                cx.find_var_in_frame3(env, y, true, o)?;
                if v.bind(cx).sexptype() == PROMSXP {
                    let p = t.root(cx, v.bind(cx));
                    let o = v.reset(cx);
                    // R: FrameValues's value = eval(value, R_GlobalEnv)
                    cx.eval_promise(p, o)?;
                }
                cx.owned_list(ans)?.set(i, v);
                Ok(())
            })?;
        }
        if k == 0 {
            // no sorting, keep NULL names
            out.set(cx, ans.bind(cx));
            return Ok(());
        }
        let mut order: Vec<usize> = (0..k).collect();
        let names: Vec<(Vec<u8>, Encoding)> = list
            .iter()
            .map(|y| {
                let n = y.bind(cx).as_sym().unwrap().name(cx);
                (n.bytes().to_vec(), n.enc())
            })
            .collect();
        if sorted && k > 0 {
            // orderVector1(indx, k, names, nalast, decreasing): Scollate,
            // ties in the listing's order
            let coll = crate::text::Scollator::new(cx);
            let mut err = None;
            order.sort_by(|&i, &j| {
                let o = if names[i] == names[j] {
                    std::cmp::Ordering::Equal
                } else {
                    let (a, b) = (crate::coerce::text_held(&names[i]), crate::coerce::text_held(&names[j]));
                    coll.cmp(a, b).unwrap_or_else(|e| {
                        err.get_or_insert(e);
                        std::cmp::Ordering::Equal
                    })
                };
                o.then(i.cmp(&j))
            });
            if let Some(e) = err {
                return Err(e.raise(cx, Some(call)));
            }
        }
        let nm = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut nm = cx.alloc_vector::<Char<'_>>(k)?;
                for (to, &from) in order.iter().enumerate() {
                    nm.set(to, cx.mk_char(&names[from].0, names[from].1)?);
                }
                Ok(nm.finish().into())
            })
        })?;
        let tag = s.root(cx, cx.sym(RSym::Names));
        if !sorted {
            // setAttrib(ans, R_NamesSymbol, names): the list the values went into
            cx.install_attrib(ans, tag, nm)?;
            out.set(cx, ans.bind(cx));
            return Ok(());
        }
        // ans2, names2: the values in the names' order
        let ans2 = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let held = ans.bind(cx).as_vector::<Ref<'_>>().unwrap();
                let mut a2 = cx.alloc_vector::<Ref<'_>>(k)?;
                for (to, &from) in order.iter().enumerate() {
                    a2.set(to, held.get(from));
                }
                Ok(a2.finish().into())
            })
        })?;
        cx.install_attrib(ans2, tag, nm)?;
        out.set(cx, ans2.bind(cx));
        Ok(())
    })
}

/// `do_globalenv`, `do_baseenv`, `do_emptyenv`: the three fixed
/// environments.
// R: envir.c:do_globalenv, do_baseenv, do_emptyenv
fn fixed_env(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    out: Out<'_>,
    row: &'static crate::registry::Builtin,
    which: fn(&Cx) -> Ref<'_>,
) -> RResult<()> {
    row.check_arity(cx, call, args)?;
    out.set(cx, which(cx));
    Ok(())
}

pub fn do_globalenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    fixed_env(cx, call, args, out, crate::row!("globalenv"), Cx::global_env)
}

pub fn do_baseenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    fixed_env(cx, call, args, out, crate::row!("baseenv"), Cx::base_env)
}

pub fn do_emptyenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    fixed_env(cx, call, args, out, crate::row!("emptyenv"), Cx::empty_env)
}

/// `.Internal(getBindingType(sym, env))`: the kind of `sym`'s binding in
/// `env`'s frame, as `R_GetBindingType` reports it ("unbound", "value",
/// "missing", "delayed", "forced", "active"). An argument not read yet is
/// "delayed" however robigo holds it (docs/g3.md §6.2).
// R: envir.c:do_bindingType
pub fn do_binding_type(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let def = crate::row!("getBindingType", true);
    def.check_arity(cx, call, args)?;
    let t = cx.binding_type(args.root(0), args.root(1))?;
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, cx.mk_char(t.name().as_bytes(), Encoding::Native)?);
        Ok(v.finish().into())
    })
}

// ---- locks, active bindings, env.profile, list2env -------------------------

/// `.Internal(lockEnvironment(env, bindings))`.
// R: envir.c:do_lockEnv
pub fn do_lock_env(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("lockEnvironment", true).check_arity(cx, call, args)?;
    // asRbool(CADR(args), call)
    let bindings = crate::util::as_bool2(cx, call, args.root(1))?;
    cx.lock_environment(args.root(0), bindings)?;
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Internal(lockBinding(sym, env))`.
// R: envir.c:do_lockBnd (PRIMVAL 0)
pub fn do_lock_bnd(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("lockBinding", true).check_arity(cx, call, args)?;
    cx.lock_binding(args.root(0), args.root(1))?;
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Internal(unlockBinding(sym, env))`.
// R: envir.c:do_lockBnd (PRIMVAL 1)
pub fn do_unlock_bnd(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("unlockBinding", true).check_arity(cx, call, args)?;
    cx.unlock_binding(args.root(0), args.root(1))?;
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Internal(bindingIsLocked(sym, env))`.
// R: envir.c:do_bndIsLocked
pub fn do_bnd_is_locked(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("bindingIsLocked", true).check_arity(cx, call, args)?;
    let locked = cx.binding_is_locked(args.root(0), args.root(1))?;
    out.set(cx, cx.logical_value(locked as i32));
    Ok(())
}

/// `.Internal(makeActiveBinding(sym, fun, env))`.
// R: envir.c:do_mkActiveBnd
pub fn do_mk_active_bnd(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("makeActiveBinding", true).check_arity(cx, call, args)?;
    cx.make_active_binding(args.root(0), args.root(1), args.root(2))?;
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Internal(bindingIsActive(sym, env))`.
// R: envir.c:do_bndIsActive, R_BindingIsActive
pub fn do_bnd_is_active(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("bindingIsActive", true).check_arity(cx, call, args)?;
    let active = cx.binding_is_active(args.root(0), args.root(1))?;
    out.set(cx, cx.logical_value(active as i32));
    Ok(())
}

/// `.Internal(activeBindingFunction(sym, env))`.
// R: envir.c:do_activeBndFun, R_ActiveBindingFunction
pub fn do_active_bnd_fun(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("activeBindingFunction", true).check_arity(cx, call, args)?;
    cx.active_binding_function(args.root(0), args.root(1), out)
}

/// The innermost promise of the chain `p` (`promiseUnwrap`: a promise
/// whose code is a promise is followed), or None for a cycle (Floyd's
/// detection, as GNU R's: "cycle detected in promise chain").
// R: envir.c:promiseUnwrap
fn promise_unwrap(p: Ref<'_>) -> Option<Ref<'_>> {
    fn code_of(x: Ref<'_>) -> Option<Ref<'_>> {
        match x.view() {
            View::Promise(pr) => Some(pr.code()),
            _ => None,
        }
    }
    let mut x = p;
    let mut slow = p;
    let mut advance_slow = false;
    loop {
        let code = code_of(x)?;
        if code.sexptype() != PROMSXP {
            return Some(x);
        }
        x = code;
        if x == slow {
            return None;
        }
        if advance_slow {
            slow = code_of(slow)?;
        }
        advance_slow = !advance_slow;
    }
}

/// What the binding accessors read of a delayed or forced binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delayed {
    /// `R_DelayedBindingExpression`
    Expr,
    /// `R_ForcedBindingExpression`
    Forced,
    /// `R_DelayedBindingEnvironment`
    Env,
}

/// `R_DelayedBindingExpression`, `R_ForcedBindingExpression` and
/// `R_DelayedBindingEnvironment` of `sym` in `env`'s own frame: the
/// expression of the innermost promise of the binding's chain (its source,
/// if it is byte code: `R_PromiseExpr`), or that promise's environment. An
/// argument robigo holds as a slot is read as GNU R's promise.
// R: envir.c:R_DelayedBindingExpression, R_ForcedBindingExpression, R_DelayedBindingEnvironment, R_GetVarLocExpression
fn delayed_binding(cx: &mut Cx, sym: Root<'_>, env: Root<'_>, what: Delayed, out: Out<'_>) -> RResult<()> {
    use robigo_rtcore::BindingType as B;
    // R_findVarLocInFrameCheck's errors, then the binding's kind
    let t = cx.binding_type(sym, env)?;
    match (what, t) {
        (Delayed::Expr, B::Delayed) | (Delayed::Forced, B::Forced) | (Delayed::Env, B::Delayed) => {}
        (Delayed::Expr, _) => return Err(cx.error("not a delayed binding")),
        (Delayed::Forced, _) => return Err(cx.error("not a forced binding")),
        // BINDING_OR_SYMBOL_VALUE's and the value's checks
        (Delayed::Env, B::Unbound) => return Err(cx.error("unbound variable")),
        (Delayed::Env, B::Active) => return Err(cx.error("BINDING_OR_SYMBOL_VALUE called on active binding")),
        (Delayed::Env, _) => return Err(cx.error("not a delayed binding")),
    }
    cx.scope(|cx, s| {
        // the binding's value, a promise (not forced: a delayed or forced
        // binding calls no function)
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(env, sym, true, o)?;
        // (binding_type checked the chain for a cycle)
        let inner = promise_unwrap(v.bind(cx)).expect("robigo: a promise chain binding_type checked");
        let View::Promise(p) = inner.view() else {
            unreachable!("robigo: a delayed or forced binding that is not a promise")
        };
        let r = match what {
            Delayed::Env => p.env(),
            _ => crate::bytecode::expr(cx, p.code()),
        };
        out.set(cx, r);
        Ok(())
    })
}

/// C API `R_DelayedBindingExpression(sym, env)`.
// R: envir.c:R_DelayedBindingExpression
pub fn delayed_binding_expr(cx: &mut Cx, sym: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    delayed_binding(cx, sym, env, Delayed::Expr, out)
}

/// C API `R_DelayedBindingEnvironment(sym, env)`.
// R: envir.c:R_DelayedBindingEnvironment
pub fn delayed_binding_env(cx: &mut Cx, sym: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    delayed_binding(cx, sym, env, Delayed::Env, out)
}

/// C API `R_ForcedBindingExpression(sym, env)`.
// R: envir.c:R_ForcedBindingExpression
pub fn forced_binding_expr(cx: &mut Cx, sym: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    delayed_binding(cx, sym, env, Delayed::Forced, out)
}

/// `.Internal(delayedBindingExpression(sym, env))`.
// R: envir.c:do_delayedBindingExpr
pub fn do_delayed_binding_expr(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::row!("delayedBindingExpression", true).check_arity(cx, call, args)?;
    delayed_binding(cx, args.root(0), args.root(1), Delayed::Expr, out)
}

/// `.Internal(delayedBindingEnvironment(sym, env))`.
// R: envir.c:do_delayedBindingEnv
pub fn do_delayed_binding_env(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::row!("delayedBindingEnvironment", true).check_arity(cx, call, args)?;
    delayed_binding(cx, args.root(0), args.root(1), Delayed::Env, out)
}

/// `.Internal(forcedBindingExpression(sym, env))`.
// R: envir.c:do_forcedBindingExpr
pub fn do_forced_binding_expr(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::row!("forcedBindingExpression", true).check_arity(cx, call, args)?;
    delayed_binding(cx, args.root(0), args.root(1), Delayed::Forced, out)
}

/// `.Internal(env.profile(env))`: a hashed environment's table as
/// `list(size, nchains, counts)`; NULL for one without a table.
// R: envir.c:do_envprofile, R_HashProfile
pub fn do_envprofile(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("env.profile", true).check_arity(cx, call, args)?;
    let profile = match args.get(cx, 0).view() {
        View::Env(e) => cx.hash_profile(e),
        _ => return Err(cx.error("argument must be a hashed environment")),
    };
    let Some(p) = profile else {
        out.set(cx, cx.nil());
        return Ok(());
    };
    cx.build(out, |cx| {
        let size = cx.alloc_with(1, |_| p.size)?.finish();
        let nchains = cx.alloc_with(1, |_| p.nchains)?.finish();
        let counts = cx.alloc_with(p.counts.len(), |i| p.counts[i])?.finish();
        let mut ans = cx.alloc_vector::<Ref<'_>>(3)?;
        ans.set(0, size.into());
        ans.set(1, nchains.into());
        ans.set(2, counts.into());
        let mut nm = cx.alloc_vector::<Char<'_>>(3)?;
        for (i, n) in [&b"size"[..], b"nchains", b"counts"].into_iter().enumerate() {
            nm.set(i, cx.mk_char(n, Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

/// `.Internal(list2env(x, envir))`: each element of the named list `x`
/// defined in `envir` under its name; `envir` is the result.
// R: envir.c:do_list2env
pub fn do_list2env(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("list2env", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("first argument must be a named list"));
    }
    let n = x.bind(cx).len().unwrap_or(0);
    cx.scope(|cx, s| {
        let xnms = s.root(cx, crate::attrib::names(x.bind(cx)).unwrap_or(cx.nil()));
        if n > 0 && (xnms.bind(cx).sexptype() != STRSXP || xnms.bind(cx).len() != Some(n)) {
            return Err(cx.error("names(x) must be a character vector of the same length as x"));
        }
        let envir = args.root(1);
        if envir.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("'envir' argument must be an environment"));
        }
        for i in 0..n {
            cx.scope(|cx, s| {
                let name = crate::text::install_tr_char(cx, s, xnms, i)?;
                // lazy_duplicate(VECTOR_ELT(x, i)): the element itself under
                // reference counting
                let v = s.root(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                cx.define_var(name, v, envir)
            })?;
        }
        out.set(cx, envir.bind(cx));
        Ok(())
    })
}

// ---- new.env, `...` (B2b) ---------------------------------------------------

/// `.Internal(new.env(hash, parent, size))`.
// R: envir.c:do_newenv
pub fn do_newenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("new.env", true).check_arity(cx, call, args)?;
    let hash = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
    cx.scope(|cx, s| {
        let enclos = match args.get(cx, 1).sexptype() {
            NILSXP => return Err(cx.error("use of NULL environment is defunct")),
            ENVSXP => args.root(1),
            OBJSXP if args.get(cx, 1).is_s4() => match crate::attrib::simple_as_environment(args.get(cx, 1)) {
                Some(e) => s.root(cx, e),
                None => return Err(cx.error("'enclos' must be an environment")),
            },
            _ => return Err(cx.error("'enclos' must be an environment")),
        };
        let size = if hash != 0 {
            let sz = crate::coerce::vector::as_integer_warn(cx, args.root(2))?;
            if sz == i32::MIN { 0 } else { sz }
        } else {
            0
        };
        cx.build(out, |cx| cx.new_env(enclos.bind(cx), hash != 0, size))
    })
}

/// `R_findDotsEnv(env)` then the frame's `...` value: the first
/// environment outwards whose frame binds `...` to a `...` list or the
/// missing argument, and that value; None if there is none.
// R: envir.c:R_findDotsEnv
fn dots_value<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>) -> RResult<Option<Root<'s>>> {
    // the frame found, then its `...` read again (an active binding runs
    // twice, as in GNU R)
    let e = dots_env(cx, s, env)?;
    frame_dots(cx, s, e)
}

/// `length_DOTS(vl)`: a `...` list's length, 0 for the missing argument.
fn dots_len(x: Ref<'_>) -> usize {
    if x.sexptype() == DOTSXP { crate::coerce::xlength(x) } else { 0 }
}

/// `...length()`.
// R: envir.c:do_dotsLength, R_DotsLength
pub fn do_dots_length(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("...length").check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let Some(v) = dots_value(cx, s, env)? else {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        };
        let n = dots_len(v.bind(cx)) as i32;
        cx.build_scalar(out, n)
    })
}

/// `...names()`.
// R: envir.c:do_dotsNames, R_DotsNames
pub fn do_dots_names(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("...names").check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let Some(v) = dots_value(cx, s, env)? else {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        };
        dots_names_of(cx, v, out)
    })
}

/// `...elt(n)`: the `n`th element of `...`, evaluated.
// R: envir.c:do_dotsElt, R_DotsElt, ddfindInFrame
pub fn do_dots_elt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("...elt").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "n")?;
    let si = args.get(cx, 0);
    if !crate::util::is_numeric(si) || crate::coerce::xlength(si) != 1 {
        return Err(cx.error_call(Some(call), "indexing '...' with an invalid index"));
    }
    let i = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
    cx.scope(|cx, s| {
        // R_DotsElt(i, R_findDotsEnv(env)): evaluated in the frame found
        let e = dots_env(cx, s, env)?;
        dots_elt_value(cx, s, e, i, out)
    })
}

/// `R_DotsElt(i, env)`: element `i` of `env`'s `...`, evaluated in `env` if
/// it is a promise or the missing argument.
// R: envir.c:R_DotsElt
fn dots_elt_value(cx: &mut Cx, s: Scope<'_>, env: Root<'_>, i: i32, out: Out<'_>) -> RResult<()> {
    let elt = dots_nth(cx, s, env, i)?;
    let ev = elt.bind(cx);
    if ev.sexptype() == PROMSXP || ev == cx.missing_arg() {
        cx.eval(elt, env, out)
    } else {
        out.set(cx, ev);
        Ok(())
    }
}

// ---- the `...` accessors with an environment and `inherits` --------------------

/// `resolveDotsEnv(env, inherits)`: with `inherits` the first environment
/// outwards whose `...` is a `...` list or the missing argument
/// (`R_findDotsEnv`), else `env` itself.
// R: envir.c:resolveDotsEnv
fn resolve_dots_env<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>, inherits: bool) -> RResult<Root<'s>> {
    if inherits { dots_env(cx, s, env) } else { Ok(s.root(cx, env.bind(cx))) }
}

/// `R_findVarInFrame(env, R_DotsSymbol)`: the frame's `...` value, None
/// when it has none (`R_UnboundValue`).
fn frame_dots<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>) -> RResult<Option<Root<'s>>> {
    if !matches!(env.bind(cx).view(), View::Env(_)) {
        // (GNU R's R_findVarInFrame reads it as an environment and crashes)
        return Err(not_yet(cx, None, "a '...' accessor's environment that is not one"));
    }
    let dots = s.root(cx, cx.sym(RSym::Dots));
    let o = s.out(cx);
    let v = o.root();
    cx.find_var_in_frame3(env, dots, true, o)?;
    Ok((v.bind(cx) != cx.unbound()).then_some(v))
}

/// [`resolve_dots_env`], then that frame's `...` value.
fn dots_at<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>, inherits: bool) -> RResult<Option<Root<'s>>> {
    let e = resolve_dots_env(cx, s, env, inherits)?;
    frame_dots(cx, s, e)
}

/// `asLogical(x)` as a C condition: NA is true.
fn c_bool(cx: &Cx, x: Ref<'_>) -> bool {
    as_logical(cx, x) != 0
}

/// `ddfindInFrame(i, rho)`: element `i` of `rho`'s `...` (the index checked
/// before the frame is read).
// R: envir.c:ddfindInFrame
fn dots_nth<'s>(cx: &mut Cx, s: Scope<'s>, rho: Root<'_>, i: i32) -> RResult<Root<'s>> {
    if i <= 0 {
        return Err(cx.error(&format!("indexing '...' with non-positive index {i}")));
    }
    let Some(v) = frame_dots(cx, s, rho)? else {
        return Err(cx.error(&format!("..{i} used in an incorrect context, no ... to look in")));
    };
    let vv = v.bind(cx);
    if vv.sexptype() != DOTSXP && vv != cx.missing_arg() {
        return Err(cx.error("bad ... value"));
    }
    if dots_len(vv) < i as usize {
        let msg = if i == 1 {
            format!("the ... list contains fewer than {i} element")
        } else {
            format!("the ... list contains fewer than {i} elements")
        };
        return Err(cx.error(&msg));
    }
    let mut c = vv.as_cons().unwrap();
    for _ in 1..i {
        c = c.cdr().as_cons().unwrap();
    }
    Ok(s.root(cx, c.car()))
}

/// `.Internal(dotsExist(env, inherits))`.
// R: envir.c:do_dotsExist, R_DotsExist
pub fn do_dots_exist(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotsExist", true).check_arity(cx, call, args)?;
    let inherits = c_bool(cx, args.get(cx, 1));
    let exists = cx.scope(|cx, s| {
        let v = dots_at(cx, s, args.root(0), inherits)?;
        Ok(v.is_some_and(|v| {
            let vv = v.bind(cx);
            vv == cx.missing_arg() || vv.sexptype() == DOTSXP
        }))
    })?;
    out.set(cx, cx.logical_value(exists as i32));
    Ok(())
}

/// `.Internal(dotsLength(env, inherits))`.
// R: envir.c:do_CDotsLength, R_DotsLength
pub fn do_cdots_length(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotsLength", true).check_arity(cx, call, args)?;
    let inherits = c_bool(cx, args.get(cx, 1));
    cx.scope(|cx, s| {
        let Some(v) = dots_at(cx, s, args.root(0), inherits)? else {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        };
        let n = dots_len(v.bind(cx)) as i32;
        cx.build_scalar(out, n)
    })
}

/// `.Internal(dotsNames(env, inherits))`.
// R: envir.c:do_CDotsNames, R_DotsNames
pub fn do_cdots_names(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotsNames", true).check_arity(cx, call, args)?;
    let inherits = c_bool(cx, args.get(cx, 1));
    cx.scope(|cx, s| {
        let Some(v) = dots_at(cx, s, args.root(0), inherits)? else {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        };
        dots_names_of(cx, v, out)
    })
}

/// `R_DotsNames` of the `...` value `v`: the tags, "" where there is none;
/// NULL if none has one.
// R: envir.c:R_DotsNames
fn dots_names_of(cx: &mut Cx, v: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        let vv = v.bind(cx);
        if vv.sexptype() != DOTSXP {
            return Ok(cx.nil());
        }
        let mut tags = Vec::new();
        let mut c = vv.as_cons();
        while let Some(cell) = c {
            tags.push(cell.tag().as_sym().map(|s| s.name(cx)));
            c = cell.cdr().as_cons();
        }
        if tags.iter().all(Option::is_none) {
            return Ok(cx.nil());
        }
        let mut r = cx.alloc_vector::<Char<'_>>(tags.len())?;
        for (i, t) in tags.iter().enumerate() {
            if let Some(t) = t {
                r.set(i, *t);
            }
        }
        Ok(r.finish().into())
    })
}

/// `.Internal(dotsElt(i, env, inherits))`: the element, evaluated in `env`'s
/// resolved frame if it is a promise or the missing argument.
// R: envir.c:do_CDotsElt, R_DotsElt
pub fn do_cdots_elt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotsElt", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let i = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
        let inherits = c_bool(cx, args.get(cx, 2));
        // the frame R_DotsElt reads and evaluates in: resolveDotsEnv's
        let e = resolve_dots_env(cx, s, args.root(1), inherits)?;
        dots_elt_value(cx, s, e, i, out)
    })
}

/// `R_findDotsEnv(env)`: the first environment outwards whose `...` is a
/// `...` list or the missing argument, else R_EmptyEnv.
// R: envir.c:R_findDotsEnv
fn dots_env<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>) -> RResult<Root<'s>> {
    let dots = s.root(cx, cx.sym(RSym::Dots));
    let e = s.root(cx, env.bind(cx));
    let v = s.out(cx).root();
    loop {
        if e.bind(cx) == cx.empty_env() || !matches!(e.bind(cx).view(), View::Env(_)) {
            return Ok(s.root(cx, cx.empty_env()));
        }
        let o = v.reset(cx);
        cx.find_var_in_frame3(e, dots, true, o)?;
        let vv = v.bind(cx);
        if vv != cx.unbound() && (vv == cx.missing_arg() || vv.sexptype() == DOTSXP) {
            return Ok(e);
        }
        e.replace_with(cx, |cx| match e.bind(cx).view() {
            View::Env(r) => Ok(r.enclos()),
            _ => unreachable!("robigo: checked above"),
        })?;
    }
}

/// What the element accessors read of a `...` element.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DotWhat {
    Type,
    DelayedExpr,
    DelayedEnv,
    ForcedExpr,
}

/// How a `...` element classifies (values match `R_DotType_t`).
#[repr(i32)]
enum DotKind {
    Value = 0,
    Missing = 1,
    Delayed = 2,
    Forced = 3,
}

fn dot_kind(cx: &mut Cx, i: i32, env: Root<'_>) -> RResult<DotKind> {
    cx.scope(|cx, s| {
        let v = dots_nth(cx, s, env, i)?;
        let vv = v.bind(cx);
        if vv == cx.missing_arg() {
            return Ok(DotKind::Missing);
        }
        if vv.sexptype() != PROMSXP {
            return Ok(DotKind::Value);
        }
        let Some(inner) = promise_unwrap(vv) else {
            return Err(cx.error("cycle detected in promise chain"));
        };
        Ok(if cx.promise_is_forced(inner) { DotKind::Forced } else { DotKind::Delayed })
    })
}

/// C API `R_GetDotType(i, env)`: returns `R_DotType_t` (`0` = Value,
/// `1` = Missing, `2` = Delayed, `3` = Forced).
// R: envir.c:R_GetDotType
pub fn dot_type(cx: &mut Cx, i: i32, env: Root<'_>) -> RResult<i32> {
    dot_kind(cx, i, env).map(|k| k as i32)
}

/// C API `R_DotDelayedExpression(i, env)`.
// R: envir.c:R_DotDelayedExpression
pub fn dot_delayed_expr(cx: &mut Cx, i: i32, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dot_element_in_frame(cx, i, env, DotWhat::DelayedExpr, out)
}

/// C API `R_DotDelayedEnvironment(i, env)`.
// R: envir.c:R_DotDelayedEnvironment
pub fn dot_delayed_env(cx: &mut Cx, i: i32, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dot_element_in_frame(cx, i, env, DotWhat::DelayedEnv, out)
}

/// C API `R_DotForcedExpression(i, env)`.
// R: envir.c:R_DotForcedExpression
pub fn dot_forced_expr(cx: &mut Cx, i: i32, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dot_element_in_frame(cx, i, env, DotWhat::ForcedExpr, out)
}

/// `R_GetDotType`, `R_DotDelayedExpression`, `R_DotDelayedEnvironment`,
/// `R_DotForcedExpression` on `(i, env)` directly (without `resolveDotsEnv`).
// R: envir.c:R_GetDotType, R_DotDelayedExpression, R_DotDelayedEnvironment, R_DotForcedExpression
fn dot_element_in_frame(cx: &mut Cx, i: i32, env: Root<'_>, what: DotWhat, out: Out<'_>) -> RResult<()> {
    if matches!(what, DotWhat::Type) {
        let t = match dot_kind(cx, i, env)? {
            DotKind::Value => "value",
            DotKind::Missing => "missing",
            DotKind::Delayed => "delayed",
            DotKind::Forced => "forced",
        };
        return cx.build(out, |cx| cx.mk_string(t.as_bytes(), Encoding::Native));
    }
    cx.scope(|cx, s| {
        let v = dots_nth(cx, s, env, i)?;
        let vv = v.bind(cx);
        let delayed_err = "not a delayed ... element";
        let forced_err = "not a forced ... element";
        if vv.sexptype() != PROMSXP {
            let msg = match what {
                DotWhat::ForcedExpr => forced_err,
                _ => delayed_err,
            };
            return Err(cx.error(msg));
        }
        let Some(inner) = promise_unwrap(vv) else {
            return Err(cx.error("cycle detected in promise chain"));
        };
        let forced = cx.promise_is_forced(inner);
        let View::Promise(p) = inner.view() else { unreachable!("robigo: a promise") };
        match what {
            DotWhat::Type => unreachable!("handled above"),
            DotWhat::DelayedExpr | DotWhat::DelayedEnv if forced => Err(cx.error(delayed_err)),
            DotWhat::ForcedExpr if !forced => Err(cx.error(forced_err)),
            DotWhat::DelayedEnv => {
                out.set(cx, p.env());
                Ok(())
            }
            _ => {
                let e = crate::bytecode::expr(cx, p.code());
                out.set(cx, e);
                Ok(())
            }
        }
    })
}

/// `R_GetDotType`, `R_DotDelayedExpression`, `R_DotDelayedEnvironment`,
/// `R_DotForcedExpression` of `(i, env, inherits)`.
// R: envir.c:R_GetDotType, R_DotDelayedExpression, R_DotDelayedEnvironment, R_DotForcedExpression
fn dot_element(cx: &mut Cx, args: Args<'_>, what: DotWhat, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let i = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
        let inherits = c_bool(cx, args.get(cx, 2));
        let e = resolve_dots_env(cx, s, args.root(1), inherits)?;
        dot_element_in_frame(cx, i, e, what, out)
    })
}

/// `.Internal(getDotType(i, env, inherits))`.
// R: envir.c:do_dotType
pub fn do_dot_type(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("getDotType", true).check_arity(cx, call, args)?;
    dot_element(cx, args, DotWhat::Type, out)
}

/// `.Internal(dotDelayedExpression(i, env, inherits))`.
// R: envir.c:do_dotDelayedExpr
pub fn do_dot_delayed_expr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotDelayedExpression", true).check_arity(cx, call, args)?;
    dot_element(cx, args, DotWhat::DelayedExpr, out)
}

/// `.Internal(dotDelayedEnvironment(i, env, inherits))`.
// R: envir.c:do_dotDelayedEnv
pub fn do_dot_delayed_env(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotDelayedEnvironment", true).check_arity(cx, call, args)?;
    dot_element(cx, args, DotWhat::DelayedEnv, out)
}

/// `.Internal(dotForcedExpression(i, env, inherits))`.
// R: envir.c:do_dotForcedExpr
pub fn do_dot_forced_expr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("dotForcedExpression", true).check_arity(cx, call, args)?;
    dot_element(cx, args, DotWhat::ForcedExpr, out)
}

// ---- eapply, builtins --------------------------------------------------------

/// `.Internal(eapply(env, FUN, all.names, USE.NAMES))`, a special: `FUN`
/// (a symbol) applied to each value of `env`'s frame in `as.list(env)`'s
/// order (a promise forced), as `FUN(X[[i]], ...)` with `X` the list of
/// values and `i` bound in `rho` (written in place each time, as GNU R
/// writes `INTEGER(ind)[0]`); the names, with `USE.NAMES`, listed again
/// after the calls.
// R: envir.c:do_eapply, FrameValues, FrameNames
pub fn do_eapply(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("eapply", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let env = s.capture(cx, |cx, o| cx.eval(args.root(0), rho, o))?;
        match env.bind(cx).sexptype() {
            NILSXP => return Err(cx.error("use of NULL environment is defunct")),
            ENVSXP => {}
            OBJSXP if env.bind(cx).is_s4() => {
                return Err(not_yet(cx, Some(call), "eapply() over an S4 object's environment"));
            }
            _ => return Err(cx.error("argument must be an environment")),
        }
        let fun = args.root(1);
        if fun.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error("arguments must be symbolic"));
        }
        let flag = |cx: &mut Cx, i: usize| -> RResult<bool> {
            let v = s.capture(cx, |cx, o| cx.eval(args.root(i), rho, o))?;
            let l = as_logical(cx, v.bind(cx));
            Ok(l != crate::coerce::vector::NA_LOGICAL && l != 0)
        };
        let all = flag(cx, 2)?;
        let use_nms = flag(cx, 3)?;
        // the symbols listed, then each value (FrameValues: a promise forced)
        let syms = s.capture(cx, |cx, o| cx.env_symbols(env, o))?;
        let list: Vec<Root<'_>> = {
            let v = syms.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (0..v.len())
                .map(|i| v.get(i))
                .filter(|y| all || y.as_sym().is_some_and(|y| y.name_bytes().first() != Some(&b'.')))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|y| s.root(cx, y))
                .collect()
        };
        let k = list.len();
        let tmp2 = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(k)?.finish().into())))?;
        for (i, &y) in list.iter().enumerate() {
            cx.scope(|cx, t| {
                let o = t.out(cx);
                let v = o.root();
                cx.find_var_in_frame3(env, y, true, o)?;
                if v.bind(cx).sexptype() == PROMSXP {
                    let p = t.root(cx, v.bind(cx));
                    let o = v.reset(cx);
                    // R: FrameValues's value = eval(value, R_GlobalEnv)
                    cx.eval_promise(p, o)?;
                }
                cx.owned_list(tmp2)?.set(i, v);
                Ok(())
            })?;
        }
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(k)?.finish().into())))?;
        // X and i bound in rho; fcall := FUN(X[[i]], ...)
        let xsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"X")?.into())))?;
        let isym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"i")?.into())))?;
        let ind = s.capture(cx, |cx, o| cx.build_scalar(o, 0i32))?;
        let fcall = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let b2 = cx.install(b"[[")?;
                let tmp = cx.lang3(b2.into(), xsym.bind(cx), isym.bind(cx))?;
                cx.lang3(fun.bind(cx), tmp, cx.sym(RSym::Dots).into())
            })
        })?;
        cx.define_var(xsym, tmp2, rho)?;
        cx.define_var(isym, ind, rho)?;
        for i in 0..k {
            cx.scope(|cx, t| {
                // INTEGER(ind)[0] = i+1: the vector `i` was bound to, in place
                cx.set_plain_shared::<i32>(ind, 0, (i + 1) as i32)?;
                let r = t.capture(cx, |cx, o| cx.with_pp_excess(6, |cx| cx.force_and_call(fcall, 1, rho, o)))?;
                cx.owned_list(ans)?.set(i, r);
                Ok(())
            })?;
        }
        if use_nms {
            // FrameNames, listed again (FUN may have changed the frame; the
            // vector keeps the length the values had)
            let syms2 = s.capture(cx, |cx, o| cx.env_symbols(env, o))?;
            let names = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let v = syms2.bind(cx).as_vector::<Ref<'_>>().unwrap();
                    let picked: Vec<Ref<'_>> = (0..v.len())
                        .map(|i| v.get(i))
                        .filter(|y| all || y.as_sym().is_some_and(|y| y.name_bytes().first() != Some(&b'.')))
                        .collect();
                    let mut r = cx.alloc_vector::<Char<'_>>(k)?;
                    for (i, y) in picked.iter().take(k).enumerate() {
                        r.set(i, y.as_sym().unwrap().name(cx));
                    }
                    Ok(r.finish().into())
                })
            })?;
            crate::attrib::set::set_attrib(cx, ans, b"names", names)?;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(builtins(internal))`: the names of the symbols with a base
/// binding (with `internal`, of those with an `.Internal`), sorted
/// decreasing by `Scollate` (`sortVector(ans, TRUE)`).
// R: envir.c:do_builtins, BuiltinNames, sort.c:sortVector
pub fn do_builtins(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("builtins", true).check_arity(cx, call, args)?;
    let intern = as_logical(cx, args.get(cx, 0));
    let intern = intern != crate::coerce::vector::NA_LOGICAL && intern != 0;
    cx.scope(|cx, s| {
        let syms = s.capture(cx, |cx, o| cx.builtin_symbols(intern, o))?;
        let names: Vec<(Vec<u8>, Encoding)> = {
            let v = syms.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (0..v.len())
                .map(|i| {
                    let n = v.get(i).as_sym().unwrap().name(cx);
                    (n.bytes().to_vec(), n.enc())
                })
                .collect()
        };
        let mut order: Vec<usize> = (0..names.len()).collect();
        let coll = crate::text::Scollator::new(cx);
        let mut err = None;
        order.sort_by(|&i, &j| {
            // (scmp: the same CHARSXP is equal)
            if names[i] == names[j] {
                return std::cmp::Ordering::Equal;
            }
            let (a, b) = (crate::coerce::text_held(&names[i]), crate::coerce::text_held(&names[j]));
            coll.cmp(b, a).unwrap_or_else(|e| {
                err.get_or_insert(e);
                std::cmp::Ordering::Equal
            })
        });
        if let Some(e) = err {
            return Err(e.raise(cx, None));
        }
        cx.build(out, |cx| {
            let v = syms.bind(cx).as_vector::<Ref<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Char<'_>>(order.len())?;
            for (i, &j) in order.iter().enumerate() {
                r.set(i, v.get(j).as_sym().unwrap().name(cx));
            }
            Ok(r.finish().into())
        })
    })
}

/// `.Internal(remove(list, envir, inherits))`: each named variable removed
/// from `envir` (or, with `inherits`, the first frame outwards that has
/// it); a warning for each not found.
// R: envir.c:do_remove
pub fn do_remove(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("remove", true).check_arity(cx, call, args)?;
    let name = args.root(0);
    match name.bind(cx).sexptype() {
        NILSXP => {
            out.set(cx, cx.nil());
            return Ok(());
        }
        STRSXP => {}
        _ => return Err(cx.error("invalid first argument")),
    }
    cx.scope(|cx, s| {
        let rm_env = match args.get(cx, 1).sexptype() {
            NILSXP => return Err(cx.error("use of NULL environment is defunct")),
            ENVSXP => args.root(1),
            OBJSXP if args.get(cx, 1).is_s4() => match crate::attrib::simple_as_environment(args.get(cx, 1)) {
                Some(e) => s.root(cx, e),
                None => return Err(cx.error("invalid 'envir' argument")),
            },
            _ => return Err(cx.error("invalid 'envir' argument")),
        };
        let inh = as_logical(cx, args.get(cx, 2));
        if inh == i32::MIN {
            return Err(cx.error("invalid 'inherits' argument"));
        }
        if cx.has_frame_event_hook() {
            cx.emit_frame_event(robigo_rtcore::FrameEvent::FrameReflect {
                env: rm_env.bind(cx),
                op: robigo_rtcore::FrameReflectOp::Remove,
            });
            cx.emit_frame_event(robigo_rtcore::FrameEvent::SideEffect);
        }
        let n = name.bind(cx).len().unwrap_or(0);
        for i in 0..n {
            cx.scope(|cx, s| {
                let sym = crate::text::install_tr_char(cx, s, name, i)?;
                let tenv = s.root(cx, rm_env.bind(cx));
                let mut done = false;
                while tenv.bind(cx) != cx.empty_env() {
                    done = cx.remove_variable(sym, tenv)?;
                    if done || inh == 0 {
                        break;
                    }
                    if !matches!(tenv.bind(cx).view(), View::Env(_)) {
                        break;
                    }
                    tenv.replace_with(cx, |cx| match tenv.bind(cx).view() {
                        View::Env(e) => Ok(e.enclos()),
                        _ => unreachable!("robigo: checked above"),
                    })?;
                }
                if !done {
                    // R: warning(_("object '%s' not found"), EncodeChar(PRINTNAME(tsym)))
                    let nm = cx.encode_sym_name(sym.bind(cx).as_sym().unwrap());
                    let msg = cx.tr_r_fmt("object '%s' not found", &[nm.as_bytes()]);
                    cx.warning_bytes(&msg)?;
                }
                Ok(())
            })?;
        }
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// `as.environment(x)`: an environment itself; a search-list name; a
/// position (`pos2env`).
// R: envir.c:do_as_environment, matchEnvir, pos2env
pub fn do_as_environment(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("as.environment").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let arg = args.get(cx, 0);
    if arg.sexptype() == ENVSXP {
        out.set(cx, arg);
        return Ok(());
    }
    static AS_ENV: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("as.environment");
    let robigo_rtcore::Dispatched::Default(out) = crate::coerce::dispatch_or_eval(cx, &AS_ENV, call, args, env, out)?
    else {
        return Ok(());
    };
    let arg = args.get(cx, 0);
    match arg.sexptype() {
        STRSXP => {
            let what = match arg.as_vector::<Char<'_>>() {
                Some(v) if !v.is_empty() => v.get(0).bytes().to_vec(),
                _ => b"NA".to_vec(),
            };
            let found = match &what[..] {
                b".GlobalEnv" => Some(cx.global_env()),
                b"package:base" => Some(cx.base_env()),
                _ => {
                    // the search list's "name" attributes
                    let mut t = match cx.global_env().view() {
                        View::Env(e) => e.enclos(),
                        _ => cx.empty_env(),
                    };
                    let mut hit = None;
                    while t != cx.empty_env() {
                        let named = crate::attrib::get_value(t, b"name")
                            .and_then(|n| n.as_vector::<Char<'_>>())
                            .is_some_and(|n| !n.is_empty() && n.get(0).bytes() == &what[..]);
                        if named {
                            hit = Some(t);
                            break;
                        }
                        t = match t.view() {
                            View::Env(e) => e.enclos(),
                            _ => break,
                        };
                    }
                    hit
                }
            };
            match found {
                Some(e) => {
                    out.set(cx, e);
                    Ok(())
                }
                None => {
                    let msg = format!("no item called \"{}\" on the search list", String::from_utf8_lossy(&what));
                    Err(cx.error_call(Some(call), &msg))
                }
            }
        }
        REALSXP | INTSXP => {
            let pos = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
            if arg_len(cx, args) != 1 {
                return Err(not_yet(cx, Some(call), "as.environment() of several positions"));
            }
            if pos == i32::MIN || pos < -1 || pos == 0 {
                return Err(cx.error_call(Some(call), "invalid 'pos' argument"));
            }
            if pos == -1 {
                let mut c = cx.global_context();
                while c.callflag() & robigo_rtcore::ctxt::FUNCTION == 0 {
                    match c.next() {
                        Some(n) => c = n,
                        None => break,
                    }
                }
                if c.callflag() & robigo_rtcore::ctxt::FUNCTION == 0 {
                    return Err(cx.error_call(Some(call), "no enclosing environment"));
                }
                let e = c.sysparent();
                out.set(cx, e);
                return Ok(());
            }
            let mut e = cx.global_env();
            let mut p = pos;
            while e != cx.empty_env() && p > 1 {
                e = match e.view() {
                    View::Env(r) => r.enclos(),
                    _ => break,
                };
                p -= 1;
            }
            if p != 1 {
                return Err(cx.error_call(Some(call), "invalid 'pos' argument"));
            }
            out.set(cx, e);
            Ok(())
        }
        NILSXP => Err(cx.error_call(Some(call), "using 'as.environment(NULL)' is defunct")),
        OBJSXP => match crate::attrib::get_s4_data_slot_readonly(arg, ENVSXP) {
            Some(e) => {
                out.set(cx, e);
                Ok(())
            }
            None => Err(cx.error_call(Some(call), "S4 object does not extend class \"environment\"")),
        },
        // as.environment.list(): `list2env(x, NULL, emptyenv())` evaluated in
        // the caller's environment, so `list2env` is looked up from there
        VECSXP => cx.scope(|cx, s| {
            let x = s.root(cx, args.get(cx, 0));
            let c = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let f: Ref<'_> = cx.install(b"list2env")?.into();
                    // lang4(install("list2env"), arg, R_NilValue, R_EmptyEnv)
                    let t = cx.cons(cx.empty_env(), cx.nil())?;
                    let t = cx.cons(cx.nil(), t)?;
                    let t = cx.cons(x.bind(cx), t)?;
                    cx.lcons(f, t)
                })
            })?;
            cx.eval(c, env, out)
        }),
        _ => Err(cx.error_call(Some(call), "invalid object for 'as.environment'")),
    }
}

fn arg_len(cx: &Cx, args: Args<'_>) -> usize {
    args.get(cx, 0).len().unwrap_or(0)
}

/// `.Internal(environmentIsLocked(env))`.
// R: envir.c:do_envIsLocked, R_EnvironmentIsLocked
pub fn do_env_is_locked(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("environmentIsLocked", true).check_arity(cx, call, args)?;
    let locked = cx.environment_is_locked(args.root(0))?;
    out.set(cx, cx.logical_value(locked as i32));
    Ok(())
}
