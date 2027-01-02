//! relop.c's comparison operators `== != < <= >= >`: `do_relop` and
//! `do_relop_dflt`, over the kernels in [`crate::kernel::relop`].
//!
//! Not here yet, each an error that says so: ordering strings under a
//! collation other than C (GNU R collates with ICU, the root collator in the
//! oracle's `C.UTF-8`), comparing a call (GNU R deparses it), and
//! `_R_COMPARE_LANG_OBJECTS` other than its default.
use crate::arith::{MISMATCH, Shape, Side, binary_shape, dim_late_error, set_ts, ts_late_error};
use crate::attrib::{self, Attrs};
use crate::coerce::{Strings, coerce_vector};
use crate::kernel::relop::{self as k, NA_LOGICAL, RelOp};
use crate::kernel::{mismatch, result_len, zip2};
use crate::text;
use crate::util::not_yet;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Cx, Dispatched, Generic, Lgl, Out, RResult, Rcomplex, Ref, Root, View};

// R: relop.c:do_relop
pub fn do_relop<const OP: u8>(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let op = RelOp::from_code(OP);
    let argc = args.len();
    let attr = |cx: &Cx, i: usize| i < argc && attrib::has_attrib(args.get(cx, i));
    let out = if attr(cx, 0) || attr(cx, 1) {
        match cx.try_dispatch(&Ops::<OP>::GENERIC, call, args, env, out)? {
            Dispatched::Done => return Ok(()),
            Dispatched::Default(out) => out,
        }
    } else {
        out
    };
    if argc != 2 {
        return Err(cx.error("operator needs two arguments"));
    }
    relop_dflt(cx, op, call, args.root(0), args.root(1), out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Str,
    Cplx,
    Num,
    Raw,
}

// R: relop.c:do_relop_dflt
pub fn relop_dflt(cx: &mut Cx, op: RelOp, call: Root<'_>, x: Root<'_>, y: Root<'_>, out: Out<'_>) -> RResult<()> {
    if x.bind(cx).needs_rooted_altrep() || y.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "comparison of a package ALTREP vector"));
    }
    // the simple scalar cases
    if let Some(v) = scalar(op, x.bind(cx), y.bind(cx)) {
        return cx.build_scalar(out, Lgl(v));
    }
    // symbols and calls (compute_language_relop, its default "eqonly")
    let lang = |r: Ref<'_>| matches!(r.sexptype(), SYMSXP | LANGSXP);
    if lang(x.bind(cx)) || lang(y.bind(cx)) {
        if robigo_inputs::var_os("_R_COMPARE_LANG_OBJECTS").is_some_and(|v| v != "eqonly") {
            return Err(not_yet(cx, Some(call), "_R_COMPARE_LANG_OBJECTS other than \"eqonly\""));
        }
        if !matches!(op, RelOp::Eq | RelOp::Ne) {
            let msg = format!("comparison ({}) is not possible for language types", op.name());
            return Err(cx.error_call(Some(call), &msg));
        }
        if x.bind(cx).sexptype() == LANGSXP || y.bind(cx).sexptype() == LANGSXP {
            // R: relop.c:do_relop_dflt — deparses LANGSXP with DEFAULTDEPARSE | DIGITS17 (1089 | 512)
            return cx.scope(|cx, s| {
                let deparse_lang = |cx: &mut Cx, r: Root<'_>, o: Out<'_>| -> RResult<()> {
                    let bytes = match cx.deparse1line(r.bind(cx), 1089 | 512) {
                        Ok(b) => b,
                        Err(m) => return Err(cx.error_call(Some(call), &m)),
                    };
                    cx.build(o, |cx| {
                        let enc = if bytes.is_ascii() {
                            robigo_rtcore::Encoding::Native
                        } else {
                            robigo_rtcore::Encoding::Utf8
                        };
                        cx.mk_string(&bytes, enc)
                    })
                };
                let x =
                    if x.bind(cx).sexptype() == LANGSXP { s.capture(cx, |cx, o| deparse_lang(cx, x, o))? } else { x };
                let y =
                    if y.bind(cx).sexptype() == LANGSXP { s.capture(cx, |cx, o| deparse_lang(cx, y, o))? } else { y };
                relop_dflt(cx, op, call, x, y, out)
            });
        }
    }
    let vec_ok = |r: Ref<'_>| matches!(r.sexptype(), NILSXP | SYMSXP) || attrib::is_vector(r);
    if !vec_ok(x.bind(cx)) || !vec_ok(y.bind(cx)) {
        let msg = format!("comparison ({}) is possible only for atomic and list types", op.name());
        return Err(cx.error_call(Some(call), &msg));
    }
    let (nx, ny, shape, ts, ty, list_target) = {
        let (xv, yv) = (x.bind(cx), y.bind(cx));
        let len = |r: Ref<'_>| if r.sexptype() == SYMSXP { 1 } else { r.len().unwrap_or(0) };
        let (nx, ny) = (len(xv), len(yv));
        let (xarray, yarray) = (attrib::is_array(xv), attrib::is_array(yv));
        let shape = if xarray || yarray {
            if xarray && yarray {
                if !attrib::conformable(xv, yv) {
                    return Err(cx.error_call(Some(call), "non-conformable arrays"));
                }
                Shape::Array(Some(Side::X))
            } else if xarray && (ny != 0 || nx == 0) {
                Shape::Array(Some(Side::X))
            } else if yarray && (nx != 0 || ny == 0) {
                Shape::Array(Some(Side::Y))
            } else {
                Shape::Array(None)
            }
        } else {
            Shape::Vector
        };
        let (xts, yts) = (attrib::is_ts(xv), attrib::is_ts(yv));
        if (xts && !yts && nx < ny) || (yts && !xts && ny < nx) {
            return Err(cx.error_call(Some(call), "time-series/vector length mismatch"));
        }
        let ts = if xts {
            Some(Side::X)
        } else if yts {
            Some(Side::Y)
        } else {
            None
        };
        let (tx, ty_code) = (xv.sexptype(), yv.sexptype());
        let has_list = matches!(tx, VECSXP | EXPRSXP) || matches!(ty_code, VECSXP | EXPRSXP);
        let (ty, list_target) = if has_list {
            // R: relop.c:do_relop_dflt's coerceVector ladder when an operand is VECSXP/EXPRSXP
            match (tx, ty_code) {
                (STRSXP | SYMSXP, _) | (_, STRSXP | SYMSXP) => (Ty::Str, Some(STRSXP)),
                (CPLXSXP, _) | (_, CPLXSXP) => (Ty::Cplx, Some(CPLXSXP)),
                (REALSXP, _) | (_, REALSXP) => (Ty::Num, Some(REALSXP)),
                (INTSXP, _) | (_, INTSXP) => (Ty::Num, Some(INTSXP)),
                (LGLSXP, _) | (_, LGLSXP) => (Ty::Num, Some(LGLSXP)),
                (RAWSXP, _) | (_, RAWSXP) => (Ty::Raw, Some(RAWSXP)),
                _ => (Ty::Num, None),
            }
        } else {
            let ty = match (tx, ty_code) {
                (STRSXP | SYMSXP, _) | (_, STRSXP | SYMSXP) => Ty::Str,
                (CPLXSXP, _) | (_, CPLXSXP) => Ty::Cplx,
                (RAWSXP, RAWSXP) => Ty::Raw,
                _ => Ty::Num,
            };
            (ty, None)
        };
        (nx, ny, shape, ts, ty, (has_list, list_target))
    };
    let n = result_len(nx, ny);
    let (has_list, list_target) = list_target;
    if has_list && n > 0 {
        return cx.scope(|cx, s| {
            if mismatch(nx, ny) {
                cx.warning_call(Some(call), MISMATCH)?;
            }
            let Some(target) = list_target else {
                return Err(cx.error_call(Some(call), "comparison of these types is not implemented"));
            };
            let cx_x = if matches!(x.bind(cx).sexptype(), VECSXP | EXPRSXP) {
                s.capture(cx, |cx, o| coerce_vector(cx, x, target, o))?
            } else {
                x
            };
            let cx_y = if matches!(y.bind(cx).sexptype(), VECSXP | EXPRSXP) {
                s.capture(cx, |cx, o| coerce_vector(cx, y, target, o))?
            } else {
                y
            };
            finish_relop(cx, op, call, x, y, cx_x, cx_y, n, shape, ts, ty, out)
        });
    }
    if n > 0 && mismatch(nx, ny) {
        cx.warning_call(Some(call), MISMATCH)?;
    }
    finish_relop(cx, op, call, x, y, x, y, n, shape, ts, ty, out)
}

#[allow(clippy::too_many_arguments)]
fn finish_relop(
    cx: &mut Cx,
    op: RelOp,
    call: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    cx_x: Root<'_>,
    cx_y: Root<'_>,
    n: usize,
    shape: Shape,
    ts: Option<Side>,
    ty: Ty,
    out: Out<'_>,
) -> RResult<()> {
    let mut vals: Option<Vec<i32>> = None;
    if n > 0 {
        match ty {
            Ty::Cplx if !matches!(op, RelOp::Eq | RelOp::Ne) => {
                return Err(cx.error_call(Some(call), "invalid comparison with complex values"));
            }
            Ty::Str => {
                let res = cx.scope(|cx, s| {
                    let (x_need, x_snap, y_need, y_snap) = {
                        let xv = cx_x.bind(cx);
                        let yv = cx_y.bind(cx);
                        let xt = xv.sexptype();
                        let yt = yv.sexptype();
                        let xn = !xv.needs_rooted_altrep() && matches!(xt, REALSXP | CPLXSXP);
                        let yn = !yv.needs_rooted_altrep() && matches!(yt, REALSXP | CPLXSXP);
                        (xn, xt == REALSXP && !attrib::has_attrib(xv), yn, yt == REALSXP && !attrib::has_attrib(yv))
                    };
                    let (sx, sy) = if (x_need || y_need) && cx.decimal_mark_warning(&cx.out_dec()).is_some() {
                        let snap = (cx.out_dec(), cx.scipen());
                        let sx = if x_need {
                            s.capture(cx, |cx, o| {
                                crate::coerce::vector::atomic_to_strings_mode(
                                    cx,
                                    cx_x,
                                    false,
                                    x_snap.then_some(snap),
                                    o,
                                )
                            })?
                        } else {
                            cx_x
                        };
                        let sy = if y_need {
                            s.capture(cx, |cx, o| {
                                crate::coerce::vector::atomic_to_strings_mode(
                                    cx,
                                    cx_y,
                                    false,
                                    y_snap.then_some(snap),
                                    o,
                                )
                            })?
                        } else {
                            cx_y
                        };
                        (sx, sy)
                    } else {
                        (cx_x, cx_y)
                    };
                    Ok(string_relop(cx, op, sx.bind(cx), sy.bind(cx)))
                })?;
                match res {
                    Ok(v) => vals = Some(v),
                    Err(e) => return Err(e.raise(cx, call)),
                }
            }
            _ => {}
        }
    }
    let (xattr, yattr) = (attrib::has_attrib(x.bind(cx)), attrib::has_attrib(y.bind(cx)));
    let late = dim_late_error(shape, None, x.bind(cx), y.bind(cx), n)
        .or_else(|| ts_late_error(shape, None, ts, x.bind(cx), y.bind(cx), n, false).map(str::to_owned));
    if let Some(msg) = late {
        return Err(cx.error(&msg));
    }
    cx.build(out, |cx| {
        let (xv, yv) = (x.bind(cx), y.bind(cx));
        let (cxv, cyv) = (cx_x.bind(cx), cx_y.bind(cx));
        let mut v = if n > 0
            && ty == Ty::Num
            && !cxv.is_altrep()
            && !cyv.is_altrep()
            && let (Some(px), Some(py)) =
                (cxv.as_vector::<f64>().and_then(|v| v.as_slice()), cyv.as_vector::<f64>().and_then(|v| v.as_slice()))
            && ((px.len() == n && py.len() == n) || py.len() == 1 || px.len() == 1)
        {
            alloc_relop_real(cx, op, px, py, n)?
        } else {
            let mut v = cx.alloc_vector::<Lgl>(n)?;
            if n > 0 {
                match (ty, &vals) {
                    (Ty::Str, Some(vals)) => v.as_mut_slice().iter_mut().zip(vals).for_each(|(o, &r)| *o = Lgl(r)),
                    (Ty::Cplx, _) => cplx_relop(op, cxv, cyv, v.as_mut_slice()),
                    (Ty::Raw, _) => {
                        let (a, b) = (raw(cxv), raw(cyv));
                        zip2(a, b, v.as_mut_slice(), |p, q| Lgl(k::raw(op, p, q)));
                    }
                    _ => numeric_relop(op, cxv, cyv, v.as_mut_slice()),
                }
            }
            v
        };
        if xattr || yattr {
            let mut a = Attrs::new();
            binary_shape(cx, &mut a, shape, None, (true, true), true, xv, yv, n)?;
            if let Some(side) = ts {
                set_ts(cx, &mut a, if side == Side::X { xv } else { yv })?;
            }
            a.apply(cx, &mut v)?;
        }
        Ok(v.finish().into())
    })
}

// R: relop.c:do_relop_dflt
#[inline]
fn scalar(op: RelOp, x: Ref<'_>, y: Ref<'_>) -> Option<i32> {
    let simple = |r: Ref<'_>| r.len() == Some(1) && !attrib::has_attrib(r);
    if !simple(x) || !simple(y) {
        return None;
    }
    match (x.view(), y.view()) {
        (View::Int(a), View::Int(b)) => Some(k::int(op, a.get(0), b.get(0))),
        (View::Int(a), View::Real(b)) => Some(k::int_real(op, a.get(0), b.get(0))),
        (View::Real(a), View::Int(b)) => Some(k::real_int(op, a.get(0), b.get(0))),
        (View::Real(a), View::Real(b)) => Some(k::real(op, a.get(0), b.get(0))),
        _ => None,
    }
}

fn raw<'g>(x: Ref<'g>) -> &'g [u8] {
    x.as_vector::<u8>().and_then(|v| v.as_slice()).unwrap_or(&[])
}

fn alloc_relop_real<'g>(
    cx: &'g Cx,
    op: RelOp,
    p: &[f64],
    q: &[f64],
    n: usize,
) -> Result<robigo_rtcore::FreshVec<'g, Lgl>, robigo_rtcore::NeedGc> {
    if p.len() == n && q.len() == n {
        let (p, q) = (&p[..n], &q[..n]);
        match op {
            RelOp::Eq => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s == t) as i32 })
            }),
            RelOp::Ne => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s != t) as i32 })
            }),
            RelOp::Lt => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s < t) as i32 })
            }),
            RelOp::Le => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s <= t) as i32 })
            }),
            RelOp::Ge => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s >= t) as i32 })
            }),
            RelOp::Gt => cx.alloc_with(n, |i| {
                let (s, t) = (p[i], q[i]);
                Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s > t) as i32 })
            }),
        }
    } else if q.len() == 1 {
        let p = &p[..n];
        let t = q[0];
        if t.is_nan() {
            return cx.alloc_with(n, |_| Lgl(NA_LOGICAL));
        }
        match op {
            RelOp::Eq => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s == t) as i32 })
            }),
            RelOp::Ne => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s != t) as i32 })
            }),
            RelOp::Lt => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s < t) as i32 })
            }),
            RelOp::Le => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s <= t) as i32 })
            }),
            RelOp::Ge => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s >= t) as i32 })
            }),
            RelOp::Gt => cx.alloc_with(n, |i| {
                let s = p[i];
                Lgl(if s.is_nan() { NA_LOGICAL } else { (s > t) as i32 })
            }),
        }
    } else {
        let q = &q[..n];
        let s = p[0];
        if s.is_nan() {
            return cx.alloc_with(n, |_| Lgl(NA_LOGICAL));
        }
        match op {
            RelOp::Eq => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s == t) as i32 })
            }),
            RelOp::Ne => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s != t) as i32 })
            }),
            RelOp::Lt => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s < t) as i32 })
            }),
            RelOp::Le => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s <= t) as i32 })
            }),
            RelOp::Ge => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s >= t) as i32 })
            }),
            RelOp::Gt => cx.alloc_with(n, |i| {
                let t = q[i];
                Lgl(if t.is_nan() { NA_LOGICAL } else { (s > t) as i32 })
            }),
        }
    }
}

/// Specialize `zip2` by `RelOp` outside the loop so LLVM hoists the operator
/// dispatch and auto-vectorizes tight comparison loops (`x > 0`, `x < -0.9`).
fn relop_real_vec(op: RelOp, p: &[f64], q: &[f64], out: &mut [Lgl]) {
    match op {
        RelOp::Eq => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s == t) as i32 })),
        RelOp::Ne => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s != t) as i32 })),
        RelOp::Lt => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s < t) as i32 })),
        RelOp::Le => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s <= t) as i32 })),
        RelOp::Ge => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s >= t) as i32 })),
        RelOp::Gt => zip2(p, q, out, |s, t| Lgl(if s.is_nan() || t.is_nan() { NA_LOGICAL } else { (s > t) as i32 })),
    }
}

fn relop_int_vec(op: RelOp, p: &[i32], q: &[i32], out: &mut [Lgl]) {
    match op {
        RelOp::Eq => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s == t) as i32 }))
        }
        RelOp::Ne => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s != t) as i32 }))
        }
        RelOp::Lt => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s < t) as i32 }))
        }
        RelOp::Le => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s <= t) as i32 }))
        }
        RelOp::Ge => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s >= t) as i32 }))
        }
        RelOp::Gt => {
            zip2(p, q, out, |s, t| Lgl(if s == NA_LOGICAL || t == NA_LOGICAL { NA_LOGICAL } else { (s > t) as i32 }))
        }
    }
}

// R: relop.c:numeric_relop
fn numeric_relop(op: RelOp, x: Ref<'_>, y: Ref<'_>, out: &mut [Lgl]) {
    enum N<'a> {
        I(std::borrow::Cow<'a, [i32]>),
        R(std::borrow::Cow<'a, [f64]>),
    }
    fn num<'a>(r: Ref<'a>) -> N<'a> {
        match r.view() {
            View::Real(v) => N::R(v.elements()),
            View::Raw(v) => N::I((0..v.len()).map(|i| v.get(i) as i32).collect::<Vec<_>>().into()),
            View::Int(v) => N::I(v.elements()),
            _ => N::I(r.as_ints().unwrap_or(&[]).into()),
        }
    }
    // raw against a logical is coerced to logical: 0/1
    let lgl = |r: Ref<'_>| r.sexptype() == LGLSXP;
    let (a, b) = (num(x), num(y));
    let (a, b) = match (a, b) {
        (N::I(p), N::I(q)) if x.sexptype() == RAWSXP && lgl(y) => {
            (N::I(p.iter().map(|&v| (v != 0) as i32).collect::<Vec<_>>().into()), N::I(q))
        }
        (N::I(p), N::I(q)) if y.sexptype() == RAWSXP && lgl(x) => {
            (N::I(p), N::I(q.iter().map(|&v| (v != 0) as i32).collect::<Vec<_>>().into()))
        }
        other => other,
    };
    match (&a, &b) {
        (N::I(p), N::I(q)) => relop_int_vec(op, p, q, out),
        (N::I(p), N::R(q)) => zip2(p, q, out, |s, t| Lgl(k::int_real(op, s, t))),
        (N::R(p), N::I(q)) => zip2(p, q, out, |s, t| Lgl(k::real_int(op, s, t))),
        (N::R(p), N::R(q)) => relop_real_vec(op, p, q, out),
    }
}

// R: relop.c:complex_relop
fn cplx_relop(op: RelOp, x: Ref<'_>, y: Ref<'_>, out: &mut [Lgl]) {
    let cplx = |r: Ref<'_>| -> Vec<Rcomplex> {
        match r.view() {
            View::Cplx(v) => (0..v.len()).map(|i| v.get(i)).collect(),
            View::Real(v) => (0..v.len()).map(|i| Rcomplex { r: v.get(i), i: 0.0 }).collect(),
            View::Raw(v) => (0..v.len()).map(|i| Rcomplex { r: v.get(i) as f64, i: 0.0 }).collect(),
            View::Int(v) => (0..v.len())
                .map(|i| {
                    let x = v.get(i);
                    if x == NA_LOGICAL {
                        Rcomplex { r: robigo_numerics::NA_REAL, i: 0.0 }
                    } else {
                        Rcomplex { r: x as f64, i: 0.0 }
                    }
                })
                .collect(),
            _ => r
                .as_ints()
                .unwrap_or(&[])
                .iter()
                .map(|&i| {
                    if i == NA_LOGICAL {
                        Rcomplex { r: robigo_numerics::NA_REAL, i: 0.0 }
                    } else {
                        Rcomplex { r: i as f64, i: 0.0 }
                    }
                })
                .collect(),
        }
    };
    let (a, b) = (cplx(x), cplx(y));
    zip2(&a, &b, out, |p, q| Lgl(k::complex(op, p, q)));
}

enum StrErr {
    Coerce(String),
    Collate(text::CollateError),
}

impl StrErr {
    fn raise(self, cx: &mut Cx, call: Root<'_>) -> robigo_rtcore::RError {
        match self {
            StrErr::Coerce(m) => cx.error_call(Some(call), &m),
            StrErr::Collate(e) => e.raise(cx, Some(call)),
        }
    }
}

// R: relop.c:string_relop
fn string_relop(cx: &Cx, op: RelOp, x: Ref<'_>, y: Ref<'_>) -> Result<Vec<i32>, StrErr> {
    let a = Strings::of(cx, x).map_err(|e| StrErr::Coerce(e.message()))?;
    let b = Strings::of(cx, y).map_err(|e| StrErr::Coerce(e.message()))?;
    let coll = crate::text::Scollator::new(cx);
    let loc = coll.loc();
    let n = result_len(a.len(), b.len());
    let mut out = vec![0; n];
    let (n1, n2) = (a.len(), b.len());
    let (mut i1, mut i2) = (0, 0);
    for o in out.iter_mut() {
        *o = match (a.get(i1), b.get(i2)) {
            (None, _) | (_, None) => NA_LOGICAL,
            (Some(s), Some(t)) => match op {
                RelOp::Eq => text::seql(s, t, loc) as i32,
                RelOp::Ne => !text::seql(s, t, loc) as i32,
                _ if a.same_char(i1, &b, i2) => op.on_equal() as i32,
                _ => op.on_order(coll.cmp(s, t)?) as i32,
            },
        };
        i1 += 1;
        if i1 == n1 {
            i1 = 0;
        }
        i2 += 1;
        if i2 == n2 {
            i2 = 0;
        }
    }
    Ok(out)
}

impl From<text::CollateError> for StrErr {
    fn from(e: text::CollateError) -> StrErr {
        StrErr::Collate(e)
    }
}

struct Ops<const OP: u8>;

impl<const OP: u8> Ops<OP> {
    const GENERIC: Generic = Generic::group("Ops", RelOp::from_code(OP).name());
}
