//! Pure-Rust port of GNU R 4.6.2's `stats/src/approx.c`, `stats/src/splines.c`,
//! `stats/src/monoSpl.c`, and `stats/src/isoreg.c`:
//! `Approx`, `ApproxTest`, `SplineCoef`, `SplineEval`, `monoFC_m`, `isoreg`.

use super::common::*;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

// =========================================================================
// approx.c
// =========================================================================

struct ApprMeth {
    ylow: f64,
    yhigh: f64,
    f1: f64,
    f2: f64,
    kind: i32,
}

#[cold]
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
/// than silently returning an empty vector on non-numeric inputs.
fn require_real_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    if x.bind(cx).sexptype() != REALSXP {
        let ty = crate::errors::r_type_to_char(x.bind(cx));
        return Err(cx.error(&format!("REAL() can only be applied to a 'numeric', not a '{ty}'")));
    }
    read_real_vec(cx, x)
}

/// `.Call(C_ApproxTest, x, y, method, f, na_rm)`
// R: stats/src/approx.c:ApproxTest
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn approx_test(
    cx: &mut Cx,
    _s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    method: Root<'_>,
    f: Root<'_>,
    na_rm: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let xv = require_real_vec(cx, x)?;
    let yv = require_real_vec(cx, y)?;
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
    if xv.len() != yv.len() {
        return Err(cx.error("approx(): invalid x / y lengths"));
    }
    if narm {
        for i in 0..xv.len() {
            if xv[i].is_nan() || yv[i].is_nan() {
                return Err(cx.error("approx(): attempted to interpolate NA values"));
            }
        }
    } else {
        for &xi in &xv {
            if xi.is_nan() {
                return Err(cx.error("approx(x,y, .., na.rm=FALSE): NA values in x are not allowed"));
            }
        }
    }
    Ok(cx.nil().sexp())
}

/// `.Call(C_Approx, x, y, v, method, yleft, yright, f, na_rm)`
// R: stats/src/approx.c:Approx
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn approx(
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
    crate::memory::safepoint(cx)?;
    let xout = coerce_vec(cx, s, v, REALSXP)?;
    let xv = require_real_vec(cx, x)?;
    let yv = require_real_vec(cx, y)?;
    if xv.len() != yv.len() {
        return Err(cx.error("approx(): invalid x / y lengths"));
    }
    let xout_v = read_real_vec(cx, xout)?;
    let fv = as_real(cx, f)?;
    let meth = ApprMeth {
        ylow: as_real(cx, yleft)?,
        yhigh: as_real(cx, yright)?,
        f1: 1.0 - fv,
        f2: fv,
        kind: as_integer(cx, method)?,
    };
    let mut yout = vec![0.0f64; xout_v.len()];
    for i in 0..xout_v.len() {
        let xo = xout_v[i];
        yout[i] = if xo.is_nan() { xo } else { approx1(xo, &xv, &yv, &meth) };
    }
    let ans = alloc_real_copy(cx, s, &yout)?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// splines.c
// =========================================================================

#[cold]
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

#[cold]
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

#[cold]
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

/// `.Call(C_SplineCoef, method, x, y)`
// R: stats/src/splines.c:SplineCoef
#[cold]
pub(super) fn spline_coef(cx: &mut Cx, s: Scope<'_>, method: Root<'_>, x: Root<'_>, y: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let x = coerce_vec(cx, s, x, REALSXP)?;
    let y = coerce_vec(cx, s, y, REALSXP)?;
    let n = xlength(cx, x)?;
    let m = as_integer(cx, method)?;
    if xlength(cx, y)? != n {
        return Err(cx.error("inputs of different lengths"));
    }
    let xv = read_real_vec(cx, x)?;
    let yv = read_real_vec(cx, y)?;
    let mut bv = vec![0.0f64; n];
    let mut cv = vec![0.0f64; n];
    let mut dv = vec![0.0f64; n];
    match m {
        1 => periodic_spline(n, &xv, &yv, &mut bv, &mut cv, &mut dv),
        2 => natural_spline(n, &xv, &yv, &mut bv, &mut cv, &mut dv),
        3 => fmm_spline(n, &xv, &yv, &mut bv, &mut cv, &mut dv),
        _ => {}
    }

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

#[cold]
fn get_list_elt<'s>(cx: &mut Cx, s: Scope<'s>, list: Root<'_>, key: &[u8]) -> RResult<Root<'s>> {
    if list.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("invalid argument type"));
    }
    let Some(names) = get_attrib(cx, s, list, b"names")? else {
        return Ok(s.root(cx, cx.nil()));
    };
    if names.bind(cx).sexptype() != STRSXP {
        return Ok(s.root(cx, cx.nil()));
    }
    let Some(nv) = names.bind(cx).as_vector::<Char<'_>>() else {
        return Err(cx.error("invalid argument type"));
    };
    let Some(lv) = list.bind(cx).as_vector::<Ref<'_>>() else {
        return Err(cx.error("invalid argument type"));
    };
    for i in 0..lv.len().min(nv.len()) {
        if nv.get(i).bytes() == key {
            return Ok(s.root(cx, lv.get(i)));
        }
    }
    Ok(s.root(cx, cx.nil()))
}

/// `.Call(C_SplineEval, xout, z)`
// R: stats/src/splines.c:SplineEval
#[cold]
pub(super) fn spline_eval(cx: &mut Cx, s: Scope<'_>, xout: Root<'_>, z: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let xout = coerce_vec(cx, s, xout, REALSXP)?;
    let u = read_real_vec(cx, xout)?;
    let nu = u.len();
    let zn = get_list_elt(cx, s, z, b"n")?;
    let nx = match zn.bind(cx).sexptype() {
        INTSXP => {
            let v = read_int_vec(cx, zn)?;
            if v.is_empty() || v[0] < 0 {
                return Err(cx.error("invalid or missing 'n' component in spline object"));
            }
            v[0] as usize
        }
        REALSXP => {
            let v = read_real_vec(cx, zn)?;
            if v.is_empty() || !(v[0].is_finite() && v[0] >= 0.0 && v[0].fract() == 0.0) {
                return Err(cx.error("invalid or missing 'n' component in spline object"));
            }
            v[0] as usize
        }
        _ => return Err(cx.error("unimplemented type in 'asXlen'")),
    };
    let zmethod = get_list_elt(cx, s, z, b"method")?;
    let method = as_integer(cx, zmethod)?;
    let rx_r = get_list_elt(cx, s, z, b"x")?;
    let ry_r = get_list_elt(cx, s, z, b"y")?;
    let rb_r = get_list_elt(cx, s, z, b"b")?;
    let rc_r = get_list_elt(cx, s, z, b"c")?;
    let rd_r = get_list_elt(cx, s, z, b"d")?;
    let x = read_real_vec(cx, rx_r)?;
    let y = read_real_vec(cx, ry_r)?;
    let b = read_real_vec(cx, rb_r)?;
    let c = read_real_vec(cx, rc_r)?;
    let d = read_real_vec(cx, rd_r)?;
    if nx == 0 || x.len() < nx || y.len() < nx || b.len() < nx || c.len() < nx || d.len() < nx {
        return Err(cx.error("invalid spline object"));
    }

    let mut v = vec![0.0f64; nu];
    let n_1 = nx.saturating_sub(1);
    if method == 1 && nx > 1 {
        let dx = x[n_1] - x[0];
        for l in 0..nu {
            let mut vl = (u[l] - x[0]) % dx;
            if vl < 0.0 {
                vl += dx;
            }
            v[l] = vl + x[0];
        }
    } else {
        v.copy_from_slice(&u);
    }

    let mut i = 0usize;
    for vl in &mut v {
        let ul = *vl;
        if ul < x[i] || (i < n_1 && x[i + 1] < ul) {
            i = 0;
            let mut j = nx;
            while j > i + 1 {
                let k = (i + j) / 2;
                if ul < x[k] {
                    j = k;
                } else {
                    i = k;
                }
            }
        }
        let dx = ul - x[i];
        let tmp = if method == 2 && ul < x[0] { 0.0 } else { d[i] };
        *vl = y[i] + dx * (b[i] + dx * (c[i] + dx * tmp));
    }

    let ans = alloc_real_copy(cx, s, &v)?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// monoSpl.c
// =========================================================================

/// `.Call(C_monoFC_m, m, Sx)`
// R: stats/src/monoSpl.c:monoFC_m
#[cold]
pub(super) fn mono_fc_m(cx: &mut Cx, s: Scope<'_>, m: Root<'_>, sx: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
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
    let sv = read_real_vec(cx, sx)?;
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
    write_real_vec(cx, val, &mv);
    Ok(sexp(cx, val))
}

// =========================================================================
// isoreg.c
// =========================================================================

/// `.Call(C_isoreg, y)`
// R: stats/src/isoreg.c:isoreg
#[cold]
pub(super) fn isoreg(cx: &mut Cx, s: Scope<'_>, y: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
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

    let yv = require_real_vec(cx, y)?;
    let mut yc = vec![0.0f64; n + 1];
    let mut tmp = 0.0;
    for i in 0..n {
        tmp += yv[i];
        yc[i + 1] = tmp;
    }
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
