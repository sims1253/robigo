//! builtin.c's `.Internal(vector(mode, length))` and
//! `.Internal(environment(fun))`, and util.c's `nargs()`.

use crate::attrib;
use crate::coerce::vector::{as_real, coerce_vector, coercion_warning};
use crate::util::{is_vector_atomic, not_yet, str2type};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RResult, Rcomplex, Ref, Root, View};

/// `asVecSize(args[i])`: a vector size from the first element of an
/// integer, double or character vector; `Err` is GNU R's error message,
/// `Ok(None)` its -999 (the caller's "invalid argument"). A string is read
/// by `asReal`, which warns "NAs introduced by coercion" first.
// R: builtin.c:asVecSize
pub fn as_vec_size(cx: &mut Cx, args: Args<'_>, i: usize) -> RResult<Result<Option<usize>, &'static str>> {
    let (size, warn) = vec_size(cx, args.get(cx, i)).map_err(|m| cx.error_bytes(&m))?;
    coercion_warning(cx, warn)?;
    Ok(size)
}

/// `asVecSize(args[i])` as GNU R returns it, an `R_xlen_t`: a negative
/// size kept (`readLines`' `n = -1`), -999 for an argument that is no
/// vector size (the caller's "invalid argument"); `Err` is GNU R's error.
// R: builtin.c:asVecSize
pub fn as_vec_size_signed(cx: &mut Cx, args: Args<'_>, i: usize) -> RResult<Result<i64, &'static str>> {
    let x = args.get(cx, i);
    if !is_vector_atomic(x) || x.len().unwrap_or(0) < 1 {
        return Ok(Ok(-999));
    }
    let (d, warn) = match x.view() {
        View::Int(v) => {
            let r = v.get(0);
            return Ok(if r == i32::MIN { Err("vector size cannot be NA") } else { Ok(r as i64) });
        }
        View::Real(v) => (v.get(0), 0),
        View::Str(_) => as_real(cx, x).map_err(|m| cx.error_bytes(&m))?,
        _ => return Ok(Ok(-999)),
    };
    coercion_warning(cx, warn)?;
    Ok(match vec_size_of(d) {
        Err(e) => Err(e),
        // (R_xlen_t) d
        Ok(_) => Ok(d as i64),
    })
}

/// [`as_vec_size`]'s size, and `asReal`'s warning bits.
fn vec_size(cx: &Cx, x: Ref<'_>) -> Result<(Result<Option<usize>, &'static str>, u8), Vec<u8>> {
    if !is_vector_atomic(x) || x.len().unwrap_or(0) < 1 {
        return Ok((Ok(None), 0));
    }
    let (d, warn) = match x.view() {
        View::Int(v) => {
            let r = v.get(0);
            if r == i32::MIN {
                return Ok((Err("vector size cannot be NA"), 0));
            }
            return Ok((Ok((r >= 0).then_some(r as usize)), 0));
        }
        View::Real(v) => (v.get(0), 0),
        View::Str(_) => as_real(cx, x)?,
        _ => return Ok((Ok(None), 0)),
    };
    Ok((vec_size_of(d), warn))
}

/// The rest of `asVecSize`, on the size as a double.
fn vec_size_of(d: f64) -> Result<Option<usize>, &'static str> {
    if d.is_nan() {
        return Err("vector size cannot be NA/NaN");
    }
    if !d.is_finite() {
        return Err("vector size cannot be infinite");
    }
    if d > 4503599627370496.0 {
        return Err("vector size specified is too large");
    }
    // (R_xlen_t) d: a negative size is the caller's error
    Ok(if d <= -1.0 { None } else { Some(d as usize) })
}

/// `.Internal(vector(mode, length))`.
// R: builtin.c:do_makevector
pub fn do_makevector(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("vector", true).check_arity(cx, call, args)?;
    if crate::coerce::xlength(args.get(cx, 1)) != 1 {
        return Err(cx.error("invalid 'length' argument"));
    }
    let len = match as_vec_size(cx, args, 1)? {
        Err(m) => return Err(cx.error(m)),
        Ok(None) => return Err(cx.error("invalid 'length' argument")),
        Ok(Some(n)) => n,
    };
    // coerceVector(mode, STRSXP)
    let mode = cx.scope(|cx, s| {
        let m = s.out(cx);
        let mr = m.root();
        coerce_vector(cx, args.root(0), STRSXP, m)?;
        let v = mr.bind(cx);
        match v.as_scalar::<Char<'_>>() {
            Some(c) => Ok(c.bytes().to_vec()),
            None => Err(cx.error("invalid 'mode' argument")),
        }
    })?;
    let ty = str2type(&mode);
    match ty {
        Some(LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | EXPRSXP | VECSXP | RAWSXP) => {}
        Some(LISTSXP) => {
            if len > i32::MAX as usize {
                return Err(cx.error("too long for a pairlist"));
            }
            return cx.fill_pairlist(out, len, |cx, fill| {
                for i in fill.start()..len {
                    if fill.put(i, Ok((cx.nil(), None, None)))? {
                        return Ok(Ok(()));
                    }
                }
                Ok(Ok(()))
            });
        }
        _ => {
            let msg = format!("vector: cannot make a vector of mode '{}'.", String::from_utf8_lossy(&mode));
            return Err(cx.error(&msg));
        }
    }
    cx.build(out, |cx| {
        Ok(match ty.unwrap() {
            LGLSXP => cx.alloc_vector::<Lgl>(len)?.finish().into(),
            INTSXP => cx.alloc_vector::<i32>(len)?.finish().into(),
            REALSXP => cx.alloc_vector::<f64>(len)?.finish().into(),
            CPLXSXP => cx.alloc_vector::<Rcomplex>(len)?.finish().into(),
            RAWSXP => cx.alloc_vector::<u8>(len)?.finish().into(),
            STRSXP => cx.alloc_vector::<Char<'_>>(len)?.finish().into(),
            EXPRSXP => cx.alloc_expression(len)?.finish().into(),
            _ => cx.alloc_vector::<Ref<'_>>(len)?.finish().into(),
        })
    })
}

/// `.Internal(environment(fun))`: a closure's environment, the calling
/// frame for NULL, else the `.Environment` attribute.
// R: builtin.c:do_envir
pub fn do_envir(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("environment", true).check_arity(cx, call, args)?;
    let x = args.get(cx, 0);
    let r = match x.view() {
        View::Closure(c) => c.env(),
        View::Null => {
            let e = cx.global_context().sysparent();
            if cx.has_frame_event_hook() {
                cx.emit_frame_event(robigo_rtcore::FrameEvent::FrameReflect {
                    env: e,
                    op: robigo_rtcore::FrameReflectOp::Environment,
                });
            }
            e
        }
        _ => attrib::get_value(x, b".Environment").unwrap_or(cx.nil()),
    };
    out.set(cx, r);
    Ok(())
}

/// `.Internal(body(fun))`: a closure's body expression (`BODY_EXPR`: byte
/// code's source); for a primitive NULL, for anything else NULL with a
/// warning.
// R: builtin.c:do_body
pub fn do_body(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("body", true).check_arity(cx, call, args)?;
    let f = args.get(cx, 0);
    match f.view() {
        View::Closure(c) => {
            let b = crate::bytecode::expr(cx, c.body());
            out.set(cx, b);
            Ok(())
        }
        View::Builtin(_) | View::Special(_) => cx.build(out, |cx| Ok(cx.nil())),
        _ => {
            cx.warning_call(Some(call), "argument is not a function")?;
            cx.build(out, |cx| Ok(cx.nil()))
        }
    }
}

/// `.Internal(bodyCode(fun))`: a closure's BODY as it is (its byte code
/// when compiled), else NULL.
// R: builtin.c:do_bodyCode
pub fn do_bodycode(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("bodyCode", true).check_arity(cx, call, args)?;
    let f = args.get(cx, 0);
    let r = match f.view() {
        View::Closure(c) => c.body(),
        _ => cx.nil(),
    };
    out.set(cx, r);
    Ok(())
}

/// `.Internal(parent.env(env))`: an environment's enclosure.
// R: builtin.c:do_parentenv
pub fn do_parentenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("parent.env", true).check_arity(cx, call, args)?;
    let e = args.get(cx, 0);
    let ev = match e.view() {
        View::Env(ev) => ev,
        _ if e.sexptype() == OBJSXP && e.is_s4() => {
            return Err(not_yet(cx, Some(call), "parent.env() of an S4 object's environment"));
        }
        _ => return Err(cx.error("argument is not an environment")),
    };
    if e.sexp() == cx.empty_env().sexp() {
        return Err(cx.error("the empty environment has no parent"));
    }
    let p = ev.enclos();
    out.set(cx, p);
    Ok(())
}

/// `nargs()`: the number of arguments supplied to the call whose frame is
/// the caller's environment.
// R: util.c:do_nargs
pub fn do_nargs(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("nargs").check_arity(cx, call, args)?;
    let n = cx.nargs(env.bind(cx));
    cx.build_scalar(out, n)
}

/// `length(x)`: an internal generic; a method's double result that is a
/// whole number in the integer range becomes an integer.
// R: array.c:do_length
pub fn do_length(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("length").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    if args.get(cx, 0).is_object() {
        static LENGTH: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("length");
        let res = out.root();
        match cx.try_dispatch(&LENGTH, call, args, env, out)? {
            robigo_rtcore::Dispatched::Done => {
                let d = match res.bind(cx).view() {
                    View::Real(v) if v.len() == 1 => Some(v.get(0)),
                    _ => None,
                };
                if let Some(d) = d
                    && d.is_finite()
                    && d >= 0.0
                    && d <= i32::MAX as f64
                    && d.floor() == d
                {
                    let o = res.reset(cx);
                    cx.build_scalar(o, d as i32)?;
                }
                return Ok(());
            }
            robigo_rtcore::Dispatched::Default(o) => return length_dflt(cx, call, args.root(0), o),
        }
    }
    length_dflt(cx, call, args.root(0), out)
}

fn length_dflt(cx: &mut Cx, call: Root<'_>, x: Root<'_>, out: Out<'_>) -> RResult<()> {
    if x.bind(cx).needs_rooted_altrep() {
        return length_altrep(cx, call, x, out);
    }
    let n = match length(cx, x.bind(cx)) {
        Some(n) => n,
        None => return Err(not_yet(cx, Some(call), "length() of this environment")),
    };
    cx.build(out, |cx| {
        if n > i32::MAX as usize {
            Ok(cx.alloc_copy(&[n as f64])?.finish().into())
        } else {
            Ok(cx.alloc_copy(&[n as i32])?.finish().into())
        }
    })
}

/// [`length_dflt`] of a package ALTREP object: GNU R returns
/// `ScalarInteger(length(x))` after `xlength(x)`, so the class's Length
/// method runs twice, and the second answer is the result.
// R: array.c:do_length, altrep.c:ALTREP_LENGTH
#[inline(never)]
fn length_altrep(cx: &mut Cx, call: Root<'_>, x: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = cx.altrep_length(x)?;
    if n > i32::MAX as usize {
        return cx.build_scalar(out, n as f64);
    }
    match cx.altrep_length(x)? {
        n if n > i32::MAX as usize => Err(not_yet(cx, Some(call), "a long ALTREP length() from length")),
        n => cx.build_scalar(out, n as i32),
    }
}

/// GNU R's `xlength(x)`: a vector's length, a pairlist's or call's cells,
/// an environment's bindings (`Rf_envxlength`, all of them), 1 for any
/// other object. None for an environment robigo cannot list, and for a
/// package ALTREP object, whose length is its class's C method
/// ([`length_mut`]).
// R: Rinlinedfuns.h:xlength, envir.c:Rf_envxlength
pub fn length(cx: &Cx, x: Ref<'_>) -> Option<usize> {
    Some(match x.view() {
        View::Env(e) => cx.frame_bindings(e, true)?.len(),
        _ if x.needs_rooted_altrep() => return None,
        _ => crate::coerce::xlength(x),
    })
}

/// [`length`], with a package ALTREP object's Length method run
/// (`ALTREP_LENGTH`: C that may allocate and re-enter R).
// R: Rinlinedfuns.h:xlength, altrep.c:ALTREP_LENGTH
pub fn length_mut(cx: &mut Cx, x: Root<'_>) -> RResult<Option<usize>> {
    if x.bind(cx).needs_rooted_altrep() {
        return cx.altrep_length(x).map(Some);
    }
    Ok(length(cx, x.bind(cx)))
}

/// `.Internal(formals(fun))`: a closure's formals (the list itself, as
/// GNU R returns it, shared); NULL for a builtin or special, with a
/// warning for anything else.
// R: builtin.c:do_formals
pub fn do_formals(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("formals", true).check_arity(cx, call, args)?;
    let f = args.get(cx, 0);
    match f.view() {
        View::Closure(c) => {
            let formals = c.formals();
            out.set(cx, formals);
            Ok(())
        }
        View::Builtin(_) | View::Special(_) => cx.build(out, |cx| Ok(cx.nil())),
        _ => {
            cx.warning_call(Some(call), "argument is not a function")?;
            cx.build(out, |cx| Ok(cx.nil()))
        }
    }
}

const LENGTH_GETS: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("length<-");

/// `length(x) <- value`: an internal generic; else `xlengthgets(x,
/// asVecSize(value))`: the first elements, padded with NA (`raw(0)`'s 0, a
/// list's NULL), names alike; no other attribute.
// R: builtin.c:do_lengthgets, xlengthgets, asVecSize
pub fn do_lengthgets(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("length<-").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let robigo_rtcore::Dispatched::Default(out) =
        crate::coerce::dispatch_or_eval(cx, &LENGTH_GETS, call, args, env, out)?
    else {
        return Ok(());
    };
    if crate::coerce::xlength(args.get(cx, 1)) != 1 {
        return Err(cx.error("wrong length for 'value' argument"));
    }
    let len: i64 = match as_vec_size(cx, args, 1)? {
        Ok(Some(k)) => k as i64,
        Ok(None) => -999,
        Err(m) => return Err(cx.error(m)),
    };
    let x = args.get(cx, 0);
    let t = x.sexptype();
    if !attrib::is_vector(x) && !matches!(t, LISTSXP | NILSXP) {
        return Err(cx.error("cannot set length of non-(vector or list)"));
    }
    if len < 0 {
        return Err(cx.error("invalid value"));
    }
    let len = len as usize;
    if t == NILSXP && len > 0 {
        cx.warning("length of NULL cannot be changed")?;
    }
    if args.get(cx, 0).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "length<- of an allocating ALTREP vector"));
    }
    if crate::coerce::xlength(args.get(cx, 0)) == len {
        out.set(cx, args.get(cx, 0));
        return Ok(());
    }
    let x = args.root(0);
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let lenx = crate::coerce::xlength(xv);
        let k = len.min(lenx);
        // the names, cut or padded with ""
        let mut attrs = attrib::Attrs::new();
        if let Some(nm) = attrib::names(xv).and_then(|n| n.as_vector::<Char<'_>>()) {
            if !matches!(t, LISTSXP | NILSXP) {
                let mut n = cx.alloc_vector::<Char<'_>>(len)?;
                let blank = cx.mk_char(b"", robigo_rtcore::Encoding::Native)?;
                for i in 0..len {
                    n.set(i, if i < k { nm.get(i) } else { blank });
                }
                attrs.install(attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: n.finish().into() });
            }
        }
        macro_rules! fin {
            ($v:expr) => {{
                let mut f = $v;
                attrs.apply(cx, &mut f)?;
                f.finish().into()
            }};
        }
        Ok(match xv.view() {
            View::Null => cx.nil(),
            View::Lgl(v) => {
                let mut a = cx.alloc_vector::<Lgl>(len)?;
                let dst = a.as_mut_slice();
                dst[..k].copy_from_slice(&v.as_slice().unwrap()[..k]);
                dst[k..].fill(Lgl::NA);
                fin!(a)
            }
            View::Int(v) => {
                let mut a = cx.alloc_vector::<i32>(len)?;
                let dst = a.as_mut_slice();
                dst[..k].copy_from_slice(&v.as_slice().unwrap()[..k]);
                dst[k..].fill(i32::MIN);
                fin!(a)
            }
            View::Real(v) => {
                let mut a = cx.alloc_vector::<f64>(len)?;
                let dst = a.as_mut_slice();
                dst[..k].copy_from_slice(&v.as_slice().unwrap()[..k]);
                dst[k..].fill(robigo_numerics::NA_REAL);
                fin!(a)
            }
            View::Cplx(v) => {
                let na = Rcomplex { r: robigo_numerics::NA_REAL, i: robigo_numerics::NA_REAL };
                let mut a = cx.alloc_vector::<Rcomplex>(len)?;
                let dst = a.as_mut_slice();
                dst[..k].copy_from_slice(&v.as_slice().unwrap()[..k]);
                dst[k..].fill(na);
                fin!(a)
            }
            View::Raw(v) => {
                let mut a = cx.alloc_vector::<u8>(len)?;
                let dst = a.as_mut_slice();
                dst[..k].copy_from_slice(&v.as_slice().unwrap()[..k]);
                dst[k..].fill(0u8);
                fin!(a)
            }
            View::Str(v) => {
                let mut a = cx.alloc_vector::<Char<'_>>(len)?;
                let na = cx.na_string();
                for i in 0..len {
                    a.set(i, if i < k { v.get(i) } else { na });
                }
                fin!(a)
            }
            View::List(v) | View::Expr(v) => {
                let mut a = if t == EXPRSXP { cx.alloc_expression(len)? } else { cx.alloc_vector::<Ref<'_>>(len)? };
                for i in 0..k {
                    a.set(i, v.get(i));
                }
                fin!(a)
            }
            View::Pairlist(_) => {
                // the first cars and tags, then NULLs
                let mut cells: Vec<(Ref<'_>, Ref<'_>)> = Vec::new();
                let mut c = xv.as_cons();
                while let Some(cell) = c {
                    cells.push((cell.car(), cell.tag()));
                    c = cell.cdr().as_cons();
                }
                let mut head = cx.nil();
                for i in (0..len).rev() {
                    head = match cells.get(i) {
                        Some(&(car, tag)) => match tag.as_sym() {
                            Some(s) => cx.cons_tagged(car, head, s)?,
                            None => cx.cons(car, head)?,
                        },
                        None => cx.cons(cx.nil(), head)?,
                    };
                }
                head
            }
            _ => unreachable!("robigo: a vector or a pairlist"),
        })
    })
}

/// `.Internal(all.names(expr, functions, max.names, unique))` (also backs
/// `all.vars` with `functions = FALSE`).
// R: list.c:do_allnames, namewalk
pub fn do_allnames(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("all.names", true).check_arity(cx, call, args)?;
    let include_functions = match crate::util::as_logical(cx, args.get(cx, 1)) {
        i32::MIN => false,
        v => v != 0,
    };
    let max_count_i = crate::coerce::vector::as_integer_warn(cx, args.root(2))?;
    let max_count = if max_count_i == -1 {
        usize::MAX
    } else if max_count_i < 0 || max_count_i == i32::MIN {
        0
    } else {
        max_count_i as usize
    };
    let unique_names = match crate::util::as_logical(cx, args.get(cx, 3)) {
        i32::MIN => true,
        v => v != 0,
    };
    fn walk<'g>(
        cx: &'g Cx,
        s: Ref<'g>,
        include_functions: bool,
        max_count: usize,
        unique_names: bool,
        collected: &mut Vec<Char<'g>>,
    ) {
        if collected.len() >= max_count {
            return;
        }
        match s.sexptype() {
            SYMSXP => {
                let name = s.as_sym().unwrap().name(cx);
                if name.bytes().is_empty() {
                    return;
                }
                if unique_names && collected.contains(&name) {
                    return;
                }
                collected.push(name);
            }
            LANGSXP => {
                let mut cur = s;
                if !include_functions {
                    cur = match cur.as_cons() {
                        Some(c) => c.cdr(),
                        None => return,
                    };
                }
                while let Some(c) = cur.as_cons() {
                    walk(cx, c.car(), include_functions, max_count, unique_names, collected);
                    if collected.len() >= max_count {
                        return;
                    }
                    cur = c.cdr();
                }
            }
            EXPRSXP => {
                let v = s.as_vector::<Ref<'_>>().unwrap();
                for i in 0..v.len() {
                    walk(cx, v.get(i), include_functions, max_count, unique_names, collected);
                    if collected.len() >= max_count {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
    let expr = args.root(0);
    cx.build(out, |cx| {
        let mut collected = Vec::new();
        walk(cx, expr.bind(cx), include_functions, max_count, unique_names, &mut collected);
        let mut v = cx.alloc_vector::<Char<'_>>(collected.len())?;
        for (i, c) in collected.into_iter().enumerate() {
            v.set(i, c);
        }
        Ok(v.finish().into())
    })
}
