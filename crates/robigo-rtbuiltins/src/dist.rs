use crate::coerce::vector::as_integer_warn;
use crate::util::{is_numeric, not_yet};
use robigo_numerics::{
    bessel, beta, binom, dist as nd, fdist, hyper, nbeta, nbinom, nchisq, nf, nt, pgamma, polygamma, signrank, tdist,
    tukey, wilcox,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Cx, Out, RResult, Ref, Root, View};

const NONNUM: &str = "non-numeric argument to mathematical function";

// R: attrib.c:shallow_duplicate_attrib
pub(crate) fn shallow_duplicate_attrib(cx: &mut Cx, to: Root<'_>, from: Root<'_>) -> RResult<()> {
    let has_attrib = from.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP);
    if has_attrib {
        cx.scope(|cx, s| {
            let a = s.root(cx, from.bind(cx).attrib().unwrap());
            let o = s.out(cx);
            let dup = o.root();
            cx.shallow_duplicate(a, o)?;
            cx.set_attrib_list(to, dup);
            Ok(())
        })?;
    }
    let (s4, obj) = (from.bind(cx).is_s4(), from.bind(cx).is_object());
    if s4 {
        cx.set_s4_bit(to, true);
    }
    if obj {
        cx.set_object_bit(to, true);
    }
    Ok(())
}

pub(crate) fn read_reals(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    let v = x.bind(cx);
    if v.needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a math function of a package ALTREP vector"));
    }
    let int_to_f64 = |i: i32| if i == i32::MIN { robigo_text::NA_REAL } else { i as f64 };
    Ok(match v.view() {
        View::Real(r) => match r.dataptr_or_null() {
            Some(s) => s.to_vec(),
            None => (0..r.len()).map(|i| r.get(i)).collect(),
        },
        View::Int(iv) => match iv.dataptr_or_null() {
            Some(s) => s.iter().map(|&i| int_to_f64(i)).collect(),
            None => (0..iv.len()).map(|i| int_to_f64(iv.get(i))).collect(),
        },
        View::Lgl(lv) => match lv.dataptr_or_null() {
            Some(s) => s.iter().map(|i| int_to_f64(i.0)).collect(),
            None => (0..lv.len()).map(|i| int_to_f64(lv.get(i).0)).collect(),
        },
        _ => unreachable!("is_numeric checked before read_reals"),
    })
}

// R: nmath/nmath.h:MATHLIB_WARNING, memory.c:R_chk_calloc
pub(crate) fn flush_nmath(cx: &mut Cx, naflag: bool) -> RResult<()> {
    let alloc_err = robigo_numerics::take_alloc_error();
    let warnings = robigo_numerics::take_warnings();
    for w in warnings {
        cx.warning(w.strip_suffix('\n').unwrap_or(&w))?;
    }
    if let Some(err) = alloc_err {
        return Err(cx.error(&err));
    }
    if naflag {
        cx.warning("NaNs produced")?;
    }
    Ok(())
}

/// Clear any stale thread-local nmath state before running a loop.
#[inline]
pub(crate) fn clear_nmath() {
    if robigo_numerics::pending() {
        robigo_numerics::take_warnings();
        robigo_numerics::take_alloc_error();
    }
}

#[inline]
fn fallback_reals(cx: &mut Cx, x: Root<'_>) -> RResult<Option<Vec<f64>>> {
    if matches!(x.bind(cx).view(), View::Real(r) if r.dataptr_or_null().is_some()) {
        Ok(None)
    } else {
        read_reals(cx, x).map(Some)
    }
}

#[inline(always)]
fn borrow_reals<'a>(cx: &'a Cx, x: Root<'_>, fb: Option<&'a [f64]>) -> &'a [f64] {
    match fb {
        Some(s) => s,
        None => x.bind(cx).as_vector::<f64>().unwrap().dataptr_or_null().unwrap(),
    }
}

#[inline]
fn fill_nan_from_a(y: &mut [f64], a: &[f64], other_is_na: bool) {
    if other_is_na {
        y.fill(robigo_text::NA_REAL);
    } else {
        for (yi, &ai) in y.iter_mut().zip(a) {
            *yi = if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN };
        }
    }
}

/// `if_NA_Math*_set`: NA_REAL if any input is NA, else NaN if any input is NaN.
#[inline(always)]
fn na2(a: f64, b: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() {
        if robigo_text::is_na(a) || robigo_text::is_na(b) { Some(robigo_text::NA_REAL) } else { Some(f64::NAN) }
    } else {
        None
    }
}

#[inline(always)]
fn na3(a: f64, b: f64, c: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() || c.is_nan() {
        if robigo_text::is_na(a) || robigo_text::is_na(b) || robigo_text::is_na(c) {
            Some(robigo_text::NA_REAL)
        } else {
            Some(f64::NAN)
        }
    } else {
        None
    }
}

#[inline(always)]
fn na4(a: f64, b: f64, c: f64, d: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() || c.is_nan() || d.is_nan() {
        if robigo_text::is_na(a) || robigo_text::is_na(b) || robigo_text::is_na(c) || robigo_text::is_na(d) {
            Some(robigo_text::NA_REAL)
        } else {
            Some(f64::NAN)
        }
    } else {
        None
    }
}

fn check_numeric_args<const K: usize>(cx: &mut Cx, roots: [Root<'_>; K]) -> RResult<[usize; K]> {
    for r in roots {
        if !is_numeric(r.bind(cx)) {
            return Err(cx.error(NONNUM));
        }
    }
    let mut lens = [0usize; K];
    for (dst, r) in lens.iter_mut().zip(roots) {
        let v: Ref<'_> = r.bind(cx);
        if v.needs_rooted_altrep() {
            return Err(not_yet(cx, None, "a math function of a package ALTREP vector"));
        }
        *dst = v.len().unwrap_or(0);
    }
    Ok(lens)
}

fn empty_math_result(cx: &mut Cx, sa: Root<'_>, na: usize, out: Out<'_>) -> RResult<()> {
    let ans = out.root();
    let r = cx.alloc_rooted::<f64>(0)?;
    let c = r.cx();
    out.set(c, r.finish());
    if na == 0 {
        shallow_duplicate_attrib(cx, ans, sa)?;
    }
    Ok(())
}

// R: arithmetic.c:math2
pub(crate) fn math2_nmath(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    f: fn(f64, f64) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb] = check_numeric_args(cx, [sa, sb])?;
    if na == 0 || nb == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        let a = borrow_reals(c, sa, a_fb.as_deref());
        let b = borrow_reals(c, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 {
            let b0 = b[0];
            if b0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib) = (0, 0);
            for yi in y.iter_mut() {
                let (ai, bi) = (a[ia], b[ib]);
                *yi = match na2(ai, bi) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
        out.set(c, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    }
    Ok(())
}

// R: arithmetic.c:math2_1
fn math2_1(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb] = check_numeric_args(cx, [sa, sb])?;
    if na == 0 || nb == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let m_opt = as_integer_warn(cx, si)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        let a = borrow_reals(c, sa, a_fb.as_deref());
        let b = borrow_reals(c, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 {
            let b0 = b[0];
            if b0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, m_opt);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib) = (0, 0);
            for yi in y.iter_mut() {
                let (ai, bi) = (a[ia], b[ib]);
                *yi = match na2(ai, bi) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, m_opt);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
        out.set(c, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    }
    Ok(())
}

// R: arithmetic.c:math2_2
fn math2_2(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    si1: Root<'_>,
    si2: Root<'_>,
    f: fn(f64, f64, bool, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb] = check_numeric_args(cx, [sa, sb])?;
    if na == 0 || nb == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let i_1 = as_integer_warn(cx, si1)? != 0;
    let i_2 = as_integer_warn(cx, si2)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        let a = borrow_reals(c, sa, a_fb.as_deref());
        let b = borrow_reals(c, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 {
            let b0 = b[0];
            if b0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib) = (0, 0);
            for yi in y.iter_mut() {
                let (ai, bi) = (a[ia], b[ib]);
                *yi = match na2(ai, bi) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
        out.set(c, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    }
    Ok(())
}

/// Allocate a Bessel work array of length `nw` (falling back to an R error on
/// OOM rather than aborting). Only finite orders within `max_alpha` are
/// considered; out-of-range orders are rejected before touching `work`.
fn alloc_bessel_work(cx: &mut Cx, b: &[f64], max_alpha: f64) -> RResult<Vec<f64>> {
    let mut amax = 0.0f64;
    for &bi in b {
        if bi.is_finite() {
            let av = bi.abs();
            if av <= max_alpha && av > amax {
                amax = av;
            }
        }
    }
    let nw = 1 + amax.floor() as usize;
    let mut work = Vec::new();
    if work.try_reserve_exact(nw).is_err() {
        return Err(cx.error("cannot allocate memory block for Bessel work array"));
    }
    work.resize(nw, 0.0);
    Ok(work)
}

/// R 4.6.2: nmath/signrank.c:psignrank floors `x + 1e-7`.
fn psignrank_462(x: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    let x = if x.is_finite() { (x + 1e-7).floor() } else { x };
    signrank::psignrank(x, n, lower_tail, log_p)
}

const MAX_ALPHA_IK: f64 = 1e9;

/// R 4.6.2: nmath/bessel_i.c:bessel_i_ex with `M_bessel_ik_max_alpha = 1e9`
/// guard before touching `work`.
fn bessel_i_ex_462(x: f64, alpha: f64, expo: f64, work: &mut [f64]) -> f64 {
    if x < 0.0 {
        robigo_numerics::ml_warning(robigo_numerics::ME_RANGE, "bessel_i");
        return f64::NAN;
    }
    let abs_alpha = alpha.abs();
    if abs_alpha > MAX_ALPHA_IK {
        robigo_numerics::mathlib_warning(format!(
            "besselI(x, nu): nu={} > max_alpha_i (= {}): too large for bessel_i() algorithm",
            robigo_numerics::fmt_g(abs_alpha),
            robigo_numerics::fmt_g(MAX_ALPHA_IK)
        ));
        if alpha < 0.0 && alpha != alpha.floor() {
            robigo_numerics::mathlib_warning(format!(
                "besselK(x, nu): |nu|={} > max_alpha_k (= {}): too large for bessel_k() algorithm",
                robigo_numerics::fmt_g(abs_alpha),
                robigo_numerics::fmt_g(MAX_ALPHA_IK)
            ));
        }
        return f64::NAN;
    }
    bessel::bessel_i_ex(x, alpha, expo, work)
}

/// R 4.6.2: nmath/bessel_k.c:bessel_k_ex with `M_bessel_ik_max_alpha = 1e9`
/// guard before touching `work`.
fn bessel_k_ex_462(x: f64, alpha: f64, expo: f64, work: &mut [f64]) -> f64 {
    if x < 0.0 {
        robigo_numerics::ml_warning(robigo_numerics::ME_RANGE, "bessel_k");
        return f64::NAN;
    }
    let abs_alpha = alpha.abs();
    if abs_alpha > MAX_ALPHA_IK {
        robigo_numerics::mathlib_warning(format!(
            "besselK(x, nu): |nu|={} > max_alpha_k (= {}): too large for bessel_k() algorithm",
            robigo_numerics::fmt_g(abs_alpha),
            robigo_numerics::fmt_g(MAX_ALPHA_IK)
        ));
        return f64::NAN;
    }
    bessel::bessel_k_ex(x, alpha, expo, work)
}

fn dwilcox_462(x: f64, m: f64, n: f64, give_log: bool) -> Result<f64, String> {
    let mf = robigo_numerics::r_forceint(m);
    let nf = robigo_numerics::r_forceint(n);
    if mf <= 0.0 || nf <= 0.0 {
        return Ok(f64::NAN);
    }
    if robigo_numerics::r_nonint(x) {
        return Ok(robigo_numerics::r_d__0(give_log));
    }
    let xf = robigo_numerics::r_forceint(x);
    if xf < 0.0 || xf > mf * nf {
        return Ok(robigo_numerics::r_d__0(give_log));
    }
    if mf > i32::MAX as f64 {
        return Err(format!("m({}) > INT_MAX", robigo_numerics::fmt_g(mf)));
    }
    if nf > i32::MAX as f64 {
        return Err(format!("n({}) > INT_MAX", robigo_numerics::fmt_g(nf)));
    }
    if xf > i32::MAX as f64 {
        return Err(format!("x({}) > INT_MAX", robigo_numerics::fmt_g(xf)));
    }
    Ok(wilcox::dwilcox(x, m, n, give_log))
}

fn pwilcox_462(q: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> Result<f64, String> {
    if !m.is_finite() || !n.is_finite() {
        return Ok(f64::NAN);
    }
    let mf = robigo_numerics::r_forceint(m);
    let nf = robigo_numerics::r_forceint(n);
    if mf <= 0.0 || nf <= 0.0 {
        return Ok(f64::NAN);
    }
    let qf = (q + 1e-7).floor();
    if qf < 0.0 {
        return Ok(robigo_numerics::r_dt_0(lower_tail, log_p));
    }
    if qf >= mf * nf {
        return Ok(robigo_numerics::r_dt_1(lower_tail, log_p));
    }
    if mf > i32::MAX as f64 {
        return Err(format!("m({}) > INT_MAX", robigo_numerics::fmt_g(mf)));
    }
    if nf > i32::MAX as f64 {
        return Err(format!("n({}) > INT_MAX", robigo_numerics::fmt_g(nf)));
    }
    Ok(wilcox::pwilcox(q, m, n, lower_tail, log_p))
}

fn qwilcox_462(x: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> Result<f64, String> {
    if !x.is_finite() || !m.is_finite() || !n.is_finite() {
        return Ok(f64::NAN);
    }
    if (log_p && x > 0.0) || (!log_p && !(0.0..=1.0).contains(&x)) {
        return Ok(f64::NAN);
    }
    let mf = robigo_numerics::r_forceint(m);
    let nf = robigo_numerics::r_forceint(n);
    if mf <= 0.0 || nf <= 0.0 {
        return Ok(f64::NAN);
    }
    if x == robigo_numerics::r_dt_0(lower_tail, log_p) {
        return Ok(0.0);
    }
    if x == robigo_numerics::r_dt_1(lower_tail, log_p) {
        return Ok(mf * nf);
    }
    if mf > i32::MAX as f64 {
        return Err(format!("m({}) > INT_MAX", robigo_numerics::fmt_g(mf)));
    }
    if nf > i32::MAX as f64 {
        return Err(format!("n({}) > INT_MAX", robigo_numerics::fmt_g(nf)));
    }
    Ok(wilcox::qwilcox(x, m, n, lower_tail, log_p))
}

fn math3_1_try(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, f64, bool) -> Result<f64, String>,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let i_1 = as_integer_warn(cx, si)? != 0;

    let ans = out.root();
    let mut naflag = false;
    let mut err: Option<String> = None;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        let (mut ia, mut ib, mut ic) = (0, 0, 0);
        for yi in y.iter_mut() {
            let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
            *yi = match na3(ai, bi, ci) {
                Some(v) => v,
                None => match f(ai, bi, ci, i_1) {
                    Ok(v) => {
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                },
            };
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
        out.set(cx_ref, r.finish());
    }
    if let Some(e) = err {
        flush_nmath(cx, false)?;
        return Err(cx.error(&e));
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn math3_2_try(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    f: fn(f64, f64, f64, bool, bool) -> Result<f64, String>,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let i_1 = as_integer_warn(cx, si)? != 0;
    let i_2 = as_integer_warn(cx, sj)? != 0;

    let ans = out.root();
    let mut naflag = false;
    let mut err: Option<String> = None;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        let (mut ia, mut ib, mut ic) = (0, 0, 0);
        for yi in y.iter_mut() {
            let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
            *yi = match na3(ai, bi, ci) {
                Some(v) => v,
                None => match f(ai, bi, ci, i_1, i_2) {
                    Ok(v) => {
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                },
            };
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
        out.set(cx_ref, r.finish());
    }
    if let Some(e) = err {
        flush_nmath(cx, false)?;
        return Err(cx.error(&e));
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
}

// R: arithmetic.c:math2B
fn math2_bessel(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    f: fn(f64, f64, &mut [f64]) -> f64,
    max_alpha: f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb] = check_numeric_args(cx, [sa, sb])?;
    if na == 0 || nb == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let mut work = {
        let b_slice = borrow_reals(cx, sb, b_fb.as_deref());
        // Compute max alpha before calling `alloc_bessel_work` so `cx` isn't borrowed.
        let mut amax = 0.0f64;
        for &bi in &b_slice[..nb] {
            if bi.is_finite() {
                let av = bi.abs();
                if av <= max_alpha && av > amax {
                    amax = av;
                }
            }
        }
        alloc_bessel_work(cx, &[amax], max_alpha)?
    };

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        let a = borrow_reals(c, sa, a_fb.as_deref());
        let b = borrow_reals(c, sb, b_fb.as_deref());
        let y = r.as_mut_slice();
        let (mut ia, mut ib) = (0, 0);
        for yi in y.iter_mut() {
            let (ai, bi) = (a[ia], b[ib]);
            *yi = match na2(ai, bi) {
                Some(v) => v,
                None => {
                    let v = f(ai, bi, &mut work);
                    if v.is_nan() {
                        naflag = true;
                    }
                    v
                }
            };
            ia += 1;
            if ia == na {
                ia = 0;
            }
            ib += 1;
            if ib == nb {
                ib = 0;
            }
        }
        out.set(c, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    }
    Ok(())
}

// R: arithmetic.c:do_math2
pub fn do_math2<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = match CODE {
        6 => crate::row!("dchisq", true),
        7 => crate::row!("pchisq", true),
        8 => crate::row!("qchisq", true),
        9 => crate::row!("dexp", true),
        10 => crate::row!("pexp", true),
        11 => crate::row!("qexp", true),
        12 => crate::row!("dgeom", true),
        13 => crate::row!("pgeom", true),
        14 => crate::row!("qgeom", true),
        15 => crate::row!("dpois", true),
        16 => crate::row!("ppois", true),
        17 => crate::row!("qpois", true),
        18 => crate::row!("dt", true),
        19 => crate::row!("pt", true),
        20 => crate::row!("qt", true),
        21 => crate::row!("dsignrank", true),
        22 => crate::row!("psignrank", true),
        23 => crate::row!("qsignrank", true),
        24 => crate::row!("besselJ", true),
        25 => crate::row!("besselY", true),
        26 => crate::row!("psigamma", true),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    // R: arithmetic.c:do_math2: if (isComplex(CAR(args))) return complex_math2(...)
    // which for all codes != 0 errors with "unimplemented complex function".
    if args.get(cx, 0).sexptype() == CPLXSXP {
        return Err(cx.error("unimplemented complex function"));
    }
    let (sa, sb) = (args.root(0), args.root(1));
    match CODE {
        6 => math2_1(cx, sa, sb, args.root(2), pgamma::dchisq, out),
        7 => math2_2(cx, sa, sb, args.root(2), args.root(3), pgamma::pchisq, out),
        8 => math2_2(cx, sa, sb, args.root(2), args.root(3), pgamma::qchisq, out),
        9 => math2_1(cx, sa, sb, args.root(2), nd::dexp, out),
        10 => math2_2(cx, sa, sb, args.root(2), args.root(3), nd::pexp, out),
        11 => math2_2(cx, sa, sb, args.root(2), args.root(3), nd::qexp, out),
        12 => math2_1(cx, sa, sb, args.root(2), nd::dgeom, out),
        13 => math2_2(cx, sa, sb, args.root(2), args.root(3), nd::pgeom, out),
        14 => math2_2(cx, sa, sb, args.root(2), args.root(3), nd::qgeom, out),
        15 => math2_1(cx, sa, sb, args.root(2), pgamma::dpois, out),
        16 => math2_2(cx, sa, sb, args.root(2), args.root(3), pgamma::ppois, out),
        17 => math2_2(cx, sa, sb, args.root(2), args.root(3), pgamma::qpois, out),
        18 => math2_1(cx, sa, sb, args.root(2), tdist::dt, out),
        19 => math2_2(cx, sa, sb, args.root(2), args.root(3), tdist::pt, out),
        20 => math2_2(cx, sa, sb, args.root(2), args.root(3), tdist::qt, out),
        21 => math2_1(cx, sa, sb, args.root(2), signrank::dsignrank, out),
        22 => math2_2(cx, sa, sb, args.root(2), args.root(3), psignrank_462, out),
        23 => math2_2(cx, sa, sb, args.root(2), args.root(3), signrank::qsignrank, out),
        24 => math2_bessel(cx, sa, sb, bessel::bessel_j_ex_462, 1e9, out),
        25 => math2_bessel(cx, sa, sb, bessel::bessel_y_ex_462, 1e7, out),
        26 => math2_nmath(cx, sa, sb, polygamma::psigamma, out),
        _ => unreachable!(),
    }
}

// ----------------------------------------------------------------------
// math3_1, math3_2, math3B (arithmetic.c)

/// Shared parallel-capable `math3` driver for flag-only normal distributions
/// (`dnorm` / `pnorm` / `qnorm`).
#[allow(clippy::too_many_arguments)]
fn math3_kernel(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    i1: bool,
    i2: bool,
    kernel: fn(&[f64], &[f64], &[f64], bool, bool, &mut [f64], Option<&std::sync::atomic::AtomicBool>) -> (bool, bool),
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;

    let ans = out.root();
    let mut out = out;
    let mut cancel = cx.interrupt_cancel_flag();
    let naflag = loop {
        let (naflag, cancelled) = {
            let mut r = cx.alloc_rooted::<f64>(n)?;
            let cx_ref = r.cx();
            let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
            let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
            let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
            let res = kernel(&a[..na], &b[..nb], &c[..nc], i1, i2, r.as_mut_slice(), cancel);
            out.set(cx_ref, r.finish());
            res
        };
        if !cancelled {
            break naflag;
        }
        cx.check_user_interrupt()?;
        out = ans.reset(cx);
        cancel = None;
    };
    if naflag {
        cx.warning("NaNs produced")?;
    }
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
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

/// Parallel-capable `dnorm` (`math3_1`, flag-only: never queues nmath warnings).
fn dnorm_par(cx: &mut Cx, sa: Root<'_>, sb: Root<'_>, sc: Root<'_>, si: Root<'_>, out: Out<'_>) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let give_log = as_integer_warn(cx, si)? != 0;
    math3_kernel(cx, sa, sb, sc, give_log, false, dnorm_kernel_wrap, out)
}

/// Parallel-capable `pnorm` (`math3_2`, flag-only: never queues nmath warnings).
fn pnorm_par(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let i1 = as_integer_warn(cx, si)? != 0;
    let i2 = as_integer_warn(cx, sj)? != 0;
    math3_kernel(cx, sa, sb, sc, i1, i2, robigo_kernels::elem::pnorm_real, out)
}

/// Parallel-capable `qnorm` (`math3_2`, flag-only: never queues nmath warnings).
fn qnorm_par(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let i1 = as_integer_warn(cx, si)? != 0;
    let i2 = as_integer_warn(cx, sj)? != 0;
    math3_kernel(cx, sa, sb, sc, i1, i2, robigo_kernels::elem::qnorm_real, out)
}

/// `math3_1`: 3 numeric arguments + 1 integer flag (`give_log`).
// R: arithmetic.c:math3_1
fn math3_1(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, f64, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let i_1 = as_integer_warn(cx, si)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 {
            let (b0, c0) = (b[0], c[0]);
            if b0.is_nan() || c0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0) || robigo_text::is_na(c0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, c0, i_1);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib, mut ic) = (0, 0, 0);
            for yi in y.iter_mut() {
                let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
                *yi = match na3(ai, bi, ci) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, ci, i_1);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
        out.set(cx_ref, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
}

// R: arithmetic.c:math3_2
fn math3_2(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    f: fn(f64, f64, f64, bool, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let i_1 = as_integer_warn(cx, si)? != 0;
    let i_2 = as_integer_warn(cx, sj)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 {
            let (b0, c0) = (b[0], c[0]);
            if b0.is_nan() || c0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0) || robigo_text::is_na(c0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, c0, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib, mut ic) = (0, 0, 0);
            for yi in y.iter_mut() {
                let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
                *yi = match na3(ai, bi, ci) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, ci, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
        out.set(cx_ref, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
}

// R: arithmetic.c:math3B
fn math3_bessel(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    f: fn(f64, f64, f64, &mut [f64]) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc] = check_numeric_args(cx, [sa, sb, sc])?;
    if na == 0 || nb == 0 || nc == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let mut work = {
        let b_slice = borrow_reals(cx, sb, b_fb.as_deref());
        let mut amax = 0.0f64;
        for &bi in &b_slice[..nb] {
            if bi.is_finite() {
                let av = bi.abs();
                if av <= 1e9 && av > amax {
                    amax = av;
                }
            }
        }
        alloc_bessel_work(cx, &[amax], 1e9)?
    };

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let y = r.as_mut_slice();
        let (mut ia, mut ib, mut ic) = (0, 0, 0);
        for yi in y.iter_mut() {
            let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
            *yi = match na3(ai, bi, ci) {
                Some(v) => v,
                None => {
                    let v = f(ai, bi, ci, &mut work);
                    if v.is_nan() {
                        naflag = true;
                    }
                    v
                }
            };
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
        out.set(cx_ref, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    }
    Ok(())
}

// R: arithmetic.c:do_math3
pub fn do_math3<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = match CODE {
        1 => crate::row!("dbeta", true),
        2 => crate::row!("pbeta", true),
        3 => crate::row!("qbeta", true),
        4 => crate::row!("dbinom", true),
        5 => crate::row!("pbinom", true),
        6 => crate::row!("qbinom", true),
        7 => crate::row!("dcauchy", true),
        8 => crate::row!("pcauchy", true),
        9 => crate::row!("qcauchy", true),
        10 => crate::row!("df", true),
        11 => crate::row!("pf", true),
        12 => crate::row!("qf", true),
        13 => crate::row!("dgamma", true),
        14 => crate::row!("pgamma", true),
        15 => crate::row!("qgamma", true),
        16 => crate::row!("dlnorm", true),
        17 => crate::row!("plnorm", true),
        18 => crate::row!("qlnorm", true),
        19 => crate::row!("dlogis", true),
        20 => crate::row!("plogis", true),
        21 => crate::row!("qlogis", true),
        22 => crate::row!("dnbinom", true),
        23 => crate::row!("pnbinom", true),
        24 => crate::row!("qnbinom", true),
        25 => crate::row!("dnorm", true),
        26 => crate::row!("pnorm", true),
        27 => crate::row!("qnorm", true),
        28 => crate::row!("dunif", true),
        29 => crate::row!("punif", true),
        30 => crate::row!("qunif", true),
        31 => crate::row!("dweibull", true),
        32 => crate::row!("pweibull", true),
        33 => crate::row!("qweibull", true),
        34 => crate::row!("dnchisq", true),
        35 => crate::row!("pnchisq", true),
        36 => crate::row!("qnchisq", true),
        37 => crate::row!("dnt", true),
        38 => crate::row!("pnt", true),
        39 => crate::row!("qnt", true),
        40 => crate::row!("dwilcox", true),
        41 => crate::row!("pwilcox", true),
        42 => crate::row!("qwilcox", true),
        43 => crate::row!("besselI", true),
        44 => crate::row!("besselK", true),
        45 => crate::row!("dnbinom_mu", true),
        46 => crate::row!("pnbinom_mu", true),
        47 => crate::row!("qnbinom_mu", true),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    let (sa, sb, sc) = (args.root(0), args.root(1), args.root(2));
    match CODE {
        1 => math3_1(cx, sa, sb, sc, args.root(3), beta::dbeta, out),
        2 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), beta::pbeta, out),
        3 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), beta::qbeta, out),
        4 => math3_1(cx, sa, sb, sc, args.root(3), binom::dbinom, out),
        5 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), binom::pbinom, out),
        6 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), binom::qbinom, out),
        7 => math3_1(cx, sa, sb, sc, args.root(3), nd::dcauchy, out),
        8 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::pcauchy, out),
        9 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::qcauchy, out),
        10 => math3_1(cx, sa, sb, sc, args.root(3), fdist::df_462, out),
        11 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), fdist::pf, out),
        12 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), fdist::qf, out),
        13 => math3_1(cx, sa, sb, sc, args.root(3), pgamma::dgamma, out),
        14 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), pgamma::pgamma, out),
        15 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), pgamma::qgamma, out),
        16 => math3_1(cx, sa, sb, sc, args.root(3), nd::dlnorm, out),
        17 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::plnorm, out),
        18 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::qlnorm, out),
        19 => math3_1(cx, sa, sb, sc, args.root(3), nd::dlogis, out),
        20 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::plogis, out),
        21 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::qlogis, out),
        22 => math3_1(cx, sa, sb, sc, args.root(3), nbinom::dnbinom, out),
        23 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nbinom::pnbinom, out),
        24 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nbinom::qnbinom, out),
        25 => dnorm_par(cx, sa, sb, sc, args.root(3), out),
        26 => pnorm_par(cx, sa, sb, sc, args.root(3), args.root(4), out),
        27 => qnorm_par(cx, sa, sb, sc, args.root(3), args.root(4), out),
        28 => math3_1(cx, sa, sb, sc, args.root(3), nd::dunif, out),
        29 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::punif, out),
        30 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::qunif, out),
        31 => math3_1(cx, sa, sb, sc, args.root(3), nd::dweibull, out),
        32 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::pweibull, out),
        33 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nd::qweibull, out),
        34 => math3_1(cx, sa, sb, sc, args.root(3), nchisq::dnchisq, out),
        35 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nchisq::pnchisq, out),
        36 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nchisq::qnchisq, out),
        37 => math3_1(cx, sa, sb, sc, args.root(3), nt::dnt, out),
        38 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nt::pnt, out),
        39 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nt::qnt, out),
        40 => math3_1_try(cx, sa, sb, sc, args.root(3), dwilcox_462, out),
        41 => math3_2_try(cx, sa, sb, sc, args.root(3), args.root(4), pwilcox_462, out),
        42 => math3_2_try(cx, sa, sb, sc, args.root(3), args.root(4), qwilcox_462, out),
        43 => math3_bessel(cx, sa, sb, sc, bessel_i_ex_462, out),
        44 => math3_bessel(cx, sa, sb, sc, bessel_k_ex_462, out),
        45 => math3_1(cx, sa, sb, sc, args.root(3), nbinom::dnbinom_mu, out),
        46 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nbinom::pnbinom_mu, out),
        47 => math3_2(cx, sa, sb, sc, args.root(3), args.root(4), nbinom::qnbinom_mu, out),
        _ => unreachable!(),
    }
}

// R: arithmetic.c:math4_1
#[allow(clippy::too_many_arguments)]
fn math4_1(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    sd: Root<'_>,
    si: Root<'_>,
    f: fn(f64, f64, f64, f64, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc, nd_len] = check_numeric_args(cx, [sa, sb, sc, sd])?;
    if na == 0 || nb == 0 || nc == 0 || nd_len == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc).max(nd_len);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let d_fb = fallback_reals(cx, sd)?;
    let i_1 = as_integer_warn(cx, si)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let d = borrow_reals(cx_ref, sd, d_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 && nd_len == 1 {
            let (b0, c0, d0) = (b[0], c[0], d[0]);
            if b0.is_nan() || c0.is_nan() || d0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0) || robigo_text::is_na(c0) || robigo_text::is_na(d0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, c0, d0, i_1);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib, mut ic, mut id) = (0, 0, 0, 0);
            for yi in y.iter_mut() {
                let (ai, bi, ci, di) = (a[ia], b[ib], c[ic], d[id]);
                *yi = match na4(ai, bi, ci, di) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, ci, di, i_1);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
                if id == nd_len {
                    id = 0;
                }
            }
        }
        out.set(cx_ref, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    } else if n == nd_len {
        shallow_duplicate_attrib(cx, ans, sd)?;
    }
    Ok(())
}

// R: arithmetic.c:math4_2
#[allow(clippy::too_many_arguments)]
fn math4_2(
    cx: &mut Cx,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    sd: Root<'_>,
    si: Root<'_>,
    sj: Root<'_>,
    f: fn(f64, f64, f64, f64, bool, bool) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let [na, nb, nc, nd_len] = check_numeric_args(cx, [sa, sb, sc, sd])?;
    if na == 0 || nb == 0 || nc == 0 || nd_len == 0 {
        return empty_math_result(cx, sa, na, out);
    }
    let n = na.max(nb).max(nc).max(nd_len);
    let a_fb = fallback_reals(cx, sa)?;
    let b_fb = fallback_reals(cx, sb)?;
    let c_fb = fallback_reals(cx, sc)?;
    let d_fb = fallback_reals(cx, sd)?;
    let i_1 = as_integer_warn(cx, si)? != 0;
    let i_2 = as_integer_warn(cx, sj)? != 0;

    let ans = out.root();
    let mut naflag = false;
    clear_nmath();
    {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let cx_ref = r.cx();
        let a = borrow_reals(cx_ref, sa, a_fb.as_deref());
        let b = borrow_reals(cx_ref, sb, b_fb.as_deref());
        let c = borrow_reals(cx_ref, sc, c_fb.as_deref());
        let d = borrow_reals(cx_ref, sd, d_fb.as_deref());
        let y = r.as_mut_slice();
        if na == n && nb == 1 && nc == 1 && nd_len == 1 {
            let (b0, c0, d0) = (b[0], c[0], d[0]);
            if b0.is_nan() || c0.is_nan() || d0.is_nan() {
                fill_nan_from_a(y, &a[..n], robigo_text::is_na(b0) || robigo_text::is_na(c0) || robigo_text::is_na(d0));
            } else {
                for (yi, &ai) in y.iter_mut().zip(&a[..n]) {
                    *yi = if ai.is_nan() {
                        if robigo_text::is_na(ai) { robigo_text::NA_REAL } else { f64::NAN }
                    } else {
                        let v = f(ai, b0, c0, d0, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    };
                }
            }
        } else {
            let (mut ia, mut ib, mut ic, mut id) = (0, 0, 0, 0);
            for yi in y.iter_mut() {
                let (ai, bi, ci, di) = (a[ia], b[ib], c[ic], d[id]);
                *yi = match na4(ai, bi, ci, di) {
                    Some(v) => v,
                    None => {
                        let v = f(ai, bi, ci, di, i_1, i_2);
                        if v.is_nan() {
                            naflag = true;
                        }
                        v
                    }
                };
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
                if id == nd_len {
                    id = 0;
                }
            }
        }
        out.set(cx_ref, r.finish());
    }
    flush_nmath(cx, naflag)?;
    if n == na {
        shallow_duplicate_attrib(cx, ans, sa)?;
    } else if n == nb {
        shallow_duplicate_attrib(cx, ans, sb)?;
    } else if n == nc {
        shallow_duplicate_attrib(cx, ans, sc)?;
    } else if n == nd_len {
        shallow_duplicate_attrib(cx, ans, sd)?;
    }
    Ok(())
}

// R: arithmetic.c:do_math4
pub fn do_math4<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = match CODE {
        1 => crate::row!("dhyper", true),
        2 => crate::row!("phyper", true),
        3 => crate::row!("qhyper", true),
        4 => crate::row!("dnbeta", true),
        5 => crate::row!("pnbeta", true),
        6 => crate::row!("qnbeta", true),
        7 => crate::row!("dnf", true),
        8 => crate::row!("pnf", true),
        9 => crate::row!("qnf", true),
        10 => crate::row!("dtukey", true),
        11 => crate::row!("ptukey", true),
        12 => crate::row!("qtukey", true),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    if CODE == 10 {
        // R: arithmetic.c:do_math4: `case 10:` is `#ifdef UNIMP`, falls through to default
        return Err(cx.error("unimplemented real function of 4 numeric arguments"));
    }
    let (sa, sb, sc, sd) = (args.root(0), args.root(1), args.root(2), args.root(3));
    match CODE {
        1 => math4_1(cx, sa, sb, sc, sd, args.root(4), hyper::dhyper_462, out),
        2 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), hyper::phyper_462, out),
        3 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), hyper::qhyper, out),
        4 => math4_1(cx, sa, sb, sc, sd, args.root(4), nbeta::dnbeta, out),
        5 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), nbeta::pnbeta, out),
        6 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), nbeta::qnbeta, out),
        7 => math4_1(cx, sa, sb, sc, sd, args.root(4), nf::dnf, out),
        8 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), nf::pnf, out),
        9 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), nf::qnf, out),
        11 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), tukey::ptukey, out),
        12 => math4_2(cx, sa, sb, sc, sd, args.root(4), args.root(5), tukey::qtukey, out),
        _ => unreachable!(),
    }
}
