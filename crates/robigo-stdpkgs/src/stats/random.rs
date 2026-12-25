use super::common::*;
use robigo_heap::{NA_INTEGER, NA_REAL};
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::rng::Rng;
use robigo_numerics::{gamma, hyper, rand as nr};
use robigo_rtbuiltins::rng::{get_rng_state, put_rng_state, with_rng_output};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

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

// R: stats/src/random.c:random1, random2, random3. A scalar parameter
// tuple is invariant. Otherwise the cursors recycle independently and
// survive promotion of the result from integer to real.
fn random<const N: usize>(
    cx: &mut Cx,
    s: Scope<'_>,
    sn: Root<'_>,
    params: [Root<'_>; N],
    ty: u8,
    mut draw: impl FnMut(&mut Rng, [f64; N]) -> Result<f64, String>,
    batch: Option<fn(&mut Rng, [f64; N], &mut [f64]) -> bool>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if params.iter().any(|&p| !is_numeric(cx, p)) {
        return Err(cx.error("invalid arguments"));
    }
    let n = result_length(cx, sn)?;
    if n == 0 {
        let x = if ty == INTSXP { alloc_int(cx, s, 0)? } else { alloc_real(cx, s, 0)? };
        return Ok(sexp(cx, x));
    }
    for p in params {
        if xlength(cx, p)? == 0 {
            let x = fill_with_nas(cx, s, n, ty)?;
            return Ok(sexp(cx, x));
        }
    }
    let mut args = [s.root(cx, cx.nil()); N];
    for (arg, p) in args.iter_mut().zip(params) {
        *arg = coerce_vec(cx, s, p, REALSXP)?;
    }
    let mut values: [Vec<f64>; N] = std::array::from_fn(|_| Vec::new());
    for (v, arg) in values.iter_mut().zip(args) {
        *v = read_real_vec(cx, arg)?;
    }
    let scalar = values.iter().all(|v| v.len() == 1);
    let first = values.each_ref().map(|v| v[0]);
    let mut index = [0; N];
    let mut next = |rng: &mut Rng| {
        let args = if scalar {
            first
        } else {
            std::array::from_fn(|i| {
                let x = values[i][index[i]];
                index[i] += 1;
                if index[i] == values[i].len() {
                    index[i] = 0;
                }
                x
            })
        };
        draw(rng, args)
    };
    let mut res = if ty == INTSXP { alloc_int(cx, s, n)? } else { alloc_real(cx, s, n)? };
    get_rng_state(cx)?;
    let mut naflag = false;
    let mut start = 0;
    if ty == INTSXP {
        let overflow = with_rng_output(cx, res, |rng, dst: &mut [i32]| {
            for (i, slot) in dst.iter_mut().enumerate() {
                let x = next(rng)?;
                if x.is_nan() {
                    naflag = true;
                    *slot = NA_INTEGER;
                } else if x > i32::MAX as f64 || x <= i32::MIN as f64 {
                    return Ok(Some((i, x)));
                } else {
                    *slot = x as i32;
                }
            }
            Ok::<_, String>(None)
        })?
        .map_err(|e| cx.error(&e))?;
        start = n;
        if let Some((i, x)) = overflow {
            // Release both borrows before coercion, which can collect.
            res = coerce_vec(cx, s, res, REALSXP)?;
            cx.owned_mut::<f64>(res)?.as_mut_slice()[i] = x;
            start = i + 1;
        }
    }
    if start < n {
        with_rng_output(cx, res, |rng, dst: &mut [f64]| {
            if scalar && let Some(fill) = batch {
                naflag |= fill(rng, first, dst);
            } else {
                for slot in &mut dst[start..] {
                    *slot = next(rng)?;
                    naflag |= slot.is_nan();
                }
            }
            Ok::<_, String>(())
        })?
        .map_err(|e| cx.error(&e))?;
    }
    flush_nmath(cx)?;
    if naflag {
        cx.warning("NAs produced")?;
    }
    put_rng_state(cx)?;
    Ok(sexp(cx, res))
}

macro_rules! def_rand1 {
    ($fn_name:ident, $ty:expr, $target:path) => {
        pub fn $fn_name(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>) -> RResult<Sexp> {
            random(cx, s, sn, [sa], $ty, |rng, [a]| Ok($target(rng, a)), None)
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
        pub fn $fn_name(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
            random(cx, s, sn, [sa, sb], $ty, |rng, [a, b]| Ok($target(rng, a, b)), None)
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
pub fn do_runif(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
    random(cx, s, sn, [sa, sb], REALSXP, |rng, [a, b]| Ok(nr::runif(rng, a, b)), Some(nr::runif_fill))
}
def_rand2!(do_rweibull, REALSXP, nr::rweibull);
def_rand2!(do_rnchisq, REALSXP, nr::rnchisq);
def_rand2!(do_rnbinom_mu, REALSXP, nr::rnbinom_mu);

// R 4.6.2: nmath/wilcox.c:rwilcox checks `m + n > INT_MAX`.
pub fn do_rwilcox(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
    random(
        cx,
        s,
        sn,
        [sa, sb],
        INTSXP,
        |rng, [m, n]| {
            if !(m.is_nan() || n.is_nan()) {
                let mf = robigo_numerics::r_forceint(m);
                let nf = robigo_numerics::r_forceint(n);
                if mf > 0.0 && nf > 0.0 && mf + nf > i32::MAX as f64 {
                    return Err(format!("m+n({}) > INT_MAX", robigo_numerics::fmt_g(mf + nf)));
                }
            }
            Ok(nr::rwilcox(rng, m, n))
        },
        None,
    )
}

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

pub fn do_rhyper(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sa: Root<'_>, sb: Root<'_>, sc: Root<'_>) -> RResult<Sexp> {
    random(cx, s, sn, [sa, sb, sc], INTSXP, |rng, [a, b, c]| Ok(rhyper_462(rng, a, b, c)), None)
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

// R: stats/src/random.c:do_rmultinom
pub fn do_rmultinom(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, ssize: Root<'_>, prob: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
    if nu != 0 {
        // R: nmath/rmultinom.c. Every column has the same probabilities.
        // Perform the long-double sum and successive divisions just once,
        // in R's order, before borrowing the output and the generator.
        let mut total = LDouble::from(0.0);
        for &pi in &p {
            total += LDouble::from(pi);
        }
        if (total - LDouble::from(1.0)).to_f64().abs() > 1e-7 {
            return Err(cx.error(&format!("rbinom: probability sum should be 1, but is {}", total.to_f64())));
        }
        for pi in &mut p[..k - 1] {
            let original = LDouble::from(*pi);
            if *pi != 0.0 {
                *pi = (original / total).to_f64();
            }
            total -= original;
        }
        with_rng_output(cx, ans, |rng, dst: &mut [i32]| {
            // alloc_matrix_int zeroed the unvisited tails of the columns.
            for col in dst.chunks_exact_mut(k) {
                let mut left = size;
                for (slot, &pp) in col.iter_mut().zip(&p[..k - 1]) {
                    if left == 0 {
                        break;
                    }
                    if pp != 0.0 {
                        *slot = if pp < 1.0 { nr::rbinom(rng, left as f64, pp) as i32 } else { left };
                        left -= *slot;
                    }
                }
                col[k - 1] = left;
            }
        })?;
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

pub use crate::stats_part2::exact_tests::rcont2 as rcont2_impl;

// R: stats/src/random.c:r2dtable
#[cold]
pub fn r2dtable(cx: &mut Cx, s: Scope<'_>, n: Root<'_>, r: Root<'_>, c: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
