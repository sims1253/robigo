use super::helpers::{
    alloc_int_root, alloc_list_root, alloc_real_root, alloc_real_vec, as_int, as_lgl, coerce_real_vec, is_na_int,
    ncols, nrows, read_real_vec,
};
use robigo_numerics::NA_REAL;
use robigo_numerics::linpack::{Util, dqrdc2, dqrutl};
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// R: stats/src/filter.c:cfilter
#[cold]
pub fn cfilter(
    cx: &mut Cx,
    _s: Scope<'_>,
    sx: Root<'_>,
    sfilter: Root<'_>,
    ssides: Root<'_>,
    scircular: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if sx.bind(cx).sexptype() != REALSXP || sfilter.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("invalid input"));
    }
    let sides = as_int(cx, ssides)?;
    let circular = as_lgl(cx, scircular);
    if is_na_int(sides) || is_na_int(circular) {
        return Err(cx.error("invalid input"));
    }
    let x = read_real_vec(cx, sx)?;
    let filter = read_real_vec(cx, sfilter)?;
    let nx = x.len() as isize;
    let nf = filter.len() as isize;
    let nshift = if sides == 2 { nf / 2 } else { 0 };
    let mut out = vec![0.0f64; x.len()];

    if circular == 0 {
        for i in 0..nx {
            if i + nshift - (nf - 1) < 0 || i + nshift >= nx {
                out[i as usize] = NA_REAL;
                continue;
            }
            let j_start = 0isize.max(nshift + i - nx);
            let j_end = nf.min(i + nshift + 1);
            let mut z = 0.0;
            let mut ok = true;
            for j in j_start..j_end {
                let tmp = x[(i + nshift - j) as usize];
                if !tmp.is_nan() {
                    z += filter[j as usize] * tmp;
                } else {
                    out[i as usize] = NA_REAL;
                    ok = false;
                    break;
                }
            }
            if ok {
                out[i as usize] = z;
            }
        }
    } else {
        for i in 0..nx {
            let mut z = 0.0;
            let mut ok = true;
            for j in 0..nf {
                let mut ii = i + nshift - j;
                if ii < 0 {
                    ii += nx;
                }
                if ii >= nx {
                    ii -= nx;
                }
                let tmp = x[ii as usize];
                if !tmp.is_nan() {
                    z += filter[j as usize] * tmp;
                } else {
                    out[i as usize] = NA_REAL;
                    ok = false;
                    break;
                }
            }
            if ok {
                out[i as usize] = z;
            }
        }
    }
    alloc_real_vec(cx, &out)
}

// R: stats/src/filter.c:rfilter
#[cold]
pub fn rfilter(cx: &mut Cx, _s: Scope<'_>, sx: Root<'_>, sfilter: Root<'_>, sout: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if sx.bind(cx).sexptype() != REALSXP
        || sfilter.bind(cx).sexptype() != REALSXP
        || sout.bind(cx).sexptype() != REALSXP
    {
        return Err(cx.error("invalid input"));
    }
    let rx = read_real_vec(cx, sx)?;
    let rf = read_real_vec(cx, sfilter)?;
    let mut r = read_real_vec(cx, sout)?;
    let nx = rx.len();
    let nf = rf.len();

    for i in 0..nx {
        let mut sum = rx[i];
        if sum.is_nan() {
            r[nf + i] = NA_REAL;
            continue;
        }
        let mut ok = true;
        for j in 0..nf {
            let tmp = r[nf + i - j - 1];
            if !tmp.is_nan() {
                sum += tmp * rf[j];
            } else {
                r[nf + i] = NA_REAL;
                ok = false;
                break;
            }
        }
        if ok {
            r[nf + i] = sum;
        }
    }
    for i in 0..nx {
        cx.set_plain_shared::<f64>(sout, nf + i, r[nf + i])?;
    }
    Ok(sout.bind(cx).sexp())
}

#[inline]
fn acf_dot_f64(a: &[f64], b: &[f64]) -> f64 {
    debug_assert_eq!(a.len(), b.len());
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let mut ca = a.chunks_exact(4);
    let mut cb = b.chunks_exact(4);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        s0 += xa[0] * xb[0];
        s1 += xa[1] * xb[1];
        s2 += xa[2] * xb[2];
        s3 += xa[3] * xb[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
        sum += xa * xb;
    }
    sum
}

/// Compute 4 consecutive lag dot products `sum_{i=0}^{nx-1-(lag+k)} col_u[i+lag+k] * col_v[i]`
/// for `k = 0..4` in a single pass over `col_v` to cut memory traffic 4x and saturate AVX2 FMAs.
#[inline]
fn acf_dot_4lags(col_u: &[f64], col_v: &[f64], lag: usize) -> [f64; 4] {
    let nx = col_u.len();
    let Some(m3) = nx.checked_sub(lag + 3) else {
        return [0.0; 4];
    };
    let u0 = &col_u[lag..lag + m3];
    let u1 = &col_u[lag + 1..lag + 1 + m3];
    let u2 = &col_u[lag + 2..lag + 2 + m3];
    let u3 = &col_u[lag + 3..lag + 3 + m3];
    let bv = &col_v[..m3];

    let mut a0 = [0.0f64; 4];
    let mut a1 = [0.0f64; 4];
    let mut a2 = [0.0f64; 4];
    let mut a3 = [0.0f64; 4];

    let n4 = m3 & !3;
    let mut i = 0usize;
    while i < n4 {
        let b0 = bv[i];
        let b1 = bv[i + 1];
        let b2 = bv[i + 2];
        let b3 = bv[i + 3];

        a0[0] += u0[i] * b0;
        a0[1] += u0[i + 1] * b1;
        a0[2] += u0[i + 2] * b2;
        a0[3] += u0[i + 3] * b3;

        a1[0] += u1[i] * b0;
        a1[1] += u1[i + 1] * b1;
        a1[2] += u1[i + 2] * b2;
        a1[3] += u1[i + 3] * b3;

        a2[0] += u2[i] * b0;
        a2[1] += u2[i + 1] * b1;
        a2[2] += u2[i + 2] * b2;
        a2[3] += u2[i + 3] * b3;

        a3[0] += u3[i] * b0;
        a3[1] += u3[i + 1] * b1;
        a3[2] += u3[i + 2] * b2;
        a3[3] += u3[i + 3] * b3;

        i += 4;
    }

    let mut s0 = (a0[0] + a0[1]) + (a0[2] + a0[3]);
    let mut s1 = (a1[0] + a1[1]) + (a1[2] + a1[3]);
    let mut s2 = (a2[0] + a2[1]) + (a2[2] + a2[3]);
    let mut s3 = (a3[0] + a3[1]) + (a3[2] + a3[3]);
    while i < m3 {
        let b = bv[i];
        s0 += u0[i] * b;
        s1 += u1[i] * b;
        s2 += u2[i] * b;
        s3 += u3[i] * b;
        i += 1;
    }
    // Tail elements where lag+0, lag+1, lag+2 still overlap col_v.
    for i in m3..(nx - lag) {
        s0 += col_u[i + lag] * col_v[i];
    }
    for i in m3..(nx - (lag + 1)) {
        s1 += col_u[i + lag + 1] * col_v[i];
    }
    for i in m3..(nx - (lag + 2)) {
        s2 += col_u[i + lag + 2] * col_v[i];
    }
    [s0, s1, s2, s3]
}

fn acf_compute(x: &[f64], nx: usize, ns: usize, nl: usize, cor: bool) -> Vec<f64> {
    let d1 = nl + 1;
    let d2 = ns * d1;
    let mut out = vec![0.0f64; d1 * ns * ns];
    let mut has_nan = vec![false; ns];
    for u in 0..ns {
        let col = &x[u * nx..(u + 1) * nx];
        has_nan[u] = col.iter().any(|v| v.is_nan());
    }

    let nx_f = nx as f64;
    for u in 0..ns {
        let col_u = &x[u * nx..(u + 1) * nx];
        for v in 0..ns {
            let col_v = &x[v * nx..(v + 1) * nx];
            let base = d1 * u + d2 * v;
            if !has_nan[u] && !has_nan[v] {
                if nx == 0 {
                    out[base..base + d1].fill(NA_REAL);
                } else {
                    let max_valid_lag = nl.min(nx - 1);
                    let mut lag = 0usize;
                    while lag + 3 <= max_valid_lag {
                        let sums = acf_dot_4lags(col_u, col_v, lag);
                        out[base + lag] = sums[0] / nx_f;
                        out[base + lag + 1] = sums[1] / nx_f;
                        out[base + lag + 2] = sums[2] / nx_f;
                        out[base + lag + 3] = sums[3] / nx_f;
                        lag += 4;
                    }
                    while lag <= max_valid_lag {
                        let m = nx - lag;
                        out[base + lag] = acf_dot_f64(&col_u[lag..lag + m], &col_v[..m]) / nx_f;
                        lag += 1;
                    }
                    for l in (max_valid_lag + 1)..=nl {
                        out[base + l] = NA_REAL;
                    }
                }
            } else {
                for lag in 0..=nl {
                    let m = nx.saturating_sub(lag);
                    if m == 0 {
                        out[base + lag] = NA_REAL;
                        continue;
                    }
                    let mut sum = 0.0;
                    let mut nu = 0usize;
                    let au = &col_u[lag..lag + m];
                    let bv = &col_v[..m];
                    for i in 0..m {
                        let a = au[i];
                        let b = bv[i];
                        if !a.is_nan() && !b.is_nan() {
                            nu += 1;
                            sum += a * b;
                        }
                    }
                    out[base + lag] = if nu > 0 { sum / (nu + lag) as f64 } else { NA_REAL };
                }
            }
        }
    }
    if cor {
        if nx == 1 {
            for u in 0..ns {
                out[d1 * u + d2 * u] = 1.0;
            }
        } else {
            let mut se = vec![0.0f64; ns];
            for u in 0..ns {
                se[u] = out[d1 * u + d2 * u].sqrt();
            }
            for u in 0..ns {
                for v in 0..ns {
                    let denom = se[u] * se[v];
                    let base = d1 * u + d2 * v;
                    for lag in 0..=nl {
                        let a = out[base + lag] / denom;
                        out[base + lag] = if a > 1.0 {
                            1.0
                        } else if a < -1.0 {
                            -1.0
                        } else {
                            a
                        };
                    }
                }
            }
        }
    }
    out
}

// R: stats/src/filter.c:acf
pub fn acf(cx: &mut Cx, s: Scope<'_>, sx: Root<'_>, lmax: Root<'_>, s_cor: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nx = nrows(cx, sx)?.max(0) as usize;
    let ns = ncols(cx, sx)?.max(0) as usize;
    let nl = as_int(cx, lmax)?.max(0) as usize;
    let cor = as_lgl(cx, s_cor) == 1;

    let x_owned = if sx.bind(cx).sexptype() != REALSXP || crate::util::try_real_slice(cx, sx).is_none() {
        Some(coerce_real_vec(cx, s, sx)?)
    } else {
        None
    };

    let out = {
        let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, sx).unwrap());
        acf_compute(x, nx, ns, nl, cor)
    };

    let ans = alloc_real_root(cx, s, &out)?;
    let dim = alloc_int_root(cx, s, &[(nl + 1) as i32, ns as i32, ns as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, ans, b"dim", dim)?;
    Ok(ans.bind(cx).sexp())
}

// R: stats/src/HoltWinters.c:HoltWinters
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn holt_winters_impl(
    x: &[f64],
    alpha: f64,
    beta: f64,
    gamma: f64,
    start_time: usize,
    seasonal: i32,
    period: usize,
    dotrend: i32,
    doseasonal: i32,
    a: f64,
    b: f64,
    s: &[f64],
    sse: &mut f64,
    level: &mut [f64],
    trend: &mut [f64],
    season: &mut [f64],
) {
    level[0] = a;
    if dotrend == 1 {
        trend[0] = b;
    }
    if doseasonal == 1 && period > 0 {
        season[..period].copy_from_slice(&s[..period]);
    }
    for i in (start_time - 1)..x.len() {
        let i0 = i + 2 - start_time;
        let s0 = i0 + period - 1;
        let mut xhat = level[i0 - 1] + if dotrend == 1 { trend[i0 - 1] } else { 0.0 };
        let stmp = if doseasonal == 1 {
            season[s0 - period]
        } else if seasonal != 1 {
            1.0
        } else {
            0.0
        };
        if seasonal == 1 {
            xhat += stmp;
        } else {
            xhat *= stmp;
        }
        let res = x[i] - xhat;
        *sse += res * res;

        if seasonal == 1 {
            level[i0] = alpha * (x[i] - stmp) + (1.0 - alpha) * (level[i0 - 1] + trend[i0 - 1]);
        } else {
            level[i0] = alpha * (x[i] / stmp) + (1.0 - alpha) * (level[i0 - 1] + trend[i0 - 1]);
        }

        if dotrend == 1 {
            trend[i0] = beta * (level[i0] - level[i0 - 1]) + (1.0 - beta) * trend[i0 - 1];
        }

        if doseasonal == 1 {
            if seasonal == 1 {
                season[s0] = gamma * (x[i] - level[i0]) + (1.0 - gamma) * stmp;
            } else {
                season[s0] = gamma * (x[i] / level[i0]) + (1.0 - gamma) * stmp;
            }
        }
    }
}

// R: stats/src/PPsum.c:pp_sum
#[cold]
pub fn pp_sum(cx: &mut Cx, s: Scope<'_>, su: Root<'_>, sl: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let u = coerce_real_vec(cx, s, su)?;
    let n = u.len();
    let l = as_int(cx, sl)?.max(0) as usize;
    let mut tmp1 = 0.0;
    for i in 1..=l {
        let mut tmp2 = 0.0;
        for j in i..n {
            tmp2 += u[j] * u[j - i];
        }
        tmp2 *= 1.0 - i as f64 / (l as f64 + 1.0);
        tmp1 += tmp2;
    }
    alloc_real_vec(cx, &[2.0 * tmp1 / n as f64])
}

// R: stats/src/PPsum.c:intgrt_vec
#[cold]
pub fn intgrt_vec(cx: &mut Cx, s: Scope<'_>, sx: Root<'_>, sxi: Root<'_>, slag: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let rx = coerce_real_vec(cx, s, sx)?;
    let rxi = coerce_real_vec(cx, s, sxi)?;
    let n = rx.len();
    let lag = as_int(cx, slag)?.max(0) as usize;
    let mut y = vec![0.0f64; n + lag];
    y[..lag].copy_from_slice(&rxi[..lag]);
    for i in lag..(lag + n) {
        y[i] = rx[i - lag] + y[i - lag];
    }
    alloc_real_vec(cx, &y)
}

// R: stats/src/burg.c:Burg
#[cold]
pub fn burg(cx: &mut Cx, s: Scope<'_>, sx: Root<'_>, order: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let x = coerce_real_vec(cx, s, sx)?;
    let n = x.len();
    let pmax = as_int(cx, order)?.max(0) as usize;

    let mut coefs = vec![0.0f64; pmax * pmax];
    let mut var1 = vec![0.0f64; pmax + 1];
    let mut var2 = vec![0.0f64; pmax + 1];
    let mut u = vec![0.0f64; n];
    let mut v = vec![0.0f64; n];
    let mut u0 = vec![0.0f64; n];

    let mut sum = 0.0;
    for t in 0..n {
        u[t] = x[n - 1 - t];
        v[t] = x[n - 1 - t];
        sum += x[t] * x[t];
    }
    var1[0] = sum / n as f64;
    var2[0] = sum / n as f64;

    for p in 1..=pmax {
        let mut s_num = 0.0;
        let mut d = 0.0;
        for t in p..n {
            s_num += v[t] * u[t - 1];
            d += v[t] * v[t] + u[t - 1] * u[t - 1];
        }
        let phii = 2.0 * s_num / d;
        coefs[pmax * (p - 1) + (p - 1)] = phii;
        if p > 1 {
            for j in 1..p {
                coefs[(p - 1) + pmax * (j - 1)] =
                    coefs[(p - 2) + pmax * (j - 1)] - phii * coefs[(p - 2) + pmax * (p - j - 1)];
            }
        }
        u0.copy_from_slice(&u);
        for t in p..n {
            u[t] = u0[t - 1] - phii * v[t];
            v[t] -= phii * u0[t - 1];
        }
        var1[p] = var1[p - 1] * (1.0 - phii * phii);
        let mut d2 = 0.0;
        for t in p..n {
            d2 += v[t] * v[t] + u[t] * u[t];
        }
        var2[p] = d2 / (2.0 * (n - p) as f64);
    }

    let r_coefs = alloc_real_root(cx, s, &coefs)?;
    let r_var1 = alloc_real_root(cx, s, &var1)?;
    let r_var2 = alloc_real_root(cx, s, &var2)?;
    let ans = alloc_list_root(cx, s, &[r_coefs, r_var1, r_var2], None)?;
    Ok(ans.bind(cx).sexp())
}

// R: stats/src/stl.c:stlest
#[allow(clippy::too_many_arguments)]
fn stlest(
    y: &[f64],
    n: usize,
    len: usize,
    ideg: i32,
    xs: f64,
    ys: &mut f64,
    nleft: usize,
    nright: usize,
    w: &mut [f64],
    use_rw: bool,
    rw: &[f64],
) -> bool {
    let range = (n - 1) as f64;
    let mut h = (xs - nleft as f64).max(nright as f64 - xs);
    if len > n {
        h += ((len - n) / 2) as f64;
    }
    let h9 = h * 0.999;
    let h1 = h * 0.001;
    let mut a = 0.0;
    for j in (nleft - 1)..nright {
        let r = ((j + 1) as f64 - xs).abs();
        if r <= h9 {
            if r <= h1 {
                w[j] = 1.0;
            } else {
                let t = r / h;
                let u = 1.0 - t * t * t;
                w[j] = u * u * u;
            }
            if use_rw {
                w[j] *= rw[j];
            }
            a += w[j];
        } else {
            w[j] = 0.0;
        }
    }
    if a <= 0.0 {
        return false;
    }
    for j in (nleft - 1)..nright {
        w[j] /= a;
    }
    if h > 0.0 && ideg > 0 {
        a = 0.0;
        for j in (nleft - 1)..nright {
            a += w[j] * (j + 1) as f64;
        }
        let mut b = xs - a;
        let mut c = 0.0;
        for j in (nleft - 1)..nright {
            let d = (j + 1) as f64 - a;
            c += w[j] * d * d;
        }
        if c.sqrt() > range * 0.001 {
            b /= c;
            for j in (nleft - 1)..nright {
                w[j] *= b * ((j + 1) as f64 - a) + 1.0;
            }
        }
    }
    let mut sum = 0.0;
    for j in (nleft - 1)..nright {
        sum += w[j] * y[j];
    }
    *ys = sum;
    true
}

// R: stats/src/stl.c:stless
#[allow(clippy::too_many_arguments)]
fn stless(
    y: &[f64],
    n: usize,
    len: usize,
    ideg: i32,
    njump: usize,
    use_rw: bool,
    rw: &[f64],
    ys: &mut [f64],
    res: &mut [f64],
) {
    if n < 2 {
        ys[0] = y[0];
        return;
    }
    let newnj = njump.min(n - 1).max(1);
    let mut nleft = 1usize;
    let mut nright = len.min(n);

    if len >= n {
        nleft = 1;
        nright = n;
        let mut i = 0;
        while i < n {
            if !stlest(y, n, len, ideg, (i + 1) as f64, &mut ys[i], nleft, nright, res, use_rw, rw) {
                ys[i] = y[i];
            }
            i += newnj;
        }
    } else {
        let nsh = len.div_ceil(2);
        if newnj == 1 {
            nleft = 1;
            nright = len;
            for i in 0..n {
                if i + 1 > nsh && nright != n {
                    nleft += 1;
                    nright += 1;
                }
                if !stlest(y, n, len, ideg, (i + 1) as f64, &mut ys[i], nleft, nright, res, use_rw, rw) {
                    ys[i] = y[i];
                }
            }
        } else {
            let mut i = 0;
            while i < n {
                if i + 1 < nsh {
                    nleft = 1;
                    nright = len;
                } else if i >= n - nsh {
                    nleft = n - len + 1;
                    nright = n;
                } else {
                    nleft = i + 2 - nsh;
                    nright = len + i + 1 - nsh;
                }
                if !stlest(y, n, len, ideg, (i + 1) as f64, &mut ys[i], nleft, nright, res, use_rw, rw) {
                    ys[i] = y[i];
                }
                i += newnj;
            }
        }
    }

    if newnj != 1 {
        let mut i = 0;
        while i + newnj < n {
            let delta = (ys[i + newnj] - ys[i]) / newnj as f64;
            for j in (i + 1)..(i + newnj) {
                ys[j] = ys[i] + delta * (j - i) as f64;
            }
            i += newnj;
        }
        let k = (n - 1) / newnj * newnj;
        if k != n - 1 {
            if !stlest(y, n, len, ideg, n as f64, &mut ys[n - 1], nleft, nright, res, use_rw, rw) {
                ys[n - 1] = y[n - 1];
            }
            let delta = (ys[n - 1] - ys[k]) / (n - 1 - k) as f64;
            for j in (k + 1)..(n - 1) {
                ys[j] = ys[k] + delta * (j - k) as f64;
            }
        }
    }
}

// R: stats/src/stl.c:stlma
fn stlma(x: &[f64], n: usize, len: usize, ave: &mut [f64]) {
    let flen = len as f64;
    let mut v = 0.0;
    for &xi in &x[..len] {
        v += xi;
    }
    ave[0] = v / flen;
    let newn = n - len + 1;
    if newn > 1 {
        for j in 1..newn {
            v += x[len + j - 1] - x[j - 1];
            ave[j] = v / flen;
        }
    }
}

// R: stats/src/stl.c:stlfts
fn stlfts(x: &[f64], n: usize, np: usize, trend: &mut [f64], work: &mut [f64]) {
    stlma(x, n, np, trend);
    stlma(trend, n - np + 1, np, work);
    stlma(work, n - (np << 1) + 2, 3, trend);
}

// R: stats/src/stl.c:stlss
#[allow(clippy::too_many_arguments)]
fn stlss(
    y: &[f64],
    n: usize,
    np: usize,
    ns: usize,
    isdeg: i32,
    nsjump: usize,
    use_rw: bool,
    rw: &[f64],
    season: &mut [f64],
    work1: &mut [f64],
    work2: &mut [f64],
    work3: &mut [f64],
    work4: &mut [f64],
) {
    for j in 0..np {
        let k = (n - (j + 1)) / np + 1;
        for i in 0..k {
            work1[i] = y[i * np + j];
        }
        if use_rw {
            for i in 0..k {
                work3[i] = rw[i * np + j];
            }
        }
        stless(work1, k, ns, isdeg, nsjump, use_rw, work3, &mut work2[1..], work4);
        let nright = ns.min(k);
        if !stlest(work1, k, ns, isdeg, 0.0, &mut work2[0], 1, nright, work4, use_rw, work3) {
            work2[0] = work2[1];
        }
        let nleft = 1usize.max((k + 1).saturating_sub(ns));
        if !stlest(work1, k, ns, isdeg, (k + 1) as f64, &mut work2[k + 1], nleft, k, work4, use_rw, work3) {
            work2[k + 1] = work2[k];
        }
        for m in 0..(k + 2) {
            season[m * np + j] = work2[m];
        }
    }
}

// R: stats/src/stl.c:psort (1-based indexing preserved verbatim so even
// descending `ind` arrays like `[n/2+1, n-n/2]` match GNU R's exact pivots)
fn stl_psort(a: &mut [f64], n: usize, ind: &[usize]) {
    let ni = ind.len();
    if n < 2 || ni == 0 {
        return;
    }
    let mut il = [0usize; 16];
    let mut iu = [0usize; 16];
    let mut indl = [0usize; 16];
    let mut indu = [0usize; 16];

    let mut jl = 1usize;
    let mut ju = ni;
    let mut i = 1usize;
    let mut j = n;
    let mut m = 0isize;
    indl[0] = 1;
    indu[0] = ni;

    'outer: loop {
        let mut enter_l10 = i < j;
        loop {
            if !enter_l10 {
                m -= 1;
                if m < 0 {
                    return;
                }
                let mu = m as usize;
                i = il[mu];
                j = iu[mu];
                jl = indl[mu];
                ju = indu[mu];
                if jl > ju {
                    continue;
                }
                if j <= i + 10 {
                    // L174
                    if i != 1 {
                        i -= 1;
                        loop {
                            i += 1;
                            if i == j {
                                break;
                            }
                            let t = a[i]; // a[i + 1] in 1-based
                            if a[i - 1] > t {
                                let mut k = i;
                                loop {
                                    a[k] = a[k - 1];
                                    k -= 1;
                                    if t >= a[k - 1] {
                                        break;
                                    }
                                }
                                a[k] = t;
                            }
                        }
                        continue;
                    }
                    continue 'outer;
                }
            }
            // L10: partition
            enter_l10 = false;
            loop {
                let mut k = i;
                let mut l = j;
                let ij = (i + j) / 2;
                let mut t = a[ij - 1];
                if a[i - 1] > t {
                    a[ij - 1] = a[i - 1];
                    a[i - 1] = t;
                    t = a[ij - 1];
                }
                if a[j - 1] < t {
                    a[ij - 1] = a[j - 1];
                    a[j - 1] = t;
                    t = a[ij - 1];
                    if a[i - 1] > t {
                        a[ij - 1] = a[i - 1];
                        a[i - 1] = t;
                        t = a[ij - 1];
                    }
                }
                loop {
                    l -= 1;
                    if a[l - 1] <= t {
                        let tt = a[l - 1];
                        loop {
                            k += 1;
                            if a[k - 1] >= t {
                                break;
                            }
                        }
                        if k > l {
                            break;
                        }
                        a[l - 1] = a[k - 1];
                        a[k - 1] = tt;
                    }
                }
                let p1 = m as usize;
                indl[p1] = jl;
                indu[p1] = ju;
                m += 1;
                if l - i <= j - k {
                    il[p1] = k;
                    iu[p1] = j;
                    j = l;
                    let mut pop = false;
                    loop {
                        if jl > ju {
                            pop = true;
                            break;
                        }
                        if ind[ju - 1] > j {
                            ju -= 1;
                        } else {
                            indl[p1] = ju + 1;
                            break;
                        }
                    }
                    if pop {
                        break;
                    }
                } else {
                    il[p1] = i;
                    iu[p1] = l;
                    i = k;
                    let mut pop = false;
                    loop {
                        if jl > ju {
                            pop = true;
                            break;
                        }
                        if ind[jl - 1] < i {
                            jl += 1;
                        } else {
                            indu[p1] = jl - 1;
                            break;
                        }
                    }
                    if pop {
                        break;
                    }
                }
                if j <= i + 10 {
                    // L174
                    if i != 1 {
                        i -= 1;
                        loop {
                            i += 1;
                            if i == j {
                                break;
                            }
                            let t = a[i];
                            if a[i - 1] > t {
                                let mut k = i;
                                loop {
                                    a[k] = a[k - 1];
                                    k -= 1;
                                    if t >= a[k - 1] {
                                        break;
                                    }
                                }
                                a[k] = t;
                            }
                        }
                        break;
                    }
                    continue 'outer;
                }
            }
        }
    }
}

// R: stats/src/stl.c:stlrwt
fn stlrwt(y: &[f64], n: usize, fit: &[f64], rw: &mut [f64]) {
    for i in 0..n {
        rw[i] = (y[i] - fit[i]).abs();
    }
    let mid0 = n / 2 + 1; // 1-based, matching stl.c:373
    let mid1 = n - mid0 + 1;
    let mid = [mid0, mid1];
    if rw[..n].iter().all(|v| v.is_finite()) {
        stl_psort(rw, n, &mid);
    } else {
        rw[..n].sort_unstable_by(f64::total_cmp);
    }
    let cmad = (rw[mid0 - 1] + rw[mid1 - 1]) * 3.0;
    let c9 = cmad * 0.999;
    let c1 = cmad * 0.001;
    for i in 0..n {
        let r = (y[i] - fit[i]).abs();
        if r <= c1 {
            rw[i] = 1.0;
        } else if r <= c9 {
            let d2 = r / cmad;
            let u = 1.0 - d2 * d2;
            rw[i] = u * u;
        } else {
            rw[i] = 0.0;
        }
    }
}

// R: stats/src/stl.c:stl_
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn stl_impl(
    y: &[f64],
    np: i32,
    ns: i32,
    nt: i32,
    nl: i32,
    isdeg: i32,
    itdeg: i32,
    ildeg: i32,
    nsjump: i32,
    ntjump: i32,
    nljump: i32,
    ni: i32,
    no: i32,
    rw: &mut [f64],
    season: &mut [f64],
    trend: &mut [f64],
) {
    let n = y.len();
    for t in &mut trend[..n] {
        *t = 0.0;
    }
    let mut newns = ns.max(3) as usize;
    let mut newnt = nt.max(3) as usize;
    let mut newnl = nl.max(3) as usize;
    if newns.is_multiple_of(2) {
        newns += 1;
    }
    if newnt.is_multiple_of(2) {
        newnt += 1;
    }
    if newnl.is_multiple_of(2) {
        newnl += 1;
    }
    let nperiod = np.max(2) as usize;
    let n2p = n + 2 * nperiod;

    let mut work1 = vec![0.0f64; n2p];
    let mut work2 = vec![0.0f64; n2p];
    let mut work3 = vec![0.0f64; n2p];
    let mut work4 = vec![0.0f64; n2p];
    let mut work5 = vec![0.0f64; n2p];

    let mut use_rw = false;
    let mut k = 0i32;
    loop {
        for _ in 0..ni {
            for i in 0..n {
                work1[i] = y[i] - trend[i];
            }
            stlss(
                &work1,
                n,
                nperiod,
                newns,
                isdeg,
                nsjump.max(1) as usize,
                use_rw,
                rw,
                &mut work2,
                &mut work3,
                &mut work4,
                &mut work5,
                season,
            );
            stlfts(&work2, n2p, nperiod, &mut work3, &mut work1);
            stless(&work3, n, newnl, ildeg, nljump.max(1) as usize, false, &work4, &mut work1, &mut work5);
            for i in 0..n {
                season[i] = work2[nperiod + i] - work1[i];
            }
            for i in 0..n {
                work1[i] = y[i] - season[i];
            }
            stless(&work1, n, newnt, itdeg, ntjump.max(1) as usize, use_rw, rw, trend, &mut work3);
        }
        k += 1;
        if k > no {
            break;
        }
        for i in 0..n {
            work1[i] = trend[i] + season[i];
        }
        stlrwt(y, n, &work1, rw);
        use_rw = true;
    }
    if no <= 0 {
        for r in &mut rw[..n] {
            *r = 1.0;
        }
    }
}

/// Row-major matrix matching `mAR.c`'s `Array` (`MATRIX(a)[i][j] == data[i * ncol + j]`).
#[derive(Clone)]
struct Mat {
    nrow: usize,
    ncol: usize,
    data: Vec<f64>,
}

impl Mat {
    fn zeros(nrow: usize, ncol: usize) -> Self {
        Self { nrow, ncol, data: vec![0.0; nrow * ncol] }
    }

    fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m.data[i * n + i] = 1.0;
        }
        m
    }

    #[inline]
    fn get(&self, i: usize, j: usize) -> f64 {
        self.data[i * self.ncol + j]
    }

    #[inline]
    fn set(&mut self, i: usize, j: usize, v: f64) {
        self.data[i * self.ncol + j] = v;
    }

    fn transpose(&self) -> Self {
        let mut out = Self::zeros(self.ncol, self.nrow);
        for i in 0..self.nrow {
            for j in 0..self.ncol {
                out.set(j, i, self.get(i, j));
            }
        }
        out
    }

    fn prod(m1: &Self, m2: &Self, trans1: bool, trans2: bool) -> Self {
        let nrow = if trans1 { m1.ncol } else { m1.nrow };
        let k_dim = if trans1 { m1.nrow } else { m1.ncol };
        let ncol = if trans2 { m2.nrow } else { m2.ncol };
        let mut out = Self::zeros(nrow, ncol);
        for i in 0..nrow {
            for j in 0..ncol {
                let mut sum = 0.0;
                for k in 0..k_dim {
                    let a = if trans1 { m1.get(k, i) } else { m1.get(i, k) };
                    let b = if trans2 { m2.get(j, k) } else { m2.get(k, j) };
                    sum += a * b;
                }
                out.set(i, j, sum);
            }
        }
        out
    }

    fn add(&self, other: &Self) -> Self {
        let data = self.data.iter().zip(&other.data).map(|(a, b)| a + b).collect();
        Self { nrow: self.nrow, ncol: self.ncol, data }
    }

    fn sub(&self, other: &Self) -> Self {
        let data = self.data.iter().zip(&other.data).map(|(a, b)| a - b).collect();
        Self { nrow: self.nrow, ncol: self.ncol, data }
    }

    fn div_scalar(&self, s: f64) -> Self {
        let data = self.data.iter().map(|a| a / s).collect();
        Self { nrow: self.nrow, ncol: self.ncol, data }
    }
}

// R: stats/src/mAR.c:qr_solve
fn qr_solve(cx: &mut Cx, x: &Mat, y: &Mat) -> RResult<Mat> {
    let n = x.nrow;
    let p = x.ncol;
    let ny = y.ncol;
    let mut xt = x.transpose(); // column-major n x p
    let mut qraux = vec![0.0f64; p];
    let mut pivot: Vec<i32> = (1..=p as i32).collect();
    let mut work = vec![0.0f64; 2 * p];
    let rank = dqrdc2(&mut xt.data, n, n, p, 1.0e-7, &mut qraux, &mut pivot, &mut work);
    if rank != p {
        return Err(cx.error("Singular matrix in qr_solve"));
    }
    let mut yt = y.transpose(); // column-major n x ny
    let mut coeft = vec![0.0f64; p * ny];
    dqrutl(Util::Coef, &mut xt.data, n, rank, &qraux, &mut yt.data, ny, &mut coeft);
    let coeft_mat = Mat { nrow: ny, ncol: p, data: coeft };
    Ok(coeft_mat.transpose())
}

// R: stats/src/mAR.c:ldet
fn ldet(cx: &mut Cx, x: &Mat) -> RResult<f64> {
    let n = x.nrow;
    let mut xtmp = x.data.clone();
    let mut qraux = vec![0.0f64; n];
    let mut pivot: Vec<i32> = (1..=n as i32).collect();
    let mut work = vec![0.0f64; 2 * n];
    let rank = dqrdc2(&mut xtmp, n, n, n, 1.0e-7, &mut qraux, &mut pivot, &mut work);
    if rank != n {
        return Err(cx.error("Singular matrix in ldet"));
    }
    let mut ll = 0.0;
    for i in 0..rank {
        ll += xtmp[i * n + i].abs().ln();
    }
    Ok(ll)
}

// R: stats/src/mAR.c:burg2
fn burg2(cx: &mut Cx, ss_ff: &Mat, ss_bb: &Mat, ss_fb: &Mat, e_mat: &Mat) -> RResult<(Mat, Mat)> {
    const BURG_MAX_ITER: usize = 20;
    const BURG_TOL: f64 = 1.0e-8;

    let nser = ss_ff.nrow;
    let ss_bf = ss_fb.transpose();
    let e = qr_solve(cx, e_mat, &ss_bf)?;
    let f = qr_solve(cx, e_mat, ss_fb)?;
    let tmp_g = qr_solve(cx, e_mat, ss_bb)?.transpose();
    let g = qr_solve(cx, e_mat, &tmp_g)?;
    let tmp_h = qr_solve(cx, e_mat, ss_ff)?.transpose();
    let h = qr_solve(cx, e_mat, &tmp_h)?;

    let mut theta = Mat::zeros(nser, nser);
    let mut theta_vec = Mat::zeros(nser * nser, 1);
    let mut ka = Mat::zeros(nser, nser);
    let mut kb = Mat::zeros(nser, nser);
    let mut d1_vec = Mat::zeros(nser * nser, 1);
    let mut d2_mat = Mat::zeros(nser * nser, nser * nser);

    let mut converged = false;
    for _ in 0..BURG_MAX_ITER {
        ka = qr_solve(cx, e_mat, &theta.transpose())?.transpose();
        kb = qr_solve(cx, e_mat, &theta)?.transpose();

        let mut s = ss_ff.clone();
        let tmp1 = Mat::prod(&ka, &ss_bf, false, false);
        s = s.sub(&tmp1).sub(&tmp1.transpose());
        let tmp2 = Mat::prod(ss_bb, &ka, false, true);
        s = s.add(&Mat::prod(&ka, &tmp2, false, false));

        s = s.add(ss_bb);
        let tmp3 = Mat::prod(&kb, ss_fb, false, false);
        s = s.sub(&tmp3).sub(&tmp3.transpose());
        let tmp4 = Mat::prod(ss_ff, &kb, false, true);
        s = s.add(&Mat::prod(&kb, &tmp4, false, false));

        let d1 = Mat::prod(&s, &f, false, false).add(&Mat::prod(&e, &s, true, false));
        let sg = Mat::prod(&s, &g, false, false);
        let sh = Mat::prod(&s, &h, false, false);

        for i in 0..nser {
            for j in 0..nser {
                d1_vec.set(nser * i + j, 0, d1.get(i, j));
                for k in 0..nser {
                    for l in 0..nser {
                        let v = (if i == k { sg.get(j, l) } else { 0.0 }) + (if j == l { sh.get(i, k) } else { 0.0 });
                        d2_mat.set(nser * i + j, nser * k + l, v);
                    }
                }
            }
        }

        let theta_old = theta_vec.clone();
        theta_vec = qr_solve(cx, &d2_mat, &d1_vec)?;
        theta.data.copy_from_slice(&theta_vec.data);

        let theta_diff = theta_old.sub(&theta_vec);
        let tmp_d = Mat::prod(&d2_mat, &theta_diff, false, false);
        let obj = Mat::prod(&theta_diff, &tmp_d, true, false);
        if obj.data[0] < BURG_TOL {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(cx.error("Burg's algorithm failed to find partial correlation"));
    }
    Ok((ka, kb))
}

// R: stats/src/mAR.c:multi_burg
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn multi_burg_impl(
    cx: &mut Cx,
    n: usize,
    x: &mut [f64],
    omax: usize,
    nser: usize,
    coef: &mut [f64],
    pacf: &mut [f64],
    var: &mut [f64],
    aic: &mut [f64],
    porder: &mut i32,
    useaic: i32,
    vmethod: i32,
) -> RResult<()> {
    let mut a_arr: Vec<Vec<Mat>> = (0..=omax).map(|_| (0..=omax).map(|_| Mat::zeros(nser, nser)).collect()).collect();
    let mut b_arr: Vec<Vec<Mat>> = (0..=omax).map(|_| (0..=omax).map(|_| Mat::zeros(nser, nser)).collect()).collect();
    let mut p_arr: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();
    let mut v_arr: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();

    let xarr = Mat { nrow: nser, ncol: n, data: x[..nser * n].to_vec() };
    let mut resid_f = xarr.clone();
    let mut resid_b = xarr.clone();
    let id = Mat::identity(nser);

    a_arr[0][0] = id.clone();
    b_arr[0][0] = id.clone();

    let mut e = Mat::prod(&resid_f, &resid_f, false, true).div_scalar(n as f64);
    v_arr[0] = e.clone();

    for m in 0..omax {
        for i in 0..nser {
            for j in ((m + 1)..n).rev() {
                let prev = resid_b.get(i, j - 1);
                resid_b.set(i, j, prev);
            }
            resid_f.set(i, m, 0.0);
            resid_b.set(i, m, 0.0);
        }
        let ss_ff = Mat::prod(&resid_f, &resid_f, false, true);
        let ss_bb = Mat::prod(&resid_b, &resid_b, false, true);
        let ss_fb = Mat::prod(&resid_f, &resid_b, false, true);

        let (ka, kb) = burg2(cx, &ss_ff, &ss_bb, &ss_fb, &e)?;

        for i in 0..=(m + 1) {
            let tmp_a = Mat::prod(&ka, &b_arr[m][m + 1 - i], false, false);
            a_arr[m + 1][i] = a_arr[m][i].sub(&tmp_a);
            let tmp_b = Mat::prod(&kb, &a_arr[m][m + 1 - i], false, false);
            b_arr[m + 1][i] = b_arr[m][i].sub(&tmp_b);
        }

        let resid_f_tmp = Mat::prod(&ka, &resid_b, false, false);
        let resid_b_tmp = Mat::prod(&kb, &resid_f, false, false);
        resid_f = resid_f.sub(&resid_f_tmp);
        resid_b = resid_b.sub(&resid_b_tmp);

        if vmethod == 1 {
            let tmp = id.sub(&Mat::prod(&ka, &kb, false, false));
            e = Mat::prod(&tmp, &e, false, false);
        } else if vmethod == 2 {
            let e1 = Mat::prod(&resid_f, &resid_f, false, true);
            let e2 = Mat::prod(&resid_b, &resid_b, false, true);
            e = e1.add(&e2).div_scalar(2.0 * (n - m - 1) as f64);
        } else {
            return Err(cx.error("Invalid vmethod"));
        }

        v_arr[m + 1] = e.clone();
        p_arr[m + 1] = ka;
    }

    let blk = nser * nser;
    for i in 0..=omax {
        pacf[i * blk..(i + 1) * blk].copy_from_slice(&p_arr[i].data);
        var[i * blk..(i + 1) * blk].copy_from_slice(&v_arr[i].data);
        aic[i] = n as f64 * ldet(cx, &v_arr[i])? + 2.0 * (i * blk) as f64;
    }

    let order = if useaic != 0 {
        let mut best = 0usize;
        let mut aicmin = aic[0];
        for i in 1..=omax {
            if aic[i] < aicmin {
                aicmin = aic[i];
                best = i;
            }
        }
        best
    } else {
        omax
    };
    *porder = order as i32;

    for i in 0..=omax {
        coef[i * blk..(i + 1) * blk].copy_from_slice(&a_arr[order][i].data);
    }

    if useaic != 0 {
        resid_f = Mat::zeros(nser, n);
        let mut resid_f_tmp = Mat::zeros(nser, n);
        for m in 0..=order {
            for i in 0..nser {
                for j in 0..(n - order) {
                    resid_f_tmp.set(i, j + order, xarr.get(i, j + order - m));
                }
            }
            resid_f_tmp = Mat::prod(&a_arr[order][m], &resid_f_tmp, false, false);
            resid_f = resid_f.add(&resid_f_tmp);
        }
    }
    x[..nser * n].copy_from_slice(&resid_f.data);
    Ok(())
}

// R: stats/src/mAR.c:whittle2
#[allow(clippy::too_many_arguments)]
fn whittle2(
    cx: &mut Cx,
    acf: &[Mat],
    a_old: &[Mat],
    b_old: &[Mat],
    lag: usize,
    forward: bool,
    a_new: &mut [Mat],
) -> RResult<(Mat, Mat)> {
    let nser = acf[0].nrow;
    let mut beta = Mat::zeros(nser, nser);
    let mut e = Mat::zeros(nser, nser);
    a_new[0] = Mat::identity(nser);

    for i in 0..lag {
        let t1 = Mat::prod(&acf[lag - i], &a_old[i], forward, true);
        beta = beta.add(&t1);
        let t2 = Mat::prod(&acf[i], &b_old[i], forward, true);
        e = e.add(&t2);
    }
    let k = qr_solve(cx, &e, &beta)?.transpose();
    for i in 1..=lag {
        let tmp = Mat::prod(&k, &b_old[lag - i], false, false);
        a_new[i] = a_old[i].sub(&tmp);
    }
    Ok((k, e))
}

// R: stats/src/mAR.c:multi_yw
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn multi_yw_impl(
    cx: &mut Cx,
    acf_slice: &[f64],
    n: usize,
    omax: usize,
    nser: usize,
    coef: &mut [f64],
    pacf: &mut [f64],
    var: &mut [f64],
    aic: &mut [f64],
    porder: &mut i32,
    useaic: i32,
) -> RResult<()> {
    let blk = nser * nser;
    let acf_arr: Vec<Mat> =
        (0..=omax).map(|i| Mat { nrow: nser, ncol: nser, data: acf_slice[i * blk..(i + 1) * blk].to_vec() }).collect();
    let mut p_fwd: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();
    let mut p_back: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();
    let mut v_fwd: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();
    let mut v_back: Vec<Mat> = (0..=omax).map(|_| Mat::zeros(nser, nser)).collect();

    let mut a_arr: Vec<Vec<Mat>> = (0..=omax).map(|_| (0..=omax).map(|_| Mat::zeros(nser, nser)).collect()).collect();
    let mut b_arr: Vec<Vec<Mat>> = (0..=omax).map(|_| (0..=omax).map(|_| Mat::zeros(nser, nser)).collect()).collect();

    let id = Mat::identity(nser);
    a_arr[0][0] = id.clone();
    b_arr[0][0] = id.clone();
    p_fwd[0] = id.clone();
    p_back[0] = id.clone();

    let mut ea = Mat::zeros(nser, nser);
    let mut ka = Mat::zeros(nser, nser);
    let mut kb = Mat::zeros(nser, nser);

    for lag in 1..=omax {
        let a_prev = a_arr[lag - 1].clone();
        let b_prev = b_arr[lag - 1].clone();
        let (ka_new, eb_new) = whittle2(cx, &acf_arr, &a_prev, &b_prev, lag, true, &mut a_arr[lag])?;
        let (kb_new, ea_new) = whittle2(cx, &acf_arr, &b_prev, &a_prev, lag, false, &mut b_arr[lag])?;
        ka = ka_new;
        kb = kb_new;
        ea = ea_new;
        v_fwd[lag - 1] = ea.clone();
        v_back[lag - 1] = eb_new;
        p_fwd[lag] = ka.clone();
        p_back[lag] = kb.clone();
    }
    let tmp = id.sub(&Mat::prod(&kb, &ka, true, true));
    v_fwd[omax] = Mat::prod(&ea, &tmp, false, false);

    for m in 0..=omax {
        pacf[m * blk..(m + 1) * blk].copy_from_slice(&p_fwd[m].data);
        var[m * blk..(m + 1) * blk].copy_from_slice(&v_fwd[m].data);
        aic[m] = n as f64 * ldet(cx, &v_fwd[m])? + 2.0 * (m * blk) as f64;
    }

    let order = if useaic != 0 {
        let mut best = 0usize;
        let mut aicmin = aic[0];
        for m in 0..=omax {
            if aic[m] < aicmin {
                aicmin = aic[m];
                best = m;
            }
        }
        best
    } else {
        omax
    };
    *porder = order as i32;

    for i in 0..=omax {
        coef[i * blk..(i + 1) * blk].copy_from_slice(&a_arr[order][i].data);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acf_ref(x: &[f64], nx: usize, ns: usize, nl: usize, cor: bool) -> Vec<f64> {
        let d1 = nl + 1;
        let d2 = ns * d1;
        let mut out = vec![0.0f64; d1 * ns * ns];
        for u in 0..ns {
            for v in 0..ns {
                for lag in 0..=nl {
                    let mut sum = 0.0;
                    let mut nu = 0usize;
                    for i in 0..nx.saturating_sub(lag) {
                        let a = x[i + lag + nx * u];
                        let b = x[i + nx * v];
                        if !a.is_nan() && !b.is_nan() {
                            nu += 1;
                            sum += a * b;
                        }
                    }
                    out[lag + d1 * u + d2 * v] = if nu > 0 { sum / (nu + lag) as f64 } else { NA_REAL };
                }
            }
        }
        if cor {
            if nx == 1 {
                for u in 0..ns {
                    out[d1 * u + d2 * u] = 1.0;
                }
            } else {
                let mut se = vec![0.0f64; ns];
                for u in 0..ns {
                    se[u] = out[d1 * u + d2 * u].sqrt();
                }
                for u in 0..ns {
                    for v in 0..ns {
                        let denom = se[u] * se[v];
                        for lag in 0..=nl {
                            let a = out[lag + d1 * u + d2 * v] / denom;
                            out[lag + d1 * u + d2 * v] = if a > 1.0 {
                                1.0
                            } else if a < -1.0 {
                                -1.0
                            } else {
                                a
                            };
                        }
                    }
                }
            }
        }
        out
    }

    #[test]
    fn acf_na_lag_exceeds_nx_does_not_panic() {
        let cases: &[(&[f64], usize, usize, usize)] = &[
            (&[1.0, NA_REAL, 3.0, 4.0, 5.0], 5, 1, 10),
            (&[1.0, 2.0, 3.0, 4.0, 5.0], 5, 1, 10),
            (&[1.0, 2.0, 3.0], 3, 1, 10),
            (&[NA_REAL], 1, 1, 5),
            (&[], 0, 1, 5),
            (&[1.0, NA_REAL, 3.0, 4.0, 5.0, 6.0], 3, 2, 8),
        ];
        for &(x, nx, ns, nl) in cases {
            for cor in [false, true] {
                let got = acf_compute(x, nx, ns, nl, cor);
                let exp = acf_ref(x, nx, ns, nl, cor);
                assert_eq!(got.len(), exp.len());
                for (i, (&g, &e)) in got.iter().zip(exp.iter()).enumerate() {
                    if e.is_nan() {
                        assert!(g.is_nan(), "expected NaN at idx {i} for nx={nx}, nl={nl}, cor={cor}, got {g}");
                    } else {
                        assert!(
                            (g - e).abs() <= 1e-12,
                            "mismatch at idx {i} for nx={nx}, nl={nl}, cor={cor}: {g} vs {e}"
                        );
                    }
                }
            }
        }
    }
}
