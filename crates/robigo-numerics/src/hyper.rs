//! The hypergeometric distribution: dhyper.c, phyper.c, qhyper.c and
//! rhyper.c.

use super::binom::{dbinom_raw, dbinom_raw_462};
use super::gamma::lfastchoose;
use super::rand::rbinom;
use super::rng::Rng;
use super::*;

/// R: nmath/dhyper.c:dhyper
pub fn dhyper(x: f64, r: f64, b: f64, n: f64, give_log: bool) -> f64 {
    dhyper_with::<false>(x, r, b, n, give_log)
}

/// R 4.6.2: nmath/dhyper.c:dhyper (uses R 4.6.2 `dbinom_raw` / `bd0`).
pub fn dhyper_462(x: f64, r: f64, b: f64, n: f64, give_log: bool) -> f64 {
    dhyper_with::<true>(x, r, b, n, give_log)
}

fn dhyper_with<const R462: bool>(x: f64, r: f64, b: f64, n: f64, give_log: bool) -> f64 {
    if x.is_nan() || r.is_nan() || b.is_nan() || n.is_nan() {
        return x + r + b + n;
    }
    if r_d_neg_i_nonint(r) || r_d_neg_i_nonint(b) || r_d_neg_i_nonint(n) || n > r + b {
        return ML_NAN;
    }
    if x < 0.0 {
        return r_d__0(give_log);
    }
    if let Some(v) = r_d_nonint_check(x, give_log) {
        return v;
    }
    let x = r_forceint(x);
    let r = r_forceint(r);
    let b = r_forceint(b);
    let n = r_forceint(n);

    if n < x || r < x || n - x > b {
        return r_d__0(give_log);
    }
    if n == 0.0 {
        return if x == 0.0 { r_d__1(give_log) } else { r_d__0(give_log) };
    }
    let p = n / (r + b);
    let q = (r + b - n) / (r + b);
    let dbinom = if R462 { dbinom_raw_462 } else { dbinom_raw };
    let p1 = dbinom(x, r, p, q, give_log);
    let p2 = dbinom(n - x, b, p, q, give_log);
    let p3 = dbinom(n, r + b, p, q, give_log);
    if give_log { p1 + p2 - p3 } else { p1 * p2 / p3 }
}

use super::ldouble::LDouble;

/// R: nmath/phyper.c:pdhyper -- phyper(x, ..)/dhyper(x, ..) (log scale if
/// log_p), assuming x * (NR + NB) <= n * NR. `sum` and `term` are
/// `long double` in C.
fn pdhyper(x: f64, nr: f64, nb: f64, n: f64, log_p: bool) -> f64 {
    let ss = LDouble::pdhyper_sum(x, nb - n, n + 1.0, nr + 1.0);
    if log_p { log1p(ss) } else { 1.0 + ss }
}

/// R: nmath/phyper.c:phyper
pub fn phyper(x: f64, nr: f64, nb: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    phyper_with::<false>(x, nr, nb, n, lower_tail, log_p)
}

/// R 4.6.2: nmath/phyper.c:phyper (uses R 4.6.2 `dhyper`).
pub fn phyper_462(x: f64, nr: f64, nb: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    phyper_with::<true>(x, nr, nb, n, lower_tail, log_p)
}

fn phyper_with<const R462: bool>(x: f64, nr: f64, nb: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if x.is_nan() || nr.is_nan() || nb.is_nan() || n.is_nan() {
        return x + nr + nb + n;
    }
    let mut x = (x + 1e-7).floor();
    let mut nr = r_forceint(nr);
    let mut nb = r_forceint(nb);
    let n = r_forceint(n);
    let mut lower_tail = lower_tail;

    if nr < 0.0 || nb < 0.0 || !(nr + nb).is_finite() || n < 0.0 || n > nr + nb {
        return ML_NAN;
    }
    if x * (nr + nb) > n * nr {
        std::mem::swap(&mut nb, &mut nr);
        x = n - x - 1.0;
        lower_tail = !lower_tail;
    }
    if x < 0.0 || x < n - nb {
        return r_dt_0(lower_tail, log_p);
    }
    if x >= nr || x >= n {
        return r_dt_1(lower_tail, log_p);
    }
    let d = dhyper_with::<R462>(x, nr, nb, n, log_p);
    if (!log_p && d == 0.0) || (log_p && d == ML_NEGINF) {
        return r_dt_0(lower_tail, log_p);
    }
    let pd = pdhyper(x, nr, nb, n, log_p);
    if log_p { r_dt_log_(d + pd, lower_tail) } else { r_d_lval(d * pd, lower_tail) }
}

/// R: nmath/qhyper.c:qhyper
pub fn qhyper(p: f64, nr: f64, nb: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if p.is_nan() || nr.is_nan() || nb.is_nan() || n.is_nan() {
        return p + nr + nb + n;
    }
    if !p.is_finite() || !nr.is_finite() || !nb.is_finite() || !n.is_finite() {
        return ML_NAN;
    }
    let mut nr = r_forceint(nr);
    let mut nb = r_forceint(nb);
    let big_n = nr + nb;
    let n = r_forceint(n);
    if nr < 0.0 || nb < 0.0 || n < 0.0 || n > big_n {
        return ML_NAN;
    }
    let xstart = fmax2(0.0, n - nb);
    let xend = fmin2(n, nr);
    if let Some(v) = r_q_p01_boundaries(p, xstart, xend, lower_tail, log_p) {
        return v;
    }
    let mut xr = xstart;
    let mut xb = n - xr;
    let small_n = big_n < 1000.0;
    let mut term = lfastchoose(nr, xr) + lfastchoose(nb, xb) - lfastchoose(big_n, n);
    if small_n {
        term = term.exp();
    }
    nr -= xr;
    nb -= xb;

    let mut p = p;
    if !lower_tail || log_p {
        p = r_dt_qiv(p, lower_tail, log_p);
    }
    p *= 1.0 - 1000.0 * DBL_EPSILON;
    let mut sum = if small_n { term } else { term.exp() };

    while sum < p && xr < xend {
        xr += 1.0;
        nb += 1.0;
        if small_n {
            term *= (nr / xr) * (xb / nb);
        } else {
            term += ((nr / xr) * (xb / nb)).ln();
        }
        sum += if small_n { term } else { term.exp() };
        xb -= 1.0;
        nr -= 1.0;
    }
    xr
}

/// R: nmath/rhyper.c:afc -- log(i!)
fn afc(i: i32) -> f64 {
    const AL: [f64; 8] = [
        0.0,
        0.0,
        0.69314718055994530941723212145817,
        1.79175946922805500081247735838070,
        3.17805383034794561964694160129705,
        4.78749174278204599424770093452324,
        6.57925121201010099506017829290394,
        8.52516136106541430016553103634712,
    ];
    if i < 0 {
        mathlib_warning(format!("rhyper.c: afc(i), i={} < 0 -- SHOULD NOT HAPPEN!\n", i));
        return -1.0;
    }
    if i <= 7 {
        return AL[i as usize];
    }
    let di = i as f64;
    let i2 = di * di;
    (di + 0.5) * di.ln() - di + M_LN_SQRT_2PI + (0.0833333333333333 - 0.00277777777777778 / i2) / di
}

/// R: nmath/rhyper.c cached setup parameters, stored per-`Rng` (isolate-local).
pub(crate) struct RhyperCache {
    n1s: i32,
    n2s: i32,
    ks: i32,
    n1: i32,
    n2: i32,
    k: i32,
    m: i32,
    minjx: i32,
    maxjx: i32,
    // branch II (HIN)
    w: f64,
    // branch III (H2PE)
    a: f64,
    xl: f64,
    xr: f64,
    lamdl: f64,
    lamdr: f64,
    p1: f64,
    p2: f64,
    p3: f64,
}

impl RhyperCache {
    fn new() -> Self {
        Self {
            n1s: -1,
            n2s: -1,
            ks: -1,
            n1: 0,
            n2: 0,
            k: 0,
            m: 0,
            minjx: 0,
            maxjx: 0,
            w: 0.0,
            a: 0.0,
            xl: 0.0,
            xr: 0.0,
            lamdl: 0.0,
            lamdr: 0.0,
            p1: 0.0,
            p2: 0.0,
            p3: 0.0,
        }
    }
}

/// R: nmath/rhyper.c:rhyper -- NR 'red', NB 'blue', n drawn; how many red.
pub fn rhyper(rng: &mut Rng, nn1in: f64, nn2in: f64, kkin: f64) -> f64 {
    if !nn1in.is_finite() || !nn2in.is_finite() || !kkin.is_finite() {
        return ML_NAN;
    }
    let nn1in = r_forceint(nn1in);
    let nn2in = r_forceint(nn2in);
    let kkin = r_forceint(kkin);

    if nn1in < 0.0 || nn2in < 0.0 || kkin < 0.0 || kkin > nn1in + nn2in {
        return ML_NAN;
    }
    if nn1in >= INT_MAX as f64 || nn2in >= INT_MAX as f64 || kkin >= INT_MAX as f64 {
        if kkin == 1.0 {
            return rbinom(rng, kkin, nn1in / (nn1in + nn2in));
        }
        let u = rng.unif_rand();
        return qhyper(u, nn1in, nn2in, kkin, false, false);
    }
    let nn1 = nn1in as i32;
    let nn2 = nn2in as i32;
    let kk = kkin as i32;
    let big_n = nn1 as f64 + nn2 as f64;

    // set-up (setup1: n1, n2; setup2: k), cached on `rng.hyper`
    let (n1, n2, k, m, minjx, maxjx, w, a, xl, xr, lamdl, lamdr, p1, p2, p3) = {
        let c = rng.hyper.get_or_insert_with(|| Box::new(RhyperCache::new()));
        let (setup1, setup2) = if nn1 != c.n1s || nn2 != c.n2s {
            (true, true)
        } else if kk != c.ks {
            (false, true)
        } else {
            (false, false)
        };
        if setup1 {
            c.n1s = nn1;
            c.n2s = nn2;
            if nn1 <= nn2 {
                c.n1 = nn1;
                c.n2 = nn2;
            } else {
                c.n1 = nn2;
                c.n2 = nn1;
            }
        }
        if setup2 {
            c.ks = kk;
            if kk as f64 + kk as f64 >= big_n {
                c.k = (big_n - kk as f64) as i32;
            } else {
                c.k = kk;
            }
        }
        if setup1 || setup2 {
            c.m = ((c.k as f64 + 1.0) * (c.n1 as f64 + 1.0) / (big_n + 2.0)) as i32;
            c.minjx = imax2(0, c.k - c.n2);
            c.maxjx = imin2(c.n1, c.k);
            if c.minjx == c.maxjx {
                // branch I: degenerate
            } else if c.m - c.minjx < 10 {
                // branch II: HIN
                const CON: f64 = 57.5646273248511421;
                let lw = if c.k < c.n2 {
                    afc(c.n2) + afc(c.n1 + c.n2 - c.k) - afc(c.n2 - c.k) - afc(c.n1 + c.n2)
                } else {
                    afc(c.n1) + afc(c.k) - afc(c.k - c.n2) - afc(c.n1 + c.n2)
                };
                c.w = (lw + CON).exp();
            } else {
                // branch III: H2PE
                let s = ((big_n - c.k as f64) * c.k as f64 * c.n1 as f64 * c.n2 as f64 / (big_n - 1.0) / big_n / big_n)
                    .sqrt();
                let d = ((1.5 * s) as i32) as f64 + 0.5;
                c.xl = c.m as f64 - d + 0.5;
                c.xr = c.m as f64 + d + 0.5;
                c.a = afc(c.m) + afc(c.n1 - c.m) + afc(c.k - c.m) + afc(c.n2 - c.k + c.m);
                let kl = (c.a
                    - afc(c.xl as i32)
                    - afc((c.n1 as f64 - c.xl) as i32)
                    - afc((c.k as f64 - c.xl) as i32)
                    - afc((c.n2 as f64 - c.k as f64 + c.xl) as i32))
                .exp();
                let kr = (c.a
                    - afc((c.xr - 1.0) as i32)
                    - afc((c.n1 as f64 - c.xr + 1.0) as i32)
                    - afc((c.k as f64 - c.xr + 1.0) as i32)
                    - afc((c.n2 as f64 - c.k as f64 + c.xr - 1.0) as i32))
                .exp();
                c.lamdl = -(c.xl * (c.n2 as f64 - c.k as f64 + c.xl)
                    / (c.n1 as f64 - c.xl + 1.0)
                    / (c.k as f64 - c.xl + 1.0))
                    .ln();
                c.lamdr = -((c.n1 as f64 - c.xr + 1.0) * (c.k as f64 - c.xr + 1.0)
                    / c.xr
                    / (c.n2 as f64 - c.k as f64 + c.xr))
                    .ln();
                c.p1 = d + d;
                c.p2 = c.p1 + kl / c.lamdl;
                c.p3 = c.p2 + kr / c.lamdr;
            }
        }
        (c.n1, c.n2, c.k, c.m, c.minjx, c.maxjx, c.w, c.a, c.xl, c.xr, c.lamdl, c.lamdr, c.p1, c.p2, c.p3)
    };

    let mut ix: i32;
    if minjx == maxjx {
        // I: degenerate distribution
        ix = maxjx;
    } else if m - minjx < 10 {
        // II: (Scaled) algorithm HIN (inverse transformation)
        const SCALE: f64 = 1e25;
        'l10: loop {
            let mut p = w;
            ix = minjx;
            let mut u = rng.unif_rand() * SCALE;
            while u > p {
                u -= p;
                p *= (n1 as f64 - ix as f64) * (k - ix) as f64;
                ix += 1;
                p = p / ix as f64 / (n2 - k + ix) as f64;
                if ix > maxjx {
                    continue 'l10;
                }
            }
            break;
        }
    } else {
        // III: H2PE Algorithm
        let mut n_uv = 0;
        loop {
            // L30:
            let u = rng.unif_rand() * p3;
            let mut v = rng.unif_rand();
            n_uv += 1;
            if n_uv >= 10000 {
                // REprintf in C (printed directly to stderr, not a warning)
                eprint!("rhyper(*, n1={}, n2={}, k={}): branch III: giving up after {} rejections", nn1, nn2, kk, n_uv);
                return ML_NAN;
            }
            if u < p1 {
                ix = (xl + u) as i32;
            } else if u <= p2 {
                ix = (xl + v.ln() / lamdl) as i32;
                if ix < minjx {
                    continue;
                }
                v = v * (u - p1) * lamdl;
            } else {
                ix = (xr - v.ln() / lamdr) as i32;
                if ix > maxjx {
                    continue;
                }
                v = v * (u - p2) * lamdr;
            }

            let reject;
            if m < 100 || ix <= 50 {
                // explicit evaluation
                let mut f = 1.0;
                if m < ix {
                    for i in (m + 1)..=ix {
                        f = f * (n1 - i + 1) as f64 * (k - i + 1) as f64 / (n2 - k + i) as f64 / i as f64;
                    }
                } else if m > ix {
                    for i in (ix + 1)..=m {
                        f = f * i as f64 * (n2 - k + i) as f64 / (n1 - i + 1) as f64 / (k - i + 1) as f64;
                    }
                }
                reject = !(v <= f);
            } else {
                const DELTAL: f64 = 0.0078;
                const DELTAU: f64 = 0.0034;
                // squeeze using upper and lower bounds
                let y = ix as f64;
                let y1 = y + 1.0;
                let ym = y - m as f64;
                let yn = n1 as f64 - y + 1.0;
                let yk = k as f64 - y + 1.0;
                let nk = n2 as f64 - k as f64 + y1;
                let r = -ym / y1;
                let s = ym / yn;
                let t = ym / yk;
                let e = -ym / nk;
                let g = yn * yk / (y1 * nk) - 1.0;
                let mut dg = 1.0;
                if g < 0.0 {
                    dg = 1.0 + g;
                }
                let gu = g * (1.0 + g * (-0.5 + g / 3.0));
                let gl = gu - 0.25 * (g * g * g * g) / dg;
                let xm = m as f64 + 0.5;
                let xn = n1 as f64 - m as f64 + 0.5;
                let xk = k as f64 - m as f64 + 0.5;
                let nm = n2 as f64 - k as f64 + xm;
                let ub = y * gu - m as f64 * gl
                    + DELTAU
                    + xm * r * (1. + r * (-0.5 + r / 3.0))
                    + xn * s * (1. + s * (-0.5 + s / 3.0))
                    + xk * t * (1. + t * (-0.5 + t / 3.0))
                    + nm * e * (1. + e * (-0.5 + e / 3.0));
                let alv = v.ln();
                if alv > ub {
                    reject = true;
                } else {
                    let mut dr = xm * (r * r * r * r);
                    if r < 0.0 {
                        dr /= 1.0 + r;
                    }
                    let mut ds = xn * (s * s * s * s);
                    if s < 0.0 {
                        ds /= 1.0 + s;
                    }
                    let mut dt = xk * (t * t * t * t);
                    if t < 0.0 {
                        dt /= 1.0 + t;
                    }
                    let mut de = nm * (e * e * e * e);
                    if e < 0.0 {
                        de /= 1.0 + e;
                    }
                    if alv < ub - 0.25 * (dr + ds + dt + de) + (y + m as f64) * (gl - gu) - DELTAL {
                        reject = false;
                    } else {
                        reject = !(alv <= (a - afc(ix) - afc(n1 - ix) - afc(k - ix) - afc(n2 - k + ix)));
                    }
                }
            }
            if !reject {
                break;
            }
        }
    }

    // L_finis: return appropriate variate
    if kk as f64 + kk as f64 >= big_n {
        if nn1 > nn2 {
            ix += kk - nn2;
        } else {
            ix = nn1 - ix;
        }
    } else if nn1 > nn2 {
        ix = kk - ix;
    }
    ix as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    #[test]
    fn rhyper_cache_matches_uncached_draws() {
        let cases = [
            (10.0, 0.0, 5.0),      // branch I: degenerate
            (5.0, 50.0, 10.0),     // branch II: HIN (k < n2)
            (10.0, 12.0, 15.0),    // branch II: HIN (kk + kk >= N)
            (50.0, 50.0, 25.0),    // branch III: H2PE small
            (500.0, 500.0, 250.0), // branch III: H2PE large (squeeze)
            (500.0, 500.0, 300.0), // setup2 only (same nn1, nn2; changed kk)
            (300.0, 200.0, 100.0), // nn1 > nn2 swap
        ];
        use crate::rng::RngKind;
        let mut rng_cached = Rng::default();
        rng_cached.init(RngKind::MersenneTwister, 12345, &mut || 1).unwrap();
        let mut rng_fresh = Rng::default();
        rng_fresh.init(RngKind::MersenneTwister, 12345, &mut || 1).unwrap();
        for &(n1, n2, k) in &cases {
            for _ in 0..20 {
                let a = rhyper(&mut rng_cached, n1, n2, k);
                rng_fresh.hyper = None;
                let b = rhyper(&mut rng_fresh, n1, n2, k);
                assert_eq!(a.to_bits(), b.to_bits(), "mismatch for ({n1}, {n2}, {k})");
            }
        }
    }
}
