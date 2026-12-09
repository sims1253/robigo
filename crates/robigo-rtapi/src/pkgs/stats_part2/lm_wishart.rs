//! Pure-Rust port of GNU R 4.6.2's linear model, influence, and Wishart C routines:
//! - `lm.c` (`Cdqrls`) — uses `robigo_numerics::linpack::dqrls`
//! - `influence.c` (`influence`) — uses `crate::stats_kernels::lminfl::lminfl`
//! - `rWishart.c` (`rWishart`) — pure-Rust Cholesky (`dpotrf`), `dtrmm`, `dsyrk`

use super::helpers::{
    alloc_int_root, alloc_list_root, alloc_real_matrix, alloc_real_root, as_int, as_lgl, as_real, coerce_real_vec,
    get_list_element, ncols, nrows, read_real_vec,
};
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// =========================================================================
// lm.c: Cdqrls
// =========================================================================

/// `.Call(C_Cdqrls, x, y, tol, chk)`
// R: stats/src/lm.c:Cdqrls
#[cold]
pub(crate) fn cdqrls(
    cx: &mut Cx,
    s: Scope<'_>,
    sx: Root<'_>,
    sy: Root<'_>,
    stol: Root<'_>,
    schk: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let rtol = as_real(cx, stol)?;
    let check = as_lgl(cx, schk) == 1;

    let dim_val = robigo_rtbuiltins::attrib::get_value(sx.bind(cx), b"dim");
    let (n, p) = match dim_val.and_then(|d| d.as_vector::<i32>()).filter(|iv| iv.len() == 2) {
        Some(iv) => (iv.get(0).max(0) as usize, iv.get(1).max(0) as usize),
        None => {
            if check {
                return Err(cx.error("'x' is not a matrix"));
            }
            return Err(cx.error("'x' is not a matrix"));
        }
    };
    let y_len = sy.bind(cx).len().unwrap_or(0);
    let ny = y_len.checked_div(n).unwrap_or(0);
    if check && n * ny != y_len {
        return Err(cx.error(&format!("dimensions of 'x' ({n},{p}) and 'y' ({y_len}) do not match")));
    }

    let x_vec = if sx.bind(cx).sexptype() != REALSXP { coerce_real_vec(cx, s, sx)? } else { read_real_vec(cx, sx)? };
    let y_vec = if sy.bind(cx).sexptype() != REALSXP { coerce_real_vec(cx, s, sy)? } else { read_real_vec(cx, sy)? };

    for &v in &x_vec {
        if !v.is_finite() {
            return Err(cx.error("NA/NaN/Inf in 'x'"));
        }
    }
    for &v in &y_vec {
        if !v.is_finite() {
            return Err(cx.error("NA/NaN/Inf in 'y'"));
        }
    }

    let mut qr_data = x_vec;
    let mut coef_data = vec![0.0f64; p * ny];
    let mut rsd_data = y_vec.clone();
    let mut eff_data = y_vec.clone();
    let mut pivot: Vec<i32> = (1..=p as i32).collect();
    let mut qraux = vec![0.0f64; p];
    let mut work = vec![0.0f64; 2 * p];

    let rank = robigo_numerics::linpack::dqrls(
        &mut qr_data,
        n,
        p,
        &y_vec,
        ny,
        rtol,
        &mut coef_data,
        &mut rsd_data,
        &mut eff_data,
        &mut pivot,
        &mut qraux,
        &mut work,
    );
    let pivoted = pivot.iter().enumerate().any(|(i, &pv)| pv != (i + 1) as i32);

    // Duplicate `x` and `y` attributes onto `qr`, `residuals`, `effects` when x/y were REALSXP
    let qr_root = if sx.bind(cx).sexptype() == REALSXP {
        let o = s.out(cx);
        let r = o.root();
        cx.shallow_duplicate(sx, o)?;
        for (i, &v) in qr_data.iter().enumerate() {
            cx.set_plain_shared::<f64>(r, i, v)?;
        }
        r
    } else {
        alloc_real_root(cx, s, &qr_data)?
    };

    let coef_root =
        if ny > 1 { alloc_real_matrix(cx, s, p, ny, &coef_data)? } else { alloc_real_root(cx, s, &coef_data)? };

    let res_root = if sy.bind(cx).sexptype() == REALSXP {
        let o = s.out(cx);
        let r = o.root();
        cx.shallow_duplicate(sy, o)?;
        for (i, &v) in rsd_data.iter().enumerate() {
            cx.set_plain_shared::<f64>(r, i, v)?;
        }
        r
    } else {
        alloc_real_root(cx, s, &rsd_data)?
    };

    let eff_root = if sy.bind(cx).sexptype() == REALSXP {
        let o = s.out(cx);
        let r = o.root();
        cx.shallow_duplicate(sy, o)?;
        for (i, &v) in eff_data.iter().enumerate() {
            cx.set_plain_shared::<f64>(r, i, v)?;
        }
        r
    } else {
        alloc_real_root(cx, s, &eff_data)?
    };

    let rank_root = alloc_int_root(cx, s, &[rank as i32])?;
    let pivot_root = alloc_int_root(cx, s, &pivot)?;
    let qraux_root = alloc_real_root(cx, s, &qraux)?;
    // ScalarLogical(pivoted): the shared value
    let pivoted_root = s.root(cx, cx.logical_value(pivoted as i32));

    let ans = alloc_list_root(
        cx,
        s,
        &[qr_root, coef_root, res_root, eff_root, rank_root, pivot_root, qraux_root, stol, pivoted_root],
        Some(&[b"qr", b"coefficients", b"residuals", b"effects", b"rank", b"pivot", b"qraux", b"tol", b"pivoted"]),
    )?;
    Ok(ans.bind(cx).sexp())
}

// =========================================================================
// influence.c: influence
// =========================================================================

/// `.Call(C_influence, mqr, e, tol)`
// R: stats/src/influence.c:influence
#[cold]
pub(crate) fn influence(cx: &mut Cx, s: Scope<'_>, mqr: Root<'_>, se: Root<'_>, stol: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let Some(sqr) = get_list_element(cx, s, mqr, b"qr") else {
        return Err(cx.error("invalid 'mqr' argument"));
    };
    let Some(sqraux) = get_list_element(cx, s, mqr, b"qraux") else {
        return Err(cx.error("invalid 'mqr' argument"));
    };
    let Some(srank) = get_list_element(cx, s, mqr, b"rank") else {
        return Err(cx.error("invalid 'mqr' argument"));
    };

    let n = nrows(cx, sqr)?.max(0) as usize;
    let k = as_int(cx, srank)?.max(0) as usize;
    let q = ncols(cx, se)?.max(0) as usize;
    let tol = as_real(cx, stol)?;

    let mut qr = read_real_vec(cx, sqr)?;
    let qraux = read_real_vec(cx, sqraux)?;
    let e = read_real_vec(cx, se)?;

    let mut hat = vec![0.0f64; n];
    let mut sigma = vec![0.0f64; n * q];
    crate::stats_kernels::lminfl::lminfl(&mut qr, n, n, k, q, &qraux, &e, &mut hat, &mut sigma, tol);
    for h in &mut hat {
        if *h > 1.0 - tol {
            *h = 1.0;
        }
    }

    let r_hat = alloc_real_root(cx, s, &hat)?;
    let r_sigma = alloc_real_matrix(cx, s, n, q, &sigma)?;
    let ans = alloc_list_root(cx, s, &[r_hat, r_sigma], Some(&[b"hat", b"sigma"]))?;
    Ok(ans.bind(cx).sexp())
}

// =========================================================================
// rWishart.c: rWishart (pure-Rust Cholesky + dtrmm + dsyrk)
// =========================================================================

/// Pure-Rust upper-triangular Cholesky factorization `A = U^T U` (LAPACK `dpotrf("U", ...)`).
/// Returns `0` on success, or `k > 0` if leading minor of order `k` is not positive definite.
fn dpotrf_upper(n: usize, a: &mut [f64]) -> usize {
    for j in 0..n {
        let mut ajj = a[j + j * n];
        for k in 0..j {
            let v = a[k + j * n];
            ajj -= v * v;
        }
        if ajj <= 0.0 || ajj.is_nan() {
            a[j + j * n] = ajj;
            return j + 1;
        }
        ajj = ajj.sqrt();
        a[j + j * n] = ajj;
        for col in (j + 1)..n {
            let mut sum = a[j + col * n];
            for k in 0..j {
                sum -= a[k + j * n] * a[k + col * n];
            }
            a[j + col * n] = sum / ajj;
        }
    }
    0
}

/// `.Call(C_rWishart, ns, nu, scal)`
// R: stats/src/rWishart.c:rWishart
#[cold]
pub(crate) fn r_wishart(cx: &mut Cx, s: Scope<'_>, sns: Root<'_>, snu: Root<'_>, scal: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let dim_val = robigo_rtbuiltins::attrib::get_value(scal.bind(cx), b"dim");
    let is_mat = dim_val.and_then(|d| d.as_vector::<i32>()).is_some_and(|iv| iv.len() == 2);
    let (d0, d1) = if is_mat {
        let iv = dim_val.unwrap().as_vector::<i32>().unwrap();
        (iv.get(0), iv.get(1))
    } else {
        (0, 0)
    };
    if !is_mat || scal.bind(cx).sexptype() != REALSXP || d0 != d1 {
        return Err(cx.error("'scal' must be a square, real matrix"));
    }
    let p = d0.max(0) as usize;
    let mut n = as_int(cx, sns)?;
    if n <= 0 {
        n = 1;
    }
    let nu = as_real(cx, snu)?;
    if nu < p as f64 || p == 0 {
        return Err(cx.error("inconsistent degrees of freedom and dimension"));
    }

    let mut sc_cp = read_real_vec(cx, scal)?;
    let psqr = p * p;
    let info = dpotrf_upper(p, &mut sc_cp);
    if info != 0 {
        return Err(cx.error("'scal' matrix is not positive-definite"));
    }

    let n_u = n as usize;
    let mut out = vec![0.0f64; psqr * n_u];
    let mut tmp = vec![0.0f64; psqr];
    let mut prod = vec![0.0f64; psqr];

    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    robigo_rtbuiltins::rng::with_rng(cx, |rng| {
        for sample in 0..n_u {
            // std_rWishart_factor(nu, p, upper = 1, tmp)
            tmp.fill(0.0);
            for j in 0..p {
                tmp[j * (p + 1)] = robigo_numerics::rand::rchisq(rng, nu - j as f64).sqrt();
                for i in 0..j {
                    tmp[i + j * p] = rng.norm_rand();
                }
            }
            // dtrmm("R", "U", "N", "N"): prod = tmp * U (U = upper triangle of sc_cp)
            prod.fill(0.0);
            for col in 0..p {
                for k in 0..=col {
                    let u_kc = sc_cp[k + col * p];
                    for row in 0..p {
                        prod[row + col * p] += tmp[row + k * p] * u_kc;
                    }
                }
            }
            // dsyrk("U", "T"): ansj = prod^T * prod, then symmetrize
            let ansj = &mut out[sample * psqr..(sample + 1) * psqr];
            for col in 0..p {
                for row in 0..=col {
                    let mut sum = 0.0;
                    for k in 0..p {
                        sum += prod[k + row * p] * prod[k + col * p];
                    }
                    ansj[row + col * p] = sum;
                    ansj[col + row * p] = sum;
                }
            }
        }
    });
    robigo_rtbuiltins::rng::put_rng_state(cx)?;

    let ans = alloc_real_root(cx, s, &out)?;
    let dim = alloc_int_root(cx, s, &[p as i32, p as i32, n])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, ans, b"dim", dim)?;
    Ok(ans.bind(cx).sexp())
}
