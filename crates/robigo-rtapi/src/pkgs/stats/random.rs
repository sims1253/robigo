//! Pure-Rust port of GNU R 4.6.2's `stats/src/random.c` and `stats/src/rcont.c`:
//! `do_r*` random variate generators, `do_rmultinom`, `r2dtable`, and `rcont2`.

use super::common::*;
use robigo_heap::{NA_INTEGER, NA_REAL};
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::rng::Rng;
use robigo_numerics::{gamma, hyper, rand as nr};
use robigo_rtbuiltins::rng::{get_rng_state, put_rng_state, with_rng};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

/// GNU R's `R_XLEN_T_MAX` on 64-bit platforms (`2^52`).
const R_XLEN_T_MAX: f64 = 4_503_599_627_370_496.0;

#[cold]
fn result_length(cx: &mut Cx, length_arg: Root<'_>) -> RResult<usize> {
    if !is_vector(cx, length_arg) {
        return Err(cx.error("invalid arguments"));
    }
    let len = xlength(cx, length_arg)?;
    if len == 1 {
        let dn = as_real(cx, length_arg)?;
        if dn.is_nan() || dn < 0.0 || dn > R_XLEN_T_MAX {
            return Err(cx.error("invalid arguments"));
        }
        Ok(dn as usize)
    } else {
        Ok(len)
    }
}

#[cold]
fn fill_with_nas<'s>(cx: &mut Cx, s: Scope<'s>, n: usize, ty: u8) -> RResult<Root<'s>> {
    let ans = if ty == INTSXP {
        let r = alloc_int(cx, s, n)?;
        cx.owned_mut::<i32>(r)?.as_mut_slice().fill(NA_INTEGER);
        r
    } else {
        let r = alloc_real(cx, s, n)?;
        cx.owned_mut::<f64>(r)?.as_mut_slice().fill(NA_REAL);
        r
    };
    cx.warning("NAs produced")?;
    Ok(ans)
}

#[cold]
fn random1(
    cx: &mut Cx,
    s: Scope<'_>,
    sn: Root<'_>,
    sa: Root<'_>,
    ty: u8,
    mut f: impl FnMut(&mut Rng, f64) -> f64,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if !is_numeric(cx, sa) {
        return Err(cx.error("invalid arguments"));
    }
    let n = result_length(cx, sn)?;
    if n == 0 {
        let x = if ty == INTSXP { alloc_int(cx, s, 0)? } else { alloc_real(cx, s, 0)? };
        return Ok(sexp(cx, x));
    }
    let na = xlength(cx, sa)?;
    if na < 1 {
        let x = fill_with_nas(cx, s, n, ty)?;
        return Ok(sexp(cx, x));
    }
    let sa = coerce_vec(cx, s, sa, REALSXP)?;
    let ra = read_real_vec(cx, sa)?;
    let res = if ty == INTSXP { alloc_int(cx, s, n)? } else { alloc_real(cx, s, n)? };
    get_rng_state(cx)?;
    let mut naflag = false;
    let res = if ty == INTSXP {
        let mut overflow_at: Option<(usize, f64)> = None;
        for i in 0..n {
            let rx = with_rng(cx, |rng| f(rng, ra[i % na]));
            if rx.is_nan() {
                naflag = true;
                cx.set_plain_shared(res, i, NA_INTEGER)?;
            } else if rx > i32::MAX as f64 || rx <= i32::MIN as f64 {
                overflow_at = Some((i, rx));
                break;
            } else {
                cx.set_plain_shared(res, i, rx as i32)?;
            }
        }
        if let Some((i0, first_rx)) = overflow_at {
            let rv = alloc_real(cx, s, n)?;
            let prev = read_int_vec(cx, res)?;
            for (i, &v) in prev.iter().take(i0).enumerate() {
                cx.set_plain_shared(rv, i, if v == NA_INTEGER { NA_REAL } else { v as f64 })?;
            }
            cx.set_plain_shared(rv, i0, first_rx)?;
            for i in (i0 + 1)..n {
                let rx = with_rng(cx, |rng| f(rng, ra[i % na]));
                if rx.is_nan() {
                    naflag = true;
                }
                cx.set_plain_shared(rv, i, rx)?;
            }
            rv
        } else {
            res
        }
    } else {
        for i in 0..n {
            let rx = with_rng(cx, |rng| f(rng, ra[i % na]));
            if rx.is_nan() {
                naflag = true;
            }
            cx.set_plain_shared(res, i, rx)?;
        }
        res
    };
    flush_nmath(cx)?;
    if naflag {
        cx.warning("NAs produced")?;
    }
    put_rng_state(cx)?;
    Ok(sexp(cx, res))
}

#[cold]
fn random2(
    cx: &mut Cx,
    s: Scope<'_>,
    sn: Root<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    ty: u8,
    mut f: impl FnMut(&mut Cx, f64, f64) -> RResult<f64>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) {
        return Err(cx.error("invalid arguments"));
    }
    let n = result_length(cx, sn)?;
    if n == 0 {
        let x = if ty == INTSXP { alloc_int(cx, s, 0)? } else { alloc_real(cx, s, 0)? };
        return Ok(sexp(cx, x));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    if na < 1 || nb < 1 {
        let x = fill_with_nas(cx, s, n, ty)?;
        return Ok(sexp(cx, x));
    }
    let sa = coerce_vec(cx, s, sa, REALSXP)?;
    let sb = coerce_vec(cx, s, sb, REALSXP)?;
    let ra = read_real_vec(cx, sa)?;
    let rb = read_real_vec(cx, sb)?;
    let res = if ty == INTSXP { alloc_int(cx, s, n)? } else { alloc_real(cx, s, n)? };
    get_rng_state(cx)?;
    let mut naflag = false;
    let res = if ty == INTSXP {
        let mut overflow_at: Option<(usize, f64)> = None;
        for i in 0..n {
            let rx = f(cx, ra[i % na], rb[i % nb])?;
            if rx.is_nan() {
                naflag = true;
                cx.set_plain_shared(res, i, NA_INTEGER)?;
            } else if rx > i32::MAX as f64 || rx <= i32::MIN as f64 {
                overflow_at = Some((i, rx));
                break;
            } else {
                cx.set_plain_shared(res, i, rx as i32)?;
            }
        }
        if let Some((i0, first_rx)) = overflow_at {
            let rv = alloc_real(cx, s, n)?;
            let prev = read_int_vec(cx, res)?;
            for (i, &v) in prev.iter().take(i0).enumerate() {
                cx.set_plain_shared(rv, i, if v == NA_INTEGER { NA_REAL } else { v as f64 })?;
            }
            cx.set_plain_shared(rv, i0, first_rx)?;
            for i in (i0 + 1)..n {
                let rx = f(cx, ra[i % na], rb[i % nb])?;
                if rx.is_nan() {
                    naflag = true;
                }
                cx.set_plain_shared(rv, i, rx)?;
            }
            rv
        } else {
            res
        }
    } else {
        for i in 0..n {
            let rx = f(cx, ra[i % na], rb[i % nb])?;
            if rx.is_nan() {
                naflag = true;
            }
            cx.set_plain_shared(res, i, rx)?;
        }
        res
    };
    flush_nmath(cx)?;
    if naflag {
        cx.warning("NAs produced")?;
    }
    put_rng_state(cx)?;
    Ok(sexp(cx, res))
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn random3(
    cx: &mut Cx,
    s: Scope<'_>,
    sn: Root<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
    ty: u8,
    mut f: impl FnMut(&mut Rng, f64, f64, f64) -> f64,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if !is_numeric(cx, sa) || !is_numeric(cx, sb) || !is_numeric(cx, sc) {
        return Err(cx.error("invalid arguments"));
    }
    let n = result_length(cx, sn)?;
    if n == 0 {
        let x = if ty == INTSXP { alloc_int(cx, s, 0)? } else { alloc_real(cx, s, 0)? };
        return Ok(sexp(cx, x));
    }
    let na = xlength(cx, sa)?;
    let nb = xlength(cx, sb)?;
    let nc = xlength(cx, sc)?;
    if na < 1 || nb < 1 || nc < 1 {
        let x = fill_with_nas(cx, s, n, ty)?;
        return Ok(sexp(cx, x));
    }
    let sa = coerce_vec(cx, s, sa, REALSXP)?;
    let sb = coerce_vec(cx, s, sb, REALSXP)?;
    let sc = coerce_vec(cx, s, sc, REALSXP)?;
    let ra = read_real_vec(cx, sa)?;
    let rb = read_real_vec(cx, sb)?;
    let rc = read_real_vec(cx, sc)?;
    let res = if ty == INTSXP { alloc_int(cx, s, n)? } else { alloc_real(cx, s, n)? };
    get_rng_state(cx)?;
    let mut naflag = false;
    let res = if ty == INTSXP {
        let mut overflow_at: Option<(usize, f64)> = None;
        for i in 0..n {
            let rx = with_rng(cx, |rng| f(rng, ra[i % na], rb[i % nb], rc[i % nc]));
            if rx.is_nan() {
                naflag = true;
                cx.set_plain_shared(res, i, NA_INTEGER)?;
            } else if rx > i32::MAX as f64 || rx <= i32::MIN as f64 {
                overflow_at = Some((i, rx));
                break;
            } else {
                cx.set_plain_shared(res, i, rx as i32)?;
            }
        }
        if let Some((i0, first_rx)) = overflow_at {
            let rv = alloc_real(cx, s, n)?;
            let prev = read_int_vec(cx, res)?;
            for (i, &v) in prev.iter().take(i0).enumerate() {
                cx.set_plain_shared(rv, i, if v == NA_INTEGER { NA_REAL } else { v as f64 })?;
            }
            cx.set_plain_shared(rv, i0, first_rx)?;
            for i in (i0 + 1)..n {
                let rx = with_rng(cx, |rng| f(rng, ra[i % na], rb[i % nb], rc[i % nc]));
                if rx.is_nan() {
                    naflag = true;
                }
                cx.set_plain_shared(rv, i, rx)?;
            }
            rv
        } else {
            res
        }
    } else {
        for i in 0..n {
            let rx = with_rng(cx, |rng| f(rng, ra[i % na], rb[i % nb], rc[i % nc]));
            if rx.is_nan() {
                naflag = true;
            }
            cx.set_plain_shared(res, i, rx)?;
        }
        res
    };
    flush_nmath(cx)?;
    if naflag {
        cx.warning("NAs produced")?;
    }
    put_rng_state(cx)?;
    Ok(sexp(cx, res))
}

macro_rules! def_rand1 {
    ($fn_name:ident, $ty:expr, $target:path) => {
        #[cold]
        pub(super) fn $fn_name(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>) -> RResult<Sexp> {
            random1(cx, s, sn, sa, $ty, $target)
        }
    };
}

def_rand1!(do_rchisq, REALSXP, nr::rchisq);
def_rand1!(do_rexp, REALSXP, nr::rexp);
def_rand1!(do_rgeom, INTSXP, nr::rgeom);
def_rand1!(do_rpois, INTSXP, nr::rpois);
def_rand1!(do_rt, REALSXP, nr::rt);
def_rand1!(do_rsignrank, INTSXP, nr::rsignrank);

macro_rules! def_rand2 {
    ($fn_name:ident, $ty:expr, $target:path) => {
        #[cold]
        pub(super) fn $fn_name(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
            random2(cx, s, sn, sa, sb, $ty, |cx, a, b| Ok(with_rng(cx, |rng| $target(rng, a, b))))
        }
    };
}

def_rand2!(do_rbeta, REALSXP, nr::rbeta);
def_rand2!(do_rbinom, INTSXP, nr::rbinom);
def_rand2!(do_rcauchy, REALSXP, nr::rcauchy);
def_rand2!(do_rf, REALSXP, nr::rf);
def_rand2!(do_rgamma, REALSXP, nr::rgamma);
def_rand2!(do_rlnorm, REALSXP, nr::rlnorm);
def_rand2!(do_rlogis, REALSXP, nr::rlogis);
def_rand2!(do_rnbinom, INTSXP, nr::rnbinom);
def_rand2!(do_rnorm, REALSXP, nr::rnorm);
def_rand2!(do_runif, REALSXP, nr::runif);
def_rand2!(do_rweibull, REALSXP, nr::rweibull);
def_rand2!(do_rnchisq, REALSXP, nr::rnchisq);
def_rand2!(do_rnbinom_mu, REALSXP, nr::rnbinom_mu);

// R 4.6.2: nmath/wilcox.c:rwilcox checks `m + n > INT_MAX`.
#[cold]
pub(super) fn do_rwilcox(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
    random2(cx, s, sn, sa, sb, INTSXP, |cx, m, n| {
        if !(m.is_nan() || n.is_nan()) {
            let mf = robigo_numerics::r_forceint(m);
            let nf = robigo_numerics::r_forceint(n);
            if mf > 0.0 && nf > 0.0 && mf + nf > i32::MAX as f64 {
                return Err(cx.error(&format!("m+n({}) > INT_MAX", robigo_numerics::fmt_g(mf + nf))));
            }
        }
        Ok(with_rng(cx, |rng| nr::rwilcox(rng, m, n)))
    })
}

/// R 4.6.2: `nmath/rhyper.c:rhyper` large-population branch (`N > INT_MAX || k >= INT_MAX`).
#[cold]
fn rhyper_462(rng: &mut Rng, nn1in: f64, nn2in: f64, kkin: f64) -> f64 {
    if !nn1in.is_finite() || !nn2in.is_finite() || !kkin.is_finite() {
        robigo_numerics::ml_warning(robigo_numerics::ME_DOMAIN, "rhyper");
        return f64::NAN;
    }
    let nn1 = robigo_numerics::r_forceint(nn1in);
    let nn2 = robigo_numerics::r_forceint(nn2in);
    let kk = robigo_numerics::r_forceint(kkin);
    let n = nn1 + nn2;
    if nn1 < 0.0 || nn2 < 0.0 || kk < 0.0 || kk > n {
        robigo_numerics::ml_warning(robigo_numerics::ME_DOMAIN, "rhyper");
        return f64::NAN;
    }
    if n > i32::MAX as f64 || kk >= i32::MAX as f64 {
        if kk == 1.0 {
            return nr::rbinom(rng, kk, nn1 / n);
        }
        return hyper::qhyper(rng.unif_rand(), nn1, nn2, kk, false, false);
    }
    if nn1 == 0.0 || kk == 0.0 {
        return 0.0;
    }
    if nn2 == 0.0 {
        return kk;
    }
    if kk == n {
        return nn1;
    }
    hyper::rhyper(rng, nn1in, nn2in, kkin)
}

#[cold]
pub(super) fn do_rhyper(
    cx: &mut Cx,
    s: Scope<'_>,
    sn: Root<'_>,
    sa: Root<'_>,
    sb: Root<'_>,
    sc: Root<'_>,
) -> RResult<Sexp> {
    random3(cx, s, sn, sa, sb, sc, INTSXP, rhyper_462)
}

#[cold]
fn fixup_prob(cx: &mut Cx, p: &mut [f64]) -> RResult<()> {
    let mut sum = 0.0;
    let mut npos = 0usize;
    for &pi in p.iter() {
        if !pi.is_finite() {
            return Err(cx.error("NA in probability vector"));
        }
        if pi < 0.0 {
            return Err(cx.error("negative probability"));
        }
        if pi > 0.0 {
            npos += 1;
            sum += pi;
        }
    }
    if npos == 0 {
        return Err(cx.error("no positive probabilities"));
    }
    for pi in p.iter_mut() {
        *pi /= sum;
    }
    Ok(())
}

/// `.Call(C_rmultinom, n, size, prob)`
// R: stats/src/random.c:do_rmultinom
#[cold]
pub(super) fn do_rmultinom(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, ssize: Root<'_>, prob: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = as_integer(cx, sn)?;
    let size = as_integer(cx, ssize)?;
    if n == NA_INTEGER || n < 0 {
        return Err(cx.error("invalid first argument 'n'"));
    }
    if size == NA_INTEGER || size < 0 {
        return Err(cx.error("invalid second argument 'size'"));
    }
    let prob = coerce_vec(cx, s, prob, REALSXP)?;
    let mut p = read_real_vec(cx, prob)?;
    let k = p.len();
    fixup_prob(cx, &mut p)?;

    let nu = n as usize;
    let ans = alloc_matrix_int(cx, s, k, nu)?;
    get_rng_state(cx)?;
    for i in 0..nu {
        let mut draw = vec![0i32; k];
        rmultinom_one(cx, size, &p, &mut draw)?;
        for (j, &val) in draw.iter().enumerate() {
            cx.set_plain_shared(ans, i * k + j, val)?;
        }
    }
    flush_nmath(cx)?;
    put_rng_state(cx)?;

    if let Some(nms) = get_attrib(cx, s, prob, b"names")? {
        let dimnms = alloc_list(cx, s, 2)?;
        set_vec_elt(cx, dimnms, 0, nms)?;
        set_attrib(cx, ans, b"dimnames", dimnms)?;
    }
    Ok(sexp(cx, ans))
}

/// Port of `nmath/rmultinom.c:rmultinom` (with `LDouble` accumulation and probability-sum check).
// R: nmath/rmultinom.c:rmultinom
#[cold]
fn rmultinom_one(cx: &mut Cx, mut n: i32, prob: &[f64], rn: &mut [i32]) -> RResult<()> {
    let k = prob.len();
    if k == 0 {
        return Ok(());
    }
    let mut p_tot = LDouble::from(0.0);
    for (idx, &pi) in prob.iter().enumerate() {
        if !pi.is_finite() || !(0.0..=1.0).contains(&pi) {
            rn[idx] = NA_INTEGER;
            cx.warning("NAs produced")?;
            return Ok(());
        }
        p_tot += LDouble::from(pi);
        rn[idx] = 0;
    }
    if ((p_tot - LDouble::from(1.0)).to_f64()).abs() > 1e-7 {
        return Err(cx.error(&format!("rbinom: probability sum should be 1, but is {}", p_tot.to_f64())));
    }
    if n == 0 || (k == 1 && p_tot.to_f64() == 0.0) {
        return Ok(());
    }
    for k_idx in 0..(k - 1) {
        if prob[k_idx] != 0.0 {
            let pp = (LDouble::from(prob[k_idx]) / p_tot).to_f64();
            rn[k_idx] = if pp < 1.0 { with_rng(cx, |rng| nr::rbinom(rng, n as f64, pp)) as i32 } else { n };
            n -= rn[k_idx];
        } else {
            rn[k_idx] = 0;
        }
        if n <= 0 {
            return Ok(());
        }
        p_tot -= LDouble::from(prob[k_idx]);
    }
    rn[k - 1] = n;
    Ok(())
}

/// Algorithm AS 159: generate a random two-way contingency table with given marginals.
// R: stats/src/rcont.c:rcont2
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn rcont2_impl(
    cx: &mut Cx,
    nrow: usize,
    ncol: usize,
    nrowt: &[i32],
    ncolt: &[i32],
    ntotal: i32,
    fact: &[f64],
    jwork: &mut [i32],
    matrix: &mut [i32],
) -> RResult<()> {
    let nr_1 = nrow - 1;
    let nc_1 = ncol - 1;
    let mut ib: i32 = 0;

    jwork[..nc_1].copy_from_slice(&ncolt[..nc_1]);

    let mut jc = ntotal;
    for l in 0..nr_1 {
        let mut ia = nrowt[l];
        let mut ic = jc;
        jc -= ia;

        for m in 0..nc_1 {
            let id = jwork[m];
            let ie = ic;
            ib = ie - ia;
            let ii = ib - id;
            ic -= id;

            if ie == 0 {
                for j in m..nc_1 {
                    matrix[l + j * nrow] = 0;
                }
                ia = 0;
                break;
            }

            let mut u = with_rng(cx, |rng| rng.unif_rand());
            let mut nlm: i32;
            'outer: loop {
                nlm = (ia as f64 * (id as f64 / ie as f64) + 0.5) as i32;
                let mut x = (fact[ia as usize] + fact[ib as usize] + fact[ic as usize] + fact[id as usize]
                    - fact[ie as usize]
                    - fact[nlm as usize]
                    - fact[(id - nlm) as usize]
                    - fact[(ia - nlm) as usize]
                    - fact[(ii + nlm) as usize])
                    .exp();
                if x >= u {
                    break 'outer;
                }
                if x == 0.0 {
                    return Err(cx.error(&format!("rcont2 [{l},{m}]: exp underflow to 0; algorithm failure")));
                }

                let mut sumprb = x;
                let mut y = x;
                let mut nll = nlm;
                loop {
                    let j = (id - nlm) as f64 * (ia - nlm) as f64;
                    let lsp = nlm == ia || nlm == id;
                    if !lsp {
                        nlm += 1;
                        x *= j / (nlm as f64 * (ii + nlm) as f64);
                        sumprb += x;
                        if sumprb >= u {
                            break 'outer;
                        }
                    }

                    loop {
                        cx.check_user_interrupt()?;
                        let j = nll as f64 * (ii + nll) as f64;
                        let lsm = nll == 0;
                        if !lsm {
                            nll -= 1;
                            y *= j / ((id - nll) as f64 * (ia - nll) as f64);
                            sumprb += y;
                            if sumprb >= u {
                                nlm = nll;
                                break 'outer;
                            }
                            if !lsp {
                                break;
                            }
                        }
                        if lsm {
                            break;
                        }
                    }

                    if lsp {
                        break;
                    }
                }
                u = sumprb * with_rng(cx, |rng| rng.unif_rand());
            }

            matrix[l + m * nrow] = nlm;
            ia -= nlm;
            jwork[m] -= nlm;
        }
        matrix[l + nc_1 * nrow] = ia;
    }

    for m in 0..nc_1 {
        matrix[nr_1 + m * nrow] = jwork[m];
    }
    matrix[nr_1 + nc_1 * nrow] = ib - matrix[nr_1 + (nc_1 - 1) * nrow];
    Ok(())
}

/// `.Call(C_r2dtable, n, r, c)`
// R: stats/src/random.c:r2dtable
#[cold]
pub(super) fn r2dtable(cx: &mut Cx, s: Scope<'_>, n: Root<'_>, r: Root<'_>, c: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let nr = xlength(cx, r)?;
    let nc = xlength(cx, c)?;
    if n.bind(cx).sexptype() != INTSXP
        || xlength(cx, n)? == 0
        || r.bind(cx).sexptype() != INTSXP
        || nr <= 1
        || c.bind(cx).sexptype() != INTSXP
        || nc <= 1
    {
        return Err(cx.error("invalid arguments"));
    }
    let n_of_samples = read_int_vec(cx, n)?[0];
    if n_of_samples < 0 {
        return Err(cx.error("invalid arguments"));
    }
    let row_sums = read_int_vec(cx, r)?;
    let col_sums = read_int_vec(cx, c)?;
    let n_of_cases: i32 = row_sums.iter().copied().sum();
    if n_of_cases < 0 {
        return Err(cx.error("invalid arguments"));
    }

    let mut fact = vec![0.0f64; (n_of_cases as usize) + 1];
    for i in 1..=(n_of_cases as usize) {
        fact[i] = gamma::lgammafn((i + 1) as f64);
    }
    let mut jwork = vec![0i32; nc];
    let mut mat_buf = vec![0i32; nr * nc];
    let ans = alloc_list(cx, s, n_of_samples as usize)?;

    get_rng_state(cx)?;
    for i in 0..(n_of_samples as usize) {
        rcont2_impl(cx, nr, nc, &row_sums, &col_sums, n_of_cases, &fact, &mut jwork, &mut mat_buf)?;
        cx.scope(|cx, s2| {
            let tmp = alloc_matrix_int(cx, s2, nr, nc)?;
            write_int_vec(cx, tmp, &mat_buf);
            set_vec_elt(cx, ans, i, tmp)?;
            Ok(())
        })?;
    }
    put_rng_state(cx)?;
    Ok(sexp(cx, ans))
}
