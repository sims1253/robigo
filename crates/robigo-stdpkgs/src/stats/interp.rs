use super::common::*;
use crate::util::{try_int_slice, try_real_slice};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

struct ApprMeth {
    ylow: f64,
    yhigh: f64,
    f1: f64,
    f2: f64,
    kind: i32,
}

#[inline]
fn approx1(v: f64, x: &[f64], y: &[f64], meth: &ApprMeth) -> f64 {
    let n = x.len();
    if n == 0 {
        return f64::NAN;
    }
    let mut i = 0usize;
    let mut j = n - 1;
    if v < x[i] {
        return meth.ylow;
    }
    if v > x[j] {
        return meth.yhigh;
    }
    while i + 1 < j {
        let ij = (i + j) / 2;
        if v < x[ij] {
            j = ij;
        } else {
            i = ij;
        }
    }
    if v == x[j] {
        return y[j];
    }
    if v == x[i] {
        return y[i];
    }
    if meth.kind == 1 {
        y[i] + (y[j] - y[i]) * ((v - x[i]) / (x[j] - x[i]))
    } else {
        (if meth.f1 != 0.0 { y[i] * meth.f1 } else { 0.0 }) + (if meth.f2 != 0.0 { y[j] * meth.f2 } else { 0.0 })
    }
}

/// Matches GNU R's `REAL(x)` accessor contract: requires `REALSXP` rather
/// than silently returning an empty vector on non-numeric inputs. Returns
/// `Ok(None)` when `x` can be borrowed zero-copy via `try_real_slice`, and
/// `Ok(Some(vec))` only when `x` is an unexpanded ALTREP vector.
#[inline]
fn require_real_owned_if_needed(cx: &mut Cx, x: Root<'_>) -> RResult<Option<Vec<f64>>> {
    if x.bind(cx).sexptype() != REALSXP {
        let ty = robigo_rtbuiltins::util::type_to_char(x.bind(cx));
        return Err(cx.error(&format!("REAL() can only be applied to a 'numeric', not a '{ty}'")));
    }
    if try_real_slice(cx, x).is_some() { Ok(None) } else { Ok(Some(read_real_vec(cx, x)?)) }
}

// R: stats/src/approx.c:ApproxTest
#[allow(clippy::too_many_arguments)]
pub fn approx_test(
    cx: &mut Cx,
    _s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    method: Root<'_>,
    f: Root<'_>,
    na_rm: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let x_owned = require_real_owned_if_needed(cx, x)?;
    let y_owned = require_real_owned_if_needed(cx, y)?;
    let m = as_integer(cx, method)?;
    let fv = as_real(cx, f)?;
    let narm = as_logical(cx, na_rm)? != 0;
    match m {
        1 => {}
        2 => {
            if !fv.is_finite() || !(0.0..=1.0).contains(&fv) {
                return Err(cx.error("approx(): invalid f value"));
            }
        }
        _ => return Err(cx.error("approx(): invalid interpolation method")),
    }
    let err_msg: Option<&'static str> = {
        let xv = x_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, x).unwrap());
        let yv = y_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, y).unwrap());
        if xv.len() != yv.len() {
            Some("approx(): invalid x / y lengths")
        } else if narm {
            if xv.iter().zip(yv.iter()).any(|(&xi, &yi)| xi.is_nan() || yi.is_nan()) {
                Some("approx(): attempted to interpolate NA values")
            } else {
                None
            }
        } else if xv.iter().any(|&xi| xi.is_nan()) {
            Some("approx(x,y, .., na.rm=FALSE): NA values in x are not allowed")
        } else {
            None
        }
    };
    if let Some(msg) = err_msg {
        return Err(cx.error(msg));
    }
    Ok(cx.nil().sexp())
}

// R: stats/src/approx.c:Approx
#[allow(clippy::too_many_arguments)]
pub fn approx(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    v: Root<'_>,
    method: Root<'_>,
    yleft: Root<'_>,
    yright: Root<'_>,
    f: Root<'_>,
    _na_rm: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let xout = if v.bind(cx).sexptype() == REALSXP { v } else { coerce_vec(cx, s, v, REALSXP)? };
    let x_owned = require_real_owned_if_needed(cx, x)?;
    let y_owned = require_real_owned_if_needed(cx, y)?;
    let xout_owned = if try_real_slice(cx, xout).is_none() { Some(read_real_vec(cx, xout)?) } else { None };
    let fv = as_real(cx, f)?;
    let meth = ApprMeth {
        ylow: as_real(cx, yleft)?,
        yhigh: as_real(cx, yright)?,
        f1: 1.0 - fv,
        f2: fv,
        kind: as_integer(cx, method)?,
    };

    enum Out {
        Scalar(f64),
        Small([f64; 16], usize),
        Large(Vec<f64>),
    }

    let out = {
        let xv = x_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, x).unwrap());
        let yv = y_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, y).unwrap());
        if xv.len() != yv.len() {
            None
        } else {
            let xout_v = xout_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, xout).unwrap());
            let nout = xout_v.len();
            if nout == 1 {
                let xo = xout_v[0];
                let yo = if xo.is_nan() { xo } else { approx1(xo, xv, yv, &meth) };
                Some(Out::Scalar(yo))
            } else if nout <= 16 {
                let mut buf = [0.0f64; 16];
                for i in 0..nout {
                    let xo = xout_v[i];
                    buf[i] = if xo.is_nan() { xo } else { approx1(xo, xv, yv, &meth) };
                }
                Some(Out::Small(buf, nout))
            } else {
                let mut yout = Vec::with_capacity(nout);
                for &xo in xout_v {
                    yout.push(if xo.is_nan() { xo } else { approx1(xo, xv, yv, &meth) });
                }
                Some(Out::Large(yout))
            }
        }
    };

    let Some(out) = out else {
        return Err(cx.error("approx(): invalid x / y lengths"));
    };
    let ans = match out {
        Out::Scalar(v) => scalar_real(cx, s, v)?,
        Out::Small(buf, n) => alloc_real_copy(cx, s, &buf[..n])?,
        Out::Large(yout) => alloc_real_copy(cx, s, &yout)?,
    };
    Ok(sexp(cx, ans))
}

fn natural_spline(n: usize, x: &[f64], y: &[f64], b: &mut [f64], c: &mut [f64], d: &mut [f64]) {
    if n < 2 {
        return;
    }
    if n < 3 {
        let t = y[1] - y[0];
        b[0] = t / (x[1] - x[0]);
        b[1] = b[0];
        c[0] = 0.0;
        c[1] = 0.0;
        d[0] = 0.0;
        d[1] = 0.0;
        return;
    }
    let nm1 = n - 1;
    // 1-based indexing mapped to 0-based (idx - 1)
    d[0] = x[1] - x[0];
    c[1] = (y[1] - y[0]) / d[0];
    for i in 1..nm1 {
        d[i] = x[i + 1] - x[i];
        b[i] = 2.0 * (d[i - 1] + d[i]);
        c[i + 1] = (y[i + 1] - y[i]) / d[i];
        c[i] = c[i + 1] - c[i];
    }
    for i in 2..nm1 {
        let t = d[i - 1] / b[i - 1];
        b[i] -= t * d[i - 1];
        c[i] -= t * c[i - 1];
    }
    c[nm1 - 1] /= b[nm1 - 1];
    for i in (1..(nm1 - 1)).rev() {
        c[i] = (c[i] - d[i] * c[i + 1]) / b[i];
    }
    c[0] = 0.0;
    c[nm1] = 0.0;

    b[0] = (y[1] - y[0]) / d[0] - d[0] * c[1];
    c[0] = 0.0;
    d[0] = c[1] / d[0];
    b[nm1] = (y[nm1] - y[nm1 - 1]) / d[nm1 - 1] + d[nm1 - 1] * c[nm1 - 1];
    for i in 1..nm1 {
        b[i] = (y[i + 1] - y[i]) / d[i] - d[i] * (c[i + 1] + 2.0 * c[i]);
        d[i] = (c[i + 1] - c[i]) / d[i];
        c[i] *= 3.0;
    }
    c[nm1] = 0.0;
    d[nm1] = 0.0;
}

fn fmm_spline(n: usize, x: &[f64], y: &[f64], b: &mut [f64], c: &mut [f64], d: &mut [f64]) {
    if n < 2 {
        return;
    }
    if n < 3 {
        let t = y[1] - y[0];
        b[0] = t / (x[1] - x[0]);
        b[1] = b[0];
        c[0] = 0.0;
        c[1] = 0.0;
        d[0] = 0.0;
        d[1] = 0.0;
        return;
    }
    let nm1 = n - 1;
    d[0] = x[1] - x[0];
    c[1] = (y[1] - y[0]) / d[0];
    for i in 1..nm1 {
        d[i] = x[i + 1] - x[i];
        b[i] = 2.0 * (d[i - 1] + d[i]);
        c[i + 1] = (y[i + 1] - y[i]) / d[i];
        c[i] = c[i + 1] - c[i];
    }
    b[0] = -d[0];
    b[nm1] = -d[nm1 - 1];
    c[0] = 0.0;
    c[nm1] = 0.0;
    if n > 3 {
        c[0] = c[2] / (x[3] - x[1]) - c[1] / (x[2] - x[0]);
        c[nm1] = c[nm1 - 1] / (x[nm1] - x[nm1 - 2]) - c[nm1 - 2] / (x[nm1 - 1] - x[nm1 - 3]);
        c[0] = c[0] * d[0] * d[0] / (x[3] - x[0]);
        c[nm1] = -c[nm1] * d[nm1 - 1] * d[nm1 - 1] / (x[nm1] - x[nm1 - 3]);
    }
    for i in 1..n {
        let t = d[i - 1] / b[i - 1];
        b[i] -= t * d[i - 1];
        c[i] -= t * c[i - 1];
    }
    c[nm1] /= b[nm1];
    for i in (0..nm1).rev() {
        c[i] = (c[i] - d[i] * c[i + 1]) / b[i];
    }
    b[nm1] = (y[nm1] - y[nm1 - 1]) / d[nm1 - 1] + d[nm1 - 1] * (c[nm1 - 1] + 2.0 * c[nm1]);
    for i in 0..nm1 {
        b[i] = (y[i + 1] - y[i]) / d[i] - d[i] * (c[i + 1] + 2.0 * c[i]);
        d[i] = (c[i + 1] - c[i]) / d[i];
        c[i] *= 3.0;
    }
    c[nm1] *= 3.0;
    d[nm1] = d[nm1 - 1];
}

fn periodic_spline(n: usize, x: &[f64], y: &[f64], b: &mut [f64], c: &mut [f64], d: &mut [f64]) {
    if n < 2 || y[0] != y[n - 1] {
        return;
    }
    if n == 2 {
        b[0] = 0.0;
        b[1] = 0.0;
        c[0] = 0.0;
        c[1] = 0.0;
        d[0] = 0.0;
        d[1] = 0.0;
        return;
    }
    if n == 3 {
        let bval = -(y[0] - y[1]) * (x[0] - 2.0 * x[1] + x[2]) / (x[2] - x[1]) / (x[1] - x[0]);
        b[0] = bval;
        b[1] = bval;
        b[2] = bval;
        c[0] = -3.0 * (y[0] - y[1]) / (x[2] - x[1]) / (x[1] - x[0]);
        c[1] = -c[0];
        c[2] = c[0];
        d[0] = -2.0 * c[0] / 3.0 / (x[1] - x[0]);
        d[1] = -d[0] * (x[1] - x[0]) / (x[2] - x[1]);
        d[2] = d[0];
        return;
    }

    let mut e = vec![0.0f64; n];
    let nm1 = n - 1;
    // 1-based i mapped to 0-based (i - 1)
    d[0] = x[1] - x[0];
    d[nm1 - 1] = x[nm1] - x[nm1 - 1];
    b[0] = 2.0 * (d[0] + d[nm1 - 1]);
    c[0] = (y[1] - y[0]) / d[0] - (y[nm1] - y[nm1 - 1]) / d[nm1 - 1];
    for i in 1..nm1 {
        d[i] = x[i + 1] - x[i];
        b[i] = 2.0 * (d[i] + d[i - 1]);
        c[i] = (y[i + 1] - y[i]) / d[i] - (y[i] - y[i - 1]) / d[i - 1];
    }

    // Cholesky decomposition (L=b, M=d, E=e)
    b[0] = b[0].sqrt();
    e[0] = (x[nm1] - x[nm1 - 1]) / b[0];
    let mut s = 0.0;
    for i in 0..(nm1 - 2) {
        d[i] /= b[i];
        if i != 0 {
            e[i] = -e[i - 1] * d[i - 1] / b[i];
        }
        b[i + 1] = (b[i + 1] - d[i] * d[i]).sqrt();
        s += e[i] * e[i];
    }
    d[nm1 - 2] = (d[nm1 - 2] - e[nm1 - 3] * d[nm1 - 3]) / b[nm1 - 2];
    b[nm1 - 1] = (b[nm1 - 1] - d[nm1 - 2] * d[nm1 - 2] - s).sqrt();

    // Forward elimination (Y=c)
    c[0] /= b[0];
    s = 0.0;
    for i in 1..(nm1 - 1) {
        c[i] = (c[i] - d[i - 1] * c[i - 1]) / b[i];
        s += e[i - 1] * c[i - 1];
    }
    c[nm1 - 1] = (c[nm1 - 1] - d[nm1 - 2] * c[nm1 - 2] - s) / b[nm1 - 1];

    // Backward substitution (X=c)
    c[nm1 - 1] /= b[nm1 - 1];
    c[nm1 - 2] = (c[nm1 - 2] - d[nm1 - 2] * c[nm1 - 1]) / b[nm1 - 2];
    for i in (0..(nm1 - 2)).rev() {
        c[i] = (c[i] - d[i] * c[i + 1] - e[i] * c[nm1 - 1]) / b[i];
    }
    c[nm1] = c[0];

    for i in 0..nm1 {
        let h = x[i + 1] - x[i];
        b[i] = (y[i + 1] - y[i]) / h - h * (c[i + 1] + 2.0 * c[i]);
        d[i] = (c[i + 1] - c[i]) / h;
        c[i] *= 3.0;
    }
    b[nm1] = b[0];
    c[nm1] = c[0];
    d[nm1] = d[0];
}

// R: stats/src/splines.c:SplineCoef
pub fn spline_coef(cx: &mut Cx, s: Scope<'_>, method: Root<'_>, x: Root<'_>, y: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let x = if x.bind(cx).sexptype() == REALSXP { x } else { coerce_vec(cx, s, x, REALSXP)? };
    let y = if y.bind(cx).sexptype() == REALSXP { y } else { coerce_vec(cx, s, y, REALSXP)? };
    let n = xlength(cx, x)?;
    let m = as_integer(cx, method)?;
    if xlength(cx, y)? != n {
        return Err(cx.error("inputs of different lengths"));
    }
    let x_owned = if try_real_slice(cx, x).is_none() { Some(read_real_vec(cx, x)?) } else { None };
    let y_owned = if try_real_slice(cx, y).is_none() { Some(read_real_vec(cx, y)?) } else { None };
    let (bv, cv, dv) = {
        let xv = x_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, x).unwrap());
        let yv = y_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, y).unwrap());
        let mut bv = vec![0.0f64; n];
        let mut cv = vec![0.0f64; n];
        let mut dv = vec![0.0f64; n];
        match m {
            1 => periodic_spline(n, xv, yv, &mut bv, &mut cv, &mut dv),
            2 => natural_spline(n, xv, yv, &mut bv, &mut cv, &mut dv),
            3 => fmm_spline(n, xv, yv, &mut bv, &mut cv, &mut dv),
            _ => {}
        }
        (bv, cv, dv)
    };

    let b = alloc_real_copy(cx, s, &bv)?;
    let c = alloc_real_copy(cx, s, &cv)?;
    let d = alloc_real_copy(cx, s, &dv)?;
    let ans = alloc_list(cx, s, 7)?;
    let sm = scalar_int(cx, s, m)?;
    let sn = if n > i32::MAX as usize { scalar_real(cx, s, n as f64)? } else { scalar_int(cx, s, n as i32)? };
    set_vec_elt(cx, ans, 0, sm)?;
    set_vec_elt(cx, ans, 1, sn)?;
    set_vec_elt(cx, ans, 2, x)?;
    set_vec_elt(cx, ans, 3, y)?;
    set_vec_elt(cx, ans, 4, b)?;
    set_vec_elt(cx, ans, 5, c)?;
    set_vec_elt(cx, ans, 6, d)?;
    set_names(cx, ans, &[b"method", b"n", b"x", b"y", b"b", b"c", b"d"])?;
    Ok(sexp(cx, ans))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_spline_point(
    ul: f64,
    method: i32,
    nx: usize,
    n_1: usize,
    x: &[f64],
    y: &[f64],
    b: &[f64],
    c: &[f64],
    d: &[f64],
    i: &mut usize,
) -> f64 {
    let mut idx = *i;
    if ul < x[idx] || (idx < n_1 && x[idx + 1] < ul) {
        idx = 0;
        let mut j = nx;
        while j > idx + 1 {
            let k = (idx + j) / 2;
            if ul < x[k] {
                j = k;
            } else {
                idx = k;
            }
        }
        *i = idx;
    }
    let dx = ul - x[idx];
    let tmp = if method == 2 && ul < x[0] { 0.0 } else { d[idx] };
    y[idx] + dx * (b[idx] + dx * (c[idx] + dx * tmp))
}

// R: stats/src/splines.c:SplineEval
pub fn spline_eval(cx: &mut Cx, s: Scope<'_>, xout: Root<'_>, z: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let xout = if xout.bind(cx).sexptype() == REALSXP { xout } else { coerce_vec(cx, s, xout, REALSXP)? };

    if z.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("invalid argument type"));
    }

    // Extract all 7 spline list fields in one pass over `names` without
    // allocating or repeating attribute lookups.
    let mut invalid_type = false;
    let (zn, zmethod, rx_r, ry_r, rb_r, rc_r, rd_r) = {
        let nil = s.root(cx, cx.nil());
        let mut f_n = None;
        let mut f_method = None;
        let mut f_x = None;
        let mut f_y = None;
        let mut f_b = None;
        let mut f_c = None;
        let mut f_d = None;
        let zr = z.bind(cx);
        if let Some(names) = robigo_rtbuiltins::attrib::get_value(zr, b"names")
            && names.sexptype() == STRSXP
        {
            if let (Some(nv), Some(lv)) = (names.as_vector::<Char<'_>>(), zr.as_vector::<Ref<'_>>()) {
                let lim = lv.len().min(nv.len());
                for i in 0..lim {
                    match nv.get(i).bytes() {
                        b"n" if f_n.is_none() => f_n = Some(s.root(cx, lv.get(i))),
                        b"method" if f_method.is_none() => f_method = Some(s.root(cx, lv.get(i))),
                        b"x" if f_x.is_none() => f_x = Some(s.root(cx, lv.get(i))),
                        b"y" if f_y.is_none() => f_y = Some(s.root(cx, lv.get(i))),
                        b"b" if f_b.is_none() => f_b = Some(s.root(cx, lv.get(i))),
                        b"c" if f_c.is_none() => f_c = Some(s.root(cx, lv.get(i))),
                        b"d" if f_d.is_none() => f_d = Some(s.root(cx, lv.get(i))),
                        _ => {}
                    }
                }
            } else {
                invalid_type = true;
            }
        }
        (
            f_n.unwrap_or(nil),
            f_method.unwrap_or(nil),
            f_x.unwrap_or(nil),
            f_y.unwrap_or(nil),
            f_b.unwrap_or(nil),
            f_c.unwrap_or(nil),
            f_d.unwrap_or(nil),
        )
    };
    if invalid_type {
        return Err(cx.error("invalid argument type"));
    }

    let nx = match zn.bind(cx).sexptype() {
        INTSXP => {
            let v0 = if let Some(sl) = try_int_slice(cx, zn) {
                sl.first().copied()
            } else {
                read_int_vec(cx, zn)?.first().copied()
            };
            match v0 {
                Some(v) if v >= 0 => v as usize,
                _ => return Err(cx.error("invalid or missing 'n' component in spline object")),
            }
        }
        REALSXP => {
            let v0 = if let Some(sl) = try_real_slice(cx, zn) {
                sl.first().copied()
            } else {
                read_real_vec(cx, zn)?.first().copied()
            };
            match v0 {
                Some(v) if v.is_finite() && v >= 0.0 && v.fract() == 0.0 => v as usize,
                _ => return Err(cx.error("invalid or missing 'n' component in spline object")),
            }
        }
        _ => return Err(cx.error("unimplemented type in 'asXlen'")),
    };
    let method = as_integer(cx, zmethod)?;

    // Only materialize components that are not contiguous standard REALSXP.
    let u_owned = if try_real_slice(cx, xout).is_none() { Some(read_real_vec(cx, xout)?) } else { None };
    let x_owned = if try_real_slice(cx, rx_r).is_none() { Some(read_real_vec(cx, rx_r)?) } else { None };
    let y_owned = if try_real_slice(cx, ry_r).is_none() { Some(read_real_vec(cx, ry_r)?) } else { None };
    let b_owned = if try_real_slice(cx, rb_r).is_none() { Some(read_real_vec(cx, rb_r)?) } else { None };
    let c_owned = if try_real_slice(cx, rc_r).is_none() { Some(read_real_vec(cx, rc_r)?) } else { None };
    let d_owned = if try_real_slice(cx, rd_r).is_none() { Some(read_real_vec(cx, rd_r)?) } else { None };

    enum Out {
        Scalar(f64),
        Small([f64; 16], usize),
        Large(Vec<f64>),
    }

    let out = {
        let u = u_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, xout).unwrap());
        let x = x_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, rx_r).unwrap());
        let y = y_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, ry_r).unwrap());
        let b = b_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, rb_r).unwrap());
        let c = c_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, rc_r).unwrap());
        let d = d_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, rd_r).unwrap());
        if nx == 0 || x.len() < nx || y.len() < nx || b.len() < nx || c.len() < nx || d.len() < nx {
            None
        } else {
            let nu = u.len();
            let n_1 = nx.saturating_sub(1);
            let periodic = method == 1 && nx > 1;
            let period = if periodic { x[n_1] - x[0] } else { 0.0 };
            let x0 = x[0];
            let mut idx = 0usize;
            if nu == 1 {
                let mut ul = u[0];
                if periodic {
                    ul = (ul - x0) % period;
                    if ul < 0.0 {
                        ul += period;
                    }
                    ul += x0;
                }
                let res = eval_spline_point(ul, method, nx, n_1, x, y, b, c, d, &mut idx);
                Some(Out::Scalar(res))
            } else if nu <= 16 {
                let mut buf = [0.0f64; 16];
                for l in 0..nu {
                    let mut ul = u[l];
                    if periodic {
                        ul = (ul - x0) % period;
                        if ul < 0.0 {
                            ul += period;
                        }
                        ul += x0;
                    }
                    buf[l] = eval_spline_point(ul, method, nx, n_1, x, y, b, c, d, &mut idx);
                }
                Some(Out::Small(buf, nu))
            } else {
                let mut v = Vec::with_capacity(nu);
                if periodic {
                    for &raw_u in u {
                        let mut ul = (raw_u - x0) % period;
                        if ul < 0.0 {
                            ul += period;
                        }
                        ul += x0;
                        v.push(eval_spline_point(ul, method, nx, n_1, x, y, b, c, d, &mut idx));
                    }
                } else {
                    for &ul in u {
                        v.push(eval_spline_point(ul, method, nx, n_1, x, y, b, c, d, &mut idx));
                    }
                }
                Some(Out::Large(v))
            }
        }
    };

    let Some(out) = out else {
        return Err(cx.error("invalid spline object"));
    };
    let ans = match out {
        Out::Scalar(val) => scalar_real(cx, s, val)?,
        Out::Small(buf, n) => alloc_real_copy(cx, s, &buf[..n])?,
        Out::Large(v) => alloc_real_copy(cx, s, &v)?,
    };
    Ok(sexp(cx, ans))
}

// R: stats/src/monoSpl.c:monoFC_m
pub fn mono_fc_m(cx: &mut Cx, s: Scope<'_>, m: Root<'_>, sx: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = xlength(cx, m)?;
    let val = if m.bind(cx).sexptype() == INTSXP {
        coerce_vec(cx, s, m, REALSXP)?
    } else {
        if m.bind(cx).sexptype() != REALSXP {
            return Err(cx.error("Argument m must be numeric"));
        }
        let o = s.out(cx);
        let dup = o.root();
        cx.duplicate(m, o)?;
        dup
    };
    if n < 2 {
        return Err(cx.error("length(m) must be at least two"));
    }
    if sx.bind(cx).sexptype() != REALSXP || xlength(cx, sx)? != n - 1 {
        return Err(cx.error("Argument Sx must be numeric vector one shorter than m[]"));
    }
    let mut mv = read_real_vec(cx, val)?;
    let s_owned = if try_real_slice(cx, sx).is_none() { Some(read_real_vec(cx, sx)?) } else { None };
    {
        let sv = s_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, sx).unwrap());
        for k in 0..(n - 1) {
            let sk = sv[k];
            let k1 = k + 1;
            if sk == 0.0 {
                mv[k] = 0.0;
                mv[k1] = 0.0;
            } else {
                let alpha = mv[k] / sk;
                let beta = mv[k1] / sk;
                let a2b3 = 2.0 * alpha + beta - 3.0;
                let ab23 = alpha + 2.0 * beta - 3.0;
                if a2b3 > 0.0 && ab23 > 0.0 && alpha * (a2b3 + ab23) < a2b3 * a2b3 {
                    let tau_s = 3.0 * sk / (alpha * alpha + beta * beta).sqrt();
                    mv[k] = tau_s * alpha;
                    mv[k1] = tau_s * beta;
                }
            }
        }
    }
    write_real_vec(cx, val, &mv);
    Ok(sexp(cx, val))
}

// R: stats/src/isoreg.c:isoreg
pub fn isoreg(cx: &mut Cx, s: Scope<'_>, y: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = xlength(cx, y)?;
    let ans = alloc_list(cx, s, 4)?;
    set_names(cx, ans, &[b"y", b"yc", b"yf", b"iKnots"])?;
    set_vec_elt(cx, ans, 0, y)?;

    if n == 0 {
        let yc = alloc_real_copy(cx, s, &[0.0])?;
        let yf = alloc_real(cx, s, 0)?;
        let ik = alloc_int(cx, s, 0)?;
        set_vec_elt(cx, ans, 1, yc)?;
        set_vec_elt(cx, ans, 2, yf)?;
        set_vec_elt(cx, ans, 3, ik)?;
        return Ok(sexp(cx, ans));
    }

    let y_owned = require_real_owned_if_needed(cx, y)?;
    let yc = {
        let yv = y_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, y).unwrap());
        let mut yc = vec![0.0f64; n + 1];
        let mut tmp = 0.0;
        for i in 0..n {
            tmp += yv[i];
            yc[i + 1] = tmp;
        }
        yc
    };
    if !yc[n].is_finite() {
        return Err(cx.error(&format!("non-finite sum(y) == {} is not allowed", robigo_numerics::fmt_g(yc[n]))));
    }
    let mut yf = vec![0.0f64; n];
    let mut iknots = Vec::new();
    let mut known = 0usize;
    while known < n {
        let mut slope = f64::INFINITY;
        let mut ip = known;
        for i in (known + 1)..=n {
            let t = (yc[i] - yc[known]) / ((i - known) as f64);
            if t < slope {
                slope = t;
                ip = i;
            }
        }
        iknots.push(ip as i32);
        let avg = (yc[ip] - yc[known]) / ((ip - known) as f64);
        for yfi in &mut yf[known..ip] {
            *yfi = avg;
        }
        known = ip;
    }

    let yc_s = alloc_real_copy(cx, s, &yc)?;
    let yf_s = alloc_real_copy(cx, s, &yf)?;
    let ik_s = alloc_int_copy(cx, s, &iknots)?;
    set_vec_elt(cx, ans, 1, yc_s)?;
    set_vec_elt(cx, ans, 2, yf_s)?;
    set_vec_elt(cx, ans, 3, ik_s)?;
    Ok(sexp(cx, ans))
}
