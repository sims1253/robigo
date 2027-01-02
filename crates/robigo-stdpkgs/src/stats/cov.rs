//! Pure-Rust port of GNU R 4.6.2's `stats/src/cov.c`: `cor` and `cov`.
//! The `LDOUBLE` sums accumulate in the numeric policy's `Accumulator`
//! (`robigo_numerics::policy`): long double under exact, double under fast.
use super::common::*;
use robigo_heap::NA_REAL;
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::policy::{Accumulator, NumericPolicy};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Ref, Root, Scope, Sexp};

macro_rules! by_policy {
    ($policy:expr, $f:ident($($a:expr),*)) => {
        match $policy {
            NumericPolicy::Exact => $f::<LDouble>($($a),*),
            NumericPolicy::Fast => $f::<f64>($($a),*),
        }
    };
}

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
fn clamp_ld<A: Accumulator>(x: A) -> A {
    if x >= A::from_f64(1.0) {
        A::from_f64(1.0)
    } else if x <= A::from_f64(-1.0) {
        A::from_f64(-1.0)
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

/// R: stats/src/cov.c:MEAN, MEAN_. Keep the correction in LDOUBLE, then
/// round the corrected mean to double *before* centering the products.
fn cov_mean<A: Accumulator>(xs: &[f64]) -> f64 {
    let n = A::from_f64(xs.len() as f64);
    let mut m = A::ZERO.sum_from(xs) / n;
    if m.to_f64().is_finite() {
        m += m.sum_dev(xs) / n;
    }
    m.to_f64()
}

#[derive(Clone, Copy)]
struct Column<'a> {
    values: &'a [f64],
    missing: bool,
    mean: f64,
}

impl Column<'_> {
    // R: stats/src/cov.c:cov_na_1, cov_na_2, cov_complete1, cov_complete2
    fn covariance<A: Accumulator>(self, other: Self, diagonal: bool, kendall: bool, divisor: A) -> f64 {
        if self.missing || other.missing {
            return NA_REAL;
        }
        let x = self.values;
        let y = other.values;
        if kendall {
            return kendall_sum(x, y);
        }
        let xm = A::from_f64(self.mean);
        let sum = if diagonal { xm.sum_sq_dev(x) } else { xm.sum_cross_dev(x, A::from_f64(other.mean), y) };
        (sum / divisor).to_f64()
    }

    // R: stats/src/cov.c:COV_SDEV. With two inputs the square root is
    // taken *before* conversion to double, unlike the symmetric case.
    fn sd<A: Accumulator>(self, kendall: bool, divisor: A) -> f64 {
        if self.missing {
            return NA_REAL;
        }
        let sum = if kendall {
            let xs = self.values;
            let untied: usize = xs.iter().map(|a| xs.iter().filter(|&b| a != b).count()).sum();
            A::from_f64(untied as f64)
        } else {
            A::from_f64(self.mean).sum_sq_dev(self.values) / divisor
        };
        sum.sqrt().to_f64()
    }
}

/// `out[j]`: the [`Column::covariance`] of `x` with `ys[j]`, four columns to
/// a pass (the same bits as one by one).
fn covariances<A: Accumulator>(x: Column<'_>, ys: &[Column<'_>], out: &mut [f64], kendall: bool, divisor: A) {
    let (fours, rest) = ys.as_chunks::<4>();
    let (out4, out_rest) = out[..ys.len()].as_chunks_mut::<4>();
    for (four, out) in fours.iter().zip(out4) {
        if kendall || x.missing || four.iter().any(|y| y.missing) {
            *out = four.map(|y| x.covariance(y, false, kendall, divisor));
        } else {
            let sums = A::sum_cross_dev4(x.mean, x.values, &four.map(|y| y.mean), four.map(|y| y.values));
            *out = sums.map(|sum| (sum / divisor).to_f64());
        }
    }
    for (&y, out) in rest.iter().zip(out_rest) {
        *out = x.covariance(y, false, kendall, divisor);
    }
}

/// `sign(a - b) * sign(c - d)` summed over the pairs of rows of `xx` and
/// `yy`, each once: whole numbers (or NaN, of equal infinities), so
/// binary64 adds them exactly, in any order.
fn kendall_pairs(xx: &[f64], yy: &[f64]) -> f64 {
    let finite = xx.iter().chain(yy).all(|v| v.is_finite());
    let mut sum = 0.0;
    for (k, (&xk, &yk)) in xx.iter().zip(yy).enumerate() {
        let before = xx[..k].iter().zip(&yy[..k]);
        if finite {
            // concordant less discordant
            let mut row = 0i32;
            for (&x1, &y1) in before {
                let (xg, xl, yg, yl) = (xk > x1, xk < x1, yk > y1, yk < y1);
                row += i32::from((xg & yg) | (xl & yl)) - i32::from((xg & yl) | (xl & yg));
            }
            sum += f64::from(row);
        } else {
            for (&x1, &y1) in before {
                sum += r_sign(xk - x1) * r_sign(yk - y1);
            }
        }
    }
    sum
}

/// Kendall's sum over all ordered pairs of rows, each with itself too (NaN
/// for an infinite value).
fn kendall_sum(xx: &[f64], yy: &[f64]) -> f64 {
    if xx.iter().chain(yy).all(|v| v.is_finite()) { 2.0 * kendall_pairs(xx, yy) } else { f64::NAN }
}

// R: stats/src/cov.c:COV_PAIRWISE_BODY. The pair-specific means are
// uncorrected and stay in LDOUBLE. Kendall counts unordered pairs here.
fn pairwise<A: Accumulator>(x: &[f64], y: &[f64], cor: bool, kendall: bool, sd_0: &mut bool) -> f64 {
    if x.len() < 2 {
        return NA_REAL;
    }
    let mut xsd = A::ZERO;
    let mut ysd = A::ZERO;
    let mut sum;
    if kendall {
        sum = A::from_f64(kendall_pairs(x, y));
        if cor {
            xsd = A::from_f64(kendall_pairs(x, x));
            ysd = A::from_f64(kendall_pairs(y, y));
        }
    } else {
        let n = A::from_f64(x.len() as f64);
        let xm = A::ZERO.sum_from(x) / n;
        let ym = A::ZERO.sum_from(y) / n;
        sum = xm.sum_cross_dev(x, ym, y);
        if cor {
            xsd = xm.sum_sq_dev(x);
            ysd = ym.sum_sq_dev(y);
        }
    }
    if cor && (xsd == A::ZERO || ysd == A::ZERO) {
        *sd_0 = true;
        return NA_REAL;
    }
    if !kendall {
        let n1 = A::from_f64((x.len() - 1) as f64);
        sum /= n1;
        if cor {
            xsd /= n1;
            ysd /= n1;
        }
    }
    if cor {
        sum /= xsd.sqrt() * ysd.sqrt();
        sum = clamp_ld(sum);
    }
    sum.to_f64()
}

// Distribute independent columns, never split a reduction. Take the longest
// columns of a symmetric result first. Only plain slices reach the workers.
fn fill_columns(ans: &mut [f64], rows: usize, n: usize, fill: impl Fn(usize, &mut [f64]) + Sync) {
    let threads = robigo_kernels::effective_threads();
    let work = ans.len().saturating_mul(n);
    let columns = ans.chunks_exact_mut(rows).enumerate();
    if threads <= 1 || columns.len() <= 1 || work < robigo_kernels::threshold(2_000_000) {
        for (i, col) in columns {
            fill(i, col);
        }
    } else {
        let count = columns.len();
        let pending = std::sync::Mutex::new(columns.rev());
        robigo_kernels::pool::parallel_scope(count, |_, _| {
            loop {
                let next = pending.lock().unwrap().next();
                let Some((i, col)) = next else { break };
                fill(i, col);
            }
        });
    }
}

#[derive(Clone, Copy)]
struct CovOptions {
    cor: bool,
    kendall: bool,
    pairwise: bool,
    everything: bool,
}

fn cov_matrix<'a, A: Accumulator + Sync>(
    n: usize,
    x: &'a [f64],
    y: Option<&'a [f64]>,
    ans: &mut [f64],
    opts: CovOptions,
) -> bool {
    if n <= 1 || ans.is_empty() {
        ans.fill(NA_REAL);
        return false;
    }
    let CovOptions { cor, kendall, pairwise: pair, everything } = opts;
    let columns = |data: &'a [f64]| {
        data.chunks_exact(n)
            .map(|values: &[f64]| {
                let missing = (everything || pair) && values.iter().any(|v| v.is_nan());
                let mean = if missing {
                    NA_REAL
                } else if pair || kendall {
                    0.0
                } else {
                    cov_mean::<A>(values)
                };
                Column { values, missing, mean }
            })
            .collect::<Vec<_>>()
    };
    let xs = columns(x);
    let ys = y.map(columns);
    let rows = xs.len();
    let mut sd_0 = false;
    let divisor = A::from_f64((n - 1) as f64);

    if pair {
        let mut xx = Vec::new();
        let mut yy = Vec::new();
        for (i, &a) in xs.iter().enumerate() {
            for (j, &b) in ys.as_deref().unwrap_or(&xs[..=i]).iter().enumerate() {
                let (x, y) = if a.missing || b.missing {
                    xx.clear();
                    yy.clear();
                    for (&u, &v) in a.values.iter().zip(b.values) {
                        if !u.is_nan() && !v.is_nan() {
                            xx.push(u);
                            yy.push(v);
                        }
                    }
                    (&xx[..], &yy[..])
                } else {
                    (a.values, b.values)
                };
                let value = pairwise::<A>(x, y, cor, kendall, &mut sd_0);
                ans[i + j * rows] = value;
                if ys.is_none() {
                    ans[j + i * rows] = value;
                }
            }
        }
    } else if let Some(ys) = ys {
        fill_columns(ans, rows, n, |j, col| {
            covariances(ys[j], &xs, col, kendall, divisor);
        });
        if cor {
            let xsd: Vec<_> = xs.iter().map(|a| a.sd(kendall, divisor)).collect();
            for (b, col) in ys.iter().zip(ans.chunks_exact_mut(rows)) {
                if !b.missing {
                    let ysd = b.sd(kendall, divisor);
                    for (i, v) in col.iter_mut().enumerate() {
                        if !xs[i].missing {
                            *v = correlation(*v, xsd[i], ysd, &mut sd_0);
                        }
                    }
                }
            }
        }
    } else {
        fill_columns(ans, rows, n, |i, col| {
            covariances(xs[i], &xs[..i], col, kendall, divisor);
            col[i] = xs[i].covariance(xs[i], true, kendall, divisor);
        });
        let mut sd = Vec::new();
        if cor {
            sd.extend(xs.iter().enumerate().map(|(i, a)| if a.missing { a.mean } else { ans[i + i * rows].sqrt() }));
        }
        for i in 0..rows {
            for j in 0..i {
                let mut value = ans[j + i * rows];
                // R: cov_na_1 checks only has_na[i] here, even if j was missing.
                if cor && !xs[i].missing {
                    value = correlation(value, sd[i], sd[j], &mut sd_0);
                    ans[j + i * rows] = value;
                }
                ans[i + j * rows] = value;
            }
            if cor {
                ans[i + i * rows] = 1.0;
            }
        }
    }
    sd_0
}

fn correlation(cov: f64, xsd: f64, ysd: f64, sd_0: &mut bool) -> f64 {
    if xsd == 0.0 || ysd == 0.0 {
        *sd_0 = true;
        NA_REAL
    } else {
        clamp_f64(cov / (xsd * ysd))
    }
}

// R: stats/src/cov.c:complete1, complete2. Only allocate a mask on the
// first missing value. Pack the shared set of rows once, in source order.
fn complete_rows(n: usize, x: &[f64], y: Option<&[f64]>, na_fail: bool) -> Result<Option<Vec<bool>>, &'static str> {
    let mut keep = None;
    for col in x.chunks_exact(n).chain(y.unwrap_or_default().chunks_exact(n)) {
        for (i, v) in col.iter().enumerate() {
            if v.is_nan() {
                if na_fail {
                    return Err("missing observations in cov/cor");
                }
                keep.get_or_insert_with(|| vec![true; n])[i] = false;
            }
        }
    }
    Ok(keep)
}

fn pack(data: &[f64], keep: &[bool], nobs: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(data.len() / keep.len() * nobs);
    for col in data.chunks_exact(keep.len()) {
        out.extend(col.iter().zip(keep).filter_map(|(&x, &ok)| ok.then_some(x)));
    }
    out
}

fn corcov(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    skendall: Root<'_>,
    cor_flag: bool,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let policy = cx.numeric_policy();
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

    // Materialize non-contiguous ALTREP inputs before borrowing either
    // slice. No runtime calls or safepoints occur during the reductions.
    let materialize = |cx: &mut Cx, input: Root<'_>| {
        if input.bind(cx).as_vector::<f64>().and_then(|v| v.dataptr_or_null()).is_some() {
            Ok(None)
        } else {
            read_real_vec(cx, input).map(Some)
        }
    };
    let x_owned = materialize(cx, x)?;
    let y_owned = y_coerced.map(|yc| materialize(cx, yc)).transpose()?.flatten();
    let slice = |input: Root<'_>| input.bind(cx).as_vector::<f64>().and_then(|v| v.dataptr_or_null()).unwrap();
    let mut xv = x_owned.as_deref().unwrap_or_else(|| slice(x));
    let mut yv = y_coerced.map(|yc| y_owned.as_deref().unwrap_or_else(|| slice(yc)));
    let mut nobs = n;
    let (packed_x, packed_y);
    if !everything && !pair && n != 0 {
        match complete_rows(n, xv, yv, na_fail) {
            Err(message) => return Err(cx.error(message)),
            Ok(None) => {}
            Ok(Some(keep)) => {
                nobs = keep.iter().filter(|&&ok| ok).count();
                if empty_err && nobs == 0 {
                    return Err(cx.error("no complete element pairs"));
                }
                packed_x = pack(xv, &keep, nobs);
                packed_y = yv.map(|ys| pack(ys, &keep, nobs));
                xv = &packed_x;
                yv = packed_y.as_deref();
            }
        }
    }
    let opts = CovOptions { cor: cor_flag, kendall, pairwise: pair, everything };
    let mut ans_buf = vec![0.0; ncx * ncy];
    let sd_0 = by_policy!(policy, cov_matrix(nobs, xv, yv, &mut ans_buf, opts));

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

// R: stats/src/cov.c:cor
pub fn cor(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    kendall: Root<'_>,
) -> RResult<Sexp> {
    corcov(cx, s, x, y, na_method, kendall, true)
}

// R: stats/src/cov.c:cov
pub fn cov(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    na_method: Root<'_>,
    kendall: Root<'_>,
) -> RResult<Sexp> {
    corcov(cx, s, x, y, na_method, kendall, false)
}

#[cfg(test)]
mod tests {
    use super::{kendall_pairs, kendall_sum, r_sign};

    // Reference loops matching GNU R 4.6.2 `stats/src/cov.c` verbatim:
    // - `cov_complete1`/`cov_complete2`/`cov_na_1`/`cov_na_2` sum over all
    //   ordered pairs `(k, j)` including `k == j` (where `Inf - Inf` is `NaN`).
    // - `cov_pairwise1`/`cov_pairwise2` sum over unordered pairs `j < k`.
    fn ref_kendall_sum(xx: &[f64], yy: &[f64]) -> f64 {
        let mut sum = 0.0;
        for k in 0..xx.len() {
            for j in 0..xx.len() {
                sum += r_sign(xx[k] - xx[j]) * r_sign(yy[k] - yy[j]);
            }
        }
        sum
    }

    fn ref_kendall_pairs(xx: &[f64], yy: &[f64]) -> f64 {
        let mut sum = 0.0;
        for k in 0..xx.len() {
            for j in 0..k {
                sum += r_sign(xx[k] - xx[j]) * r_sign(yy[k] - yy[j]);
            }
        }
        sum
    }

    #[test]
    fn kendall_matches_gnu_r_cov_c_on_finite_and_infinite_inputs() {
        let cases: &[(&[f64], &[f64])] = &[
            (&[], &[]),
            (&[1.0, 2.0, 3.0], &[1.0, 2.0, 3.0]),
            (&[1.0, 2.0, 2.0, 4.0], &[4.0, 3.0, 2.0, 1.0]),
            (&[1.0, 2.0, f64::INFINITY], &[1.0, 2.0, 3.0]),
            (&[1.0, f64::NEG_INFINITY, f64::INFINITY], &[1.0, 2.0, 3.0]),
            (&[1.0, f64::INFINITY, f64::INFINITY], &[1.0, 2.0, 3.0]),
            (&[1.0, 2.0, 3.0], &[1.0, f64::NEG_INFINITY, 3.0]),
        ];
        for &(x, y) in cases {
            let got_sum = kendall_sum(x, y);
            let want_sum = ref_kendall_sum(x, y);
            assert_eq!(got_sum.is_nan(), want_sum.is_nan(), "kendall_sum NaN mismatch for {x:?}, {y:?}");
            if !want_sum.is_nan() {
                assert_eq!(got_sum, want_sum, "kendall_sum value mismatch for {x:?}, {y:?}");
            }

            let got_pairs = kendall_pairs(x, y);
            let want_pairs = ref_kendall_pairs(x, y);
            assert_eq!(got_pairs.is_nan(), want_pairs.is_nan(), "kendall_pairs NaN mismatch for {x:?}, {y:?}");
            if !want_pairs.is_nan() {
                assert_eq!(got_pairs, want_pairs, "kendall_pairs value mismatch for {x:?}, {y:?}");
            }
        }
        // Explicitly confirm GNU R `cov.c` semantics: `cov_complete*`/`cov_na_*`
        // (`kendall_sum`) yields NaN on any ±Inf because of the diagonal `k == j`,
        // while `cov_pairwise*` (`kendall_pairs`) yields finite 3.0 for a single Inf.
        assert!(kendall_sum(&[1.0, 2.0, f64::INFINITY], &[1.0, 2.0, 3.0]).is_nan());
        assert_eq!(kendall_pairs(&[1.0, 2.0, f64::INFINITY], &[1.0, 2.0, 3.0]), 3.0);
        assert!(kendall_pairs(&[1.0, f64::INFINITY, f64::INFINITY], &[1.0, 2.0, 3.0]).is_nan());
    }
}
