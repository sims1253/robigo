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
    /// Running sums of `w[i] / cdf_c`, for as long as calls divide by the
    /// same `cdf_c`: `[pq]wilcox` add these up again for every element.
    cdf: Vec<f64>,
    cdf_c: f64,
}

/// An allocation that failed: elements, bytes each.
type NoMemory = (u64, u64);

const EMPTY: Table = Table { m: 0, n: 0, w: Vec::new(), sigma: Vec::new(), cdf: Vec::new(), cdf_c: 0.0 };

thread_local! {
    static TABLE: RefCell<Table> = const { RefCell::new(EMPTY) };
}

/// Free the table the last `[dpq]wilcox` left.
// R: nmath/wilcox.c:wilcox_free
pub fn wilcox_free() {
    TABLE.with_borrow_mut(|t| *t = EMPTY);
}

impl Table {
    /// Keeps the table unless `m` or `n` is larger than it was made for.
    // R: nmath/wilcox.c:w_init_maybe
    fn init(&mut self, m: i32, n: i32) -> Result<(), NoMemory> {
        if m <= self.m && n <= self.n {
            return Ok(());
        }
        *self = EMPTY;
        let len = m as u64 * n as u64 / 2 + 1;
        let room = usize::try_from(len).map_err(|_| (len, 8))?;
        self.w.try_reserve_exact(room).map_err(|_| (len, 8))?;
        self.sigma.try_reserve_exact(room).map_err(|_| (len, 4))?;
        (self.m, self.n) = (m, n);
        Ok(())
    }

    // R: nmath/wilcox.c:w_fill_to_k
    fn fill_to(&mut self, m: i32, n: i32, k: usize) {
        let from = self.w.len();
        if k < from {
            return;
        }
        // cwilcox_sigma(k): the divisors of `k` up to `m`, less those from
        // `n + 1` to `m + n`; here by the multiples of each divisor
        self.sigma.resize(k + 1, 0);
        let (m, n) = (m as usize, n as usize);
        let mut sieve = |divisors: std::ops::RangeInclusive<usize>, sign: i32| {
            for d in divisors {
                for i in (from.max(1).div_ceil(d) * d..=k).step_by(d) {
                    self.sigma[i] += sign * d as i32;
                }
            }
        };
        sieve(1..=m.min(k), 1);
        sieve(n + 1..=(m + n).min(k), -1);
        for k in from..=k {
            let v = if k == 0 {
                1.0
            } else {
                // the recursion formula: w[i] * sigma[k - i], in order
                let terms = self.w.iter().zip(self.sigma[1..=k].iter().rev());
                terms.fold(0.0, |s, (&w, &g)| s + w * g as f64) / k as f64
            };
            self.w.push(v);
        }
    }

    /// The number of choices with statistic `k`.
    // R: nmath/wilcox.c:cwilcox
    fn cwilcox(&mut self, k: i32, m: i32, n: i32) -> Result<f64, NoMemory> {
        let u = m.wrapping_mul(n);
        if k < 0 || k > u {
            return Ok(0.0);
        }
        let k = if k > u / 2 { u - k } else { k }; // hence k <= floor(u / 2)
        let (i, j) = (m.min(n), m.max(n));
        if i == 0 || k == 0 {
            return Ok(if k == 0 { 1.0 } else { 0.0 });
        }
        self.init(i, j)?;
        self.fill_to(i, j, k as usize);
        Ok(self.w[k as usize])
    }

    /// `cwilcox(0) / c + ... + cwilcox(k) / c`, added in that order.
    fn sum_to(&mut self, k: i32, m: i32, n: i32, c: f64) -> Result<f64, NoMemory> {
        let u = m.checked_mul(n).unwrap_or(0);
        if k < 1 || k > u / 2 {
            // (past the half that is stored, or a size GNU R's `int` product
            // overflows for)
            let mut p = 0.0;
            for i in 0..=k {
                p += self.cwilcox(i, m, n)? / c;
            }
            return Ok(p);
        }
        let k = k as usize;
        let (i, j) = (m.min(n), m.max(n));
        self.init(i, j)?;
        if self.cdf_c.to_bits() != c.to_bits() {
            self.cdf.clear();
            self.cdf_c = c;
        }
        if k >= self.cdf.len() {
            self.fill_to(i, j, k);
            let mut p = self.cdf.last().copied().unwrap_or(0.0);
            for w in &self.w[self.cdf.len()..=k] {
                p += w / c;
                self.cdf.push(p);
            }
        }
        Ok(self.cdf[k])
    }

    /// The first `q` whose sum up to it `reached` accepts.
    fn first(&mut self, m: i32, n: i32, c: f64, reached: impl Fn(f64) -> bool) -> Result<i32, NoMemory> {
        let half = m.checked_mul(n).unwrap_or(0) / 2;
        let mut p = 0.0;
        let mut q = 0;
        // the sums there are, in steps so that a small quantile does not
        // make them all
        while q < half {
            let to = (q + 63).min(half);
            p = self.sum_to(to, m, n, c)?;
            if reached(p) {
                return Ok(self.cdf.partition_point(|&p| !reached(p)) as i32);
            }
            q = to + 1;
        }
        loop {
            p += self.cwilcox(q, m, n)? / c;
            // (GNU R does not stop when the whole sum is not enough, as when
            // the number of choices is infinite)
            if reached(p) || q as i64 >= m as i64 * n as i64 || q == i32::MAX {
                return Ok(q);
            }
            q += 1;
        }
    }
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
    let c = match TABLE.with_borrow_mut(|t| t.cwilcox(xx, mm, nn)) {
        Ok(c) => c,
        Err((nelem, size)) => return Ok(alloc_error(nelem, size)),
    };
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

    let q = (q + 1e-7).floor();

    if q < 0.0 {
        return Ok(r_dt_0(lower_tail, log_p));
    }
    if q >= m * n {
        return Ok(r_dt_1(lower_tail, log_p));
    }

    let (mm, nn) = (int("m", m)?, int("n", n)?);
    let c = choose(m + n, n);
    // Use summation of probs over the shorter range
    let (last, lower_tail) = if q <= m * n / 2.0 {
        (q, lower_tail)
    } else {
        (m * n - q - 1.0, !lower_tail) // p = 1 - p;
    };
    let p = match TABLE.with_borrow_mut(|t| t.sum_to(last as i32, mm, nn, c)) {
        Ok(p) => p,
        Err((nelem, size)) => return Ok(alloc_error(nelem, size)),
    };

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
    let q = TABLE.with_borrow_mut(|t| {
        if x <= 0.5 {
            x -= 10.0 * DBL_EPSILON;
            t.first(mm, nn, c, |p| p >= x)
        } else {
            x = 1.0 - x + 10.0 * DBL_EPSILON;
            Ok((m * n - t.first(mm, nn, c, |p| p > x)? as f64) as i32)
        }
    });
    match q {
        Ok(q) => Ok(q as f64),
        Err((nelem, size)) => Ok(alloc_error(nelem, size)),
    }
}

#[cfg(test)]
mod tests {
    use super::{dwilcox as d, pwilcox as p, qwilcox as q, *};

    fn dwilcox(x: f64, m: f64, n: f64, log: bool) -> f64 {
        d(x, m, n, log).unwrap()
    }
    fn pwilcox(x: f64, m: f64, n: f64, lower: bool, log: bool) -> f64 {
        p(x, m, n, lower, log).unwrap()
    }
    fn qwilcox(x: f64, m: f64, n: f64, lower: bool, log: bool) -> f64 {
        q(x, m, n, lower, log).unwrap()
    }

    #[test]
    fn wilcox_cache_and_symmetry() {
        wilcox_free();
        let mut total = 0.0;
        for k in 0..=30 {
            let d1 = dwilcox(k as f64, 5.0, 6.0, false);
            let d2 = dwilcox((30 - k) as f64, 6.0, 5.0, false);
            assert!((d1 - d2).abs() < 1e-15, "k={k}: {d1} vs {d2}");
            total += d1;
        }
        assert!((total - 1.0).abs() < 1e-14);
        // Cached pwilcox / qwilcox round-trip + parameter switch + free.
        for &k in &[0.0, 1.0, 14.0, 15.0, 16.0, 29.0, 30.0] {
            let p = pwilcox(k, 5.0, 6.0, true, false);
            let q = qwilcox(p, 5.0, 6.0, true, false);
            assert_eq!(q, k, "round-trip k={k}, p={p}");
        }
        // Odd m*n edge around 0.5 + 10*DBL_EPSILON (matches GNU R's 10*eps tolerance)
        assert_eq!(qwilcox(0.5 + 1e-15, 5.0, 7.0, true, false), 17.0);
        assert_eq!(qwilcox(0.5 + 1e-14, 5.0, 7.0, true, false), 18.0);
        assert!((dwilcox(0.0, 3.0, 3.0, false) - 0.05).abs() < 1e-15);
        wilcox_free();
        assert!((dwilcox(0.0, 3.0, 3.0, false) - 0.05).abs() < 1e-15);
    }
}
