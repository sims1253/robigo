//! Pure-Rust port of GNU R 4.6.2's exact & permutation test C routines:
//! - `rcont.c` (`rcont2` helper used by `chisqsim.c` and `ks.c`)
//! - `d2x2xk.c` (`d2x2xk`)
//! - `chisqsim.c` (`Fisher_sim`, `chisq_sim`)
//! - `permdist.c` (`dpermdist1`, `dpermdist2`)
//! - `ks.c` (`pkolmogorov_two_exact`, `pkolmogorov_two_limit`, `psmirnov_exact`, `Smirnov_sim`)
//! - `fexact.c` (`Fexact`)

use super::helpers::{
    alloc_real_vec, as_int, as_real, coerce_int_vec, coerce_real_vec, ncols, nrows, read_int_vec, read_real_vec,
};
use robigo_rtcore::types::NILSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// =========================================================================
// rcont.c: rcont2 (internal helper for chisqsim, fisher_sim, Smirnov_sim)
// =========================================================================

// R: stats/src/rcont.c:rcont2
#[cold]
pub fn rcont2(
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
    let mut ib = 0i32;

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

            let mut u = robigo_rtbuiltins::rng::unif_rand(cx)?;
            let nlm: i32;
            'outer: loop {
                let mut cur_nlm = (ia as f64 * (id as f64 / ie as f64) + 0.5) as i32;
                let mut x = (fact[ia as usize] + fact[ib as usize] + fact[ic as usize] + fact[id as usize]
                    - fact[ie as usize]
                    - fact[cur_nlm as usize]
                    - fact[(id - cur_nlm) as usize]
                    - fact[(ia - cur_nlm) as usize]
                    - fact[(ii + cur_nlm) as usize])
                    .exp();
                if x >= u {
                    nlm = cur_nlm;
                    break 'outer;
                }
                if x == 0.0 {
                    return Err(cx.error(&format!("rcont2 [{l},{m}]: exp underflow to 0; algorithm failure")));
                }

                let mut sumprb = x;
                let mut y = x;
                let mut nll = cur_nlm;
                let mut lsp: bool;
                loop {
                    let j = (id - cur_nlm) as f64 * (ia - cur_nlm) as f64;
                    lsp = cur_nlm == ia || cur_nlm == id;
                    if !lsp {
                        cur_nlm += 1;
                        x *= j / (cur_nlm as f64 * (ii + cur_nlm) as f64);
                        sumprb += x;
                        if sumprb >= u {
                            nlm = cur_nlm;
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

                u = sumprb * robigo_rtbuiltins::rng::unif_rand(cx)?;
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

// =========================================================================
// d2x2xk.c: d2x2xk
// =========================================================================

/// `.Call(C_d2x2xk, K, m, n, t, rn)`
// R: stats/src/d2x2xk.c:d2x2xk
#[cold]
pub fn d2x2xk(
    cx: &mut Cx,
    s: Scope<'_>,
    sk: Root<'_>,
    sm: Root<'_>,
    sn: Root<'_>,
    st: Root<'_>,
    srn: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let k = as_int(cx, sk)?.max(0) as usize;
    let rn = as_int(cx, srn)?.max(0) as usize;
    let mv = coerce_real_vec(cx, s, sm)?;
    let nv = coerce_real_vec(cx, s, sn)?;
    let tv = coerce_real_vec(cx, s, st)?;

    let mut c_prev = vec![1.0f64];
    let mut l = 0usize;
    for i in 0..k {
        let mi = mv[i];
        let ni = nv[i];
        let ti = tv[i];
        let y = 0i32.max((ti - ni) as i32);
        let z = (mi as i32).min(ti as i32);
        let span = (z - y).max(0) as usize;
        let mut c_next = vec![0.0f64; l + span + 1];
        for j in 0..=span {
            let u = robigo_numerics::hyper::dhyper((j as i32 + y) as f64, mi, ni, ti, false);
            for w in 0..=l {
                c_next[w + j] += c_prev[w] * u;
            }
        }
        l += span;
        c_prev = c_next;
    }

    let u: f64 = c_prev[..=l].iter().sum();
    let mut d = vec![0.0f64; rn];
    for j in 0..=l.min(rn.saturating_sub(1)) {
        d[j] = c_prev[j] / u;
    }
    alloc_real_vec(cx, &d)
}

// =========================================================================
// chisqsim.c: Fisher_sim, chisq_sim
// =========================================================================

/// `.Call(C_Fisher_sim, sr, sc, B)`
// R: stats/src/chisqsim.c:Fisher_sim
#[cold]
pub fn fisher_sim(cx: &mut Cx, s: Scope<'_>, sr: Root<'_>, sc: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nrowt = coerce_int_vec(cx, s, sr)?;
    let ncolt = coerce_int_vec(cx, s, sc)?;
    let nr = nrowt.len();
    let nc = ncolt.len();
    let b = as_int(cx, sb)?.max(0) as usize;
    let n: i32 = nrowt.iter().sum();
    let nu = n.max(0) as usize;

    let mut fact = vec![0.0f64; nu + 1];
    for i in 2..=nu {
        fact[i] = fact[i - 1] + (i as f64).ln();
    }
    let mut observed = vec![0i32; nr * nc];
    let mut jwork = vec![0i32; nc];
    let mut results = vec![0.0f64; b];

    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    let res = (|| -> RResult<()> {
        for iter in 0..b {
            rcont2(cx, nr, nc, &nrowt, &ncolt, n, &fact, &mut jwork, &mut observed)?;
            let mut ans = 0.0;
            for j in 0..nc {
                let base = j * nr;
                for i in 0..nr {
                    ans -= fact[observed[base + i] as usize];
                }
            }
            results[iter] = ans;
        }
        Ok(())
    })();
    robigo_rtbuiltins::rng::put_rng_state(cx)?;
    res?;
    alloc_real_vec(cx, &results)
}

/// `.Call(C_chisq_sim, sr, sc, B, E)`
// R: stats/src/chisqsim.c:chisq_sim
#[cold]
pub fn chisq_sim(cx: &mut Cx, s: Scope<'_>, sr: Root<'_>, sc: Root<'_>, sb: Root<'_>, se: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nrowt = coerce_int_vec(cx, s, sr)?;
    let ncolt = coerce_int_vec(cx, s, sc)?;
    let expected = coerce_real_vec(cx, s, se)?;
    let nr = nrowt.len();
    let nc = ncolt.len();
    let b = as_int(cx, sb)?.max(0) as usize;
    let n: i32 = nrowt.iter().sum();
    let nu = n.max(0) as usize;

    let mut fact = vec![0.0f64; nu + 1];
    for i in 2..=nu {
        fact[i] = fact[i - 1] + (i as f64).ln();
    }
    let mut observed = vec![0i32; nr * nc];
    let mut jwork = vec![0i32; nc];
    let mut results = vec![0.0f64; b];

    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    let res = (|| -> RResult<()> {
        for iter in 0..b {
            rcont2(cx, nr, nc, &nrowt, &ncolt, n, &fact, &mut jwork, &mut observed)?;
            let mut chisq = 0.0;
            for j in 0..nc {
                let base = j * nr;
                for i in 0..nr {
                    let e = expected[base + i];
                    let o = observed[base + i] as f64;
                    chisq += (o - e) * (o - e) / e;
                }
            }
            results[iter] = chisq;
        }
        Ok(())
    })();
    robigo_rtbuiltins::rng::put_rng_state(cx)?;
    res?;
    alloc_real_vec(cx, &results)
}

// =========================================================================
// permdist.c: dpermdist1, dpermdist2
// =========================================================================

/// `.Call(C_dpermdist2, x, m)`
// R: stats/src/permdist.c:dpermdist2
#[cold]
pub fn dpermdist2(cx: &mut Cx, _s: Scope<'_>, x: Root<'_>, m: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let iscore_b = read_int_vec(cx, x)?;
    let mv = read_int_vec(cx, m)?;
    let n = iscore_b.len();
    let sum_a = mv[0] as usize;
    let mut sum_b = 0usize;
    for &v in &iscore_b[(n - sum_a)..n] {
        sum_b += v as usize;
    }
    let sum_bp1 = sum_b + 1;
    let mut dh = vec![0.0f64; (sum_a + 1) * sum_bp1];
    dh[0] = 1.0;

    let mut s_a = 0usize;
    let mut s_b = 0usize;
    let mut ic = 10_000i32;
    for &sb_k in &iscore_b {
        s_a += 1;
        s_b += sb_k as usize;
        let min_b = sum_b.min(s_b);
        let sk = sb_k as usize;
        for i in (1..=sum_a.min(s_a)).rev() {
            let idx = i * sum_bp1;
            let idx2_base = (i - 1) * sum_bp1;
            for j in (sk..=min_b).rev() {
                ic -= 1;
                if ic == 0 {
                    cx.check_user_interrupt()?;
                    ic = 10_000;
                }
                dh[idx + j] += dh[idx2_base + j - sk];
            }
        }
    }

    let mut dret = vec![0.0f64; sum_b];
    let idx = sum_a * sum_bp1 + 1;
    let mut msum = 0.0;
    for j in 0..sum_b {
        let v = dh[idx + j];
        if !v.is_finite() {
            return Err(cx.error("overflow error; cannot compute exact distribution"));
        }
        dret[j] = v;
        msum += v;
    }
    if !msum.is_finite() || msum == 0.0 {
        return Err(cx.error("overflow error; cannot compute exact distribution"));
    }
    for v in &mut dret {
        *v /= msum;
    }
    alloc_real_vec(cx, &dret)
}

/// `.Call(C_dpermdist1, x)`
// R: stats/src/permdist.c:dpermdist1
#[cold]
pub fn dpermdist1(cx: &mut Cx, _s: Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let iscores = read_int_vec(cx, x)?;
    let sum_a: usize = iscores.iter().map(|&v| v as usize).sum();
    let mut dh = vec![0.0f64; sum_a + 1];
    dh[0] = 1.0;

    let mut s_a = 0usize;
    let mut ic = 10_000i32;
    for &sk_i in &iscores {
        let sk = sk_i as usize;
        s_a += sk;
        for i in (sk..=s_a).rev() {
            ic -= 1;
            if ic == 0 {
                cx.check_user_interrupt()?;
                ic = 10_000;
            }
            dh[i] += dh[i - sk];
        }
    }

    let mut msum = 0.0;
    for &v in &dh {
        if !v.is_finite() {
            return Err(cx.error("overflow error: cannot compute exact distribution"));
        }
        msum += v;
    }
    if !msum.is_finite() || msum == 0.0 {
        return Err(cx.error("overflow error: cannot compute exact distribution"));
    }
    for v in &mut dh {
        *v /= msum;
    }
    alloc_real_vec(cx, &dh)
}

// =========================================================================
// ks.c: pkolmogorov_two_limit, psmirnov_exact, pkolmogorov_two_exact, Smirnov_sim
// =========================================================================

// R: stats/src/ks.c:K2l
fn k2l(x: f64, lower: bool, tol: f64) -> f64 {
    if x <= 0.0 {
        if lower { 0.0 } else { 1.0 }
    } else if x < 1.0 {
        let k_max = (2.0 - tol.ln()).sqrt() as i32;
        let w = x.ln();
        let z = -(std::f64::consts::FRAC_PI_2 * std::f64::consts::FRAC_PI_4) / (x * x);
        let mut s = 0.0;
        let mut k = 1i32;
        while k < k_max {
            s += ((k * k) as f64 * z - w).exp();
            k += 2;
        }
        let p = s / robigo_numerics::M_1_SQRT_2PI;
        if lower { p } else { 1.0 - p }
    } else {
        let z = -2.0 * x * x;
        let mut s = -1.0;
        let (mut k, mut old, mut new) = if lower { (1i32, 0.0, 1.0) } else { (2i32, 0.0, 2.0 * z.exp()) };
        while (old - new).abs() > tol {
            old = new;
            new += 2.0 * s * (z * (k * k) as f64).exp();
            s = -s;
            k += 1;
        }
        new
    }
}

/// `.Call(C_pkolmogorov_two_limit, sq, slower, stol)`
// R: stats/src/ks.c:pkolmogorov_two_limit
#[cold]
pub fn pkolmogorov_two_limit(
    cx: &mut Cx,
    _s: Scope<'_>,
    sq: Root<'_>,
    slower: Root<'_>,
    stol: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let lower = as_int(cx, slower)? != 0;
    let tol = as_real(cx, stol)?;
    let qv = read_real_vec(cx, sq)?;
    let ans: Vec<f64> = qv.iter().map(|&q| k2l(q, lower, tol)).collect();
    alloc_real_vec(cx, &ans)
}

#[inline]
fn psmirnov_test(q: f64, r: f64, s: f64, two: bool) -> bool {
    if two { (r - s).abs() >= q } else { (r - s) >= q }
}

// R: stats/src/ks.c:psmirnov_exact_uniq_lower
fn psmirnov_exact_uniq_lower(q: f64, m: usize, n: usize, two: bool) -> f64 {
    let md = m as f64;
    let nd = n as f64;
    let mut u = vec![0.0f64; n + 1];
    u[0] = 1.0;
    for j in 1..=n {
        u[j] = if psmirnov_test(q, 0.0, j as f64 / nd, two) { 0.0 } else { u[j - 1] };
    }
    for i in 1..=m {
        let w = i as f64 / (i + n) as f64;
        u[0] = if psmirnov_test(q, i as f64 / md, 0.0, two) { 0.0 } else { w * u[0] };
        for j in 1..=n {
            u[j] = if psmirnov_test(q, i as f64 / md, j as f64 / nd, two) { 0.0 } else { w * u[j] + u[j - 1] };
        }
    }
    u[n]
}

// R: stats/src/ks.c:psmirnov_exact_uniq_upper
fn psmirnov_exact_uniq_upper(q: f64, m: usize, n: usize, two: bool) -> f64 {
    let md = m as f64;
    let nd = n as f64;
    let mut u = vec![0.0f64; n + 1];
    u[0] = 0.0;
    for j in 1..=n {
        u[j] = if psmirnov_test(q, 0.0, j as f64 / nd, two) { 1.0 } else { u[j - 1] };
    }
    for i in 1..=m {
        if psmirnov_test(q, i as f64 / md, 0.0, two) {
            u[0] = 1.0;
        }
        for j in 1..=n {
            if psmirnov_test(q, i as f64 / md, j as f64 / nd, two) {
                u[j] = 1.0;
            } else {
                let v = i as f64 / (i + j) as f64;
                let w = j as f64 / (i + j) as f64;
                u[j] = v * u[j] + w * u[j - 1];
            }
        }
    }
    u[n]
}

// R: stats/src/ks.c:psmirnov_exact_ties_lower
fn psmirnov_exact_ties_lower(q: f64, m: usize, n: usize, z: &[i32], two: bool) -> f64 {
    let md = m as f64;
    let nd = n as f64;
    let mut u = vec![0.0f64; n + 1];
    u[0] = 1.0;
    for j in 1..=n {
        u[j] = if psmirnov_test(q, 0.0, j as f64 / nd, two) && z[j] != 0 { 0.0 } else { u[j - 1] };
    }
    for i in 1..=m {
        let w = i as f64 / (i + n) as f64;
        u[0] = if psmirnov_test(q, i as f64 / md, 0.0, two) && z[i] != 0 { 0.0 } else { w * u[0] };
        for j in 1..=n {
            u[j] = if psmirnov_test(q, i as f64 / md, j as f64 / nd, two) && z[i + j] != 0 {
                0.0
            } else {
                w * u[j] + u[j - 1]
            };
        }
    }
    u[n]
}

// R: stats/src/ks.c:psmirnov_exact_ties_upper
fn psmirnov_exact_ties_upper(q: f64, m: usize, n: usize, z: &[i32], two: bool) -> f64 {
    let md = m as f64;
    let nd = n as f64;
    let mut u = vec![0.0f64; n + 1];
    u[0] = 0.0;
    for j in 1..=n {
        u[j] = if psmirnov_test(q, 0.0, j as f64 / nd, two) && z[j] != 0 { 1.0 } else { u[j - 1] };
    }
    for i in 1..=m {
        if psmirnov_test(q, i as f64 / md, 0.0, two) && z[i] != 0 {
            u[0] = 1.0;
        }
        for j in 1..=n {
            if psmirnov_test(q, i as f64 / md, j as f64 / nd, two) && z[i + j] != 0 {
                u[j] = 1.0;
            } else {
                let v = i as f64 / (i + j) as f64;
                let w = j as f64 / (i + j) as f64;
                u[j] = v * u[j] + w * u[j - 1];
            }
        }
    }
    u[n]
}

/// `.Call(C_psmirnov_exact, sq, sm, sn, sz, stwo, slower)`
// R: stats/src/ks.c:psmirnov_exact
#[cold]
pub fn psmirnov_exact(
    cx: &mut Cx,
    _s: Scope<'_>,
    sq: Root<'_>,
    sm: Root<'_>,
    sn: Root<'_>,
    sz: Root<'_>,
    stwo: Root<'_>,
    slower: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let m = as_int(cx, sm)?.max(0) as usize;
    let n = as_int(cx, sn)?.max(0) as usize;
    let two = as_int(cx, stwo)? != 0;
    let lower = as_int(cx, slower)? != 0;
    let ties = sz.bind(cx).sexptype() != NILSXP;
    let zv = if ties { Some(read_int_vec(cx, sz)?) } else { None };
    let qv = read_real_vec(cx, sq)?;
    let md = m as f64;
    let nd = n as f64;
    let mut ans = vec![0.0f64; qv.len()];
    for (i, &qi) in qv.iter().enumerate() {
        let q = (0.5 + (qi * md * nd - 1e-7).floor()) / (md * nd);
        ans[i] = match (&zv, lower) {
            (Some(z), true) => psmirnov_exact_ties_lower(q, m, n, z, two),
            (Some(z), false) => psmirnov_exact_ties_upper(q, m, n, z, two),
            (None, true) => psmirnov_exact_uniq_lower(q, m, n, two),
            (None, false) => psmirnov_exact_uniq_upper(q, m, n, two),
        };
    }
    alloc_real_vec(cx, &ans)
}

// R: stats/src/ks.c:m_multiply
fn m_multiply(a: &[f64], b: &[f64], c: &mut [f64], m: usize) {
    for i in 0..m {
        for j in 0..m {
            let mut s = 0.0;
            for k in 0..m {
                s += a[i * m + k] * b[k * m + j];
            }
            c[i * m + j] = s;
        }
    }
}

// R: stats/src/ks.c:m_power
fn m_power(a: &[f64], ea: i32, v: &mut [f64], ev: &mut i32, m: usize, n: i32) {
    if n == 1 {
        v[..m * m].copy_from_slice(&a[..m * m]);
        *ev = ea;
        return;
    }
    m_power(a, ea, v, ev, m, n / 2);
    let mut b = vec![0.0f64; m * m];
    m_multiply(v, v, &mut b, m);
    let eb = 2 * *ev;
    if n % 2 == 0 {
        v[..m * m].copy_from_slice(&b);
        *ev = eb;
    } else {
        m_multiply(a, &b, v, m);
        *ev = ea + eb;
    }
    if v[(m / 2) * m + (m / 2)] > 1e140 {
        for x in &mut v[..m * m] {
            *x *= 1e-140;
        }
        *ev += 140;
    }
}

// R: stats/src/ks.c:K2x
fn k2x(n: i32, d: f64) -> f64 {
    let k = (n as f64 * d) as usize + 1;
    let m = 2 * k - 1;
    let h = k as f64 - n as f64 * d;
    let mut hmat = vec![0.0f64; m * m];
    let mut qmat = vec![0.0f64; m * m];

    for i in 0..m {
        for j in 0..m {
            hmat[i * m + j] = if (i as isize - j as isize + 1) < 0 { 0.0 } else { 1.0 };
        }
    }
    for i in 0..m {
        hmat[i * m] -= robigo_numerics::r_pow_di(h, (i + 1) as i32);
        hmat[(m - 1) * m + i] -= robigo_numerics::r_pow_di(h, (m - i) as i32);
    }
    if 2.0 * h - 1.0 > 0.0 {
        hmat[(m - 1) * m] += robigo_numerics::r_pow_di(2.0 * h - 1.0, m as i32);
    }
    for i in 0..m {
        for j in 0..m {
            let diff = i as isize - j as isize + 1;
            if diff > 0 {
                for g in 1..=diff {
                    hmat[i * m + j] /= g as f64;
                }
            }
        }
    }
    let mut eq = 0i32;
    m_power(&hmat, 0, &mut qmat, &mut eq, m, n);
    let mut s = qmat[(k - 1) * m + (k - 1)];
    for i in 1..=n {
        s = s * i as f64 / n as f64;
        if s < 1e-140 {
            s *= 1e140;
            eq -= 140;
        }
    }
    s * robigo_numerics::r_pow_di(10.0, eq)
}

/// `.Call(C_pkolmogorov_two_exact, sq, sn)`
// R: stats/src/ks.c:pkolmogorov_two_exact
#[cold]
pub fn pkolmogorov_two_exact(cx: &mut Cx, _s: Scope<'_>, sq: Root<'_>, sn: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = as_int(cx, sn)?;
    let qv = read_real_vec(cx, sq)?;
    let ans: Vec<f64> = qv.iter().map(|&q| k2x(n, q)).collect();
    alloc_real_vec(cx, &ans)
}

/// `.Call(C_Smirnov_sim, sr, sc, B, twosided)`
// R: stats/src/ks.c:Smirnov_sim
#[cold]
pub fn smirnov_sim(
    cx: &mut Cx,
    s: Scope<'_>,
    sr: Root<'_>,
    sc: Root<'_>,
    sb: Root<'_>,
    twosided: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nrowt = coerce_int_vec(cx, s, sr)?;
    let ncolt = coerce_int_vec(cx, s, sc)?;
    let nr = nrowt.len();
    let nc = ncolt.len();
    let b = as_int(cx, sb)?.max(0) as usize;
    if nc != 2 {
        return Err(cx.error("Smirnov statistic only defined for two groups"));
    }
    let mut n = 0i32;
    for &r in &nrowt {
        if n > i32::MAX - r {
            return Err(cx.error("Sample size too large"));
        }
        n += r;
    }
    let ts_v = read_int_vec(cx, twosided)?;
    let is_two = ts_v[0] != 0;
    let nu = n.max(0) as usize;
    let mut fact = vec![0.0f64; nu + 1];
    for i in 2..=nu {
        fact[i] = fact[i - 1] + (i as f64).ln();
    }
    let mut observed = vec![0i32; nr * nc];
    let mut jwork = vec![0i32; nc];
    let mut results = vec![0.0f64; b];

    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    let res = (|| -> RResult<()> {
        for iter in 0..b {
            rcont2(cx, nr, nc, &nrowt, &ncolt, n, &fact, &mut jwork, &mut observed)?;
            let mut s_max = 0.0f64;
            let mut cs0 = 0i32;
            let mut cs1 = 0i32;
            for j in 0..nr {
                cs0 += observed[j];
                cs1 += observed[nr + j];
                let mut diff = cs0 as f64 / ncolt[0] as f64 - cs1 as f64 / ncolt[1] as f64;
                if is_two {
                    diff = diff.abs();
                }
                if diff > s_max {
                    s_max = diff;
                }
            }
            results[iter] = s_max;
        }
        Ok(())
    })();
    robigo_rtbuiltins::rng::put_rng_state(cx)?;
    res?;
    alloc_real_vec(cx, &results)
}

// =========================================================================
// fexact.c: Fexact (ACM TOMS 643)
// =========================================================================

#[cold]
fn prterr(cx: &mut Cx, icode: i32, mes: &str) -> robigo_rtcore::RError {
    cx.error(&format!("FEXACT error {icode}.\n{mes}"))
}

// R: stats/src/fexact.c:f9xact
#[inline]
fn f9xact(n: usize, ntot: i32, ir: &[i32], fact: &[f64]) -> f64 {
    let mut d = fact[ntot as usize];
    for &r in &ir[..n] {
        d -= fact[r as usize];
    }
    d
}

// R: stats/src/fexact.c:f11act
fn f11act(irow: &[i32], i1: usize, i2: usize, new: &mut [i32]) {
    new[..(i1 - 1)].copy_from_slice(&irow[..(i1 - 1)]);
    if i1 <= i2 {
        new[(i1 - 1)..i2].copy_from_slice(&irow[i1..=i2]);
    }
}

// R: stats/src/fexact.c:f8xact
fn f8xact(irow: &[i32], is: i32, i1: usize, izero: usize, new: &mut [i32]) {
    // 1-based indexing in C: irow[1..=izero], new[1..=izero]
    new[..(i1 - 1)].copy_from_slice(&irow[..(i1 - 1)]);
    let mut i = i1;
    while i < izero {
        if is >= irow[i] {
            break;
        }
        new[i - 1] = irow[i];
        i += 1;
    }
    new[i - 1] = is;
    loop {
        i += 1;
        if i > izero {
            return;
        }
        new[i - 1] = irow[i - 1];
    }
}

// R: stats/src/fexact.c:f10act
fn f10act(
    nrow: usize,
    irow: &[i32],
    ncol: usize,
    icol: &[i32],
    val: &mut f64,
    fact: &[f64],
    nd: &mut [i32],
    ne: &mut [i32],
    m: &mut [i32],
) -> bool {
    let nri = nrow as i32;
    for item in &mut nd[..nrow - 1] {
        *item = 0;
    }
    let mut is = icol[0] / nri;
    let mut ix = icol[0] - nri * is;
    ne[0] = is;
    m[0] = ix;
    if ix != 0 {
        nd[(ix - 1) as usize] += 1;
    }
    for i in 1..ncol {
        ix = icol[i] / nri;
        ne[i] = ix;
        is += ix;
        ix = icol[i] - nri * ix;
        m[i] = ix;
        if ix != 0 {
            nd[(ix - 1) as usize] += 1;
        }
    }
    if nrow >= 3 {
        for i in (0..=nrow - 3).rev() {
            nd[i] += nd[i + 1];
        }
    }
    ix = 0;
    for i in (2..=nrow).rev() {
        ix += is + nd[nrow - i] - irow[i - 1];
        if ix < 0 {
            return false;
        }
    }
    for i in 0..ncol {
        let e = ne[i] as usize;
        let rem = m[i];
        *val += rem as f64 * fact[e + 1] + (nri - rem) as f64 * fact[e];
    }
    true
}

// R: stats/src/fexact.c:f6xact
fn f6xact(
    nrow: usize,
    irow: &mut [i32],
    kyy: &[i32],
    key: &mut [i32],
    ldkey: usize,
    last: &mut usize,
    ipn: &mut usize,
) -> bool {
    loop {
        *last += 1;
        if *last <= ldkey {
            if key[*last - 1] < 0 {
                continue;
            }
            let mut kval = key[*last - 1];
            key[*last - 1] = -9999;
            for j in (1..nrow).rev() {
                irow[j] = kval / kyy[j];
                kval -= irow[j] * kyy[j];
            }
            irow[0] = kval;
            *ipn = *last;
            return false;
        } else {
            *last = 0;
            return true;
        }
    }
}

// R: stats/src/fexact.c:f7xact
fn f7xact(nrow: usize, iro: &[i32], idif: &mut [i32], k: &mut usize, ks: &mut usize) -> bool {
    // 1-based indexing in C: iro[1..=nrow], idif[1..=nrow]
    if *ks == 0 {
        loop {
            *ks += 1;
            if idif[*ks - 1] != iro[*ks - 1] {
                break;
            }
        }
    }
    if idif[*k - 1] > 0 && *k > *ks {
        idif[*k - 1] -= 1;
        loop {
            *k -= 1;
            if iro[*k - 1] != 0 {
                break;
            }
        }
        let mut m = *k;
        while idif[m - 1] >= iro[m - 1] {
            m -= 1;
        }
        idif[m - 1] += 1;
        if m == *ks && idif[m - 1] == iro[m - 1] {
            *ks = *k;
        }
        true
    } else {
        loop {
            let mut found = None;
            for kk in (*k + 1)..=nrow {
                if idif[kk - 1] > 0 {
                    found = Some(kk);
                    break;
                }
            }
            let Some(kk) = found else {
                return false;
            };
            let mut mm = 1i32;
            for i in 1..=*k {
                mm += idif[i - 1];
                idif[i - 1] = 0;
            }
            *k = kk;
            loop {
                *k -= 1;
                let m = mm.min(iro[*k - 1]);
                idif[*k - 1] = m;
                mm -= m;
                if !(mm > 0 && *k != 1) {
                    break;
                }
            }
            if mm > 0 {
                if kk != nrow {
                    *k = kk;
                    continue;
                }
                return false;
            }
            idif[kk - 1] -= 1;
            *ks = 0;
            loop {
                *ks += 1;
                if *ks > *k {
                    return true;
                }
                if idif[*ks - 1] < iro[*ks - 1] {
                    break;
                }
            }
            return true;
        }
    }
}

/// Replaces `static int itmp, ird, ipn, itp` in `f5xact`.
#[derive(Default)]
struct F5State {
    itp: usize,
}

// R: stats/src/fexact.c:f5xact
#[allow(clippy::too_many_arguments)]
fn f5xact(
    cx: &mut Cx,
    pastp: f64,
    tol: f64,
    kval: i32,
    key: &mut [i32],
    ldkey: usize,
    ipoin: &mut [i32],
    stp: &mut [f64],
    ldstp: usize,
    ifrq: &mut [i32],
    npoin: &mut [i32],
    nr: &mut [i32],
    nl: &mut [i32],
    ifreq: i32,
    itop: &mut usize,
    psh: bool,
    st: &mut F5State,
) -> RResult<()> {
    // key, ipoin are 0-based [0..ldkey]; stp, ifrq, npoin, nr, nl are 1-based [1..=ldstp] -> idx - 1
    if psh {
        let ird = (kval as usize) % ldkey;
        let mut found_existing = false;
        let mut found_empty = false;
        let mut itp = 0usize;
        for cand in ird..ldkey {
            if key[cand] == kval {
                itp = cand;
                found_existing = true;
                break;
            }
            if key[cand] < 0 {
                itp = cand;
                found_empty = true;
                break;
            }
        }
        if !found_existing && !found_empty {
            for cand in 0..ird {
                if key[cand] == kval {
                    itp = cand;
                    found_existing = true;
                    break;
                }
                if key[cand] < 0 {
                    itp = cand;
                    found_empty = true;
                    break;
                }
            }
        }
        if !found_existing && !found_empty {
            return Err(cx.error(&format!(
                "FEXACT error 6 (f5xact).  LDKEY={ldkey} is too small for this problem: kval={kval}.\nTry increasing the size of the workspace."
            )));
        }
        st.itp = itp;
        if found_empty {
            key[itp] = kval;
            *itop += 1;
            ipoin[itp] = *itop as i32;
            if *itop > ldstp {
                return Err(cx.error(&format!(
                    "FEXACT error 7(update key). LDSTP={ldstp} is too small for this problem,\n  (kval={kval}, itop-ldstp={}).\nIncrease workspace or consider using 'simulate.p.value=TRUE'.",
                    *itop - ldstp
                )));
            }
            let t = *itop - 1;
            npoin[t] = -1;
            nr[t] = -1;
            nl[t] = -1;
            stp[t] = pastp;
            ifrq[t] = ifreq;
            return Ok(());
        }
    }

    // L40
    let itp = st.itp;
    let mut ipn = ipoin[itp];
    let test1 = pastp - tol;
    let test2 = pastp + tol;
    loop {
        let u = (ipn - 1) as usize;
        if stp[u] < test1 {
            ipn = nl[u];
        } else if stp[u] > test2 {
            ipn = nr[u];
        } else {
            if i32::MAX - ifrq[u] < ifreq {
                return Err(cx.error("integer overflow in exact computation"));
            }
            ifrq[u] += ifreq;
            return Ok(());
        }
        if ipn <= 0 {
            break;
        }
    }

    *itop += 1;
    if *itop > ldstp {
        let ipn0 = ipoin[itp];
        return Err(cx.error(&format!(
            "FEXACT error 7(location). LDSTP={ldstp} is too small for this problem,\n  (pastp={pastp}, ipn_0:=ipoin[itp={itp}]={ipn0}, stp[ipn_0]={}).\nIncrease workspace or consider using 'simulate.p.value=TRUE'",
            stp[(ipn0 - 1) as usize]
        )));
    }

    let mut ipn = ipoin[itp];
    let mut itmp = ipn;
    loop {
        let u = (ipn - 1) as usize;
        if stp[u] < test1 {
            itmp = ipn;
            ipn = nl[u];
            if ipn > 0 {
                continue;
            }
            nl[(itmp - 1) as usize] = *itop as i32;
            break;
        } else if stp[u] > test2 {
            itmp = ipn;
            ipn = nr[u];
            if ipn > 0 {
                continue;
            }
            nr[(itmp - 1) as usize] = *itop as i32;
            break;
        } else {
            break;
        }
    }
    let t = *itop - 1;
    let tm = (itmp - 1) as usize;
    npoin[t] = npoin[tm];
    npoin[tm] = *itop as i32;
    stp[t] = pastp;
    ifrq[t] = ifreq;
    nl[t] = -1;
    nr[t] = -1;
    Ok(())
}

// R: stats/src/fexact.c:f3xact
#[allow(clippy::too_many_arguments)]
fn f3xact(
    cx: &mut Cx,
    nrow: usize,
    irow: &[i32],
    ncol: usize,
    icol: &[i32],
    ntot: i32,
    fact: &[f64],
    tol: f64,
    ldst: usize,
) -> RResult<f64> {
    if nrow <= 1 {
        let mut lp = 0.0;
        if nrow > 0 {
            for &c in &icol[..ncol] {
                lp -= fact[c as usize];
            }
        }
        return Ok(lp);
    }
    if ncol <= 1 {
        let mut lp = 0.0;
        if ncol > 0 {
            for &r in &irow[..nrow] {
                lp -= fact[r as usize];
            }
        }
        return Ok(lp);
    }
    if nrow * ncol == 4 {
        let n11 = (irow[0] + 1) * (icol[0] + 1) / (ntot + 2);
        let n12 = irow[0] - n11;
        return Ok(-(fact[n11 as usize]
            + fact[n12 as usize]
            + fact[(icol[0] - n11) as usize]
            + fact[(icol[1] - n12) as usize]));
    }

    let mdim = nrow.max(ncol);
    let mut ico = vec![0i32; mdim + 1];
    let mut iro = vec![0i32; mdim + 1];
    let mut it = vec![0i32; mdim + 1];
    let mut lb = vec![0i32; mdim + 1];
    let mut nr = vec![0i32; mdim + 1];
    let mut nt = vec![0i32; mdim + 1];
    let mut nu = vec![0i32; mdim + 1];
    let mut itc = vec![0usize; 2 * ldst + 1];
    let mut ist = vec![-1i32; 2 * ldst + 1];
    let mut stv = vec![0.0f64; 2 * ldst + 1];
    let mut alen = vec![0.0f64; mdim + 1];

    let mut val = 0.0;
    let mut xmin = if irow[nrow - 1] <= irow[0] + ncol as i32 {
        f10act(nrow, irow, ncol, icol, &mut val, fact, &mut lb[1..], &mut nu[1..], &mut nr[1..])
    } else {
        false
    };
    if !xmin && icol[ncol - 1] <= icol[0] + nrow as i32 {
        xmin = f10act(ncol, icol, nrow, irow, &mut val, fact, &mut lb[1..], &mut nu[1..], &mut nr[1..]);
    }
    if xmin {
        return Ok(-val);
    }

    let mut nn = ntot;
    let (mut nro, nco) = if nrow >= ncol {
        ico[1] = icol[0];
        nt[1] = nn - ico[1];
        for i in 2..=ncol {
            ico[i] = icol[i - 1];
            nt[i] = nt[i - 1] - ico[i];
        }
        iro[1..=nrow].copy_from_slice(&irow[..nrow]);
        (nrow, ncol)
    } else {
        ico[1] = irow[0];
        nt[1] = nn - ico[1];
        for i in 2..=nrow {
            ico[i] = irow[i - 1];
            nt[i] = nt[i - 1] - ico[i];
        }
        iro[1..=ncol].copy_from_slice(&icol[..ncol]);
        (ncol, nrow)
    };

    let nc1s = nco - 1;
    let kyy = ico[nco] + 1;
    let mut irl = 1usize;
    let mut ks = 0usize;
    let mut k = ldst;
    let mut nst = 0usize;
    let mut nitc = 0usize;
    let mut vmn = 1e100f64;

    'new_node: loop {
        let mut lev = 1usize;
        let nr1 = (nro - 1) as i32;
        let nrt = iro[irl];
        let nct = ico[1];
        lb[1] = (((nrt as f64 + 1.0) * (nct as f64 + 1.0)) / (nn + nr1 * nc1s as i32 + 1) as f64 - tol) as i32 - 1;
        nu[1] =
            (((nrt + nc1s as i32) as f64 * (nct + nr1) as f64) / (nn + nr1 + nc1s as i32) as f64) as i32 - lb[1] + 1;
        nr[1] = nrt - lb[1];

        'loop_node: loop {
            nu[lev] -= 1;
            if nu[lev] == 0 {
                if lev == 1 {
                    // L200: pop item from stack
                    loop {
                        if nitc > 0 {
                            let itp = itc[nitc + k] + k;
                            nitc -= 1;
                            val = stv[itp];
                            let mut key = ist[itp];
                            ist[itp] = -1;
                            for i in (2..=nco).rev() {
                                ico[i] = key % kyy;
                                key /= kyy;
                            }
                            ico[1] = key;
                            nt[1] = nn - ico[1];
                            for i in 2..=nco {
                                nt[i] = nt[i - 1] - ico[i];
                            }
                            let mut xmin = if iro[nro] <= iro[irl] + nco as i32 {
                                f10act(
                                    nro,
                                    &iro[irl..],
                                    nco,
                                    &ico[1..],
                                    &mut val,
                                    fact,
                                    &mut lb[1..],
                                    &mut nu[1..],
                                    &mut nr[1..],
                                )
                            } else {
                                false
                            };
                            if !xmin && ico[nco] <= ico[1] + nro as i32 {
                                xmin = f10act(
                                    nco,
                                    &ico[1..],
                                    nro,
                                    &iro[irl..],
                                    &mut val,
                                    fact,
                                    &mut lb[1..],
                                    &mut nu[1..],
                                    &mut nr[1..],
                                );
                            }
                            if xmin {
                                if vmn > val {
                                    vmn = val;
                                }
                                continue;
                            } else {
                                continue 'new_node;
                            }
                        } else if nro > 2 && nst > 0 {
                            nitc = nst;
                            nst = 0;
                            k = ks;
                            ks = ldst - ks;
                            nn -= iro[irl];
                            irl += 1;
                            nro -= 1;
                            continue;
                        } else {
                            return Ok(-vmn);
                        }
                    }
                }
                lev -= 1;
                continue 'loop_node;
            }
            lb[lev] += 1;
            nr[lev] -= 1;

            loop {
                alen[lev] = alen[lev - 1] + fact[lb[lev] as usize];
                if lev >= nc1s {
                    break;
                }
                let nn1 = nt[lev];
                let nrt = nr[lev];
                lev += 1;
                let nc1 = (nco - lev) as i32;
                let nct = ico[lev];
                lb[lev] = (((nrt as f64 + 1.0) * (nct as f64 + 1.0)) / (nn1 + nr1 * nc1 + 1) as f64 - tol) as i32;
                nu[lev] = (((nrt + nc1) as f64 * (nct + nr1) as f64) / (nn1 + nr1 + nc1) as f64 - lb[lev] as f64 + 1.0)
                    as i32;
                nr[lev] = nrt - lb[lev];
            }
            alen[nco] = alen[lev] + fact[nr[lev] as usize];
            lb[nco] = nr[lev];

            let mut v = val + alen[nco];
            if nro == 2 {
                v += fact[(ico[1] - lb[1]) as usize] + fact[(ico[2] - lb[2]) as usize];
                for i in 3..=nco {
                    v += fact[(ico[i] - lb[i]) as usize];
                }
                if vmn > v {
                    vmn = v;
                }
            } else if nro == 3 && nco == 2 {
                let nn1 = nn - iro[irl] + 2;
                let ic1 = ico[1] - lb[1];
                let ic2 = ico[2] - lb[2];
                let n11 = (iro[irl + 1] + 1) * (ic1 + 1) / nn1;
                let n12 = iro[irl + 1] - n11;
                v += fact[n11 as usize] + fact[n12 as usize] + fact[(ic1 - n11) as usize] + fact[(ic2 - n12) as usize];
                if vmn > v {
                    vmn = v;
                }
            } else {
                for i in 1..=nco {
                    it[i] = (ico[i] - lb[i]).max(0);
                }
                if nco == 2 {
                    if it[1] > it[2] {
                        it.swap(1, 2);
                    }
                } else {
                    it[1..=nco].sort_unstable();
                }

                let dky = kyy as f64;
                let mut dkey = it[1] as f64 * dky + it[2] as f64;
                for i in 3..=nco {
                    dkey = it[i] as f64 + dkey * dky;
                }
                if dkey > i32::MAX as f64 {
                    let dkey_str = if dkey.is_finite() {
                        let mut dkey_buf = Vec::new();
                        robigo_text::printf::Spec::parse(b"%.0g").unwrap().double(&mut dkey_buf, dkey);
                        String::from_utf8_lossy(&dkey_buf).into_owned()
                    } else {
                        dkey.to_string()
                    };
                    return Err(cx.error(&format!(
                        "FEXACT[f3xact()] error: hash key {dkey_str} > INT_MAX, kyy={kyy}, it[i (= nco = {})]= {}.\nRather set 'simulate.p.value=TRUE'\n",
                        nco + 1,
                        it.get(nco + 1).copied().unwrap_or(0)
                    )));
                }
                let key = dkey as i32;
                let ipn = (key as usize) % ldst + 1;

                let mut pushed = false;
                for itp in ipn..=ldst {
                    let ii = ks + itp;
                    if ist[ii] < 0 {
                        ist[ii] = key;
                        stv[ii] = v;
                        nst += 1;
                        itc[nst + ks] = itp;
                        pushed = true;
                        break;
                    } else if ist[ii] == key {
                        if v < stv[ii] {
                            stv[ii] = v;
                        }
                        pushed = true;
                        break;
                    }
                }
                if !pushed {
                    for itp in 1..ipn {
                        let ii = ks + itp;
                        if ist[ii] < 0 {
                            ist[ii] = key;
                            stv[ii] = v;
                            nst += 1;
                            itc[nst + ks] = itp;
                            pushed = true;
                            break;
                        } else if ist[ii] == key {
                            if v < stv[ii] {
                                stv[ii] = v;
                            }
                            pushed = true;
                            break;
                        }
                    }
                }
                if !pushed {
                    return Err(cx.error(&format!(
                        "FEXACT error 30.  Stack length exceeded in f3xact,\n  (ldst={ldst}, key={key}, ipn={ipn}, itp={ipn}, ist[ii={}]={}).\nIncrease workspace or consider using 'simulate.p.value=TRUE'",
                        ks + ipn,
                        ist[ks + ipn]
                    )));
                }
            }
        }
    }
}

// R: stats/src/fexact.c:f4xact
fn f4xact(nrow: usize, irow: &[i32], ncol: usize, icol: &[i32], dspt: f64, fact: &[f64], tol: f64) -> f64 {
    if nrow == 1 {
        let mut sp = 0.0;
        for &c in &icol[..ncol] {
            sp -= fact[c as usize];
        }
        return sp;
    }
    if ncol == 1 {
        let mut sp = 0.0;
        for &r in &irow[..nrow] {
            sp -= fact[r as usize];
        }
        return sp;
    }
    if nrow * ncol == 4 {
        return if irow[1] <= icol[1] {
            -(fact[irow[1] as usize] + fact[icol[1] as usize] + fact[(icol[1] - irow[1]) as usize])
        } else {
            -(fact[icol[1] as usize] + fact[irow[1] as usize] + fact[(irow[1] - icol[1]) as usize])
        };
    }

    let stk_len = nrow + ncol + 2;
    let mut irstk = vec![0i32; (stk_len + 1) * nrow];
    let mut icstk = vec![0i32; (stk_len + 1) * ncol];
    let mut nrstk = vec![0usize; stk_len + 1];
    let mut ncstk = vec![0usize; stk_len + 1];
    let mut lstk = vec![0usize; stk_len + 1];
    let mut mstk = vec![0usize; stk_len + 1];
    let mut nstk = vec![0usize; stk_len + 1];
    let mut ystk = vec![0.0f64; stk_len + 1];

    // 1-based level `istk` stored at slice `[istk * nrow .. (istk + 1) * nrow]`
    for i in 0..nrow {
        irstk[nrow + i] = irow[nrow - 1 - i];
    }
    for j in 0..ncol {
        icstk[ncol + j] = icol[ncol - 1 - j];
    }

    let mut nro = nrow;
    let mut nco = ncol;
    nrstk[1] = nro;
    ncstk[1] = nco;
    ystk[1] = 0.0;
    let mut y = 0.0;
    let mut istk = 1usize;
    let mut l = 1usize;
    let mut amx = 0.0;
    let mut sp = dspt;
    let mut m = 0usize;
    let mut n = 0usize;
    let mut skip_choose_mn = false;

    loop {
        if !skip_choose_mn {
            let ir1 = irstk[istk * nrow];
            let ic1 = icstk[istk * ncol];
            if ir1 > ic1 {
                if nro >= nco {
                    m = nco - 1;
                    n = 2;
                } else {
                    m = nro;
                    n = 1;
                }
            } else if ir1 < ic1 {
                if nro <= nco {
                    m = nro - 1;
                    n = 1;
                } else {
                    m = nco;
                    n = 2;
                }
            } else if nro <= nco {
                m = nro - 1;
                n = 1;
            } else {
                m = nco - 1;
                n = 2;
            }
        }
        skip_choose_mn = false;

        // L60
        let (i, j) = if n == 1 { (l, 1) } else { (1, l) };
        let irt = irstk[istk * nrow + (i - 1)];
        let ict = icstk[istk * ncol + (j - 1)];
        y += fact[irt.min(ict) as usize];

        let (ir_cur, ir_nxt) = irstk.split_at_mut((istk + 1) * nrow);
        let ir_src = &ir_cur[istk * nrow..(istk + 1) * nrow];
        let ir_dst = &mut ir_nxt[..nrow];

        let (ic_cur, ic_nxt) = icstk.split_at_mut((istk + 1) * ncol);
        let ic_src = &ic_cur[istk * ncol..(istk + 1) * ncol];
        let ic_dst = &mut ic_nxt[..ncol];

        if irt == ict {
            nro -= 1;
            nco -= 1;
            f11act(ir_src, i, nro, ir_dst);
            f11act(ic_src, j, nco, ic_dst);
        } else if irt > ict {
            nco -= 1;
            f11act(ic_src, j, nco, ic_dst);
            f8xact(ir_src, irt - ict, i, nro, ir_dst);
        } else {
            nro -= 1;
            f11act(ir_src, i, nro, ir_dst);
            f8xact(ic_src, ict - irt, j, nco, ic_dst);
        }

        let finished = if nro == 1 {
            for k in 0..nco {
                y += fact[icstk[(istk + 1) * ncol + k] as usize];
            }
            true
        } else if nco == 1 {
            for k in 0..nro {
                y += fact[irstk[(istk + 1) * nrow + k] as usize];
            }
            true
        } else {
            false
        };

        if !finished {
            lstk[istk] = l;
            mstk[istk] = m;
            nstk[istk] = n;
            istk += 1;
            nrstk[istk] = nro;
            ncstk[istk] = nco;
            ystk[istk] = y;
            l = 1;
            continue;
        }

        // L90
        if y > amx {
            amx = y;
            if sp - amx <= tol {
                return -dspt;
            }
        }

        // L100
        'pop: loop {
            istk -= 1;
            if istk == 0 {
                sp -= amx;
                return if sp - amx <= tol { -dspt } else { sp - dspt };
            }
            l = lstk[istk] + 1;
            while l <= mstk[istk] {
                n = nstk[istk];
                nro = nrstk[istk];
                nco = ncstk[istk];
                y = ystk[istk];
                if n == 1 {
                    if irstk[istk * nrow + (l - 1)] < irstk[istk * nrow + (l - 2)] {
                        skip_choose_mn = true;
                        break 'pop;
                    }
                } else if n == 2 && icstk[istk * ncol + (l - 1)] < icstk[istk * ncol + (l - 2)] {
                    skip_choose_mn = true;
                    break 'pop;
                }
                l += 1;
            }
        }
    }
}

// R: stats/src/fexact.c:fexact + f2xact
#[allow(clippy::too_many_arguments)]
#[cold]
fn fexact_impl(
    cx: &mut Cx,
    nrow: usize,
    ncol: usize,
    table: &[i32],
    ldtabl: usize,
    expect: f64,
    percnt: f64,
    emin: f64,
    workspace: i32,
    mult: i32,
) -> RResult<(f64, f64)> {
    const AMISS: f64 = -12345.0;
    const TOL: f64 = 3.45254e-7;
    const CH_ERR_5: &str = "The hash table key cannot be computed because the largest key\nis larger than the largest representable int.\nThe algorithm cannot proceed.\nReduce the workspace, consider using 'simulate.p.value=TRUE' or another algorithm.";

    let iwkmax = 2 * (workspace / 2);
    let n2_stack = 200usize.max((iwkmax / 1000).max(0) as usize);

    if nrow > ldtabl {
        return Err(prterr(cx, 1, "NROW must be less than or equal to LDTABL."));
    }
    let mut ntot = 0i32;
    for i in 0..nrow {
        for j in 0..ncol {
            let v = table[i + j * ldtabl];
            if v < 0 {
                return Err(prterr(cx, 2, "All elements of TABLE must be nonnegative."));
            }
            ntot += v;
        }
    }
    if ntot == 0 {
        return Err(prterr(cx, 3, "All elements of TABLE are zero.\nPRT and PRE are set to missing values."));
    }
    if ncol <= 1 {
        return Err(prterr(cx, 4, "NCOL must be at least 2"));
    }

    let nco = nrow.max(ncol);
    let nro = nrow.min(ncol);
    let k_dim = nrow + ncol + 1;
    let kk = k_dim * nco;

    // Simulate GNU R's iwork() workspace accounting for exact ldkey/ldstp & error 40 behavior
    let mut iwkpt = 0i32;
    let mut iwork_alloc = |number: i32, is_double: bool| -> RResult<()> {
        if is_double {
            iwkpt += number << 1;
        } else {
            iwkpt += number;
        }
        if iwkpt > iwkmax {
            return Err(prterr(cx, 40, "Out of workspace."));
        }
        Ok(())
    };
    iwork_alloc(ntot + 1, true)?;
    iwork_alloc(nco as i32, false)?;
    iwork_alloc(nco as i32, false)?;
    iwork_alloc(nco as i32, false)?;
    iwork_alloc(nro as i32, false)?;
    iwork_alloc(nro as i32, false)?;
    let ikh1 = (k_dim * 5 + (kk << 1)).max(nco * 7 + 4 * n2_stack) as i32;
    iwork_alloc(ikh1, false)?;
    let ikh2 = (nco + 1 + 2 * n2_stack).max(k_dim) as i32;
    iwork_alloc(ikh2, true)?;

    let numb = 18 + 10 * mult;
    let ldkey_i = (iwkmax - iwkpt) / numb - 1;
    if mult as f64 * ldkey_i as f64 > i32::MAX as f64 {
        return Err(
            cx.error(&format!("integer overflow would happen in 'mult * ldkey' = {}", mult as f64 * ldkey_i as f64))
        );
    }
    let ldstp_i = mult * ldkey_i;
    if ldkey_i <= 0 || ldstp_i <= 0 {
        return Err(prterr(cx, 40, "Out of workspace."));
    }
    let ldkey = ldkey_i as usize;
    let ldstp = ldstp_i as usize;

    // Allocate f2xact arrays (1-based convenience with len + 1)
    let mut key = vec![-9999i32; 2 * ldkey + 1];
    let mut key2 = vec![-9999i32; 2 * ldkey + 1];
    let mut ipoin = vec![0i32; 2 * ldkey + 1];
    let mut stp = vec![0.0f64; 2 * ldstp + 1];
    let mut ifrq = vec![0i32; 6 * ldstp + 1];
    let mut lp_arr = vec![0.0f64; 2 * ldkey + 1];
    let mut sp_arr = vec![0.0f64; 2 * ldkey + 1];
    let mut tm_arr = vec![0.0f64; 2 * ldkey + 1];

    let mut ico = vec![0i32; nco + 1];
    let mut iro = vec![0i32; nco + 1];
    let mut kyy = vec![0i32; nco + 1];
    let mut idif = vec![0i32; nro + 1];
    let mut irn = vec![0i32; nro + 1];

    let nr_gt_nc = nrow > ncol;
    for i in 1..=nrow {
        let mut s = 0;
        for j in 1..=ncol {
            s += table[(i - 1) + (j - 1) * ldtabl];
        }
        iro[i] = s;
    }
    for j in 1..=ncol {
        let mut s = 0;
        for i in 1..=nrow {
            s += table[(i - 1) + (j - 1) * ldtabl];
        }
        ico[j] = s;
    }
    iro[1..=nrow].sort_unstable();
    ico[1..=ncol].sort_unstable();
    if nr_gt_nc {
        for i in 1..=nco {
            let ii = iro[i];
            if i <= nro {
                iro[i] = ico[i];
            }
            ico[i] = ii;
        }
    }

    kyy[1] = 1;
    for i in 1..nro {
        if iro[i] < i32::MAX / kyy[i] {
            kyy[i + 1] = kyy[i] * (iro[i] + 1);
        } else {
            return Err(prterr(cx, 5, CH_ERR_5));
        }
    }
    if iro[nro] + 1 > i32::MAX / kyy[nro] {
        return Err(prterr(cx, 501, CH_ERR_5));
    }

    let ntot_u = ntot as usize;
    let mut fact = vec![0.0f64; ntot_u + 1];
    if ntot_u >= 2 {
        fact[2] = 2.0f64.ln();
    }
    let mut i = 3usize;
    while i <= ntot_u {
        fact[i] = fact[i - 1] + (i as f64).ln();
        let j = i + 1;
        if j <= ntot_u {
            fact[j] = fact[i] + fact[2] + fact[j / 2] - fact[j / 2 - 1];
        }
        i += 2;
    }

    let mut obs = TOL;
    let mut ntot_chk = 0i32;
    for j in 1..=nco {
        let mut dd = 0.0;
        if nr_gt_nc {
            for i in 1..=nro {
                let v = table[(j - 1) + (i - 1) * ldtabl];
                dd += fact[v as usize];
                ntot_chk += v;
            }
        } else {
            for i in 1..=nro {
                let v = table[(i - 1) + (j - 1) * ldtabl];
                dd += fact[v as usize];
                ntot_chk += v;
            }
        }
        obs += fact[ico[j] as usize] - dd;
    }

    let dro = f9xact(nro, ntot_chk, &iro[1..=nro], &fact);
    let prt = (obs - dro).exp();
    let mut pre = 0.0f64;
    let mut itop = 0usize;
    let maybe_chisq = expect > 0.0;

    let mut k = nco;
    let mut last = ldkey + 1;
    let mut jkey = ldkey + 1;
    let mut jstp = ldstp + 1;
    let mut jstp2 = ldstp * 3 + 1;
    let jstp3 = (ldstp << 2) + 1;
    let jstp4 = ldstp * 5 + 1;
    let mut ikkey = 0usize;
    let mut ikstp = 0usize;
    let mut ikstp2 = ldstp << 1;
    let mut ipo = 1usize;
    ipoin[1] = 1;
    stp[1] = 0.0;
    ifrq[1] = 1;
    ifrq[ikstp2 + 1] = -1;

    let mut f5st = F5State::default();
    let _ = AMISS;

    'outer_loop: loop {
        let kb = nco - k + 1;
        let mut ks = 0usize;
        let mut n = ico[kb];
        let mut kd = nro + 1;
        let mut kmax = nro;
        for item in &mut idif[1..=nro] {
            *item = 0;
        }
        loop {
            kd -= 1;
            let take = n.min(iro[kd]);
            idif[kd] = take;
            if idif[kmax] == 0 {
                kmax -= 1;
            }
            n -= take;
            if !(n > 0 && kd != 1) {
                break;
            }
        }

        if n == 0 {
            let k1 = k - 1;
            let n_col = ico[kb];
            let mut ntot_rem = 0i32;
            for i in (kb + 1)..=nco {
                ntot_rem += ico[i];
            }

            'l150: loop {
                for i in 1..=nro {
                    irn[i] = iro[i] - idif[i];
                }
                let nrb = if k1 > 1 {
                    if nro == 2 {
                        if irn[1] > irn[2] {
                            irn.swap(1, 2);
                        }
                    } else {
                        irn[1..=nro].sort_unstable();
                    }
                    let mut pos = nro + 1;
                    for i in 1..=nro {
                        if irn[i] != 0 {
                            pos = i;
                            break;
                        }
                    }
                    pos
                } else {
                    1
                };
                let nro2 = nro - nrb + 1;
                let ddf = f9xact(nro, n_col, &idif[1..=nro], &fact);
                let drn = f9xact(nro2, ntot_rem, &irn[nrb..=nro], &fact) - dro + ddf;

                let mut kval = 0i32;
                let mut itp = 0usize;
                if k1 > 1 {
                    kval = irn[1];
                    for i in 2..=nro {
                        kval += irn[i] * kyy[i];
                    }
                    let start = (kval as usize) % (ldkey << 1) + 1;
                    let mut found = false;
                    let mut last_ii = 0i32;
                    for cand in start..=(ldkey << 1) {
                        last_ii = key2[cand];
                        if last_ii == kval {
                            itp = cand;
                            found = true;
                            break;
                        } else if last_ii < 0 {
                            key2[cand] = kval;
                            lp_arr[cand] = 1.0;
                            sp_arr[cand] = 1.0;
                            itp = cand;
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        for cand in 1..start {
                            last_ii = key2[cand];
                            if last_ii == kval {
                                itp = cand;
                                found = true;
                                break;
                            } else if last_ii < 0 {
                                key2[cand] = kval;
                                lp_arr[cand] = 1.0;
                                itp = cand;
                                found = true;
                                break;
                            }
                        }
                    }
                    if !found {
                        return Err(cx.error(&format!(
                            "FEXACT error 6.  LDKEY={ldkey} is too small for this problem,\n  (ii := key2[itp={start}] = {last_ii}, ldstp={ldstp})\nTry increasing the size of the workspace and possibly 'mult'"
                        )));
                    }
                }

                // L240
                let mut psh = true;
                let mut ipn = ipoin[ipo + ikkey] as usize;
                let mut pastp = stp[ipn + ikstp];
                let mut ifreq = ifrq[ipn + ikstp];

                let (obs2, obs3, chisq, tmp) = if k1 > 1 {
                    let mut obs2 = obs - fact[ico[kb + 1] as usize] - fact[ico[kb + 2] as usize] - ddf;
                    for i in 3..=k1 {
                        obs2 -= fact[ico[kb + i] as usize];
                    }
                    if lp_arr[itp] > 0.0 {
                        let dspt = obs - obs2 - ddf;
                        lp_arr[itp] = f3xact(
                            cx,
                            nro2,
                            &irn[nrb..=nro],
                            k1,
                            &ico[kb + 1..=kb + k1],
                            ntot_rem,
                            &fact,
                            TOL,
                            n2_stack,
                        )?;
                        if lp_arr[itp] > 0.0 {
                            lp_arr[itp] = 0.0;
                        }
                        sp_arr[itp] = f4xact(nro2, &irn[nrb..=nro], k1, &ico[kb + 1..=kb + k1], dspt, &fact, TOL);
                        if sp_arr[itp] > 0.0 {
                            sp_arr[itp] = 0.0;
                        }
                        if maybe_chisq && (irn[nrb] * ico[kb + 1]) as f64 > ntot_rem as f64 * emin {
                            let mut ncell = 0usize;
                            for i in 0..nro2 {
                                for j in 1..=k1 {
                                    if (irn[nrb + i] * ico[kb + j]) as f64 >= ntot_rem as f64 * expect {
                                        ncell += 1;
                                    }
                                }
                            }
                            if (ncell * 100) as f64 >= (k1 * nro2) as f64 * percnt {
                                let mut t = 0.0;
                                for i in 0..nro2 {
                                    let v = irn[nrb + i] as usize;
                                    t += fact[v] - fact[v - 1];
                                }
                                t *= (k1 - 1) as f64;
                                for j in 1..=k1 {
                                    let v = ico[kb + j] as usize;
                                    t += (nro2 - 1) as f64 * (fact[v] - fact[v - 1]);
                                }
                                let df = ((nro2 - 1) * (k1 - 1)) as f64;
                                t += df * 1.83787706640934548356065947281;
                                t -= (nro2 * k1 - 1) as f64 * (fact[ntot_rem as usize] - fact[(ntot_rem - 1) as usize]);
                                tm_arr[itp] = (obs - dro) * -2.0 - t;
                            } else {
                                tm_arr[itp] = -9876.0;
                            }
                        } else {
                            tm_arr[itp] = -9876.0;
                        }
                    }
                    let obs3 = obs2 - lp_arr[itp];
                    let obs2 = obs2 - sp_arr[itp];
                    if tm_arr[itp] == -9876.0 { (obs2, obs3, false, 0.0) } else { (obs2, obs3, true, tm_arr[itp]) }
                } else {
                    let o = obs - drn - dro;
                    (o, o, false, 0.0)
                };

                // L300
                loop {
                    if pastp <= obs3 {
                        pre += ifreq as f64 * (pastp + drn).exp();
                    } else if pastp < obs2 {
                        if chisq {
                            let df = ((nro2 - 1) * (k1 - 1)) as f64;
                            let pv = robigo_numerics::pgamma::pgamma(
                                (tmp + (pastp + drn) * 2.0).max(0.0) / 2.0,
                                df / 2.0,
                                1.0,
                                false,
                                true,
                            );
                            pre += ifreq as f64 * (pastp + drn + pv).exp();
                        } else {
                            // Split ifrq into disjoint mutable slices for jstp, jstp2, jstp3, jstp4
                            let (s_low, s_high) = ifrq.split_at_mut(jstp3);
                            let (s_j1, s_j2) = s_low.split_at_mut(jstp2);
                            let (s_j3, s_j4) = s_high.split_at_mut(jstp4 - jstp3);
                            f5xact(
                                cx,
                                pastp + ddf,
                                TOL,
                                kval,
                                &mut key[jkey..jkey + ldkey],
                                ldkey,
                                &mut ipoin[jkey..jkey + ldkey],
                                &mut stp[jstp..jstp + ldstp],
                                ldstp,
                                &mut s_j1[jstp..jstp + ldstp],
                                &mut s_j2[..ldstp],
                                &mut s_j3[..ldstp],
                                &mut s_j4[..ldstp],
                                ifreq,
                                &mut itop,
                                psh,
                                &mut f5st,
                            )?;
                            psh = false;
                        }
                    }
                    let next_ipn = ifrq[ipn + ikstp2];
                    if next_ipn > 0 {
                        ipn = next_ipn as usize;
                        pastp = stp[ipn + ikstp];
                        ifreq = ifrq[ipn + ikstp];
                    } else {
                        break;
                    }
                }

                if f7xact(kmax, &iro[1..=nro], &mut idif[1..=nro], &mut kd, &mut ks) {
                    continue 'l150;
                }
                break;
            }
        }

        // L310
        loop {
            if !f6xact(
                nro,
                &mut iro[1..=nro],
                &kyy[1..=nro],
                &mut key[ikkey + 1..ikkey + 1 + ldkey],
                ldkey,
                &mut last,
                &mut ipo,
            ) {
                continue 'outer_loop;
            }
            k -= 1;
            itop = 0;
            ikkey = jkey - 1;
            ikstp = jstp - 1;
            ikstp2 = jstp2 - 1;
            jkey = ldkey + 2 - jkey;
            jstp = ldstp + 2 - jstp;
            jstp2 = (ldstp << 1) + jstp;
            for item in &mut key2[1..=(ldkey << 1)] {
                *item = -9999;
            }
            if k < 2 {
                return Ok((prt, pre));
            }
        }
    }
}

/// `.Call(C_Fexact, x, pars, work, mult)`
// R: stats/src/fexact.c:Fexact
#[cold]
pub fn fexact(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    pars: Root<'_>,
    work: Root<'_>,
    smult: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nr = nrows(cx, x)?.max(0) as usize;
    let nc = ncols(cx, x)?.max(0) as usize;
    let ws = as_int(cx, work)?;
    let mult = as_int(cx, smult)?;
    let rp = coerce_real_vec(cx, s, pars)?;
    let xv = read_int_vec(cx, x)?;
    let (_prt, p) = fexact_impl(cx, nr, nc, &xv, nr, rp[0], rp[1], rp[2], ws, mult)?;
    alloc_real_vec(cx, &[p])
}
