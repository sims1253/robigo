//! The Wilcoxon rank sum distribution: wilcox.c.

use super::gamma::{choose, lchoose};
use super::*;
use std::cell::RefCell;

/// Cached Loeffler recurrence tables for `cwilcox(k, m, n)` and cumulative
/// sums `sum_{i=0..=k} w[i] / choose(m + n, n)` for one `(m, n)` pair (`m <= n`).
///
/// R: nmath/wilcox.c (`w`, `sigma`, `allocated_m`, `allocated_n`, `max_k`).
struct WilcoxCache {
    m: i32,
    n: i32,
    max_k: i32,
    w: Vec<f64>,
    sigma: Vec<i32>,
    cdf_c: f64,
    cdf: Vec<f64>,
}

impl WilcoxCache {
    const fn new() -> Self {
        Self { m: 0, n: 0, max_k: -1, w: Vec::new(), sigma: Vec::new(), cdf_c: 0.0, cdf: Vec::new() }
    }

    fn clear(&mut self) {
        self.m = 0;
        self.n = 0;
        self.max_k = -1;
        self.w = Vec::new();
        self.sigma = Vec::new();
        self.cdf_c = 0.0;
        self.cdf = Vec::new();
    }

    /// R: nmath/wilcox.c:w_init_maybe
    fn init_maybe(&mut self, i: i32, j: i32) -> Result<(), (u64, u64)> {
        debug_assert!(i > 0 && j > 0 && i <= j);
        if self.m == i && self.n == j && !self.w.is_empty() {
            return Ok(());
        }
        let u = (i as u64).saturating_mul(j as u64);
        let nelem = u / 2 + 1;
        self.clear();
        if nelem > usize::MAX as u64 {
            return Err((nelem, 8));
        }
        let len = nelem as usize;
        let mut w = Vec::new();
        if w.try_reserve_exact(len).is_err() {
            return Err((nelem, 8));
        }
        let mut sigma = Vec::new();
        if sigma.try_reserve_exact(len).is_err() {
            return Err((nelem, 4));
        }
        w.resize(len, 0.0);
        sigma.resize(len, 0);
        self.w = w;
        self.sigma = sigma;
        self.m = i;
        self.n = j;
        self.max_k = -1;
        Ok(())
    }

    /// R: nmath/wilcox.c:w_fill_to_k + cwilcox_sigma
    ///
    /// Lazily extends `sigma` and `w` through `new_k`. The divisor sum
    /// `cwilcox_sigma(k, m, n) = sum_{d|k, d<=m} d - sum_{d|k, n<d<=m+n} d`
    /// is computed over `[max_k + 1 ..= new_k]` by sieving multiples of `d`,
    /// producing exact integer values identical to GNU R's per-k trial division.
    fn fill_to_k(&mut self, new_k: i32) {
        if new_k <= self.max_k {
            return;
        }
        let start = (self.max_k + 1) as usize;
        let end = new_k as usize;
        let m = self.m as usize;
        let n = self.n as usize;

        let lo = start.max(1);
        if lo <= end {
            let iter1 = m.min(end);
            for d in 1..=iter1 {
                let mut mult = lo.div_ceil(d) * d;
                let di = d as i32;
                while mult <= end {
                    self.sigma[mult] += di;
                    mult += d;
                }
            }
            let iter2 = (m + n).min(end);
            if n < iter2 {
                for d in (n + 1)..=iter2 {
                    let mut mult = lo.div_ceil(d) * d;
                    let di = d as i32;
                    while mult <= end {
                        self.sigma[mult] -= di;
                        mult += d;
                    }
                }
            }
        }

        for k in start..=end {
            if k == 0 {
                self.w[0] = 1.0;
            } else {
                let mut s = 0.0;
                for i in 0..k {
                    s += self.w[i] * self.sigma[k - i] as f64;
                }
                self.w[k] = s / k as f64;
            }
        }
        self.max_k = new_k;
    }

    /// R: nmath/wilcox.c:cwilcox
    fn cwilcox(&mut self, k: i32, m: i32, n: i32) -> Result<f64, (u64, u64)> {
        let u = (m as i64) * (n as i64);
        if k < 0 || (k as i64) > u {
            return Ok(0.0);
        }
        let c = u / 2;
        let k = if (k as i64) > c { (u - k as i64) as i32 } else { k };
        let (i, j) = if m < n { (m, n) } else { (n, m) };
        if i == 0 || j == 0 || k == 0 {
            return Ok(if k == 0 { 1.0 } else { 0.0 });
        }
        self.init_maybe(i, j)?;
        self.fill_to_k(k);
        Ok(self.w[k as usize])
    }

    /// Ensures `self.cdf[..=target]` holds exact sequential prefix sums
    /// `sum_{idx=0..=k} w[idx] / c_binom` for `(i, j)` (`i <= j`, `target <= i*j/2`).
    fn ensure_cdf(&mut self, target: usize, i: i32, j: i32, c_binom: f64) -> Result<(), (u64, u64)> {
        self.init_maybe(i, j)?;
        self.fill_to_k(target as i32);
        if self.cdf_c.to_bits() != c_binom.to_bits() {
            self.cdf.clear();
            self.cdf_c = c_binom;
        }
        let mut idx = self.cdf.len();
        if idx <= target {
            let mut acc = if idx == 0 { 0.0 } else { self.cdf[idx - 1] };
            while idx <= target {
                acc += self.w[idx] / c_binom;
                self.cdf.push(acc);
                idx += 1;
            }
        }
        Ok(())
    }

    /// Cumulative sum `sum_{idx=0..=target} cwilcox(idx, m, n) / c_binom`
    /// where `target <= (m * n) / 2`.
    fn cdf_at(&mut self, target: usize, m: i32, n: i32, c_binom: f64) -> Result<f64, (u64, u64)> {
        let (i, j) = if m < n { (m, n) } else { (n, m) };
        self.ensure_cdf(target, i, j, c_binom)?;
        Ok(self.cdf[target])
    }

    /// Smallest `q >= 0` with `cdf(q) >= target` (if `inclusive`) or `cdf(q) > target`.
    fn find_quantile(&mut self, target: f64, inclusive: bool, m: i32, n: i32, c_binom: f64) -> Result<i32, (u64, u64)> {
        let (i, j) = if m < n { (m, n) } else { (n, m) };
        let u = (i as usize) * (j as usize);
        let half = u / 2;
        self.init_maybe(i, j)?;
        if self.cdf_c.to_bits() != c_binom.to_bits() {
            self.cdf.clear();
            self.cdf_c = c_binom;
        }

        let reached = |p: f64| if inclusive { p >= target } else { p > target };

        if self.cdf.is_empty() || !reached(*self.cdf.last().unwrap()) {
            // Extend lazily in chunks so small quantiles don't build the whole table.
            while self.cdf.len() <= half {
                let next_end = (self.cdf.len() + 63).min(half);
                self.ensure_cdf(next_end, i, j, c_binom)?;
                if reached(*self.cdf.last().unwrap()) {
                    break;
                }
            }
        }

        if let Some(&last) = self.cdf.last()
            && reached(last)
        {
            let q = if inclusive {
                self.cdf.partition_point(|&p| p < target)
            } else {
                self.cdf.partition_point(|&p| p <= target)
            };
            return Ok(q as i32);
        }

        // Rare case (e.g. odd m*n with x slightly above 0.5 + 10*DBL_EPSILON):
        // continue past half using symmetry w[u - q].
        let mut p = *self.cdf.last().unwrap_or(&0.0);
        let mut q = half + 1;
        while q <= u {
            p += self.w[u - q] / c_binom;
            if reached(p) {
                return Ok(q as i32);
            }
            q += 1;
        }
        Ok(u as i32)
    }
}

thread_local! {
    static CACHE: RefCell<WilcoxCache> = const { RefCell::new(WilcoxCache::new()) };
}

/// R: nmath/wilcox.c:wilcox_free
pub fn wilcox_free() {
    CACHE.with(|c| c.borrow_mut().clear());
}

/// R: nmath/wilcox.c:dwilcox
pub fn dwilcox(x: f64, m: f64, n: f64, give_log: bool) -> f64 {
    if x.is_nan() || m.is_nan() || n.is_nan() {
        return x + m + n;
    }
    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return ML_NAN;
    }

    if r_nonint(x) {
        return r_d__0(give_log);
    }
    let x = r_forceint(x);
    if x < 0.0 || x > m * n {
        return r_d__0(give_log);
    }

    let (mm, nn, xx) = (m as i32, n as i32, x as i32);
    let cw = match CACHE.with(|c| c.borrow_mut().cwilcox(xx, mm, nn)) {
        Ok(v) => v,
        Err((nelem, elsize)) => return alloc_error(nelem, elsize),
    };
    if give_log { cw.ln() - lchoose(m + n, n) } else { cw / choose(m + n, n) }
}

/// R: nmath/wilcox.c:pwilcox
pub fn pwilcox(q: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if q.is_nan() || m.is_nan() || n.is_nan() {
        return q + m + n;
    }
    if !m.is_finite() || !n.is_finite() {
        return ML_NAN;
    }
    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return ML_NAN;
    }

    let q = (q + 1e-7).floor();

    if q < 0.0 {
        return r_dt_0(lower_tail, log_p);
    }
    if q >= m * n {
        return r_dt_1(lower_tail, log_p);
    }

    let (mm, nn) = (m as i32, n as i32);
    let c = choose(m + n, n);
    let (target, lower_tail) =
        if q <= m * n / 2.0 { (q as usize, lower_tail) } else { ((m * n - q) as usize - 1, !lower_tail) };
    let p = match CACHE.with(|cache| cache.borrow_mut().cdf_at(target, mm, nn, c)) {
        Ok(v) => v,
        Err((nelem, elsize)) => return alloc_error(nelem, elsize),
    };

    r_dt_val(p, lower_tail, log_p)
}

/// R: nmath/wilcox.c:qwilcox
pub fn qwilcox(x: f64, m: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if x.is_nan() || m.is_nan() || n.is_nan() {
        return x + m + n;
    }
    if !x.is_finite() || !m.is_finite() || !n.is_finite() {
        return ML_NAN;
    }
    if r_q_p01_check(x, log_p) {
        return ML_NAN;
    }

    let m = r_forceint(m);
    let n = r_forceint(n);
    if m <= 0.0 || n <= 0.0 {
        return ML_NAN;
    }

    if x == r_dt_0(lower_tail, log_p) {
        return 0.0;
    }
    if x == r_dt_1(lower_tail, log_p) {
        return m * n;
    }

    let mut x = x;
    if log_p || !lower_tail {
        x = r_dt_qiv(x, lower_tail, log_p); // lower_tail, non-log "p"
    }

    let (mm, nn) = (m as i32, n as i32);
    let c = choose(m + n, n);
    let q = if x <= 0.5 {
        let target = x - 10.0 * DBL_EPSILON;
        match CACHE.with(|cache| cache.borrow_mut().find_quantile(target, true, mm, nn, c)) {
            Ok(q) => q,
            Err((nelem, elsize)) => return alloc_error(nelem, elsize),
        }
    } else {
        let target = 1.0 - x + 10.0 * DBL_EPSILON;
        match CACHE.with(|cache| cache.borrow_mut().find_quantile(target, false, mm, nn, c)) {
            Ok(q) => (m * n - q as f64) as i32,
            Err((nelem, elsize)) => return alloc_error(nelem, elsize),
        }
    };

    q as f64
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Switch parameters without wilcox_free() — must not serve stale table.
        assert!((dwilcox(0.0, 3.0, 3.0, false) - 0.05).abs() < 1e-15);
        wilcox_free();
        assert!((dwilcox(0.0, 3.0, 3.0, false) - 0.05).abs() < 1e-15);
    }
}
