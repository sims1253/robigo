use super::helpers::{alloc_real_vec, as_int, as_real, coerce_real_vec};
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

#[inline]
fn r_sign(x: i32) -> f64 {
    if x > 0 {
        1.0
    } else if x < 0 {
        -1.0
    } else {
        0.0
    }
}

// R: stats/src/ansari.c:cansari
fn cansari(k: i32, m: usize, n: usize, w: &mut [Vec<Option<Vec<f64>>>]) -> f64 {
    let mi = m as i32;
    let ni = n as i32;
    let l = (mi + 1) * (mi + 1) / 4;
    let u = l + mi * ni / 2;

    if k < l || k > u {
        return 0.0;
    }

    if w[m][n].is_none() {
        w[m][n] = Some(vec![-1.0; (u + 1) as usize]);
    }
    let ku = k as usize;
    if w[m][n].as_ref().unwrap()[ku] < 0.0 {
        let val = if m == 0 {
            if k == 0 { 1.0 } else { 0.0 }
        } else if n == 0 {
            if k == l { 1.0 } else { 0.0 }
        } else {
            cansari(k, m, n - 1, w) + cansari(k - (mi + ni + 1) / 2, m - 1, n, w)
        };
        w[m][n].as_mut().unwrap()[ku] = val;
    }
    w[m][n].as_ref().unwrap()[ku]
}

// R: stats/src/ansari.c:pAnsari
#[cold]
pub fn p_ansari(cx: &mut Cx, s: Scope<'_>, q: Root<'_>, sm: Root<'_>, sn: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let m = as_int(cx, sm)?;
    let n = as_int(cx, sn)?;
    let qv = coerce_real_vec(cx, s, q)?;
    let mu = m.max(0) as usize;
    let nu = n.max(0) as usize;
    let mut w: Vec<Vec<Option<Vec<f64>>>> = vec![vec![None; nu + 1]; mu + 1];
    let l = (m + 1) * (m + 1) / 4;
    let u = l + m * n / 2;
    let c = robigo_numerics::choose((m + n) as f64, m as f64);

    let mut pv = vec![0.0; qv.len()];
    for (i, &qi) in qv.iter().enumerate() {
        let qf = (qi + 1e-7).floor();
        if qf < l as f64 {
            pv[i] = 0.0;
        } else if qf > u as f64 {
            pv[i] = 1.0;
        } else {
            let mut p = 0.0;
            let mut j = l;
            while (j as f64) <= qf {
                p += cansari(j, mu, nu, &mut w);
                j += 1;
            }
            pv[i] = p / c;
        }
    }
    alloc_real_vec(cx, &pv)
}

// R: stats/src/ansari.c:qAnsari
#[cold]
pub fn q_ansari(cx: &mut Cx, s: Scope<'_>, p: Root<'_>, sm: Root<'_>, sn: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let m = as_int(cx, sm)?;
    let n = as_int(cx, sn)?;
    let pv = coerce_real_vec(cx, s, p)?;
    let mu = m.max(0) as usize;
    let nu = n.max(0) as usize;
    let mut w: Vec<Vec<Option<Vec<f64>>>> = vec![vec![None; nu + 1]; mu + 1];
    let l = (m + 1) * (m + 1) / 4;
    let u = l + m * n / 2;
    let c = robigo_numerics::choose((m + n) as f64, m as f64);

    let mut qv = vec![0.0; pv.len()];
    for (i, &xi) in pv.iter().enumerate() {
        if xi < 0.0 || xi > 1.0 {
            return Err(cx.error("probabilities outside [0,1] in qansari()"));
        }
        if xi == 0.0 {
            qv[i] = l as f64;
        } else if xi == 1.0 {
            qv[i] = u as f64;
        } else {
            let mut acc = 0.0;
            let mut q = 0i32;
            loop {
                acc += cansari(q, mu, nu, &mut w) / c;
                if acc >= xi {
                    break;
                }
                q += 1;
            }
            qv[i] = q as f64;
        }
    }
    alloc_real_vec(cx, &qv)
}

/// Compute Mahonian numbers `T(n, k)` for `0 <= k <= cap` (with `cap <= u_n / 2`)
/// using the exact O(n * cap) <= O(n^3 / 4) symmetric sliding-window recurrence.
///
/// Only the rising half `k <= u_m / 2` is computed via the sliding window:
/// because `T(m - 1, k) >= T(m - 1, k - m)` on the rising half, every increment
/// `prev[k] - prev[k - m]` is non-negative, preventing catastrophic floating-point
/// cancellation at large `n`. The falling half is mirrored by exact symmetry
/// `T(m, u_m - k) = T(m, k)`.
// R: stats/src/kendall.c:ckendall
fn mahonian_half(nu: usize, cap: usize) -> Vec<f64> {
    let mut prev = vec![0.0f64; cap + 1];
    let mut cur = vec![0.0f64; cap + 1];
    prev[0] = 1.0;

    for m in 2..=nu {
        let u_m = m * (m - 1) / 2;
        let half_m = u_m / 2;
        let lim = half_m.min(cap);

        let mut acc = 1.0f64;
        cur[0] = 1.0;

        let rise_end = m.min(lim + 1);
        for k in 1..rise_end {
            acc += prev[k];
            cur[k] = acc;
        }
        for k in m..=lim {
            acc += prev[k] - prev[k - m];
            cur[k] = acc;
        }

        let mirror_end = u_m.min(cap);
        for k in (half_m + 1)..=mirror_end {
            cur[k] = cur[u_m - k];
        }

        std::mem::swap(&mut prev, &mut cur);
    }

    prev
}

// R: stats/src/kendall.c:pkendall
fn pkendall_slice(qv: &[f64], n: i32) -> Vec<f64> {
    let nu = n.max(0) as usize;
    let denom = robigo_numerics::gammafn(n as f64 + 1.0);
    let u_n = if nu >= 2 { nu * (nu - 1) / 2 } else { 0 };
    let max_k = u_n as f64;

    let mut max_qf: Option<usize> = None;
    for &qi in qv {
        let qf = (qi + 1e-7).floor();
        if qf >= 0.0 && qf <= max_k {
            let k = (qf as usize).min(u_n);
            max_qf = Some(max_qf.map_or(k, |cur| cur.max(k)));
        }
    }

    let cdf: Vec<f64> = match max_qf {
        None => Vec::new(),
        Some(_) if nu == 0 => vec![0.0],
        Some(_) if nu == 1 => vec![1.0],
        Some(max_q) => {
            let cap = max_q.min(u_n / 2);
            let counts = mahonian_half(nu, cap);
            let mut prefix = Vec::with_capacity(max_q + 1);
            let mut acc = 0.0;
            for j in 0..=max_q {
                let sym_j = j.min(u_n - j);
                acc += counts[sym_j];
                prefix.push(acc);
            }
            prefix
        }
    };

    let mut pv = vec![0.0; qv.len()];
    for (i, &qi) in qv.iter().enumerate() {
        let qf = (qi + 1e-7).floor();
        if qf < 0.0 {
            pv[i] = 0.0;
        } else if qf > max_k {
            pv[i] = 1.0;
        } else if qf.is_nan() {
            pv[i] = 0.0 / denom;
        } else {
            let k = (qf as usize).min(u_n);
            pv[i] = cdf[k] / denom;
        }
    }
    pv
}

// R: stats/src/kendall.c:pKendall
pub fn p_kendall(cx: &mut Cx, s: Scope<'_>, q: Root<'_>, sn: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let qv = coerce_real_vec(cx, s, q)?;
    let n = as_int(cx, sn)?;
    let pv = pkendall_slice(&qv, n);
    alloc_real_vec(cx, &pv)
}

// R: stats/src/prho.c:prho
#[cold]
fn prho_impl(n: i32, is: f64, lower_tail: bool) -> Result<f64, i32> {
    const C1: f64 = 0.2274;
    const C2: f64 = 0.2531;
    const C3: f64 = 0.1745;
    const C4: f64 = 0.0758;
    const C5: f64 = 0.1033;
    const C6: f64 = 0.3932;
    const C7: f64 = 0.0879;
    const C8: f64 = 0.0151;
    const C9: f64 = 0.0072;
    const C10: f64 = 0.0831;
    const C11: f64 = 0.0131;
    const C12: f64 = 4.6e-4;
    const N_SMALL: i32 = 9;

    let pv_init = if lower_tail { 0.0 } else { 1.0 };
    if n <= 1 {
        return Err(1);
    }
    if is <= 0.0 {
        return Ok(pv_init);
    }
    let nf = n as f64;
    let n3 = nf * (nf * nf - 1.0) / 3.0;
    if is > n3 {
        return Ok(1.0 - pv_init);
    }

    if n <= N_SMALL {
        let nu = n as usize;
        let mut l = [0i32; 9];
        let mut nfac = 1i32;
        for i in 1..=n {
            nfac *= i;
            l[(i - 1) as usize] = i;
        }
        let ifr = if is == n3 {
            1
        } else {
            let mut ifr = 0i32;
            for _ in 0..nfac {
                let mut ise = 0i32;
                for i in 0..nu {
                    let n1 = (i as i32) + 1 - l[i];
                    ise += n1 * n1;
                }
                if is <= ise as f64 {
                    ifr += 1;
                }
                let mut n1 = nu;
                loop {
                    let mt = l[0];
                    for i in 1..n1 {
                        l[i - 1] = l[i];
                    }
                    n1 -= 1;
                    l[n1] = mt;
                    if !(mt == (n1 as i32) + 1 && n1 > 1) {
                        break;
                    }
                }
            }
            ifr
        };
        let num = if lower_tail { nfac - ifr } else { ifr };
        Ok(num as f64 / nfac as f64)
    } else {
        let y = nf;
        let b = 1.0 / y;
        let x = (6.0 * (is - 1.0) * b / (y * y - 1.0) - 1.0) * (y - 1.0).sqrt();
        let y2 = x * x;
        let u = x
            * b
            * (C1
                + b * (C2 + C3 * b)
                + y2 * (-C4 + b * (C5 + C6 * b)
                    - y2 * b * (C7 + C8 * b - y2 * (C9 - C10 * b + y2 * b * (C11 - C12 * y2)))));
        let adj = u / (y2 / 2.0).exp();
        let p = (if lower_tail { -adj } else { adj }) + robigo_numerics::norm::pnorm(x, 0.0, 1.0, lower_tail, false);
        Ok(p.clamp(0.0, 1.0))
    }
}

// R: stats/src/prho.c:pRho
#[cold]
pub fn p_rho(cx: &mut Cx, _s: Scope<'_>, q: Root<'_>, sn: Root<'_>, lower: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let s_val = as_real(cx, q)?;
    let n = as_int(cx, sn)?;
    let ltail = as_int(cx, lower)? != 0;
    match prho_impl(n, s_val, ltail) {
        Ok(p) => alloc_real_vec(cx, &[p]),
        Err(_) => Err(cx.error("invalid sample size 'n' in C routine prho(n,s,*)")),
    }
}

// R: stats/src/swilk.c:poly
fn poly(cc: &[f64], x: f64) -> f64 {
    let mut ret_val = cc[0];
    let nord = cc.len();
    if nord > 1 {
        let mut p = x * cc[nord - 1];
        for j in (1..nord - 1).rev() {
            p = (p + cc[j]) * x;
        }
        ret_val += p;
    }
    ret_val
}

// R: stats/src/swilk.c:swilk
#[cold]
fn swilk_impl(x: &[f64]) -> (f64, f64, i32) {
    let n = x.len();
    let nn2 = n / 2;
    let mut a = vec![0.0; nn2 + 1]; // 1-based

    const SMALL: f64 = 1e-19;
    const G: [f64; 2] = [-2.273, 0.459];
    const C1: [f64; 6] = [0.0, 0.221157, -0.147981, -2.07119, 4.434685, -2.706056];
    const C2: [f64; 6] = [0.0, 0.042981, -0.293762, -1.752461, 5.682633, -3.582633];
    const C3: [f64; 4] = [0.544, -0.39978, 0.025054, -6.714e-4];
    const C4: [f64; 4] = [1.3822, -0.77857, 0.062767, -0.0020322];
    const C5: [f64; 4] = [-1.5861, -0.31082, -0.083751, 0.0038915];
    const C6: [f64; 3] = [-0.4803, -0.082676, 0.0030302];

    let mut w = 0.0;
    let mut pw = 1.0;
    if n < 3 {
        return (w, pw, 1);
    }

    let an = n as f64;
    if n == 3 {
        a[1] = 0.70710678;
    } else {
        let an25 = an + 0.25;
        let mut summ2 = 0.0;
        for i in 1..=nn2 {
            a[i] = robigo_numerics::norm::qnorm((i as f64 - 0.375) / an25, 0.0, 1.0, true, false);
            summ2 += a[i] * a[i];
        }
        summ2 *= 2.0;
        let ssumm2 = summ2.sqrt();
        let rsn = 1.0 / an.sqrt();
        let a1 = poly(&C1, rsn) - a[1] / ssumm2;

        let (i1, fac) = if n > 5 {
            let a2 = -a[2] / ssumm2 + poly(&C2, rsn);
            let fac = ((summ2 - 2.0 * (a[1] * a[1]) - 2.0 * (a[2] * a[2])) / (1.0 - 2.0 * (a1 * a1) - 2.0 * (a2 * a2)))
                .sqrt();
            a[2] = a2;
            (3, fac)
        } else {
            let fac = ((summ2 - 2.0 * (a[1] * a[1])) / (1.0 - 2.0 * (a1 * a1))).sqrt();
            (2, fac)
        };
        a[1] = a1;
        for i in i1..=nn2 {
            a[i] /= -fac;
        }
    }

    let range = x[n - 1] - x[0];
    if range < SMALL {
        return (w, pw, 6);
    }

    let mut ifault = 0i32;
    let mut xx = x[0] / range;
    let mut sx = xx;
    let mut sa = -a[1];
    let mut i = 1usize;
    let mut j = n - 1;
    while i < n {
        let xi = x[i] / range;
        if xx - xi > SMALL {
            ifault = 7;
        }
        sx += xi;
        i += 1;
        if i != j {
            sa += r_sign(i as i32 - j as i32) * a[i.min(j)];
        }
        xx = xi;
        j = j.wrapping_sub(1);
    }
    if n > 5000 {
        ifault = 2;
    }

    sa /= an;
    sx /= an;
    let mut ssa = 0.0;
    let mut ssx = 0.0;
    let mut sax = 0.0;
    for i in 0..n {
        let j = n - 1 - i;
        let asa = if i != j { r_sign(i as i32 - j as i32) * a[1 + i.min(j)] - sa } else { -sa };
        let xsx = x[i] / range - sx;
        ssa += asa * asa;
        ssx += xsx * xsx;
        sax += asa * xsx;
    }

    let ssassx = (ssa * ssx).sqrt();
    let w1 = (ssassx - sax) * (ssassx + sax) / (ssa * ssx);
    w = 1.0 - w1;

    if n == 3 {
        let pi6 = 1.90985931710274;
        let stqr = 1.04719755119660;
        pw = pi6 * (w.sqrt().asin() - stqr);
        if pw < 0.0 {
            pw = 0.0;
        }
        return (w, pw, ifault);
    }

    let mut y = w1.ln();
    let lnan = an.ln();
    let (m, s_val) = if n <= 11 {
        let gamma = poly(&G, an);
        if y >= gamma {
            pw = 1e-99;
            return (w, pw, ifault);
        }
        y = -(gamma - y).ln();
        (poly(&C3, an), poly(&C4, an).exp())
    } else {
        (poly(&C5, lnan), poly(&C6, lnan).exp())
    };
    pw = robigo_numerics::norm::pnorm(y, m, s_val, false, false);
    (w, pw, ifault)
}

// R: stats/src/swilk.c:SWilk
#[cold]
pub fn swilk(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let xv = coerce_real_vec(cx, s, x)?;
    let (w, pw, ifault) = swilk_impl(&xv);
    if ifault > 0 && ifault != 7 {
        return Err(cx.error(&format!("ifault={ifault}. This should not happen")));
    }
    alloc_real_vec(cx, &[w, pw])
}

#[cfg(test)]
mod kendall_tests {
    use super::{mahonian_half, pkendall_slice};

    fn ckendall_ref(k: i32, n: usize, w: &mut [Option<Vec<f64>>]) -> f64 {
        let ni = n as i32;
        let u = ni * (ni - 1) / 2;
        if k < 0 || k > u {
            return 0.0;
        }
        if w[n].is_none() {
            w[n] = Some(vec![-1.0; (u + 1) as usize]);
        }
        let ku = k as usize;
        if w[n].as_ref().unwrap()[ku] < 0.0 {
            let val = if n == 1 {
                if k == 0 { 1.0 } else { 0.0 }
            } else {
                let mut s = 0.0;
                for i in 0..ni {
                    s += ckendall_ref(k - i, n - 1, w);
                }
                s
            };
            w[n].as_mut().unwrap()[ku] = val;
        }
        w[n].as_ref().unwrap()[ku]
    }

    #[test]
    fn mahonian_half_matches_reference_and_factorial_sum() {
        for n in 2..=18usize {
            let u = n * (n - 1) / 2;
            let half = u / 2;
            let fast = mahonian_half(n, half);
            let mut w = vec![None; n + 1];
            for k in 0..=u {
                let got = fast[k.min(u - k)];
                let exp = ckendall_ref(k as i32, n, &mut w);
                assert_eq!(got, exp, "exact mismatch at n={n}, k={k}");
            }
        }
        for n in 19..=60usize {
            let u = n * (n - 1) / 2;
            let half = u / 2;
            let fast = mahonian_half(n, half);
            assert_eq!(fast[0], 1.0);
            let total: f64 = (0..=u).map(|k| fast[k.min(u - k)]).sum();
            let fact = robigo_numerics::gammafn((n + 1) as f64);
            let rel = (total - fact).abs() / fact;
            assert!(rel < 1e-13, "sum mismatch at n={n}: rel={rel}");
        }
    }

    #[test]
    fn pkendall_small_and_negative_n_never_panics() {
        let qs = [-1.0, 0.0, 0.5, 1.0, 2.0, 3.0, 4.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];

        // GNU R 4.6.2: n = 0 => [0, 0, 0, 1, 1, 1, 1, 0, 1, 0]
        assert_eq!(pkendall_slice(&qs, 0), vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0]);
        // GNU R 4.6.2: n = 1 => [0, 1, 1, 1, 1, 1, 1, 0, 1, 0]
        assert_eq!(pkendall_slice(&qs, 1), vec![0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0]);
        // GNU R 4.6.2: n = 2 => [0, 0.5, 0.5, 1, 1, 1, 1, 0, 1, 0]
        assert_eq!(pkendall_slice(&qs, 2), vec![0.0, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0]);

        // Negative n (including NA_integer_ = i32::MIN): GNU R segfaults/OOMs,
        // robigo must never panic OOB.
        for &n in &[-2, -1, i32::MIN] {
            let out = pkendall_slice(&qs, n);
            assert_eq!(out.len(), qs.len());
            assert_eq!(out[0], 0.0);
            assert!(out[1].is_nan());
            assert!(out[2].is_nan());
            assert_eq!(out[3], 1.0);
            assert_eq!(out[4], 1.0);
            assert_eq!(out[5], 1.0);
            assert_eq!(out[6], 1.0);
            assert!(out[7].is_nan());
            assert_eq!(out[8], 1.0);
            assert_eq!(out[9], 0.0);
        }
    }
}
