use super::vector::{coerce_vector, coerce_vector_lazy};
use crate::attrib::{self, Attrs};
use crate::registry;
use crate::util::check1arg;
use crate::util::{is_numeric, not_yet, str2type, type_to_char, type2char};
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Args, Char, Cx, Dispatched, Encoding, FreshVec, Generic, Lgl, NeedGc, Out, RResult, Ref, Root, View,
};

// R: coerce.c:do_asfunction
pub fn do_asfunction(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("as.function.default", true).check_arity(cx, call, args)?;
    let (arglist, envir) = (args.root(0), args.root(1));
    if !matches!(arglist.bind(cx).sexptype(), NILSXP | VECSXP) {
        return Err(cx.error("list argument expected"));
    }
    match envir.bind(cx).sexptype() {
        NILSXP => return Err(cx.error("use of NULL environment is defunct")),
        ENVSXP => {}
        _ => return Err(cx.error("invalid environment")),
    }
    let n = arglist.bind(cx).len().unwrap_or(0);
    if n < 1 {
        return Err(cx.error("argument must have length at least 1"));
    }
    cx.scope(|cx, s| {
        // the formals: elements 1..n-1, tagged by their non-empty names via
        // installTrChar in forward order (R: coerce.c:do_asfunction)
        let tags = crate::text::install_names(cx, s, arglist, n - 1)?;
        let formals = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let l = arglist.bind(cx);
                let v = l.as_vector::<Ref<'_>>().unwrap();
                let mut p = cx.nil();
                for i in (0..n - 1).rev() {
                    p = match tags.get(i).copied().flatten() {
                        Some(t) => cx.cons_tagged(v.get(i), p, t.bind(cx).as_sym().unwrap())?,
                        None => cx.cons(v.get(i), p)?,
                    };
                }
                Ok(p)
            })
        })?;
        crate::bytecode::check_formals(cx, formals, "as.function")?;
        let body = s.root(cx, arglist.bind(cx).as_vector::<Ref<'_>>().unwrap().get(n - 1));
        let ok = matches!(body.bind(cx).sexptype(), NILSXP | LISTSXP | LANGSXP | SYMSXP | EXPRSXP | BCODESXP)
            || crate::attrib::is_vector(body.bind(cx));
        if !ok {
            return Err(cx.error("invalid body for function"));
        }
        // R: dstruct.c:mkCLOSXP
        cx.build(out, |cx| cx.closure(formals.bind(cx), body.bind(cx), envir.bind(cx)))
    })
}

/// `DispatchOrEval(call, op, generic, args, rho, &ans, dropmissing, 1)` for
/// a builtin: a method runs only when the first argument is an object.
pub fn dispatch_or_eval<'o>(
    cx: &mut Cx,
    g: &'static Generic,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'o>,
) -> RResult<Dispatched<'o>> {
    if !args.is_empty() && args.get(cx, 0).is_object() {
        cx.try_dispatch(g, call, args, env, out)
    } else {
        Ok(Dispatched::Default(out))
    }
}

fn without_attrib<'g>(cx: &'g Cx, x: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    if !attrib::has_attrib(x) && !x.is_object() && !x.is_s4() {
        return Ok(x);
    }
    let none = Attrs::new();
    copy_with(cx, x, &none)
}

/// Replace `res` with a copy stripped of its attributes (rooting the previous
/// value before [`Root::reset`] clears the slot to `NULL`).
fn strip_attrib_in_place(cx: &mut Cx, res: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let prev = s.root(cx, res.bind(cx));
        let o = res.reset(cx);
        cx.build(o, |cx| without_attrib(cx, prev.bind(cx)))
    })
}

pub fn copy_with<'g>(cx: &'g Cx, x: Ref<'g>, a: &Attrs<'g>) -> Result<Ref<'g>, NeedGc> {
    macro_rules! plain {
        ($t:ty, $v:expr) => {{
            let mut c = match $v.dataptr_or_null() {
                Some(s) => cx.alloc_copy::<$t>(s)?,
                None => cx.alloc_with::<$t>($v.len(), |i| $v.get(i))?,
            };
            a.apply(cx, &mut c)?;
            c.finish().into()
        }};
    }
    Ok(match x.view() {
        View::Lgl(v) => plain!(Lgl, v),
        View::Int(v) => plain!(i32, v),
        View::Real(v) => plain!(f64, v),
        View::Cplx(v) => plain!(robigo_rtcore::Rcomplex, v),
        View::Raw(v) => plain!(u8, v),
        View::Str(v) => {
            let mut c = cx.alloc_vector::<Char<'g>>(v.len())?;
            for i in 0..v.len() {
                c.set(i, v.get(i));
            }
            a.apply(cx, &mut c)?;
            c.finish().into()
        }
        View::List(v) | View::Expr(v) => {
            let mut c = if x.sexptype() == EXPRSXP { cx.alloc_expression(v.len())? } else { cx.alloc_vector(v.len())? };
            for i in 0..v.len() {
                c.set(i, v.get(i));
            }
            a.apply(cx, &mut c)?;
            c.finish().into()
        }
        _ => x,
    })
}

/// `ascommon(call, u, type)` then (`clear`) `CLEAR_ATTRIB`, using
/// [`coerce_vector_with`] so character/list/pairlist coercions collect
/// between elements. `CLOSXP` (`asFunction`) is not ported.
// R: coerce.c:ascommon
pub(crate) fn ascommon(cx: &mut Cx, call: Root<'_>, u: Root<'_>, ty: u8, clear: bool, out: Out<'_>) -> RResult<()> {
    let uv = u.bind(cx);
    let t = uv.sexptype();
    let is_vector = attrib::is_vector(uv);
    let is_list = matches!(t, LISTSXP | NILSXP);
    let is_language = matches!(t, LANGSXP | NILSXP);
    if is_vector || is_list || is_language || (t == SYMSXP && ty == EXPRSXP) {
        let res = out.root();
        if ty != ANYSXP && t != ty {
            coerce_vector_lazy(cx, u, ty, !clear, out)?;
        } else {
            out.set(cx, uv);
        }
        // as.pairlist of an atomic vector drops its attributes (the tags
        // stay: they are the pairlist's names)
        let rv = res.bind(cx);
        if clear && !matches!(rv.sexptype(), NILSXP | LISTSXP | LANGSXP) && attrib::has_attrib(rv) {
            strip_attrib_in_place(cx, res)?;
        }
        return Ok(());
    }
    if t == SYMSXP && ty == STRSXP {
        return cx.build(out, |cx| {
            let mut s = cx.alloc_vector::<Char<'_>>(1)?;
            s.set(0, u.bind(cx).as_sym().unwrap().name(cx));
            Ok(s.finish().into())
        });
    }
    if t == SYMSXP && ty == SYMSXP {
        out.set(cx, uv);
        return Ok(());
    }
    if t == SYMSXP && ty == VECSXP {
        return cx.build(out, |cx| {
            let mut l = cx.alloc_vector::<Ref<'_>>(1)?;
            l.set(0, u.bind(cx));
            Ok(l.finish().into())
        });
    }
    let msg = format!("cannot coerce type '{}' to vector of type '{}'", type_to_char(uv), type2char(ty));
    Err(cx.error_call(Some(call), &msg))
}

const AS_CHARACTER: Generic = Generic::builtin("as.character");
const AS_INTEGER: Generic = Generic::builtin("as.integer");
const AS_DOUBLE: Generic = Generic::builtin("as.double");
const AS_COMPLEX: Generic = Generic::builtin("as.complex");
const AS_LOGICAL: Generic = Generic::builtin("as.logical");
const AS_RAW: Generic = Generic::builtin("as.raw");

/// `do_asatomic` for names.c's code `CODE`: 0 `as.character`, 1
/// `as.integer`, 2 `as.double`, 3 `as.complex`, 4 `as.logical`, 5
/// `as.raw`.
// R: coerce.c:do_asatomic
pub fn do_asatomic<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    check1arg(cx, args, call, "x")?;
    let (g, ty): (&'static Generic, u8) = match CODE {
        0 => (&AS_CHARACTER, STRSXP),
        1 => (&AS_INTEGER, INTSXP),
        2 => (&AS_DOUBLE, REALSXP),
        3 => (&AS_COMPLEX, CPLXSXP),
        4 => (&AS_LOGICAL, LGLSXP),
        _ => (&AS_RAW, RAWSXP),
    };
    let Dispatched::Default(out) = dispatch_or_eval(cx, g, call, args, env, out)? else { return Ok(()) };
    // checkArity: as.raw takes one argument, the others any number
    if CODE == 5 {
        crate::row!("as.raw").check_arity(cx, call, args)?;
    }
    if args.is_empty() {
        // CAR(R_NilValue) is NULL
        return cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            ascommon(cx, call, nil, ty, true, out)
        });
    }
    let x = args.root(0);
    if x.bind(cx).sexptype() == ty {
        if x.bind(cx).needs_rooted_altrep() {
            return without_attrib_altrep(cx, x, out);
        }
        return cx.build(out, |cx| without_attrib(cx, x.bind(cx)));
    }
    if ty == REALSXP
        && x.bind(cx).own_class() == Some(robigo_rtcore::altrep::own::OwnClass::CompactIntseq)
        && !attrib::has_attrib(x.bind(cx))
    {
        return cx.coerce_compact_to_real_lazy(x, out);
    }
    ascommon(cx, call, x, ty, true, out)
}

#[cold]
#[inline(never)]
fn without_attrib_altrep(cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
    if !attrib::has_attrib(x.bind(cx)) {
        out.set(cx, x.bind(cx));
        return Ok(());
    }
    let res = out.root();
    cx.shallow_duplicate(x, out)?;
    if attrib::has_attrib(res.bind(cx)) {
        strip_attrib_in_place(cx, res)?;
    }
    Ok(())
}

const AS_VECTOR: Generic = Generic::builtin("as.vector");

// R: coerce.c:do_asvector
pub fn do_asvector(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let Dispatched::Default(out) = dispatch_or_eval(cx, &AS_VECTOR, call, args, env, out)? else { return Ok(()) };
    crate::row!("as.vector", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let mode = {
            let m = args.get(cx, 1);
            m.as_scalar::<Char<'_>>().map(|c| c.bytes().to_vec())
        };
        let Some(mode) = mode else { return Err(cx.error("invalid 'mode' argument")) };
        let ty = if mode == b"function" { Some(CLOSXP) } else { str2type(&mode) };
        let mut x = args.root(0);
        {
            let xv = x.bind(cx);
            if xv.is_s4() && xv.sexptype() == OBJSXP {
                // R: coerce.c:do_asvector: R_getS4DataSlot(x, ANYSXP)
                match crate::attrib::get_s4_data_slot_readonly(xv, ANYSXP) {
                    Some(slot) => x = s.root(cx, slot),
                    None => return Err(cx.error("no method for coercing this S4 class to a vector")),
                }
            }
        }
        let Some(ty) = ty.filter(|&t| {
            matches!(
                t,
                SYMSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | EXPRSXP | VECSXP | LISTSXP | CLOSXP | RAWSXP
            ) || t == ANYSXP
        }) else {
            // "any" and the type itself are taken before this check in GNU R;
            // an unknown mode reaches it
            let same = ty.is_some_and(|t| t == x.bind(cx).sexptype());
            if same {
                out.set(cx, x.bind(cx));
                return Ok(());
            }
            return Err(cx.error("invalid 'mode' argument"));
        };
        if ty == CLOSXP && x.bind(cx).sexptype() != CLOSXP {
            let f = x.bind(cx).sexptype();
            if !matches!(f, BUILTINSXP | SPECIALSXP) {
                return Err(not_yet(cx, Some(call), "as.vector(x, \"function\") (asFunction)"));
            }
        }
        let xt = x.bind(cx).sexptype();
        if ty == ANYSXP || xt == ty {
            match xt {
                LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => {
                    if x.bind(cx).needs_rooted_altrep() {
                        return without_attrib_altrep(cx, x, out);
                    }
                    return cx.build(out, |cx| without_attrib(cx, x.bind(cx)));
                }
                // _R_IS_AS_VECTOR_EXPERIMENTS_ is unset: a list stays as
                // it is
                EXPRSXP | VECSXP => {
                    out.set(cx, x.bind(cx));
                    return Ok(());
                }
                _ => {}
            }
        }
        if ty == CLOSXP {
            // isFunction(x): a builtin or special is returned as it is
            out.set(cx, x.bind(cx));
            return Ok(());
        }
        // CLEAR_ATTRIB unless the result is NULL, a pairlist, a call or a list
        let clear = !matches!(ty, NILSXP | LISTSXP | LANGSXP | VECSXP | EXPRSXP);
        let res = out.root();
        ascommon(cx, call, x, ty, clear, out)?;
        let rv = res.bind(cx);
        if !matches!(rv.sexptype(), NILSXP | LISTSXP | LANGSXP | VECSXP | EXPRSXP) && attrib::has_attrib(rv) {
            strip_attrib_in_place(cx, res)?;
        }
        Ok(())
    })
}

// R: coerce.c:do_typeof
pub fn do_typeof(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("typeof", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    cx.build(out, |cx| {
        let name = type_to_char(x.bind(cx));
        cx.mk_string(name.as_bytes(), Encoding::Native)
    })
}

// R: coerce.c:do_isvector
pub fn do_isvector(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("is.vector", true).check_arity(cx, call, args)?;
    let Some(mode) = args.get(cx, 1).as_scalar::<Char<'_>>().map(|c| c.bytes().to_vec()) else {
        return Err(cx.error("invalid 'mode' argument"));
    };
    let x = args.get(cx, 0);
    let stype: &[u8] = if mode == b"name" { b"symbol" } else { &mode };
    let mut ans = if stype == b"any" {
        attrib::is_vector(x)
    } else if stype == b"numeric" {
        is_numeric(x) && x.sexptype() != LGLSXP
    } else {
        stype == type_to_char(x).as_bytes()
    };
    // only a names attribute is allowed
    if ans && attrib::attrs(x).any(|a| a.tag.name_bytes() != b"names") {
        ans = false;
    }
    cx.build_scalar(out, Lgl(ans as i32))
}

// R: coerce.c:copyDimAndNames
fn dim_and_names<'g>(x: Ref<'g>) -> Attrs<'g> {
    let mut a = Attrs::new();
    if !attrib::is_vector(x) {
        return a;
    }
    if let Some(d) = attrib::get(x, b"dim") {
        a.install(d);
    }
    let nm = if attrib::is_array(x) { attrib::get(x, b"dimnames") } else { attrib::get(x, b"names") };
    if let Some(n) = nm {
        a.install(n);
    }
    a
}

fn lgl_like<'g>(cx: &'g Cx, x: Ref<'g>, n: usize, f: impl FnMut(usize) -> bool) -> Result<Ref<'g>, NeedGc> {
    let mut f = f;
    let mut r: FreshVec<'g, Lgl> = cx.alloc_with(n, |i| Lgl(f(i) as i32))?;
    dim_and_names(x).apply(cx, &mut r)?;
    Ok(r.finish().into())
}

fn list_elt_na(cx: &Cx, s: Ref<'_>) -> bool {
    if !attrib::is_vector(s) || s.len() != Some(1) {
        return false;
    }
    match s.view() {
        View::Lgl(v) => v.get(0).0 == i32::MIN,
        View::Int(v) => v.get(0) == i32::MIN,
        View::Real(v) => v.get(0).is_nan(),
        View::Str(v) => v.get(0) == cx.na_string(),
        View::Cplx(v) => v.get(0).r.is_nan() || v.get(0).i.is_nan(),
        _ => false,
    }
}

const IS_NA: Generic = Generic { name: "is.na", group: None, drop_missing: true, args_evaluated: true };
const IS_NAN: Generic = Generic { name: "is.nan", group: None, drop_missing: true, args_evaluated: true };
const IS_FINITE: Generic = Generic::builtin("is.finite");
const IS_INFINITE: Generic = Generic::builtin("is.infinite");

fn is_family<'o>(
    cx: &mut Cx,
    row: &'static registry::Builtin,
    g: &'static Generic,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'o>,
) -> RResult<Option<Out<'o>>> {
    row.check_arity(cx, call, args)?;
    let name = row.name;
    check1arg(cx, args, call, "x")?;
    match dispatch_or_eval(cx, g, call, args, env, out)? {
        Dispatched::Done => Ok(None),
        Dispatched::Default(o) => {
            if args.get(cx, 0).needs_rooted_altrep() {
                return Err(not_yet(cx, Some(call), &format!("{name}() of a package ALTREP vector")));
            }
            Ok(Some(o))
        }
    }
}

// R: coerce.c:do_isna
pub fn do_isna(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let row = crate::row!("is.na");
    row.check_arity(cx, call, args)?;
    check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = dispatch_or_eval(cx, &IS_NA, call, args, env, out)? else { return Ok(()) };
    let x = args.root(0);
    if x.bind(cx).needs_rooted_altrep() {
        if let Some((arg, _)) = cx.deferred_string_arg_and_info(x.bind(cx)) {
            if !arg.needs_rooted_altrep() {
                return cx.build(out, |cx| {
                    let xv = x.bind(cx);
                    let (arg, _) = cx.deferred_string_arg_and_info(xv).unwrap();
                    if arg.known_no_na() {
                        let n = arg.len().expect("robigo: non-rooted deferred_string source has a length");
                        return lgl_like(cx, xv, n, |_| false);
                    }
                    match arg.view() {
                        View::Int(v) => lgl_like(cx, xv, v.len(), |i| v.get(i) == i32::MIN),
                        View::Real(v) => lgl_like(cx, xv, v.len(), |i| robigo_text::is_na(v.get(i))),
                        _ => unreachable!("robigo: deferred_string source is INTSXP or REALSXP"),
                    }
                });
            }
            cx.materialize(x)?;
        } else {
            return Err(not_yet(cx, Some(call), "is.na() of a package ALTREP vector"));
        }
    }
    let t = x.bind(cx).sexptype();
    let other = !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | LISTSXP | VECSXP | RAWSXP | NILSXP);
    if other {
        let msg = format!("is.na() applied to non-(list or vector) of type '{}'", type_to_char(x.bind(cx)));
        cx.warning_call(Some(call), &msg)?;
    }
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let na = cx.na_string();
        match xv.view() {
            View::Lgl(v) => lgl_like(cx, xv, v.len(), |i| v.get(i).0 == i32::MIN),
            View::Int(v) => lgl_like(cx, xv, v.len(), |i| v.get(i) == i32::MIN),
            View::Real(v) => lgl_like(cx, xv, v.len(), |i| v.get(i).is_nan()),
            View::Cplx(v) => lgl_like(cx, xv, v.len(), |i| v.get(i).r.is_nan() || v.get(i).i.is_nan()),
            View::Str(v) => lgl_like(cx, xv, v.len(), |i| v.get(i) == na),
            View::List(v) => lgl_like(cx, xv, v.len(), |i| list_elt_na(cx, v.get(i))),
            View::Pairlist(_) => {
                let items = cars(xv);
                lgl_like(cx, xv, items.len(), |i| list_elt_na(cx, items[i]))
            }
            View::Raw(v) => lgl_like(cx, xv, v.len(), |_| false),
            // the other types: xlength(x) FALSEs
            _ => lgl_like(cx, xv, xlength(xv), |_| false),
        }
    })
}

fn cars(x: Ref<'_>) -> Vec<Ref<'_>> {
    let mut v = Vec::new();
    let mut c = x.as_cons();
    while let Some(cell) = c {
        v.push(cell.car());
        c = cell.cdr().as_cons();
    }
    v
}

/// GNU R's `xlength(x)`: a vector's length, a pairlist's or call's number
/// of cells, an environment's number of bindings is not needed here (1 for
/// any other object). A package ALTREP vector's length is its class's
/// Length method, which this cannot run: such an object reads as 1, so a
/// caller that can meet one uses [`xlength_mut`].
pub fn xlength(x: Ref<'_>) -> usize {
    match x.sexptype() {
        NILSXP => 0,
        LISTSXP | LANGSXP | DOTSXP => cars(x).len(),
        _ => x.len().unwrap_or(1),
    }
}

/// [`xlength`] where a package ALTREP vector's length is its class's Length
/// method (`XLENGTH` and `LENGTH` call `ALTREP_LENGTH`: C that may allocate
/// or re-enter R).
// R: Rinlinedfuns.h:xlength, altrep.c:ALTREP_LENGTH
pub fn xlength_mut(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    if x.bind(cx).needs_rooted_altrep() {
        return cx.altrep_length(x);
    }
    Ok(xlength(x.bind(cx)))
}

// R: coerce.c:do_isnan
pub fn do_isnan(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let Some(out) = is_family(cx, crate::row!("is.nan"), &IS_NAN, call, args, env, out)? else { return Ok(()) };
    finite_family(cx, call, args.root(0), out, |v| v.is_nan() && !robigo_text::is_na(v), false)
}

// R: coerce.c:do_isfinite
pub fn do_isfinite(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let Some(out) = is_family(cx, crate::row!("is.finite"), &IS_FINITE, call, args, env, out)? else { return Ok(()) };
    finite_family(cx, call, args.root(0), out, f64::is_finite, true)
}

// R: coerce.c:do_isinfinite
pub fn do_isinfinite(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let Some(out) = is_family(cx, crate::row!("is.infinite"), &IS_INFINITE, call, args, env, out)? else {
        return Ok(());
    };
    finite_family(cx, call, args.root(0), out, f64::is_infinite, false)
}

fn finite_family(
    cx: &mut Cx,
    call: Root<'_>,
    x: Root<'_>,
    out: Out<'_>,
    real: fn(f64) -> bool,
    finite: bool,
) -> RResult<()> {
    let t = x.bind(cx).sexptype();
    if !matches!(t, STRSXP | RAWSXP | NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP) {
        let msg = format!("default method not implemented for type '{}'", type_to_char(x.bind(cx)));
        return Err(cx.error_call(Some(call), &msg));
    }
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        match xv.view() {
            View::Lgl(v) => lgl_like(cx, xv, v.len(), |i| finite && v.get(i).0 != i32::MIN),
            View::Int(v) => lgl_like(cx, xv, v.len(), |i| finite && v.get(i) != i32::MIN),
            View::Real(v) => lgl_like(cx, xv, v.len(), |i| real(v.get(i))),
            View::Cplx(v) => lgl_like(cx, xv, v.len(), |i| {
                let z = v.get(i);
                if finite { real(z.r) && real(z.i) } else { real(z.r) || real(z.i) }
            }),
            _ => lgl_like(cx, xv, xlength(xv), |_| false),
        }
    })
}

const ANY_NA: Generic = Generic::builtin("anyNA");

// R: coerce.c:do_anyNA
pub fn do_any_na(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.is_empty() || args.len() > 2 {
        return Err(cx.error_call(Some(call), "anyNA takes 1 or 2 arguments"));
    }
    let Dispatched::Default(out) = dispatch_or_eval(cx, &ANY_NA, call, args, env, out)? else { return Ok(()) };
    let (x_root, recursive) = if args.len() == 1 {
        check1arg(cx, args, call, "x")?;
        (args.root(0), false)
    } else {
        // R: coerce.c:do_anyNA — matchArgs_NR over formals (x, recursive)
        let m = crate::util::match_args(cx, call, &["x", "recursive"], args)?;
        let Some(xi) = m.formals[0] else {
            return Err(cx.error_call(Some(call), "argument \"x\" is missing, with no default"));
        };
        let recursive = match m.formals[1] {
            Some(ri) => crate::util::as_bool2(cx, call, args.root(ri))?,
            None => false,
        };
        (args.root(xi), recursive)
    };
    let ans = any_na(cx, call, x_root, recursive, env)?;
    cx.build_scalar(out, Lgl(ans as i32))
}

// R: coerce.c:anyNA
fn any_na(cx: &mut Cx, call: Root<'_>, x: Root<'_>, recursive: bool, env: Root<'_>) -> RResult<bool> {
    let (t, obj) = {
        let xv = x.bind(cx);
        (xv.sexptype(), xv.is_object())
    };
    let is_list = matches!(t, VECSXP | LISTSXP);
    if obj || (is_list && !recursive) {
        return cx.scope(|cx, s| {
            let e = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let isna = cx.install(b"is.na")?;
                    let any = cx.install(b"any")?;
                    let inner = cx.lang2(isna.into(), x.bind(cx))?;
                    cx.lang2(any.into(), inner)
                })
            })?;
            let r = s.capture(cx, |cx, o| cx.eval(e, env, o))?;
            Ok(crate::util::as_logical(cx, r.bind(cx)) == 1)
        });
    }
    if x.bind(cx).needs_rooted_altrep() {
        if cx.altrep_no_na(x)? {
            return Ok(false);
        }
        return cx.scope(|cx, s| {
            let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec_region(x, o))?;
            any_na(cx, call, mat, recursive, env)
        });
    }
    let xv = x.bind(cx);
    if xv.known_no_na() {
        return Ok(false);
    }
    let na = cx.na_string();
    Ok(match xv.view() {
        // (INTEGER_NO_NA, then ITERATE_BY_REGION: one of robigo's compact
        // sequences, reached in a list, is read by element)
        View::Real(v) => match v.dataptr_or_null() {
            Some(s) => s.iter().any(|x| x.is_nan()),
            None => (0..v.len()).any(|i| v.get(i).is_nan()),
        },
        View::Int(v) => match v.dataptr_or_null() {
            Some(s) => s.contains(&i32::MIN),
            None => (0..v.len()).any(|i| v.get(i) == i32::MIN),
        },
        View::Lgl(v) => match v.dataptr_or_null() {
            Some(s) => s.iter().any(|x| x.0 == i32::MIN),
            None => (0..v.len()).any(|i| v.get(i).0 == i32::MIN),
        },
        View::Cplx(v) => v.as_slice().unwrap().iter().any(|z| z.r.is_nan() || z.i.is_nan()),
        View::Str(v) => v.as_slice().unwrap().contains(&na),
        View::Raw(_) | View::Null => false,
        View::List(_) | View::Pairlist(_) => {
            let n = xlength(xv);
            for i in 0..n {
                let found = cx.scope(|cx, s| {
                    let e = s.root(cx, nth(x.bind(cx), i));
                    if e.bind(cx).is_object() {
                        return Err(not_yet(cx, Some(call), "anyNA(recursive = TRUE) of a list holding objects"));
                    }
                    any_na(cx, call, e, true, env)
                })?;
                if found {
                    return Ok(true);
                }
            }
            false
        }
        _ => {
            let msg = format!("anyNA() applied to non-(list or vector) of type '{}'", type_to_char(xv));
            return Err(cx.error(&msg));
        }
    })
}

fn nth(x: Ref<'_>, i: usize) -> Ref<'_> {
    match x.view() {
        View::List(v) | View::Expr(v) => v.get(i),
        _ => cars(x)[i],
    }
}

// R: coerce.c:do_storage_mode
pub fn do_storage_mode(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("storage.mode<-").check_arity(cx, call, args)?;
    check1arg(cx, args, call, "x")?;
    let value = {
        let v = args.get(cx, 1);
        match v.as_vector::<Char<'_>>() {
            Some(s) if !s.is_empty() && s.get(0) != cx.na_string() => Some(s.get(0).bytes().to_vec()),
            _ => None,
        }
    };
    let Some(value) = value else { return Err(cx.error("'value' must be non-null character string")) };
    let Some(ty) = str2type(&value) else {
        return Err(cx.error(match &value[..] {
            b"real" => "use of 'real' is defunct: use 'double' instead",
            b"single" => "use of 'single' is defunct: use mode<- instead",
            _ => "invalid value",
        }));
    };
    let obj = args.root(0);
    let (t, factor, atomic) = {
        let o = obj.bind(cx);
        (o.sexptype(), attrib::inherits(o, b"factor"), crate::util::is_vector_atomic(o))
    };
    if t == ty {
        out.set(cx, obj.bind(cx));
        return Ok(());
    }
    if factor {
        return Err(cx.error("invalid to change the storage mode of a factor"));
    }
    if !atomic && attrib::has_attrib(obj.bind(cx)) {
        return cx.scope(|cx, s| {
            let ans = s.capture(cx, |cx, o| coerce_vector(cx, obj, ty, o))?;
            if ans.bind(cx).sexptype() != NILSXP {
                let pairs: Vec<_> =
                    attrib::attrs(obj.bind(cx)).map(|a| (s.root(cx, a.tag.as_ref()), s.root(cx, a.value))).collect();
                for (tag, val) in pairs {
                    cx.install_attrib(ans, tag, val)?;
                }
                cx.set_object_bit(ans, obj.bind(cx).is_object());
            }
            out.set(cx, ans.bind(cx));
            Ok(())
        });
    }
    // coerceVector then SHALLOW_DUPLICATE_ATTRIB(ans, obj): an atomic
    // coercion keeps every attribute already
    coerce_vector_lazy(cx, obj, ty, true, out)
}

// R: coerce.c:do_docall
pub fn do_docall(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("do.call", true).check_arity(cx, call, args)?;
    let (fun, a, envir) = (args.root(0), args.root(1), args.root(2));
    let is_fn = matches!(fun.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP);
    let is_str = fun.bind(cx).as_vector::<Char<'_>>().is_some_and(|v| v.len() == 1);
    if !(is_fn || is_str) {
        return Err(cx.error("'what' must be a function or character string"));
    }
    if !matches!(a.bind(cx).sexptype(), NILSXP | VECSXP) {
        return Err(cx.error("'args' must be a list"));
    }
    if envir.bind(cx).sexptype() != ENVSXP {
        return Err(cx.error("'envir' must be an environment"));
    }
    if fun.bind(cx).sexptype() == SPECIALSXP {
        // PRIMNAME(fun) == ".Internal": the primitive object base binds
        let is_internal = cx.scope(|cx, s| {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".Internal")?.into())))?;
            let base = s.root(cx, cx.base_env());
            let v = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, true, o))?;
            Ok::<bool, robigo_rtcore::RError>(v.bind(cx) == fun.bind(cx))
        })?;
        if is_internal {
            return Err(cx.error("illegal usage"));
        }
    }
    cx.scope(|cx, s| {
        // R: coerce.c:do_docall: translateChar(STRING_ELT(fun, 0)), then
        // check ".Internal" and install(str)
        let froot = if is_str {
            let fname = crate::text::native_elt(cx, fun, 0)?;
            if fname == b".Internal" {
                return Err(cx.error("illegal usage"));
            }
            if let Err(m) = crate::text::check_install_name(&fname) {
                return Err(cx.error(&m));
            }
            cx.install_rooted(s, &fname)?
        } else {
            fun
        };
        let n = match a.bind(cx).view() {
            View::List(v) => v.len(),
            _ => 0,
        };
        let tags = crate::text::install_names(cx, s, a, n)?;
        let c = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let av = a.bind(cx);
                let items: Vec<Ref<'_>> = match av.view() {
                    View::List(v) => (0..v.len()).map(|i| v.get(i)).collect(),
                    _ => Vec::new(),
                };
                let mut l = cx.nil();
                for (i, &e) in items.iter().enumerate().rev() {
                    l = match tags.get(i).copied().flatten() {
                        Some(t) => cx.cons_tagged(e, l, t.bind(cx).as_sym().unwrap())?,
                        None => cx.cons(e, l)?,
                    };
                }
                cx.lcons(froot.bind(cx), l)
            })
        })?;
        // under PROTECT(names) and PROTECT(c) (robigo_rtcore's ppacct); the
        // call is new each time, so it is evaluated without being compiled
        if crate::util::a4_plant_case(cx, call) && args.get(cx, 1).len() == Some(2) {
            // PLANT(A4, log): the function called one more time, its value dropped
            let o2 = s.out(cx);
            cx.with_pp_excess(2, |cx| cx.eval_call(c, envir, o2))?;
        }
        cx.with_pp_excess(2, |cx| cx.eval_call(c, envir, out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Options, OwnedIsolate};

    fn any_na_err(cx: &mut Cx, val: Root<'_>) -> String {
        cx.scope(|cx, s| {
            let call = s.root(cx, cx.nil());
            let env = s.root(cx, cx.global_env());
            let args = s.args(cx, &[val.bind(cx)], None);
            let out = s.out(cx);
            let err = do_any_na(cx, call, args, env, out).expect_err("expected anyNA error on non-vector");
            let msg_out = s.out(cx);
            let msg_root = msg_out.root();
            cx.resolve_exit(err, Some(msg_out));
            msg_root
                .bind(cx)
                .as_vector::<Char<'_>>()
                .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                .unwrap_or_default()
        })
    }

    #[test]
    fn any_na_rejects_env_and_special_symbol_without_reading_aliased_extra_bits() {
        let mut iso = OwnedIsolate::with_options(Options::default());
        let cx = iso.cx();
        cx.scope(|cx, s| {
            // `globalenv()` and a fresh closure-like environment frame:
            // `known_no_na()` / `known_sorted()` must ignore `extra::vector` bits
            // on ENVSXP (which alias non-vector header bits).
            let genv = s.root(cx, cx.global_env());
            assert!(!genv.bind(cx).known_no_na());
            assert_eq!(genv.bind(cx).known_sorted(), None);
            assert_eq!(any_na_err(cx, genv), "anyNA() applied to non-(list or vector) of type 'environment'");

            let frame = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(genv.bind(cx), false, 0))).unwrap();
            assert!(!frame.bind(cx).known_no_na());
            assert_eq!(frame.bind(cx).known_sorted(), None);
            assert_eq!(any_na_err(cx, frame), "anyNA() applied to non-(list or vector) of type 'environment'");

            // `quote(..1)` is a special symbol (`DDVAL`/special flags):
            // `known_no_na()` / `known_sorted()` must ignore `extra::vector` bits on SYMSXP.
            let dd1 = cx.install_rooted(s, b"..1").unwrap();
            assert!(!dd1.bind(cx).known_no_na());
            assert_eq!(dd1.bind(cx).known_sorted(), None);
            assert_eq!(any_na_err(cx, dd1), "anyNA() applied to non-(list or vector) of type 'symbol'");
        });
    }

    #[test]
    fn is_na_on_deferred_string_real_treats_nan_as_false_and_na_as_true() {
        let mut iso = OwnedIsolate::with_options(Options::default());
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let src = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[1.0, f64::NAN, robigo_text::NA_REAL])?.finish().into()))
                })
                .unwrap();
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(src, o)).unwrap();
            let call = s.root(cx, cx.nil());
            let env = s.root(cx, cx.global_env());
            let args = s.args(cx, &[ds.bind(cx)], None);
            let out = s.out(cx);
            let res = out.root();
            do_isna(cx, call, args, env, out).unwrap();
            let lv = res.bind(cx).as_vector::<Lgl>().unwrap();
            assert_eq!((0..lv.len()).map(|i| lv.get(i).0).collect::<Vec<_>>(), vec![0, 0, 1]);
        });
    }
}
