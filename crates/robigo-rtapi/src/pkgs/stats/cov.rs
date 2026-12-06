//! Pure-Rust port of GNU R 4.6.2's `stats/src/cov.c`: `cor` and `cov`.

use super::common::*;
use robigo_heap::NA_REAL;
use robigo_numerics::ldouble::LDouble;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Ref, Root, Scope, Sexp};

const VAR_FACTOR_MSG: &str = "Calling var(x) on a factor x is defunct.\n  Use something like 'all(duplicated(x)[-1L])' to test for a constant vector.";

#[inline]
fn r_sign(x: f64) -> f64 {
    if x.is_nan() {
        x
    } else if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

#[inline]
fn clamp_ld(x: LDouble) -> LDouble {
    if x >= LDouble::from_f64(1.0) {
        LDouble::from_f64(1.0)
    } else if x <= LDouble::from_f64(-1.0) {
        LDouble::from_f64(-1.0)
    } else {
        x
    }
}

#[inline]
fn clamp_f64(x: f64) -> f64 {
    if x >= 1.0 {
        1.0
    } else if x <= -1.0 {
        -1.0
    } else {
        x
    }
}

#[inline]
fn sqrt_ld(x: LDouble) -> LDouble {
    x.sqrt()
}

#[cold]
fn is_factor(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    if x.bind(cx).sexptype() != INTSXP || !x.bind(cx).is_object() {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let Some(cl) = get_attrib(cx, s, x, b"class")? else {
            return Ok(false);
        };
        if let Some(cv) = cl.bind(cx).as_vector::<robigo_rtcore::Char<'_>>() {
            for i in 0..cv.len() {
                if cv.get(i).bytes() == b"factor" {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

#[cold]
fn cov_pairwise_one(xx: &[f64], yy: &[f64], sd_0: &mut bool, cor: bool, kendall: bool) -> f64 {
    let n = xx.len();
    let mut nobs = 0usize;
    let mut xmean = LDouble::from_f64(0.0);
    let mut ymean = LDouble::from_f64(0.0);
    if !kendall {
        for k in 0..n {
            if !(xx[k].is_nan() || yy[k].is_nan()) {
                nobs += 1;
                xmean += LDouble::from_f64(xx[k]);
                ymean += LDouble::from_f64(yy[k]);
            }
        }
    } else {
        for k in 0..n {
            if !(xx[k].is_nan() || yy[k].is_nan()) {
                nobs += 1;
            }
        }
    }
    if nobs < 2 {
        return NA_REAL;
    }
    let mut sum = LDouble::from_f64(0.0);
    let mut xsd = LDouble::from_f64(0.0);
    let mut ysd = LDouble::from_f64(0.0);
    let n1 = (nobs - 1) as f64;
    if !kendall {
        xmean /= LDouble::from_f64(nobs as f64);
        ymean /= LDouble::from_f64(nobs as f64);
    }
    for k in 0..n {
        if !(xx[k].is_nan() || yy[k].is_nan()) {
            if !kendall {
                let xm = LDouble::from_f64(xx[k]) - xmean;
                let ym = LDouble::from_f64(yy[k]) - ymean;
                sum += xm * ym;
                if cor {
                    xsd += xm * xm;
                    ysd += ym * ym;
                }
            } else {
                for n1i in 0..k {
                    if !(xx[n1i].is_nan() || yy[n1i].is_nan()) {
                        let xm = LDouble::from_f64(r_sign(xx[k] - xx[n1i]));
                        let ym = LDouble::from_f64(r_sign(yy[k] - yy[n1i]));
                        sum += xm * ym;
                        if cor {
                            xsd += xm * xm;
                            ysd += ym * ym;
                        }
                    }
                }
            }
        }
    }
    if cor {
        if xsd == LDouble::from_f64(0.0) || ysd == LDouble::from_f64(0.0) {
            *sd_0 = true;
            return NA_REAL;
        }
        if !kendall {
            let n1_ld = LDouble::from_f64(n1);
            xsd /= n1_ld;
            ysd /= n1_ld;
            sum /= n1_ld;
        }
        sum /= sqrt_ld(xsd) * sqrt_ld(ysd);
        sum = clamp_ld(sum);
    } else if !kendall {
        sum /= LDouble::from_f64(n1);
    }
    sum.to_f64()
}

#[cold]
fn cov_pairwise1(n: usize, ncx: usize, x: &[f64], ans: &mut [f64], sd_0: &mut bool, cor: bool, kendall: bool) {
    for i in 0..ncx {
        let xx = &x[i * n..(i + 1) * n];
        for j in 0..=i {
            let yy = &x[j * n..(j + 1) * n];
            let v = cov_pairwise_one(xx, yy, sd_0, cor, kendall);
            ans[i + j * ncx] = v;
            ans[j + i * ncx] = v;
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn cov_pairwise2(
    n: usize,
    ncx: usize,
    ncy: usize,
    x: &[f64],
    y: &[f64],
    ans: &mut [f64],
    sd_0: &mut bool,
    cor: bool,
    kendall: bool,
) {
    for i in 0..ncx {
        let xx = &x[i * n..(i + 1) * n];
        for j in 0..ncy {
            let yy = &y[j * n..(j + 1) * n];
            ans[i + j * ncx] = cov_pairwise_one(xx, yy, sd_0, cor, kendall);
        }
    }
}

#[cold]
fn compute_means_ind(n: usize, nc: usize, x: &[f64], ind: &[i32], nobs: usize) -> Vec<f64> {
    let mut xm = vec![0.0f64; nc];
    let nobs_ld = LDouble::from_f64(nobs as f64);
    for i in 0..nc {
        let xx = &x[i * n..(i + 1) * n];
        let mut sum = LDouble::from_f64(0.0);
        for k in 0..n {
            if ind[k] != 0 {
                sum += LDouble::from_f64(xx[k]);
            }
        }
        let mut tmp = sum / nobs_ld;
        if tmp.to_f64().is_finite() {
            sum = LDouble::from_f64(0.0);
            for k in 0..n {
                if ind[k] != 0 {
                    sum += LDouble::from_f64(xx[k]) - tmp;
                }
            }
            tmp += sum / nobs_ld;
        }
        xm[i] = tmp.to_f64();
    }
    xm
}

#[cold]
fn compute_means_na(n: usize, nc: usize, x: &[f64], has_na: &[bool]) -> Vec<f64> {
    let mut xm = vec![0.0f64; nc];
    let n_ld = LDouble::from_f64(n as f64);
    for i in 0..nc {
        if has_na[i] {
            xm[i] = NA_REAL;
        } else {
            let xx = &x[i * n..(i + 1) * n];
            let mut sum = LDouble::from_f64(0.0);
            for &v in xx {
                sum += LDouble::from_f64(v);
            }
            let mut tmp = sum / n_ld;
            if tmp.to_f64().is_finite() {
                sum = LDouble::from_f64(0.0);
                for &v in xx {
                    sum += LDouble::from_f64(v) - tmp;
                }
                tmp += sum / n_ld;
            }
            xm[i] = tmp.to_f64();
        }
    }
    xm
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn cov_complete1(
    n: usize,
    ncx: usize,
    x: &[f64],
    ind: &[i32],
    ans: &mut [f64],
    sd_0: &mut bool,
    cor: bool,
    kendall: bool,
) {
    let nobs = ind.iter().filter(|&&v| v != 0).count();
    if nobs <= 1 {
        ans.fill(NA_REAL);
        return;
    }
    let mut xm = if !kendall { compute_means_ind(n, ncx, x, ind, nobs) } else { vec![0.0; ncx] };
    let n1 = LDouble::from_f64((nobs - 1) as f64);

    for i in 0..ncx {
        let xx = &x[i * n..(i + 1) * n];
        if !kendall {
            let xxm = LDouble::from_f64(xm[i]);
            for j in 0..=i {
                let yy = &x[j * n..(j + 1) * n];
                let yym = LDouble::from_f64(xm[j]);
                let mut sum = LDouble::from_f64(0.0);
                for k in 0..n {
                    if ind[k] != 0 {
                        sum += (LDouble::from_f64(xx[k]) - xxm) * (LDouble::from_f64(yy[k]) - yym);
                    }
                }
                let v = (sum / n1).to_f64();
                ans[i + j * ncx] = v;
                ans[j + i * ncx] = v;
            }
        } else {
            for j in 0..=i {
                let yy = &x[j * n..(j + 1) * n];
                let mut sum = LDouble::from_f64(0.0);
                for k in 0..n {
                    if ind[k] != 0 {
                        for n1i in 0..n {
                            if ind[n1i] != 0 {
                                sum += LDouble::from_f64(r_sign(xx[k] - xx[n1i]) * r_sign(yy[k] - yy[n1i]));
                            }
                        }
                    }
                }
                let v = sum.to_f64();
                ans[i + j * ncx] = v;
                ans[j + i * ncx] = v;
            }
        }
    }

    if cor {
        for i in 0..ncx {
            xm[i] = ans[i + i * ncx].sqrt();
        }
        for i in 0..ncx {
            for j in 0..i {
                if xm[i] == 0.0 || xm[j] == 0.0 {
                    *sd_0 = true;
                    ans[i + j * ncx] = NA_REAL;
                    ans[j + i * ncx] = NA_REAL;
                } else {
                    let s = clamp_f64(ans[i + j * ncx] / (xm[i] * xm[j]));
                    ans[i + j * ncx] = s;
                    ans[j + i * ncx] = s;
                }
            }
            ans[i + i * ncx] = 1.0;
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn cov_na_1(
    n: usize,
    ncx: usize,
    x: &[f64],
    has_na: &[bool],
    ans: &mut [f64],
    sd_0: &mut bool,
    cor: bool,
    kendall: bool,
) {
    if n <= 1 {
        ans.fill(NA_REAL);
        return;
    }
    let mut xm = if !kendall { compute_means_na(n, ncx, x, has_na) } else { vec![0.0; ncx] };
    let n1 = LDouble::from_f64((n - 1) as f64);

    for i in 0..ncx {
        if has_na[i] {
            for j in 0..=i {
                ans[i + j * ncx] = NA_REAL;
                ans[j + i * ncx] = NA_REAL;
            }
        } else {
            let xx = &x[i * n..(i + 1) * n];
            if !kendall {
                let xxm = LDouble::from_f64(xm[i]);
                for j in 0..=i {
                    if has_na[j] {
                        ans[i + j * ncx] = NA_REAL;
                        ans[j + i * ncx] = NA_REAL;
                    } else {
                        let yy = &x[j * n..(j + 1) * n];
                        let yym = LDouble::from_f64(xm[j]);
                        let mut sum = LDouble::from_f64(0.0);
                        for k in 0..n {
                            sum += (LDouble::from_f64(xx[k]) - xxm) * (LDouble::from_f64(yy[k]) - yym);
                        }
                        let v = (sum / n1).to_f64();
                        ans[i + j * ncx] = v;
                        ans[j + i * ncx] = v;
                    }
                }
            } else {
                for j in 0..=i {
                    if has_na[j] {
                        ans[i + j * ncx] = NA_REAL;
                        ans[j + i * ncx] = NA_REAL;
                    } else {
                        let yy = &x[j * n..(j + 1) * n];
                        let mut sum = LDouble::from_f64(0.0);
                        for k in 0..n {
                            for n1i in 0..n {
                                sum += LDouble::from_f64(r_sign(xx[k] - xx[n1i]) * r_sign(yy[k] - yy[n1i]));
                            }
                        }
                        let v = sum.to_f64();
                        ans[i + j * ncx] = v;
                        ans[j + i * ncx] = v;
                    }
                }
            }
        }
    }

    if cor {
        for i in 0..ncx {
            if !has_na[i] {
                xm[i] = ans[i + i * ncx].sqrt();
            }
        }
        for i in 0..ncx {
            if !has_na[i] {
                for j in 0..i {
                    if !has_na[j] {
                        if xm[i] == 0.0 || xm[j] == 0.0 {
                            *sd_0 = true;
                            ans[i + j * ncx] = NA_REAL;
                            ans[j + i * ncx] = NA_REAL;
                        } else {
                            let s = clamp_f64(ans[i + j * ncx] / (xm[i] * xm[j]));
                            ans[i + j * ncx] = s;
                            ans[j + i * ncx] = s;
                        }
                    }
                }
            }
            ans[i + i * ncx] = 1.0;
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn cov_complete2(
    n: usize,
    ncx: usize,
    ncy: usize,
    x: &[f64],
    y: &[f64],
    ind: &[i32],
    ans: &mut [f64],
    sd_0: &mut bool,
    cor: bool,
    kendall: bool,
) {
    let nobs = ind.iter().filter(|&&v| v != 0).count();
    if nobs <= 1 {
        ans.fill(NA_REAL);
        return;
    }
    let mut xm = if !kendall { compute_means_ind(n, ncx, x, ind, nobs) } else { vec![0.0; ncx] };
    let mut ym = if !kendall { compute_means_ind(n, ncy, y, ind, nobs) } else { vec![0.0; ncy] };
    let n1 = LDouble::from_f64((nobs - 1) as f64);

    for i in 0..ncx {
        let xx = &x[i * n..(i + 1) * n];
        if !kendall {
            let xxm = LDouble::from_f64(xm[i]);
            for j in 0..ncy {
                let yy = &y[j * n..(j + 1) * n];
                let yym = LDouble::from_f64(ym[j]);
                let mut sum = LDouble::from_f64(0.0);
                for k in 0..n {
                    if ind[k] != 0 {
                        sum += (LDouble::from_f64(xx[k]) - xxm) * (LDouble::from_f64(yy[k]) - yym);
                    }
                }
                ans[i + j * ncx] = (sum / n1).to_f64();
            }
        } else {
            for j in 0..ncy {
                let yy = &y[j * n..(j + 1) * n];
                let mut sum = LDouble::from_f64(0.0);
                for k in 0..n {
                    if ind[k] != 0 {
                        for n1i in 0..n {
                            if ind[n1i] != 0 {
                                sum += LDouble::from_f64(r_sign(xx[k] - xx[n1i]) * r_sign(yy[k] - yy[n1i]));
                            }
                        }
                    }
                }
                ans[i + j * ncx] = sum.to_f64();
            }
        }
    }

    if cor {
        for (data, nc, means) in [(x, ncx, &mut xm), (y, ncy, &mut ym)] {
            for i in 0..nc {
                let xx = &data[i * n..(i + 1) * n];
                let mut sum = LDouble::from_f64(0.0);
                if !kendall {
                    let xxm = LDouble::from_f64(means[i]);
                    for k in 0..n {
                        if ind[k] != 0 {
                            let d = LDouble::from_f64(xx[k]) - xxm;
                            sum += d * d;
                        }
                    }
                    sum /= n1;
                } else {
                    for k in 0..n {
                        if ind[k] != 0 {
                            for n1i in 0..n {
                                if ind[n1i] != 0 && xx[k] != xx[n1i] {
                                    sum += LDouble::from_f64(1.0);
                                }
                            }
                        }
                    }
                }
                means[i] = sqrt_ld(sum).to_f64();
            }
        }
        for i in 0..ncx {
            for j in 0..ncy {
                if xm[i] == 0.0 || ym[j] == 0.0 {
                    *sd_0 = true;
                    ans[i + j * ncx] = NA_REAL;
                } else {
                    ans[i + j * ncx] = clamp_f64(ans[i + j * ncx] / (xm[i] * ym[j]));
                }
            }
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn cov_na_2(
    n: usize,
    ncx: usize,
    ncy: usize,
    x: &[f64],
    y: &[f64],
    has_na_x: &[bool],
    has_na_y: &[bool],
    ans: &mut [f64],
    sd_0: &mut bool,
    cor: bool,
    kendall: bool,
) {
    if n <= 1 {
        ans.fill(NA_REAL);
        return;
    }
    let mut xm = if !kendall { compute_means_na(n, ncx, x, has_na_x) } else { vec![0.0; ncx] };
    let mut ym = if !kendall { compute_means_na(n, ncy, y, has_na_y) } else { vec![0.0; ncy] };
    let n1 = LDouble::from_f64((n - 1) as f64);

    for i in 0..ncx {
        if has_na_x[i] {
            for j in 0..ncy {
                ans[i + j * ncx] = NA_REAL;
            }
        } else {
            let xx = &x[i * n..(i + 1) * n];
            if !kendall {
                let xxm = LDouble::from_f64(xm[i]);
                for j in 0..ncy {
                    if has_na_y[j] {
                        ans[i + j * ncx] = NA_REAL;
                    } else {
                        let yy = &y[j * n..(j + 1) * n];
                        let yym = LDouble::from_f64(ym[j]);
                        let mut sum = LDouble::from_f64(0.0);
                        for k in 0..n {
                            sum += (LDouble::from_f64(xx[k]) - xxm) * (LDouble::from_f64(yy[k]) - yym);
                        }
                        ans[i + j * ncx] = (sum / n1).to_f64();
                    }
                }
            } else {
                for j in 0..ncy {
                    if has_na_y[j] {
                        ans[i + j * ncx] = NA_REAL;
                    } else {
                        let yy = &y[j * n..(j + 1) * n];
                        let mut sum = LDouble::from_f64(0.0);
                        for k in 0..n {
                            for n1i in 0..n {
                                sum += LDouble::from_f64(r_sign(xx[k] - xx[n1i]) * r_sign(yy[k] - yy[n1i]));
                            }
                        }
                        ans[i + j * ncx] = sum.to_f64();
                    }
                }
            }
        }
    }

    if cor {
        for (data, nc, has_na, means) in [(x, ncx, has_na_x, &mut xm), (y, ncy, has_na_y, &mut ym)] {
            for i in 0..nc {
                if !has_na[i] {
                    let xx = &data[i * n..(i + 1) * n];
                    let mut sum = LDouble::from_f64(0.0);
                    if !kendall {
                        let xxm = LDouble::from_f64(means[i]);
                        for &v in xx {
                            let d = LDouble::from_f64(v) - xxm;
                            sum += d * d;
                        }
                        sum /= n1;
                    } else {
                        for k in 0..n {
                            for n1i in 0..n {
                                if xx[k] != xx[n1i] {
                                    sum += LDouble::from_f64(1.0);
                                }
                            }
                        }
                    }
                    means[i] = sqrt_ld(sum).to_f64();
                }
            }
        }
        for i in 0..ncx {
            if !has_na_x[i] {
                for j in 0..ncy {
                    if !has_na_y[j] {
                        if xm[i] == 0.0 || ym[j] == 0.0 {
                            *sd_0 = true;
                            ans[i + j * ncx] = NA_REAL;
                        } else {
                            ans[i + j * ncx] = clamp_f64(ans[i + j * ncx] / (xm[i] * ym[j]));
                        }
                    }
                }
            }
        }
    }
}

#[cold]
fn find_na(n: usize, nc: usize, x: &[f64]) -> Vec<bool> {
    let mut has_na = vec![false; nc];
    for j in 0..nc {
        let z = &x[j * n..(j + 1) * n];
        if z.iter().any(|v| v.is_nan()) {
            has_na[j] = true;
        }
    }
    has_na
}

#[cold]
fn complete_ind(
    cx: &mut Cx,
    n: usize,
    ncx: usize,
    x: &[f64],
    y: Option<(usize, &[f64])>,
    na_fail: bool,
) -> RResult<Vec<i32>> {
    let mut ind = vec![1i32; n];
    for j in 0..ncx {
        let z = &x[j * n..(j + 1) * n];
        for i in 0..n {
            if z[i].is_nan() {
                if na_fail {
                    return Err(cx.error("missing observations in cov/cor"));
                }
                ind[i] = 0;
            }
        }
    }
    if let Some((ncy, yv)) = y {
        for j in 0..ncy {
            let z = &yv[j * n..(j + 1) * n];
            for i in 0..n {
                if z[i].is_nan() {
                    if na_fail {
                        return Err(cx.error("missing observations in cov/cor"));
                    }
                    ind[i] = 0;
                }
            }
        }
    }
    Ok(ind)
}

#[cold]
fn corcov(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    skendall: Root<'_>,
    cor_flag: bool,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if x.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("'x' is NULL"));
    }
    if is_factor(cx, x)? {
        return Err(cx.error(VAR_FACTOR_MSG));
    }
    let x = coerce_vec(cx, s, x, REALSXP)?;
    let (mut ansmat, n, ncx) =
        if is_matrix(cx, x)? { (true, nrows(cx, x)?, ncols(cx, x)?) } else { (false, xlength(cx, x)?, 1usize) };

    let y_is_null = y.bind(cx).sexptype() == NILSXP;
    let (y_coerced, ncy) = if y_is_null {
        (None, ncx)
    } else {
        if is_factor(cx, y)? {
            return Err(cx.error(VAR_FACTOR_MSG));
        }
        let yc = coerce_vec(cx, s, y, REALSXP)?;
        if is_matrix(cx, yc)? {
            if nrows(cx, yc)? != n {
                return Err(cx.error("incompatible dimensions"));
            }
            ansmat = true;
            (Some(yc), ncols(cx, yc)?)
        } else {
            if xlength(cx, yc)? != n {
                return Err(cx.error("incompatible dimensions"));
            }
            (Some(yc), 1usize)
        }
    };

    let method = as_integer(cx, na_method)?;
    let kendall = robigo_rtbuiltins::util::as_bool(cx, skendall)?;

    let mut na_fail = false;
    let mut everything = false;
    let mut empty_err = true;
    let mut pair = false;
    match method {
        1 => na_fail = true,
        2 => {
            if xlength(cx, x)? == 0 {
                return Err(cx.error("no complete element pairs"));
            }
        }
        3 => pair = true,
        4 => {
            everything = true;
            empty_err = false;
        }
        5 => empty_err = false,
        _ => return Err(cx.error("invalid 'use' (computational method)")),
    }
    if empty_err && xlength(cx, x)? == 0 {
        return Err(cx.error("'x' is empty"));
    }

    let xv = read_real_vec(cx, x)?;
    let mut ans_buf = vec![0.0f64; ncx * ncy];
    let mut sd_0 = false;

    if let Some(yc) = y_coerced {
        let yv = read_real_vec(cx, yc)?;
        if everything {
            let hnx = find_na(n, ncx, &xv);
            let hny = find_na(n, ncy, &yv);
            cov_na_2(n, ncx, ncy, &xv, &yv, &hnx, &hny, &mut ans_buf, &mut sd_0, cor_flag, kendall);
        } else if !pair {
            let ind = complete_ind(cx, n, ncx, &xv, Some((ncy, &yv)), na_fail)?;
            cov_complete2(n, ncx, ncy, &xv, &yv, &ind, &mut ans_buf, &mut sd_0, cor_flag, kendall);
            if empty_err && !ind.contains(&1) {
                return Err(cx.error("no complete element pairs"));
            }
        } else {
            cov_pairwise2(n, ncx, ncy, &xv, &yv, &mut ans_buf, &mut sd_0, cor_flag, kendall);
        }
    } else if everything {
        let hnx = find_na(n, ncx, &xv);
        cov_na_1(n, ncx, &xv, &hnx, &mut ans_buf, &mut sd_0, cor_flag, kendall);
    } else if !pair {
        let ind = complete_ind(cx, n, ncx, &xv, None, na_fail)?;
        cov_complete1(n, ncx, &xv, &ind, &mut ans_buf, &mut sd_0, cor_flag, kendall);
        if empty_err && !ind.contains(&1) {
            return Err(cx.error("no complete element pairs"));
        }
    } else {
        cov_pairwise1(n, ncx, &xv, &mut ans_buf, &mut sd_0, cor_flag, kendall);
    }

    let ans = if ansmat { alloc_matrix_real(cx, s, ncx, ncy)? } else { alloc_real(cx, s, ncx * ncy)? };
    write_real_vec(cx, ans, &ans_buf);

    if ansmat {
        if let Some(yc) = y_coerced {
            let dx = get_attrib(cx, s, x, b"dimnames")?;
            let dy = get_attrib(cx, s, yc, b"dimnames")?;
            let x_col = dx.and_then(|d| {
                let lv = d.bind(cx).as_vector::<Ref<'_>>()?;
                if lv.len() >= 2 && lv.get(1).sexptype() != NILSXP { Some(s.root(cx, lv.get(1))) } else { None }
            });
            let y_col = dy.and_then(|d| {
                let lv = d.bind(cx).as_vector::<Ref<'_>>()?;
                if lv.len() >= 2 && lv.get(1).sexptype() != NILSXP { Some(s.root(cx, lv.get(1))) } else { None }
            });
            if x_col.is_some() || y_col.is_some() {
                let dn = alloc_list(cx, s, 2)?;
                if let Some(xc) = x_col {
                    let o = s.out(cx);
                    let dup = o.root();
                    cx.duplicate(xc, o)?;
                    set_vec_elt(cx, dn, 0, dup)?;
                }
                if let Some(yc_n) = y_col {
                    let o = s.out(cx);
                    let dup = o.root();
                    cx.duplicate(yc_n, o)?;
                    set_vec_elt(cx, dn, 1, dup)?;
                }
                set_attrib(cx, ans, b"dimnames", dn)?;
            }
        } else if let Some(dx) = get_attrib(cx, s, x, b"dimnames")? {
            let x_col = dx.bind(cx).as_vector::<Ref<'_>>().and_then(|lv| {
                if lv.len() >= 2 && lv.get(1).sexptype() != NILSXP { Some(s.root(cx, lv.get(1))) } else { None }
            });
            if let Some(xc) = x_col {
                let dn = alloc_list(cx, s, 2)?;
                let o0 = s.out(cx);
                let d0 = o0.root();
                cx.duplicate(xc, o0)?;
                let o1 = s.out(cx);
                let d1 = o1.root();
                cx.duplicate(xc, o1)?;
                set_vec_elt(cx, dn, 0, d0)?;
                set_vec_elt(cx, dn, 1, d1)?;
                set_attrib(cx, ans, b"dimnames", dn)?;
            }
        }
    }

    if sd_0 {
        cx.warning("the standard deviation is zero")?;
    }
    Ok(sexp(cx, ans))
}

/// `.Call(C_cor, x, y, use, kendall)`
// R: stats/src/cov.c:cor
#[cold]
pub(super) fn cor(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    kendall: Root<'_>,
) -> RResult<Sexp> {
    corcov(cx, s, x, y, na_method, kendall, true)
}

/// `.Call(C_cov, x, y, use, kendall)`
// R: stats/src/cov.c:cov
#[cold]
pub(super) fn cov(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    kendall: Root<'_>,
) -> RResult<Sexp> {
    corcov(cx, s, x, y, na_method, kendall, false)
}
