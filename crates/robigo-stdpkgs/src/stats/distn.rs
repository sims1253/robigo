use super::common::*;
use robigo_heap::NA_REAL;
use robigo_numerics::{
    beta, binom, dist as nd, fdist, hyper, nbeta, nbinom, nchisq, nf, nt, pgamma, signrank, tdist, tukey, wilcox,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

const R_MSG_NA: &str = "NaNs produced";
const R_MSG_NONNUM_MATH: &str = "Non-numeric argument to mathematical function";

#[inline]
fn fill_nan_from_a(y: &mut [f64], a: &[f64], other_is_na: bool) {
    if other_is_na {
        y.fill(NA_REAL);
    } else {
        for (yi, &ai) in y.iter_mut().zip(a) {
            *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
        }
    }
}

fn math2_1(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    if na == 0 || nb == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let m_opt = as_integer(cx, si)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 {
            let b0 = b[0];
            if b0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, m_opt);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib) = (0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi) = (a[ia], b[ib]);
                if let Some(na_val) = na_or_nan2(ai, bi) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, m_opt);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    }
    Ok(sexp(cx, sy))
}

fn math2_2(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    si1: Root<'_>,
    si2: Root<'_>,
    f: fn(f64, f64, bool, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    if na == 0 || nb == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let i1 = as_integer(cx, si1)? != 0;
    let i2 = as_integer(cx, si2)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 {
            let b0 = b[0];
            if b0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, i1, i2);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib) = (0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi) = (a[ia], b[ib]);
                if let Some(na_val) = na_or_nan2(ai, bi) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, i1, i2);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    }
    Ok(sexp(cx, sy))
}

fn math3_1(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, f64, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    if na == 0 || nb == 0 || nc == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let i1 = as_integer(cx, si)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 {
            let (b0, c0) = (b[0], c[0]);
            if b0.is_nan() || c0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0) || is_na_real(c0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, c0, i1);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib, mut ic) = (0usize, 0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
                if let Some(na_val) = na_or_nan3(ai, bi, ci) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, ci, i1);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
                ic += 1;
                if ic == nc {
                    ic = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    }
    Ok(sexp(cx, sy))
}

#[allow(clippy::too_many_arguments)]
fn math3_2(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    f: fn(f64, f64, f64, bool, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    if na == 0 || nb == 0 || nc == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let i1 = as_integer(cx, si)? != 0;
    let i2 = as_integer(cx, sj)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 {
            let (b0, c0) = (b[0], c[0]);
            if b0.is_nan() || c0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0) || is_na_real(c0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, c0, i1, i2);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib, mut ic) = (0usize, 0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
                if let Some(na_val) = na_or_nan3(ai, bi, ci) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, ci, i1, i2);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
                ic += 1;
                if ic == nc {
                    ic = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    }
    Ok(sexp(cx, sy))
}

#[allow(clippy::too_many_arguments)]
fn math4_1(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    sd: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, f64, f64, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) || !is_numeric(cx, sd) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    let nd = xlength(cx, sd)?;
    if na == 0 || nb == 0 || nc == 0 || nd == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc).max(nd);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let sd = if sd.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sd, REALSXP)? } else { sd };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let d_fb = fallback_real_vec(cx, sd)?;
    let i1 = as_integer(cx, si)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
        let d = borrow_real_slice(rcx, sd, d_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 && nd == 1 {
            let (b0, c0, d0) = (b[0], c[0], d[0]);
            if b0.is_nan() || c0.is_nan() || d0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0) || is_na_real(c0) || is_na_real(d0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, c0, d0, i1);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib, mut ic, mut id) = (0usize, 0usize, 0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi, ci, di) = (a[ia], b[ib], c[ic], d[id]);
                if let Some(na_val) = na_or_nan4(ai, bi, ci, di) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, ci, di, i1);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
                ic += 1;
                if ic == nc {
                    ic = 0;
                }
                id += 1;
                if id == nd {
                    id = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    } else if n == nd {
        shallow_duplicate_attrib(cx, sy, sd)?;
    }
    Ok(sexp(cx, sy))
}

#[allow(clippy::too_many_arguments)]
fn math4_2(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    sd: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    f: fn(f64, f64, f64, f64, bool, bool) -> f64,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) || !is_numeric(cx, sd) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    let nd = xlength(cx, sd)?;
    if na == 0 || nb == 0 || nc == 0 || nd == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc).max(nd);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let sd = if sd.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sd, REALSXP)? } else { sd };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let d_fb = fallback_real_vec(cx, sd)?;
    let i1 = as_integer(cx, si)? != 0;
    let i2 = as_integer(cx, sj)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
        let d = borrow_real_slice(rcx, sd, d_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 && nd == 1 {
            let (b0, c0, d0) = (b[0], c[0], d[0]);
            if b0.is_nan() || c0.is_nan() || d0.is_nan() {
                fill_nan_from_a(y, &a[..n], is_na_real(b0) || is_na_real(c0) || is_na_real(d0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    if ai.is_nan() {
                        *yi = if is_na_real(ai) { NA_REAL } else { f64::NAN };
                    } else {
                        let v = f(ai, b0, c0, d0, i1, i2);
                        *yi = v;
                        if v.is_nan() {
                            naflag = true;
                        }
                    }
                }
            }
        } else {
            let (mut ia, mut ib, mut ic, mut id) = (0usize, 0usize, 0usize, 0usize);
            for yi in y.iter_mut() {
                let (ai, bi, ci, di) = (a[ia], b[ib], c[ic], d[id]);
                if let Some(na_val) = na_or_nan4(ai, bi, ci, di) {
                    *yi = na_val;
                } else {
                    let v = f(ai, bi, ci, di, i1, i2);
                    *yi = v;
                    if v.is_nan() {
                        naflag = true;
                    }
                }
                ia += 1;
                if ia == na {
                    ia = 0;
                }
                ib += 1;
                if ib == nb {
                    ib = 0;
                }
                ic += 1;
                if ic == nc {
                    ic = 0;
                }
                id += 1;
                if id == nd {
                    id = 0;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    } else if n == nd {
        shallow_duplicate_attrib(cx, sy, sd)?;
    }
    Ok(sexp(cx, sy))
}

// --- MATH2_1 ---
macro_rules! def_math2_1 {
    ($fn_name:ident, $target:path) => {
        pub fn $fn_name(cx: &mut Cx, s: Scope<'_>, sa: Root<'_>, sb: Root<'_>, si: Root<'_>) -> RResult<Sexp> {
            math2_1(cx, s, sa, sb, si, $target)
        }
    };
}

def_math2_1!(do_dchisq, pgamma::dchisq);
def_math2_1!(do_dexp, nd::dexp);
def_math2_1!(do_dgeom, nd::dgeom);
def_math2_1!(do_dpois, pgamma::dpois);
def_math2_1!(do_dt, tdist::dt);
def_math2_1!(do_dsignrank, signrank::dsignrank);

// --- MATH2_2 ---
macro_rules! def_math2_2 {
    ($fn_name:ident, $target:path) => {
        pub fn $fn_name(
            cx: &mut Cx,
            s: Scope<'_>,
            sa: Root<'_>,
            sb: Root<'_>,
            si: Root<'_>,
            sj: Root<'_>,
        ) -> RResult<Sexp> {
            math2_2(cx, s, sa, sb, si, sj, $target)
        }
    };
}

def_math2_2!(do_pchisq, pgamma::pchisq);
def_math2_2!(do_qchisq, pgamma::qchisq);
def_math2_2!(do_pexp, nd::pexp);
def_math2_2!(do_qexp, nd::qexp);
def_math2_2!(do_pgeom, nd::pgeom);
def_math2_2!(do_qgeom, nd::qgeom);
def_math2_2!(do_ppois, pgamma::ppois);
def_math2_2!(do_qpois, pgamma::qpois);
def_math2_2!(do_pt, tdist::pt);
def_math2_2!(do_qt, tdist::qt);
def_math2_2!(do_qsignrank, signrank::qsignrank);

// R 4.6.2: nmath/signrank.c:psignrank floors `x + 1e-7`.
fn psignrank_462(x: f64, n: f64, lt: bool, lp: bool) -> f64 {
    let xf = if x.is_finite() { (x + 1e-7).floor() } else { x };
    signrank::psignrank(xf, n, lt, lp)
}

pub fn do_psignrank(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
) -> RResult<Sexp> {
    math2_2(cx, s, sa, sb, si, sj, psignrank_462)
}

// --- MATH3_1 ---
macro_rules! def_math3_1 {
    ($fn_name:ident, $target:path) => {
        pub fn $fn_name(
            cx: &mut Cx,
            s: Scope<'_>,
            sa: Root<'_>,
            sb: Root<'_>,
            sc: Root<'_>,
            si: Root<'_>,
        ) -> RResult<Sexp> {
            math3_1(cx, s, sa, sb, sc, si, $target)
        }
    };
}

def_math3_1!(do_dbeta, beta::dbeta);
def_math3_1!(do_dbinom, binom::dbinom);
def_math3_1!(do_dcauchy, nd::dcauchy);
def_math3_1!(do_df, fdist::df);
def_math3_1!(do_dgamma, pgamma::dgamma);
def_math3_1!(do_dlnorm, nd::dlnorm);
def_math3_1!(do_dlogis, nd::dlogis);
def_math3_1!(do_dnbinom, nbinom::dnbinom);
def_math3_1!(do_dnbinom_mu, nbinom::dnbinom_mu_462);

#[allow(clippy::too_many_arguments)]
fn math3_kernel(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Option<Root<'_>>,
    kernel: fn(&[f64], &[f64], &[f64], bool, bool, &mut [f64], Option<&std::sync::atomic::AtomicBool>) -> (bool, bool),
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    if na == 0 || nb == 0 || nc == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let i1 = as_integer(cx, si)? != 0;
    let i2 = match sj {
        Some(sj) => as_integer(cx, sj)? != 0,
        None => false,
    };

    let mut out = s.out(cx);
    let sy = out.root();
    let mut cancel = cx.interrupt_cancel_flag();
    let naflag = loop {
        let (naflag, cancelled) = {
            let mut r = cx.alloc_rooted::<f64>(n)?;
            let rcx = r.cx();
            let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
            let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
            let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
            let res = kernel(&a[..na], &b[..nb], &c[..nc], i1, i2, r.as_mut_slice(), cancel);
            out.set(rcx, r.finish());
            res
        };
        if !cancelled {
            break naflag;
        }
        cx.check_user_interrupt()?;
        out = sy.reset(cx);
        cancel = None;
    };
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    }
    Ok(sexp(cx, sy))
}

fn dnorm_kernel_wrap(
    x: &[f64],
    mu: &[f64],
    sigma: &[f64],
    give_log: bool,
    _unused: bool,
    out: &mut [f64],
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> (bool, bool) {
    robigo_kernels::elem::dnorm_real(x, mu, sigma, give_log, out, cancel)
}

pub fn do_dnorm(cx: &mut Cx, s: Scope<'_>, sa: Root<'_>, sb: Root<'_>, sc: Root<'_>, si: Root<'_>) -> RResult<Sexp> {
    math3_kernel(cx, s, sa, sb, sc, si, None, dnorm_kernel_wrap)
}

def_math3_1!(do_dweibull, nd::dweibull);
def_math3_1!(do_dunif, nd::dunif);
def_math3_1!(do_dnt, nt::dnt);
def_math3_1!(do_dnchisq, nchisq::dnchisq);

// R 4.6.2: nmath/wilcox.c:dwilcox checks m, n, x > INT_MAX before narrowing.
pub fn do_dwilcox(cx: &mut Cx, s: Scope<'_>, sa: Root<'_>, sb: Root<'_>, sc: Root<'_>, si: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) {
        return Err(cx.error(R_MSG_NONNUM_MATH));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    if na == 0 || nb == 0 || nc == 0 {
        let sy = alloc_real(cx, s, 0)?;
        if na == 0 {
            shallow_duplicate_attrib(cx, sy, sa)?;
        }
        return Ok(sexp(cx, sy));
    }
    let n = na.max(nb).max(nc);
    let sa = if sa.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sa, REALSXP)? } else { sa };
    let sb = if sb.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sb, REALSXP)? } else { sb };
    let sc = if sc.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sc, REALSXP)? } else { sc };
    let a_fb = fallback_real_vec(cx, sa)?;
    let b_fb = fallback_real_vec(cx, sb)?;
    let c_fb = fallback_real_vec(cx, sc)?;
    let give_log = as_integer(cx, si)? != 0;

    let out = s.out(cx);
    let sy = out.root();
    let mut naflag = false;
    let mut err: Option<String> = None;
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let a = borrow_real_slice(rcx, sa, a_fb.as_deref());
        let b = borrow_real_slice(rcx, sb, b_fb.as_deref());
        let c = borrow_real_slice(rcx, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        let (mut ia, mut ib, mut ic) = (0usize, 0usize, 0usize);
        for yi in y.iter_mut() {
            let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
            if let Some(na_val) = na_or_nan3(ai, bi, ci) {
                *yi = na_val;
            } else {
                let mf = robigo_numerics::r_forceint(bi);
                let nf = robigo_numerics::r_forceint(ci);
                if mf > 0.0 && nf > 0.0 && !robigo_numerics::r_nonint(ai) {
                    let xf = robigo_numerics::r_forceint(ai);
                    if xf >= 0.0 && xf <= mf * nf {
                        if mf > i32::MAX as f64 {
                            err = Some(format!("m({}) > INT_MAX", robigo_numerics::fmt_g(mf)));
                            break;
                        }
                        if nf > i32::MAX as f64 {
                            err = Some(format!("n({}) > INT_MAX", robigo_numerics::fmt_g(nf)));
                            break;
                        }
                        if xf > i32::MAX as f64 {
                            err = Some(format!("x({}) > INT_MAX", robigo_numerics::fmt_g(xf)));
                            break;
                        }
                    }
                }
                let v = wilcox::dwilcox(ai, bi, ci, give_log);
                *yi = v;
                if v.is_nan() {
                    naflag = true;
                }
            }
            ia += 1;
            if ia == na {
                ia = 0;
            }
            ib += 1;
            if ib == nb {
                ib = 0;
            }
            ic += 1;
            if ic == nc {
                ic = 0;
            }
        }
        if err.is_none() {
            out.set(rcx, r.finish());
        }
    }
    if let Some(msg) = err {
        return Err(cx.error(&msg));
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning(R_MSG_NA)?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, sy, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, sy, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, sy, sc)?;
    }
    Ok(sexp(cx, sy))
}

// --- MATH3_2 ---
macro_rules! def_math3_2 {
    ($fn_name:ident, $target:path) => {
        #[allow(clippy::too_many_arguments)]
        pub fn $fn_name(
            cx: &mut Cx,
            s: Scope<'_>,
            sa: Root<'_>,
            sb: Root<'_>,
            sc: Root<'_>,
            si: Root<'_>,
            sj: Root<'_>,
        ) -> RResult<Sexp> {
            math3_2(cx, s, sa, sb, sc, si, sj, $target)
        }
    };
}

def_math3_2!(do_pbeta, beta::pbeta);
def_math3_2!(do_qbeta, beta::qbeta);
def_math3_2!(do_pbinom, binom::pbinom);
def_math3_2!(do_qbinom, binom::qbinom);
def_math3_2!(do_pcauchy, nd::pcauchy);
def_math3_2!(do_qcauchy, nd::qcauchy);
def_math3_2!(do_pf, fdist::pf);
def_math3_2!(do_qf, fdist::qf);
def_math3_2!(do_pgamma, pgamma::pgamma);
def_math3_2!(do_qgamma, pgamma::qgamma);
def_math3_2!(do_plnorm, nd::plnorm);
def_math3_2!(do_qlnorm, nd::qlnorm);
def_math3_2!(do_plogis, nd::plogis);
def_math3_2!(do_qlogis, nd::qlogis);
def_math3_2!(do_pnbinom, nbinom::pnbinom);
def_math3_2!(do_qnbinom, nbinom::qnbinom);
def_math3_2!(do_pnbinom_mu, nbinom::pnbinom_mu);
def_math3_2!(do_qnbinom_mu, nbinom::qnbinom_mu);

#[allow(clippy::too_many_arguments)]
pub fn do_pnorm(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
) -> RResult<Sexp> {
    math3_kernel(cx, s, sa, sb, sc, si, Some(sj), robigo_kernels::elem::pnorm_real)
}

#[allow(clippy::too_many_arguments)]
pub fn do_qnorm(
    cx: &mut Cx,
    s: Scope<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
) -> RResult<Sexp> {
    math3_kernel(cx, s, sa, sb, sc, si, Some(sj), robigo_kernels::elem::qnorm_real)
}

def_math3_2!(do_pweibull, nd::pweibull);
def_math3_2!(do_qweibull, nd::qweibull);
def_math3_2!(do_punif, nd::punif);
def_math3_2!(do_qunif, nd::qunif);
def_math3_2!(do_pnt, nt::pnt);
def_math3_2!(do_qnt, nt::qnt);
def_math3_2!(do_pnchisq, nchisq::pnchisq);
def_math3_2!(do_qnchisq, nchisq::qnchisq);
def_math3_2!(do_pwilcox, wilcox::pwilcox);
def_math3_2!(do_qwilcox, wilcox::qwilcox);

// --- MATH4_1 ---
macro_rules! def_math4_1 {
    ($fn_name:ident, $target:path) => {
        #[allow(clippy::too_many_arguments)]
        pub fn $fn_name(
            cx: &mut Cx,
            s: Scope<'_>,
            sa: Root<'_>,
            sb: Root<'_>,
            sc: Root<'_>,
            sd: Root<'_>,
            si: Root<'_>,
        ) -> RResult<Sexp> {
            math4_1(cx, s, sa, sb, sc, sd, si, $target)
        }
    };
}

def_math4_1!(do_dhyper, hyper::dhyper);
def_math4_1!(do_dnbeta, nbeta::dnbeta);
def_math4_1!(do_dnf, nf::dnf);

// --- MATH4_2 ---
macro_rules! def_math4_2 {
    ($fn_name:ident, $target:path) => {
        #[allow(clippy::too_many_arguments)]
        pub fn $fn_name(
            cx: &mut Cx,
            s: Scope<'_>,
            sa: Root<'_>,
            sb: Root<'_>,
            sc: Root<'_>,
            sd: Root<'_>,
            si: Root<'_>,
            sj: Root<'_>,
        ) -> RResult<Sexp> {
            math4_2(cx, s, sa, sb, sc, sd, si, sj, $target)
        }
    };
}

def_math4_2!(do_phyper, hyper::phyper);
def_math4_2!(do_qhyper, hyper::qhyper);
def_math4_2!(do_pnbeta, nbeta::pnbeta);
def_math4_2!(do_qnbeta, nbeta::qnbeta);
def_math4_2!(do_pnf, nf::pnf);
def_math4_2!(do_qnf, nf::qnf);
def_math4_2!(do_ptukey, tukey::ptukey);
def_math4_2!(do_qtukey, tukey::qtukey);

/// `.External(C_signrank_free)` — release cached signed-rank DP table.
// R: stats/src/distn.c:stats_signrank_free
#[cold]
pub fn stats_signrank_free(cx: &mut Cx, _s: Scope<'_>, _args: Root<'_>) -> RResult<Sexp> {
    signrank::signrank_free();
    Ok(cx.nil().sexp())
}

/// `.External(C_wilcox_free)` — release cached Wilcoxon DP table.
// R: stats/src/distn.c:stats_wilcox_free
#[cold]
pub fn stats_wilcox_free(cx: &mut Cx, _s: Scope<'_>, _args: Root<'_>) -> RResult<Sexp> {
    wilcox::wilcox_free();
    Ok(cx.nil().sexp())
}
