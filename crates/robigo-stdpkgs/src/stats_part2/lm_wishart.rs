use super::helpers::{
    alloc_int_root, alloc_list_root, alloc_real_matrix, alloc_real_root, as_int, as_lgl, as_real, coerce_real_vec,
    get_list_element, ncols, nrows, read_real_vec,
};
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// R: stats/src/lm.c:Cdqrls
#[cold]
pub fn cdqrls(cx: &mut Cx, s: Scope<'_>, sx: Root<'_>, sy: Root<'_>, stol: Root<'_>, schk: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
        cx.unique_mut::<f64>(r)?.as_mut_slice().copy_from_slice(&qr_data);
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
        cx.unique_mut::<f64>(r)?.as_mut_slice().copy_from_slice(&rsd_data);
        r
    } else {
        alloc_real_root(cx, s, &rsd_data)?
    };

    let eff_root = if sy.bind(cx).sexptype() == REALSXP {
        let o = s.out(cx);
        let r = o.root();
        cx.shallow_duplicate(sy, o)?;
        cx.unique_mut::<f64>(r)?.as_mut_slice().copy_from_slice(&eff_data);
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

// R: stats/src/influence.c:influence
#[cold]
pub fn influence(cx: &mut Cx, s: Scope<'_>, mqr: Root<'_>, se: Root<'_>, stol: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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

#[inline]
fn dot_f64(a: &[f64], b: &[f64]) -> f64 {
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

#[inline]
fn axpy_f64(y: &mut [f64], x: &[f64], alpha: f64) {
    debug_assert_eq!(y.len(), x.len());
    let mut cy = y.chunks_exact_mut(4);
    let mut cx = x.chunks_exact(4);
    for (dy, dx) in cy.by_ref().zip(cx.by_ref()) {
        dy[0] += dx[0] * alpha;
        dy[1] += dx[1] * alpha;
        dy[2] += dx[2] * alpha;
        dy[3] += dx[3] * alpha;
    }
    for (dy, &dx) in cy.into_remainder().iter_mut().zip(cx.remainder()) {
        *dy += dx * alpha;
    }
}

/// Upper-triangular matrix product `prod = tmp * U`, where both `tmp` and `U`
/// are column-major `p x p` upper-triangular matrices. Only writes the upper
/// triangle of `prod` (caller keeps lower triangle of `prod` zeroed).
fn dtrmm_uu_right(p: usize, tmp: &[f64], u: &[f64], prod: &mut [f64]) {
    let mut col = 0usize;
    while col + 4 <= p {
        let c0 = col;
        let c1 = col + 1;
        let c2 = col + 2;
        let c3 = col + 3;
        let (p0, rest) = prod[c0 * p..].split_at_mut(p);
        let (p1, rest) = rest.split_at_mut(p);
        let (p2, rest) = rest.split_at_mut(p);
        let p3 = &mut rest[..p];
        p0[..=c0].fill(0.0);
        p1[..=c1].fill(0.0);
        p2[..=c2].fill(0.0);
        p3[..=c3].fill(0.0);

        for k in 0..=c0 {
            let tk = &tmp[k * p..k * p + k + 1];
            let u0 = u[k + c0 * p];
            let u1 = u[k + c1 * p];
            let u2 = u[k + c2 * p];
            let u3 = u[k + c3 * p];
            let mut r = 0usize;
            let n4 = (k + 1) & !3;
            while r < n4 {
                let t0 = tk[r];
                let t1 = tk[r + 1];
                let t2 = tk[r + 2];
                let t3 = tk[r + 3];
                p0[r] += t0 * u0;
                p0[r + 1] += t1 * u0;
                p0[r + 2] += t2 * u0;
                p0[r + 3] += t3 * u0;
                p1[r] += t0 * u1;
                p1[r + 1] += t1 * u1;
                p1[r + 2] += t2 * u1;
                p1[r + 3] += t3 * u1;
                p2[r] += t0 * u2;
                p2[r + 1] += t1 * u2;
                p2[r + 2] += t2 * u2;
                p2[r + 3] += t3 * u2;
                p3[r] += t0 * u3;
                p3[r + 1] += t1 * u3;
                p3[r + 2] += t2 * u3;
                p3[r + 3] += t3 * u3;
                r += 4;
            }
            while r <= k {
                let t = tk[r];
                p0[r] += t * u0;
                p1[r] += t * u1;
                p2[r] += t * u2;
                p3[r] += t * u3;
                r += 1;
            }
        }
        // Remaining triangular tail for columns c1, c2, c3.
        {
            let k = c1;
            let tk = &tmp[k * p..k * p + k + 1];
            axpy_f64(&mut p1[..=k], tk, u[k + c1 * p]);
            axpy_f64(&mut p2[..=k], tk, u[k + c2 * p]);
            axpy_f64(&mut p3[..=k], tk, u[k + c3 * p]);
        }
        {
            let k = c2;
            let tk = &tmp[k * p..k * p + k + 1];
            axpy_f64(&mut p2[..=k], tk, u[k + c2 * p]);
            axpy_f64(&mut p3[..=k], tk, u[k + c3 * p]);
        }
        {
            let k = c3;
            let tk = &tmp[k * p..k * p + k + 1];
            axpy_f64(&mut p3[..=k], tk, u[k + c3 * p]);
        }
        col += 4;
    }
    while col < p {
        let pc = &mut prod[col * p..col * p + col + 1];
        pc.fill(0.0);
        for k in 0..=col {
            let tk = &tmp[k * p..k * p + k + 1];
            axpy_f64(&mut pc[..=k], tk, u[k + col * p]);
        }
        col += 1;
    }
}

fn dpotrf_upper(n: usize, a: &mut [f64]) -> usize {
    for j in 0..n {
        let col_j_off = j * n;
        let ajj = a[col_j_off + j] - dot_f64(&a[col_j_off..col_j_off + j], &a[col_j_off..col_j_off + j]);
        if ajj <= 0.0 || ajj.is_nan() {
            a[col_j_off + j] = ajj;
            return j + 1;
        }
        let diag = ajj.sqrt();
        a[col_j_off + j] = diag;
        let inv_diag = 1.0 / diag;
        let (left, right) = a.split_at_mut((j + 1) * n);
        let col_j = &left[col_j_off..col_j_off + j];
        for col in (j + 1)..n {
            let c_off = (col - (j + 1)) * n;
            let sum = right[c_off + j] - dot_f64(col_j, &right[c_off..c_off + j]);
            right[c_off + j] = sum * inv_diag;
        }
    }
    0
}

// R: stats/src/rWishart.c:rWishart
pub fn r_wishart(cx: &mut Cx, s: Scope<'_>, sns: Root<'_>, snu: Root<'_>, scal: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
    let u_all_finite = nu.is_finite()
        && nu < 1.0e150
        && (0..p).all(|col| sc_cp[col * p..col * p + col + 1].iter().all(|v| v.is_finite()));
    let blas_mode =
        if u_all_finite { robigo_numerics::blas::BlasMode::Finite } else { robigo_numerics::blas::BlasMode::Full };

    let n_u = n as usize;
    let mut out = vec![0.0f64; psqr * n_u];
    let mut tmp = vec![0.0f64; psqr];
    let mut prod = vec![0.0f64; psqr];

    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    robigo_rtbuiltins::rng::with_rng(cx, |rng| {
        for sample in 0..n_u {
            // std_rWishart_factor(nu, p, upper = 1, tmp) — exact GNU R RNG draw order.
            // Lower triangle of `tmp` remains 0.0 across samples.
            for j in 0..p {
                tmp[j * (p + 1)] = robigo_numerics::rand::rchisq(rng, nu - j as f64).sqrt();
                for i in 0..j {
                    tmp[i + j * p] = rng.norm_rand();
                }
            }
            // dtrmm("R", "U", "N", "N"): prod = tmp * U (both upper triangular).
            // Lower triangle of `prod` remains 0.0 across samples.
            dtrmm_uu_right(p, &tmp, &sc_cp, &mut prod);

            // dsyrk("U", "T"): ansj = prod^T * prod via blocked AVX2 BLAS, then symmetrize.
            let ansj = &mut out[sample * psqr..(sample + 1) * psqr];
            robigo_kernels::blas::dsyrk_upper(blas_mode, true, p, p, &prod, p, ansj, p, None);
            for i in 1..p {
                for k in 0..i {
                    ansj[i + k * p] = ansj[k + i * p];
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
