//! Pure-Rust port of GNU R 4.6.2's `stats/src/lowess.c`, `stats/src/ksmooth.c`,
//! `stats/src/line.c`, and `stats/src/smooth.c`:
//! `lowess`, `ksmooth`, `tukeyline`, `Rsm`.

use super::common::*;
use robigo_heap::{NA_INTEGER, NA_REAL};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

#[inline]
fn fsquare(x: f64) -> f64 {
    x * x
}

#[inline]
fn fcube(x: f64) -> f64 {
    x * x * x
}

#[cold]
fn r_psort(arr: &mut [f64], k: usize) {
    // Partial sort so arr[k] has the k-th order statistic (matching R's rPsort for finite doubles).
    if k < arr.len() {
        arr.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    }
}

#[cold]
fn r_rsort(arr: &mut [f64]) {
    arr.sort_by(|a, b| a.total_cmp(b));
}

// =========================================================================
// lowess.c
// =========================================================================

#[cold]
#[allow(clippy::too_many_arguments)]
fn lowest(
    x: &[f64],
    y: &[f64],
    xs: f64,
    nleft: usize,
    nright: usize,
    w: &mut [f64],
    userw: bool,
    rw: &[f64],
) -> Option<f64> {
    let n = x.len();
    let range = x[n - 1] - x[0];
    let h = (xs - x[nleft]).max(x[nright] - xs);
    let h9 = 0.999 * h;
    let h1 = 0.001 * h;

    let mut a = 0.0;
    let mut j = nleft;
    while j < n {
        w[j] = 0.0;
        let r = (x[j] - xs).abs();
        if r <= h9 {
            w[j] = if r <= h1 { 1.0 } else { fcube(1.0 - fcube(r / h)) };
            if userw {
                w[j] *= rw[j];
            }
            a += w[j];
        } else if x[j] > xs {
            break;
        }
        j += 1;
    }

    let nrt = j; // exclusive upper bound (1-based nrt = j - 1)
    if a <= 0.0 {
        return None;
    }
    for wj in &mut w[nleft..nrt] {
        *wj /= a;
    }
    if h > 0.0 {
        a = 0.0;
        for k in nleft..nrt {
            a += w[k] * x[k];
        }
        let mut b = xs - a;
        let mut c = 0.0;
        for k in nleft..nrt {
            c += w[k] * fsquare(x[k] - a);
        }
        if c.sqrt() > 0.001 * range {
            b /= c;
            for k in nleft..nrt {
                w[k] *= b * (x[k] - a) + 1.0;
            }
        }
    }
    let mut ys = 0.0;
    for k in nleft..nrt {
        ys += w[k] * y[k];
    }
    Some(ys)
}

#[cold]
fn clowess(x: &[f64], y: &[f64], f: f64, nsteps: i32, delta: f64, ys: &mut [f64]) {
    let n = x.len();
    if n < 2 {
        if n == 1 {
            ys[0] = y[0];
        }
        return;
    }
    let ns = ((f * n as f64 + 1e-7) as usize).min(n).max(2);
    let mut rw = vec![0.0f64; n];
    let mut res = vec![0.0f64; n];

    let mut iter = 1i32;
    while iter <= nsteps + 1 {
        let mut nleft = 0usize;
        let mut nright = ns - 1;
        let mut last: Option<usize> = None;
        let mut i = 0usize;

        loop {
            if nright + 1 < n {
                let d1 = x[i] - x[nleft];
                let d2 = x[nright + 1] - x[i];
                if d1 > d2 {
                    nleft += 1;
                    nright += 1;
                    continue;
                }
            }

            ys[i] = lowest(x, y, x[i], nleft, nright, &mut res, iter > 1, &rw).unwrap_or(y[i]);

            if let Some(last_idx) = last
                && last_idx + 1 < i
            {
                let denom = x[i] - x[last_idx];
                for j in (last_idx + 1)..i {
                    let alpha = (x[j] - x[last_idx]) / denom;
                    ys[j] = alpha * ys[i] + (1.0 - alpha) * ys[last_idx];
                }
            }

            let mut cur_last = i;
            let cut = x[cur_last] + delta;
            let mut next_i = cur_last + 1;
            while next_i < n {
                if x[next_i] > cut {
                    break;
                }
                if x[next_i] == x[cur_last] {
                    ys[next_i] = ys[cur_last];
                    cur_last = next_i;
                }
                next_i += 1;
            }
            last = Some(cur_last);
            i = (cur_last + 1).max(next_i.saturating_sub(1));
            if cur_last + 1 >= n {
                break;
            }
        }

        for k in 0..n {
            res[k] = y[k] - ys[k];
        }
        let sc: f64 = res.iter().map(|v| v.abs()).sum::<f64>() / (n as f64);

        if iter > nsteps {
            break;
        }
        for k in 0..n {
            rw[k] = res[k].abs();
        }
        let m1 = n / 2;
        r_psort(&mut rw, m1);
        let cmad = if n.is_multiple_of(2) {
            let m2 = n - m1 - 1;
            r_psort(&mut rw, m2);
            3.0 * (rw[m1] + rw[m2])
        } else {
            6.0 * rw[m1]
        };
        if cmad < 1e-7 * sc {
            break;
        }
        let c9 = 0.999 * cmad;
        let c1 = 0.001 * cmad;
        for k in 0..n {
            let r = res[k].abs();
            rw[k] = if r <= c1 {
                1.0
            } else if r <= c9 {
                fsquare(1.0 - fsquare(r / cmad))
            } else {
                0.0
            };
        }
        iter += 1;
    }
}

/// `.Call(C_lowess, x, y, f, iter, delta)`
// R: stats/src/lowess.c:lowess
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn lowess(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    sf: Root<'_>,
    siter: Root<'_>,
    sdelta: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if x.bind(cx).sexptype() != REALSXP || y.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("invalid input"));
    }
    let nx = xlength(cx, x)?;
    if nx == 0 {
        return Err(cx.error("invalid input"));
    }
    let f = as_real(cx, sf)?;
    if !f.is_finite() || f <= 0.0 {
        return Err(cx.error("'f' must be finite and > 0"));
    }
    let iter = as_integer(cx, siter)?;
    if iter == NA_INTEGER || iter < 0 {
        return Err(cx.error("'iter' must be finite and >= 0"));
    }
    let delta = as_real(cx, sdelta)?;
    if !delta.is_finite() || delta < 0.0 {
        return Err(cx.error("'delta' must be finite and > 0"));
    }
    let xv = read_real_vec(cx, x)?;
    let yv = read_real_vec(cx, y)?;
    let mut ys = vec![0.0f64; nx];
    clowess(&xv, &yv, f, iter, delta, &mut ys);
    let ans = alloc_real_copy(cx, s, &ys)?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// ksmooth.c
// =========================================================================

#[inline]
fn dokern(x: f64, kern: i32) -> f64 {
    if kern == 1 {
        1.0
    } else if kern == 2 {
        (-0.5 * x * x).exp()
    } else {
        0.0
    }
}

/// `.Call(C_ksmooth, x, y, xp, krn, bw)`
// R: stats/src/ksmooth.c:ksmooth
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn ksmooth(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    xp: Root<'_>,
    skrn: Root<'_>,
    sbw: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let krn = as_integer(cx, skrn)?;
    let mut bw = as_real(cx, sbw)?;
    let x = coerce_vec(cx, s, x, REALSXP)?;
    let y = coerce_vec(cx, s, y, REALSXP)?;
    let xp = coerce_vec(cx, s, xp, REALSXP)?;
    let xv = read_real_vec(cx, x)?;
    let yv = read_real_vec(cx, y)?;
    let xpv = read_real_vec(cx, xp)?;
    let n = xv.len();
    let np = xpv.len();
    let mut ypv = vec![0.0f64; np];

    if np > 0 {
        let mut cutoff = 0.0;
        if krn == 1 {
            bw *= 0.5;
            cutoff = bw;
        } else if krn == 2 {
            bw *= 0.3706506;
            cutoff = 4.0 * bw;
        }
        let mut imin = 0usize;
        while imin < n && xv[imin] < xpv[0] - cutoff {
            imin += 1;
        }
        for j in 0..np {
            let mut num = 0.0;
            let mut den = 0.0;
            let x0 = xpv[j];
            let start = imin;
            for i in start..n {
                if xv[i] < x0 - cutoff {
                    imin = i;
                } else {
                    if xv[i] > x0 + cutoff {
                        break;
                    }
                    let w = dokern((xv[i] - x0).abs() / bw, krn);
                    num += w * yv[i];
                    den += w;
                }
            }
            ypv[j] = if den > 0.0 { num / den } else { NA_REAL };
        }
    }

    let yp = alloc_real_copy(cx, s, &ypv)?;
    let ans = alloc_list(cx, s, 2)?;
    set_vec_elt(cx, ans, 0, xp)?;
    set_vec_elt(cx, ans, 1, yp)?;
    set_names(cx, ans, &[b"x", b"y"])?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// line.c
// =========================================================================

#[inline]
fn il(n: usize, x: f64) -> usize {
    (((n - 1) as f64) * x).floor() as usize
}

#[inline]
fn iu(n: usize, x: f64) -> usize {
    (((n - 1) as f64) * x).ceil() as usize
}

/// `.Call(C_tukeyline, x, y, iter, call)`
// R: stats/src/line.c:tukeyline
#[cold]
pub(super) fn tukeyline(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    siter: Root<'_>,
    call: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = xlength(cx, x)?;
    if n < 2 {
        return Err(cx.error("insufficient observations"));
    }
    let iter = as_integer(cx, siter)?;
    let xv = read_real_vec(cx, x)?;
    let yv = read_real_vec(cx, y)?;

    let mut z = xv.clone();
    let mut w = yv.clone();
    r_rsort(&mut z);
    let x1 = 0.5 * (z[il(n, 1.0 / 3.0)] + z[iu(n, 1.0 / 3.0)]);
    let x2 = 0.5 * (z[il(n, 2.0 / 3.0)] + z[iu(n, 2.0 / 3.0)]);

    let mut k = 0usize;
    for &xi in &xv {
        if xi <= x1 {
            z[k] = xi;
            k += 1;
        }
    }
    r_rsort(&mut z[..k]);
    let xb = 0.5 * (z[il(k, 0.5)] + z[iu(k, 0.5)]);

    k = 0;
    for &xi in &xv {
        if xi >= x2 {
            z[k] = xi;
            k += 1;
        }
    }
    r_rsort(&mut z[..k]);
    let xt = 0.5 * (z[il(k, 0.5)] + z[iu(k, 0.5)]);

    let mut slope = 0.0;
    for _ in 0..iter {
        k = 0;
        for i in 0..n {
            if xv[i] <= x1 {
                z[k] = w[i];
                k += 1;
            }
        }
        r_rsort(&mut z[..k]);
        let yb = 0.5 * (z[il(k, 0.5)] + z[iu(k, 0.5)]);

        k = 0;
        for i in 0..n {
            if xv[i] >= x2 {
                z[k] = w[i];
                k += 1;
            }
        }
        r_rsort(&mut z[..k]);
        let yt = 0.5 * (z[il(k, 0.5)] + z[iu(k, 0.5)]);

        slope += (yt - yb) / (xt - xb);
        for i in 0..n {
            w[i] = yv[i] - slope * xv[i];
        }
    }

    r_rsort(&mut w);
    let yint = 0.5 * (w[il(n, 0.5)] + w[iu(n, 0.5)]);

    let mut fit = vec![0.0f64; n];
    let mut res = vec![0.0f64; n];
    for i in 0..n {
        fit[i] = yint + slope * xv[i];
        res[i] = yv[i] - fit[i];
    }

    let ans = alloc_list(cx, s, 4)?;
    set_names(cx, ans, &[b"call", b"coefficients", b"residuals", b"fitted.values"])?;
    let coef_s = alloc_real_copy(cx, s, &[yint, slope])?;
    let res_s = alloc_real_copy(cx, s, &res)?;
    let fit_s = alloc_real_copy(cx, s, &fit)?;
    set_vec_elt(cx, ans, 0, call)?;
    set_vec_elt(cx, ans, 1, coef_s)?;
    set_vec_elt(cx, ans, 2, res_s)?;
    set_vec_elt(cx, ans, 3, fit_s)?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// smooth.c (Tukey median smoothing)
// =========================================================================

const SM_NO_ENDRULE: i32 = 0;
const SM_COPY_ENDRULE: i32 = 1;
const SM_TUKEY_ENDRULE: i32 = 2;

#[inline]
fn med3(u: f64, v: f64, w: f64) -> f64 {
    if (u <= v && v <= w) || (u >= v && v >= w) {
        v
    } else if (u <= w && w <= v) || (u >= w && w >= v) {
        w
    } else {
        u
    }
}

#[inline]
fn imed3(u: f64, v: f64, w: f64) -> isize {
    if (u <= v && v <= w) || (u >= v && v >= w) {
        0
    } else if (u <= w && w <= v) || (u >= w && w >= v) {
        1
    } else {
        -1
    }
}

#[cold]
fn sm_do_endrule(cx: &mut Cx, x: &[f64], y: &mut [f64], end_rule: i32, chg: &mut bool) -> RResult<()> {
    let n = x.len();
    match end_rule {
        SM_NO_ENDRULE => Ok(()),
        SM_COPY_ENDRULE => {
            y[0] = x[0];
            y[n - 1] = x[n - 1];
            Ok(())
        }
        SM_TUKEY_ENDRULE => {
            y[0] = med3(3.0 * y[1] - 2.0 * y[2], x[0], y[1]);
            *chg = *chg || (y[0] != x[0]);
            y[n - 1] = med3(y[n - 2], x[n - 1], 3.0 * y[n - 2] - 2.0 * y[n - 3]);
            *chg = *chg || (y[n - 1] != x[n - 1]);
            Ok(())
        }
        _ => Err(cx.error(&format!("invalid end-rule for running median of 3: {end_rule}"))),
    }
}

#[cold]
fn sm_3(cx: &mut Cx, x: &[f64], y: &mut [f64], end_rule: i32) -> RResult<bool> {
    let n = x.len();
    if n <= 2 {
        y[..n].copy_from_slice(&x[..n]);
        return Ok(false);
    }
    let mut chg = false;
    for i in 1..(n - 1) {
        let j = imed3(x[i - 1], x[i], x[i + 1]);
        y[i] = x[(i as isize + j) as usize];
        chg = chg || (j != 0);
    }
    sm_do_endrule(cx, x, y, end_rule, &mut chg)?;
    Ok(chg)
}

#[cold]
fn sm_3r(cx: &mut Cx, x: &[f64], y: &mut [f64], z: &mut [f64], end_rule: i32) -> RResult<i32> {
    let n = x.len();
    let mut chg = sm_3(cx, x, y, SM_COPY_ENDRULE)?;
    let mut iter = i32::from(chg);
    while chg {
        chg = sm_3(cx, y, z, SM_NO_ENDRULE)?;
        if chg {
            iter += 1;
            y[1..(n - 1)].copy_from_slice(&z[1..(n - 1)]);
        }
    }
    if n > 2 {
        sm_do_endrule(cx, x, y, end_rule, &mut chg)?;
    }
    Ok(if iter != 0 { iter } else { i32::from(chg) })
}

#[inline]
fn sptest(x: &[f64], i: usize) -> bool {
    if x[i] != x[i + 1] {
        return false;
    }
    if (x[i - 1] <= x[i] && x[i + 1] <= x[i + 2]) || (x[i - 1] >= x[i] && x[i + 1] >= x[i + 2]) {
        return false;
    }
    true
}

#[cold]
fn sm_split3(x: &[f64], y: &mut [f64], do_ends: bool) -> bool {
    let n = x.len();
    y[..n].copy_from_slice(&x[..n]);
    if n <= 4 {
        return false;
    }
    let mut chg = false;
    if do_ends && sptest(x, 1) {
        chg = true;
        y[1] = x[0];
        y[2] = med3(x[2], x[3], 3.0 * x[3] - 2.0 * x[4]);
    }
    for i in 2..(n - 3) {
        if sptest(x, i) {
            let j = imed3(x[i], x[i - 1], 3.0 * x[i - 1] - 2.0 * x[i - 2]);
            if j > -1 {
                y[i] = if j == 0 { x[i - 1] } else { 3.0 * x[i - 1] - 2.0 * x[i - 2] };
                chg = y[i] != x[i];
            }
            let j = imed3(x[i + 1], x[i + 2], 3.0 * x[i + 2] - 2.0 * x[i + 3]);
            if j > -1 {
                y[i + 1] = if j == 0 { x[i + 2] } else { 3.0 * x[i + 2] - 2.0 * x[i + 3] };
                chg = y[i + 1] != x[i + 1];
            }
        }
    }
    if do_ends && sptest(x, n - 3) {
        chg = true;
        y[n - 2] = x[n - 1];
        y[n - 3] = med3(x[n - 3], x[n - 4], 3.0 * x[n - 4] - 2.0 * x[n - 5]);
    }
    chg
}

#[cold]
fn sm_3rs3r(
    cx: &mut Cx,
    x: &[f64],
    y: &mut [f64],
    z: &mut [f64],
    w: &mut [f64],
    end_rule: i32,
    split_ends: bool,
) -> RResult<i32> {
    let mut iter = sm_3r(cx, x, y, z, end_rule)?;
    let chg = sm_split3(y, z, split_ends);
    if chg {
        iter += sm_3r(cx, z, y, w, end_rule)?;
    }
    Ok(iter + i32::from(chg))
}

#[cold]
fn sm_3rss(cx: &mut Cx, x: &[f64], y: &mut [f64], z: &mut [f64], end_rule: i32, split_ends: bool) -> RResult<i32> {
    let iter = sm_3r(cx, x, y, z, end_rule)?;
    let chg = sm_split3(y, z, split_ends);
    if chg {
        sm_split3(z, y, split_ends);
    }
    Ok(iter + i32::from(chg))
}

#[cold]
fn sm_3rsr(
    cx: &mut Cx,
    x: &[f64],
    y: &mut [f64],
    z: &mut [f64],
    w: &mut [f64],
    end_rule: i32,
    split_ends: bool,
) -> RResult<i32> {
    let n = x.len();
    let mut iter = sm_3r(cx, x, y, z, end_rule)?;
    loop {
        iter += 1;
        let chg = sm_split3(y, z, split_ends);
        let ch2 = sm_3r(cx, z, y, w, end_rule)? != 0;
        if !(chg || ch2) {
            break;
        }
        if (iter as usize) > 2 * n {
            break;
        }
        for i in 0..n {
            z[i] = x[i] - y[i];
        }
    }
    Ok(iter)
}

/// `.Call(C_Rsm, x, type, end)`
// R: stats/src/smooth.c:Rsm
#[cold]
pub(super) fn rsm(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, stype: Root<'_>, send: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let iend = as_integer(cx, send)?;
    let ty = as_integer(cx, stype)?;
    let xv = read_real_vec(cx, x)?;
    let n = xv.len();
    let mut yv = vec![0.0f64; n];

    let ans = alloc_list(cx, s, 2)?;
    if ty <= 5 {
        let iter = match ty {
            1 => {
                let mut z = vec![0.0; n];
                let mut w = vec![0.0; n];
                sm_3rs3r(cx, &xv, &mut yv, &mut z, &mut w, iend.abs(), iend < 0)?
            }
            2 => {
                let mut z = vec![0.0; n];
                sm_3rss(cx, &xv, &mut yv, &mut z, iend.abs(), iend < 0)?
            }
            3 => {
                let mut z = vec![0.0; n];
                let mut w = vec![0.0; n];
                sm_3rsr(cx, &xv, &mut yv, &mut z, &mut w, iend.abs(), iend < 0)?
            }
            4 => {
                let mut z = vec![0.0; n];
                sm_3r(cx, &xv, &mut yv, &mut z, iend)?
            }
            5 => i32::from(sm_3(cx, &xv, &mut yv, iend)?),
            _ => 0,
        };
        let y_s = alloc_real_copy(cx, s, &yv)?;
        let it_s = scalar_int(cx, s, iter)?;
        set_vec_elt(cx, ans, 0, y_s)?;
        set_vec_elt(cx, ans, 1, it_s)?;
        set_names(cx, ans, &[b"y", b"iter"])?;
    } else {
        let changed = sm_split3(&xv, &mut yv, iend != 0);
        let y_s = alloc_real_copy(cx, s, &yv)?;
        let ch_s = scalar_lgl(cx, s, i32::from(changed))?;
        set_vec_elt(cx, ans, 0, y_s)?;
        set_vec_elt(cx, ans, 1, ch_s)?;
        set_names(cx, ans, &[b"y", b"changed"])?;
    }
    Ok(sexp(cx, ans))
}
