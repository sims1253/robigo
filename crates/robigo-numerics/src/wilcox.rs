//! The Wilcoxon rank sum distribution: wilcox.c.

use super::gamma::{choose, lchoose};
use super::*;
use std::cell::RefCell;

/// wilcox.c's static table: one half of the distribution for the sizes it
/// was made for, filled up to `w.len() - 1` (`max_k`).
///
/// GNU R keeps it from one element of `x`, `m` and `n` to the next (the R
/// wrappers free it, [`wilcox_free`]) and makes a new one only for a larger
/// `m` or `n`: a call for smaller sizes reads what the larger ones filled.
/// The results show it, so robigo keeps it as long.
struct Table {
    m: i32,
    n: i32,
    w: Vec<f64>,
    sigma: Vec<i32>,
}

thread_local! {
    static TABLE: RefCell<Table> = const { RefCell::new(Table { m: 0, n: 0, w: Vec::new(), sigma: Vec::new() }) };
}

/// Free the table the last `[dpq]wilcox` left.
// R: nmath/wilcox.c:wilcox_free
pub fn wilcox_free() {
    TABLE.with_borrow_mut(|t| *t = Table { m: 0, n: 0, w: Vec::new(), sigma: Vec::new() });
}

/// `sigma(k)`: the divisors of `k` up to `m`, less those from `n + 1` to
/// `m + n`.
// R: nmath/wilcox.c:cwilcox_sigma
fn cwilcox_sigma(k: i32, m: i32, n: i32) -> i32 {
    let divisors = |r: std::ops::RangeInclusive<i32>| r.filter(|d| k % d == 0).sum::<i32>();
    divisors(1..=m.min(k)) - divisors(n.saturating_add(1)..=m.wrapping_add(n).min(k))
}

impl Table {
    // R: nmath/wilcox.c:w_fill_to_k
    fn fill_to(&mut self, m: i32, n: i32, k: i32) {
        for k in self.w.len()..=k as usize {
            self.sigma.push(cwilcox_sigma(k as i32, m, n));
            let v = if k == 0 {
                1.0
            } else {
                // the recursion formula: w[i] * sigma[k - i], in order
                let terms = self.w.iter().zip(self.sigma[1..].iter().rev());
                terms.fold(0.0, |s, (&w, &g)| s + w * g as f64) / k as f64
            };
            self.w.push(v);
        }
    }
}

/// The number of choices with statistic `k`.
// R: nmath/wilcox.c:cwilcox
fn cwilcox(k: i32, m: i32, n: i32) -> f64 {
    let u = m.wrapping_mul(n);
    if k < 0 || k > u {
        return 0.0;
    }
    let k = if k > u / 2 { u - k } else { k }; // hence k <= floor(u / 2)
    let (i, j) = (m.min(n), m.max(n));
    if i == 0 || k == 0 {
        return if k == 0 { 1.0 } else { 0.0 };
    }
    TABLE.with_borrow_mut(|t| {
        // w_init_maybe
        if i > t.m || j > t.n {
            *t = Table { m: i, n: j, w: Vec::new(), sigma: Vec::new() };
        }
        t.fill_to(i, j, k);
        t.w[k as usize]
    })
}

/// `v` as a C `int`, or GNU R's error for a size (or statistic) past it.
fn int(name: &str, v: f64) -> Result<i32, String> {
    if v > i32::MAX as f64 { Err(format!("{name}({}) > INT_MAX", fmt_g(v))) } else { Ok(v as i32) }
}

/// `Err`: GNU R's message for a size past `INT_MAX`.
// R: nmath/wilcox.c:dwilcox
pub fn dwilcox(x: f64, m: f64, n: f64, give_log: bool) -> Result<f64, String> {
    if x.is_nan() || m.is_nan() || n.is_nan() {
        return Ok(x + m + n);
    }
    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return Ok(ML_NAN);
    }

    if r_nonint(x) {
        return Ok(r_d__0(give_log));
    }
    let x = r_forceint(x);
    if x < 0.0 || x > m * n {
        return Ok(r_d__0(give_log));
    }

    let (mm, nn, xx) = (int("m", m)?, int("n", n)?, int("x", x)?);
    let c = cwilcox(xx, mm, nn);
    Ok(if give_log { c.ln() - lchoose(m + n, n) } else { c / choose(m + n, n) })
}

/// `Err`: GNU R's message for a size past `INT_MAX`.
// R: nmath/wilcox.c:pwilcox
pub fn pwilcox(q: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> Result<f64, String> {
    if q.is_nan() || m.is_nan() || n.is_nan() {
        return Ok(q + m + n);
    }
    if !m.is_finite() || !n.is_finite() {
        return Ok(ML_NAN);
    }
    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return Ok(ML_NAN);
    }

    let mut q = (q + 1e-7).floor();

    if q < 0.0 {
        return Ok(r_dt_0(lower_tail, log_p));
    }
    if q >= m * n {
        return Ok(r_dt_1(lower_tail, log_p));
    }

    let (mm, nn) = (int("m", m)?, int("n", n)?);
    let c = choose(m + n, n);
    let mut p = 0.0;
    let mut lower_tail = lower_tail;
    // Use summation of probs over the shorter range
    if q <= m * n / 2.0 {
        let mut i = 0.0;
        while i <= q {
            p += cwilcox(i as i32, mm, nn) / c;
            i += 1.0;
        }
    } else {
        q = m * n - q;
        let mut i = 0.0;
        while i < q {
            p += cwilcox(i as i32, mm, nn) / c;
            i += 1.0;
        }
        lower_tail = !lower_tail; // p = 1 - p;
    }

    Ok(r_dt_val(p, lower_tail, log_p))
}

/// `Err`: GNU R's message for a size past `INT_MAX`.
// R: nmath/wilcox.c:qwilcox
pub fn qwilcox(x: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> Result<f64, String> {
    if x.is_nan() || m.is_nan() || n.is_nan() {
        return Ok(x + m + n);
    }
    if !x.is_finite() || !m.is_finite() || !n.is_finite() {
        return Ok(ML_NAN);
    }
    if r_q_p01_check(x, log_p) {
        return Ok(ML_NAN);
    }

    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return Ok(ML_NAN);
    }

    if x == r_dt_0(lower_tail, log_p) {
        return Ok(0.0);
    }
    if x == r_dt_1(lower_tail, log_p) {
        return Ok(m * n);
    }

    let mut x = x;
    if log_p || !lower_tail {
        x = r_dt_qiv(x, lower_tail, log_p); // lower_tail, non-log "p"
    }

    let (mm, nn) = (int("m", m)?, int("n", n)?);
    let c = choose(m + n, n);
    let mut p = 0.0;
    let mut q = 0;
    if x <= 0.5 {
        x -= 10.0 * DBL_EPSILON;
        loop {
            p += cwilcox(q, mm, nn) / c;
            if p >= x {
                break;
            }
            q += 1;
        }
    } else {
        x = 1.0 - x + 10.0 * DBL_EPSILON;
        loop {
            p += cwilcox(q, mm, nn) / c;
            if p > x {
                q = (m * n - q as f64) as i32;
                break;
            }
            q += 1;
        }
    }

    Ok(q as f64)
}
