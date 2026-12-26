//! The Wilcoxon signed rank distribution: signrank.c.

use super::*;
use std::cell::RefCell;

/// `w_init_maybe()` + `csignrank()`'s memo table (`w[]` in C) and cumulative
/// sums `sum_{i=0..=k} w[i] * exp(-n * M_LN2)` for one `n`.
struct CSignrank {
    n: i32,
    w: Vec<f64>,
    computed: bool,
    f: f64,
    cdf: Vec<f64>,
}

impl CSignrank {
    /// R: nmath/signrank.c:w_init_maybe.  `Err` means `calloc` failed; the
    /// requested element count is returned so the caller can raise R's
    /// error.
    fn new(n_f64: f64) -> Result<Self, (u64, u64)> {
        let n = c_int_cast(n_f64); // `(int) n`
        let u = n.wrapping_mul(n.wrapping_add(1)) / 2;
        let c = u / 2;
        // `calloc((size_t) c + 1, sizeof(double))`: a negative count wraps.
        let nelem = (c as i64).wrapping_add(1) as u64;
        let mut w: Vec<f64> = Vec::new();
        if nelem > usize::MAX as u64 || w.try_reserve_exact(nelem as usize).is_err() {
            return Err((nelem, 8));
        }
        w.resize(nelem as usize, 0.0);
        let f = (-n_f64 * M_LN2).exp();
        Ok(CSignrank { n, w, computed: false, f, cdf: Vec::new() })
    }

    fn ensure_computed(&mut self) {
        if self.computed {
            return;
        }
        if self.n == 1 {
            self.w[0] = 1.0;
            self.computed = true;
            return;
        }
        let u = self.n * (self.n + 1) / 2;
        let c = u / 2;
        self.w[0] = 1.0;
        self.w[1] = 1.0;
        for j in 2..self.n + 1 {
            let end = imin2(j * (j + 1) / 2, c);
            let mut i = end;
            while i >= j {
                self.w[i as usize] += self.w[(i - j) as usize];
                i -= 1;
            }
        }
        self.computed = true;
    }

    /// R: nmath/signrank.c:csignrank
    fn get(&mut self, k: i32) -> f64 {
        let u = self.n * (self.n + 1) / 2;
        let c = u / 2;

        if k < 0 || k > u {
            return 0.0;
        }
        let mut k = k;
        if k > c {
            k = u - k;
        }

        if self.n == 1 {
            return 1.0;
        }
        self.ensure_computed();
        self.w[k as usize]
    }

    /// Ensures `self.cdf[..=target]` holds sequential prefix sums
    /// `sum_{i=0..=k} w[i] * f` (`target <= c`).
    fn ensure_cdf(&mut self, target: usize) {
        self.ensure_computed();
        let mut idx = self.cdf.len();
        if idx <= target {
            let mut acc = if idx == 0 { 0.0 } else { self.cdf[idx - 1] };
            let f = self.f;
            while idx <= target {
                acc += self.w[idx] * f;
                self.cdf.push(acc);
                idx += 1;
            }
        }
    }

    fn cdf_at(&mut self, target: usize) -> f64 {
        self.ensure_cdf(target);
        self.cdf[target]
    }

    fn find_quantile(&mut self, target: f64, inclusive: bool) -> i32 {
        let u = (self.n * (self.n + 1) / 2) as usize;
        let half = u / 2;
        self.ensure_computed();
        let reached = |p: f64| if inclusive { p >= target } else { p > target };

        if self.cdf.is_empty() || !reached(*self.cdf.last().unwrap()) {
            self.ensure_cdf(half);
        }

        if let Some(&last) = self.cdf.last()
            && reached(last)
        {
            let q = if inclusive {
                self.cdf.partition_point(|&p| p < target)
            } else {
                self.cdf.partition_point(|&p| p <= target)
            };
            return q as i32;
        }

        // Rare case (e.g. odd u with x slightly above 0.5 + 10*DBL_EPSILON):
        // continue past half using symmetry w[u - q].
        let mut p = *self.cdf.last().unwrap_or(&0.0);
        let f = self.f;
        let mut q = half + 1;
        while q <= u {
            p += self.w[u - q] * f;
            if reached(p) {
                return q as i32;
            }
            q += 1;
        }
        u as i32
    }
}

thread_local! {
    static CACHE: RefCell<Option<CSignrank>> = const { RefCell::new(None) };
}

fn with_cache<T>(n_f64: f64, op: impl FnOnce(&mut CSignrank) -> T) -> Result<T, (u64, u64)> {
    let n = c_int_cast(n_f64);
    CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hit = n > 0 && slot.as_ref().is_some_and(|t| t.n == n);
        if !hit {
            *slot = None;
            *slot = Some(CSignrank::new(n_f64)?);
        }
        Ok(op(slot.as_mut().unwrap()))
    })
}

/// R: nmath/signrank.c:signrank_free
pub fn signrank_free() {
    CACHE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

/// R: nmath/signrank.c:dsignrank
pub fn dsignrank(x: f64, n: f64, give_log: bool) -> f64 {
    if x.is_nan() || n.is_nan() {
        return x + n;
    }
    let n = r_forceint(n);
    if n <= 0.0 {
        return ML_NAN;
    }

    if r_nonint(x) {
        return r_d__0(give_log);
    }
    let x = r_forceint(x);
    if x < 0.0 || x > n * (n + 1.0) / 2.0 {
        return r_d__0(give_log);
    }

    let c = match with_cache(n, |w| w.get(c_int_cast(x))) {
        Ok(v) => v,
        Err((nelem, elsize)) => return alloc_error(nelem, elsize),
    };
    r_d_exp(c.ln() - n * M_LN2, give_log)
}

/// R: nmath/signrank.c:psignrank
pub fn psignrank(x: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if x.is_nan() || n.is_nan() {
        return x + n;
    }
    if !n.is_finite() {
        return ML_NAN;
    }
    let n = r_forceint(n);
    if n <= 0.0 {
        return ML_NAN;
    }

    let x = r_forceint(x + 1e-7);
    if x < 0.0 {
        return r_dt_0(lower_tail, log_p);
    }
    if x >= n * (n + 1.0) / 2.0 {
        return r_dt_1(lower_tail, log_p);
    }

    let (target, lower_tail) = if x <= n * (n + 1.0) / 4.0 {
        (c_int_cast(x) as usize, lower_tail)
    } else {
        (c_int_cast(n * (n + 1.0) / 2.0 - x) as usize - 1, !lower_tail)
    };
    let p = match with_cache(n, |w| w.cdf_at(target)) {
        Ok(v) => v,
        Err((nelem, elsize)) => return alloc_error(nelem, elsize),
    };

    r_dt_val(p, lower_tail, log_p)
}

/// R: nmath/signrank.c:qsignrank
pub fn qsignrank(x: f64, n: f64, lower_tail: bool, log_p: bool) -> f64 {
    if x.is_nan() || n.is_nan() {
        return x + n;
    }
    if !x.is_finite() || !n.is_finite() {
        return ML_NAN;
    }
    if r_q_p01_check(x, log_p) {
        return ML_NAN;
    }

    let n = r_forceint(n);
    if n <= 0.0 {
        return ML_NAN;
    }

    if x == r_dt_0(lower_tail, log_p) {
        return 0.0;
    }
    if x == r_dt_1(lower_tail, log_p) {
        return n * (n + 1.0) / 2.0;
    }

    let mut x = x;
    if log_p || !lower_tail {
        x = r_dt_qiv(x, lower_tail, log_p); // lower_tail, non-log "p"
    }

    let q = if x <= 0.5 {
        let target = x - 10.0 * DBL_EPSILON;
        match with_cache(n, |w| w.find_quantile(target, true)) {
            Ok(q) => q,
            Err((nelem, elsize)) => return alloc_error(nelem, elsize),
        }
    } else {
        let target = 1.0 - x + 10.0 * DBL_EPSILON;
        match with_cache(n, |w| w.find_quantile(target, false)) {
            Ok(q) => c_int_cast(n * (n + 1.0) / 2.0 - q as f64),
            Err((nelem, elsize)) => return alloc_error(nelem, elsize),
        }
    };

    q as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signrank_cache_and_edges() {
        signrank_free();
        assert_eq!(dsignrank(0.0, 1.0, false), 0.5);
        assert_eq!(dsignrank(1.0, 1.0, false), 0.5);
        assert_eq!(psignrank(0.0, 1.0, true, false), 0.5);
        assert_eq!(psignrank(1.0, 1.0, true, false), 1.0);
        assert_eq!(qsignrank(0.5, 1.0, true, false), 0.0);
        assert_eq!(qsignrank(0.5 + 1e-15, 1.0, true, false), 0.0);
        assert_eq!(qsignrank(0.5 + 1e-14, 1.0, true, false), 1.0);

        let mut sum = 0.0;
        for k in 0..=55 {
            sum += dsignrank(k as f64, 10.0, false);
        }
        assert!((sum - 1.0).abs() < 1e-14);
        for &k in &[0.0, 5.0, 27.0, 28.0, 54.0, 55.0] {
            let p = psignrank(k, 10.0, true, false);
            assert_eq!(qsignrank(p, 10.0, true, false), k);
        }
        // Parameter switch without signrank_free()
        let expected = (2.0f64.ln() - 4.0 * M_LN2).exp();
        assert_eq!(dsignrank(3.0, 4.0, false).to_bits(), expected.to_bits());
        assert!((dsignrank(3.0, 4.0, false) - 0.125).abs() < 1e-15);
        signrank_free();
        assert_eq!(dsignrank(3.0, 4.0, false).to_bits(), expected.to_bits());
    }
}
