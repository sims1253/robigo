use super::Accumulator;

// Four independent lanes permit SLP without LLVM's unsafe floating-point
// reassociation flags. Used for short slices (< 32) and non-AVX2 targets.
#[inline]
fn reduce4(xs: &[f64], init: f64, identity: f64, op: impl Fn(f64, f64) -> f64, term: impl Fn(f64) -> f64) -> f64 {
    if xs.is_empty() {
        return init;
    }
    let mut a = [init, identity, identity, identity];
    let mut chunks = xs.chunks_exact(4);
    for c in &mut chunks {
        for j in 0..4 {
            a[j] = op(a[j], term(c[j]));
        }
    }
    let mut s = op(op(a[0], a[1]), op(a[2], a[3]));
    for &x in chunks.remainder() {
        s = op(s, term(x));
    }
    s
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
pub(crate) mod avx2 {
    //! Multi-accumulator (`U = 8`, 32 lanes) AVX2 / AVX2+FMA reductions for
    //! `NumericPolicy::Fast`. Eight independent `ymm` dependency chains saturate
    //! L1/L2 load bandwidth instead of stalling on 4-cycle add/FMA latency.
    use core::arch::x86_64::*;

    /// Minimum slice length for the kernels below; equal to the 8x4 unrolled
    /// main loop's width.
    pub(super) const MIN_LEN: usize = 32;

    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) fn hsum256(v: __m256d) -> f64 {
        let hi = _mm256_extractf128_pd::<1>(v);
        let lo = _mm256_castpd256_pd128(v);
        let sum2 = _mm_add_pd(lo, hi);
        let hi64 = _mm_unpackhi_pd(sum2, sum2);
        _mm_cvtsd_f64(_mm_add_sd(sum2, hi64))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn hprod256(v: __m256d) -> f64 {
        let hi = _mm256_extractf128_pd::<1>(v);
        let lo = _mm256_castpd256_pd128(v);
        let prod2 = _mm_mul_pd(lo, hi);
        let hi64 = _mm_unpackhi_pd(prod2, prod2);
        _mm_cvtsd_f64(_mm_mul_sd(prod2, hi64))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tree_sum8(
        a0: __m256d,
        a1: __m256d,
        a2: __m256d,
        a3: __m256d,
        a4: __m256d,
        a5: __m256d,
        a6: __m256d,
        a7: __m256d,
    ) -> f64 {
        let s01 = _mm256_add_pd(a0, a1);
        let s23 = _mm256_add_pd(a2, a3);
        let s45 = _mm256_add_pd(a4, a5);
        let s67 = _mm256_add_pd(a6, a7);
        let s03 = _mm256_add_pd(s01, s23);
        let s47 = _mm256_add_pd(s45, s67);
        hsum256(_mm256_add_pd(s03, s47))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn tree_prod8(
        a0: __m256d,
        a1: __m256d,
        a2: __m256d,
        a3: __m256d,
        a4: __m256d,
        a5: __m256d,
        a6: __m256d,
        a7: __m256d,
    ) -> f64 {
        let p01 = _mm256_mul_pd(a0, a1);
        let p23 = _mm256_mul_pd(a2, a3);
        let p45 = _mm256_mul_pd(a4, a5);
        let p67 = _mm256_mul_pd(a6, a7);
        let p03 = _mm256_mul_pd(p01, p23);
        let p47 = _mm256_mul_pd(p45, p67);
        hprod256(_mm256_mul_pd(p03, p47))
    }

    /// # Safety
    /// Caller guarantees CPU supports `avx2`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sum_from(init: f64, xs: &[f64]) -> f64 {
        let mut p = xs.as_ptr();
        let mut rem = xs.len();
        let z = _mm256_setzero_pd();
        let mut a0 = _mm256_set_pd(0.0, 0.0, 0.0, init);
        let mut a1 = z;
        let mut a2 = z;
        let mut a3 = z;
        let mut a4 = z;
        let mut a5 = z;
        let mut a6 = z;
        let mut a7 = z;

        while rem >= 32 {
            // SAFETY: `rem >= 32` ensures `p..p.add(32)` is within `xs`.
            unsafe {
                a0 = _mm256_add_pd(a0, _mm256_loadu_pd(p));
                a1 = _mm256_add_pd(a1, _mm256_loadu_pd(p.add(4)));
                a2 = _mm256_add_pd(a2, _mm256_loadu_pd(p.add(8)));
                a3 = _mm256_add_pd(a3, _mm256_loadu_pd(p.add(12)));
                a4 = _mm256_add_pd(a4, _mm256_loadu_pd(p.add(16)));
                a5 = _mm256_add_pd(a5, _mm256_loadu_pd(p.add(20)));
                a6 = _mm256_add_pd(a6, _mm256_loadu_pd(p.add(24)));
                a7 = _mm256_add_pd(a7, _mm256_loadu_pd(p.add(28)));
                p = p.add(32);
            }
            rem -= 32;
        }
        while rem >= 4 {
            // SAFETY: `rem >= 4` ensures `p..p.add(4)` is within `xs`.
            unsafe {
                a0 = _mm256_add_pd(a0, _mm256_loadu_pd(p));
                p = p.add(4);
            }
            rem -= 4;
        }
        let mut s = tree_sum8(a0, a1, a2, a3, a4, a5, a6, a7);
        while rem > 0 {
            // SAFETY: `rem > 0` ensures `p` is within `xs`.
            unsafe {
                s += *p;
                p = p.add(1);
            }
            rem -= 1;
        }
        s
    }

    /// # Safety
    /// Caller guarantees CPU supports `avx2`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn prod_from(init: f64, xs: &[f64]) -> f64 {
        let mut p = xs.as_ptr();
        let mut rem = xs.len();
        let one = _mm256_set1_pd(1.0);
        let mut a0 = _mm256_set_pd(1.0, 1.0, 1.0, init);
        let mut a1 = one;
        let mut a2 = one;
        let mut a3 = one;
        let mut a4 = one;
        let mut a5 = one;
        let mut a6 = one;
        let mut a7 = one;

        while rem >= 32 {
            // SAFETY: `rem >= 32` ensures `p..p.add(32)` is within `xs`.
            unsafe {
                a0 = _mm256_mul_pd(a0, _mm256_loadu_pd(p));
                a1 = _mm256_mul_pd(a1, _mm256_loadu_pd(p.add(4)));
                a2 = _mm256_mul_pd(a2, _mm256_loadu_pd(p.add(8)));
                a3 = _mm256_mul_pd(a3, _mm256_loadu_pd(p.add(12)));
                a4 = _mm256_mul_pd(a4, _mm256_loadu_pd(p.add(16)));
                a5 = _mm256_mul_pd(a5, _mm256_loadu_pd(p.add(20)));
                a6 = _mm256_mul_pd(a6, _mm256_loadu_pd(p.add(24)));
                a7 = _mm256_mul_pd(a7, _mm256_loadu_pd(p.add(28)));
                p = p.add(32);
            }
            rem -= 32;
        }
        while rem >= 4 {
            // SAFETY: `rem >= 4` ensures `p..p.add(4)` is within `xs`.
            unsafe {
                a0 = _mm256_mul_pd(a0, _mm256_loadu_pd(p));
                p = p.add(4);
            }
            rem -= 4;
        }
        let mut s = tree_prod8(a0, a1, a2, a3, a4, a5, a6, a7);
        while rem > 0 {
            // SAFETY: `rem > 0` ensures `p` is within `xs`.
            unsafe {
                s *= *p;
                p = p.add(1);
            }
            rem -= 1;
        }
        s
    }

    /// # Safety
    /// Caller guarantees CPU supports `avx2`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sum_dev(mean: f64, xs: &[f64]) -> f64 {
        let mut p = xs.as_ptr();
        let mut rem = xs.len();
        let vm = _mm256_set1_pd(mean);
        let z = _mm256_setzero_pd();
        let mut a0 = z;
        let mut a1 = z;
        let mut a2 = z;
        let mut a3 = z;
        let mut a4 = z;
        let mut a5 = z;
        let mut a6 = z;
        let mut a7 = z;

        while rem >= 32 {
            // SAFETY: `rem >= 32` ensures `p..p.add(32)` is within `xs`.
            unsafe {
                a0 = _mm256_add_pd(a0, _mm256_sub_pd(_mm256_loadu_pd(p), vm));
                a1 = _mm256_add_pd(a1, _mm256_sub_pd(_mm256_loadu_pd(p.add(4)), vm));
                a2 = _mm256_add_pd(a2, _mm256_sub_pd(_mm256_loadu_pd(p.add(8)), vm));
                a3 = _mm256_add_pd(a3, _mm256_sub_pd(_mm256_loadu_pd(p.add(12)), vm));
                a4 = _mm256_add_pd(a4, _mm256_sub_pd(_mm256_loadu_pd(p.add(16)), vm));
                a5 = _mm256_add_pd(a5, _mm256_sub_pd(_mm256_loadu_pd(p.add(20)), vm));
                a6 = _mm256_add_pd(a6, _mm256_sub_pd(_mm256_loadu_pd(p.add(24)), vm));
                a7 = _mm256_add_pd(a7, _mm256_sub_pd(_mm256_loadu_pd(p.add(28)), vm));
                p = p.add(32);
            }
            rem -= 32;
        }
        while rem >= 4 {
            // SAFETY: `rem >= 4` ensures `p..p.add(4)` is within `xs`.
            unsafe {
                a0 = _mm256_add_pd(a0, _mm256_sub_pd(_mm256_loadu_pd(p), vm));
                p = p.add(4);
            }
            rem -= 4;
        }
        let mut s = tree_sum8(a0, a1, a2, a3, a4, a5, a6, a7);
        while rem > 0 {
            // SAFETY: `rem > 0` ensures `p` is within `xs`.
            unsafe {
                s += *p - mean;
                p = p.add(1);
            }
            rem -= 1;
        }
        s
    }

    /// # Safety
    /// Caller guarantees CPU supports `avx2` and `fma`.
    #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn sum_sq_dev(mean: f64, xs: &[f64]) -> f64 {
        let mut p = xs.as_ptr();
        let mut rem = xs.len();
        let vm = _mm256_set1_pd(mean);
        let z = _mm256_setzero_pd();
        let mut a0 = z;
        let mut a1 = z;
        let mut a2 = z;
        let mut a3 = z;
        let mut a4 = z;
        let mut a5 = z;
        let mut a6 = z;
        let mut a7 = z;

        while rem >= 32 {
            // SAFETY: `rem >= 32` ensures `p..p.add(32)` is within `xs`.
            unsafe {
                let d0 = _mm256_sub_pd(_mm256_loadu_pd(p), vm);
                a0 = _mm256_fmadd_pd(d0, d0, a0);
                let d1 = _mm256_sub_pd(_mm256_loadu_pd(p.add(4)), vm);
                a1 = _mm256_fmadd_pd(d1, d1, a1);
                let d2 = _mm256_sub_pd(_mm256_loadu_pd(p.add(8)), vm);
                a2 = _mm256_fmadd_pd(d2, d2, a2);
                let d3 = _mm256_sub_pd(_mm256_loadu_pd(p.add(12)), vm);
                a3 = _mm256_fmadd_pd(d3, d3, a3);
                let d4 = _mm256_sub_pd(_mm256_loadu_pd(p.add(16)), vm);
                a4 = _mm256_fmadd_pd(d4, d4, a4);
                let d5 = _mm256_sub_pd(_mm256_loadu_pd(p.add(20)), vm);
                a5 = _mm256_fmadd_pd(d5, d5, a5);
                let d6 = _mm256_sub_pd(_mm256_loadu_pd(p.add(24)), vm);
                a6 = _mm256_fmadd_pd(d6, d6, a6);
                let d7 = _mm256_sub_pd(_mm256_loadu_pd(p.add(28)), vm);
                a7 = _mm256_fmadd_pd(d7, d7, a7);
                p = p.add(32);
            }
            rem -= 32;
        }
        while rem >= 4 {
            // SAFETY: `rem >= 4` ensures `p..p.add(4)` is within `xs`.
            unsafe {
                let d = _mm256_sub_pd(_mm256_loadu_pd(p), vm);
                a0 = _mm256_fmadd_pd(d, d, a0);
                p = p.add(4);
            }
            rem -= 4;
        }
        let mut s = tree_sum8(a0, a1, a2, a3, a4, a5, a6, a7);
        while rem > 0 {
            // SAFETY: `rem > 0` ensures `p` is within `xs`.
            unsafe {
                let d = *p - mean;
                s = d.mul_add(d, s);
                p = p.add(1);
            }
            rem -= 1;
        }
        s
    }

    /// # Safety
    /// Caller guarantees CPU supports `avx2` and `fma`, and `xs.len() == ys.len()`.
    #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn sum_cross_dev(xm: f64, xs: &[f64], ym: f64, ys: &[f64]) -> f64 {
        debug_assert_eq!(xs.len(), ys.len());
        let mut xp = xs.as_ptr();
        let mut yp = ys.as_ptr();
        let mut rem = xs.len();
        let vxm = _mm256_set1_pd(xm);
        let vym = _mm256_set1_pd(ym);
        let z = _mm256_setzero_pd();
        let mut a0 = z;
        let mut a1 = z;
        let mut a2 = z;
        let mut a3 = z;
        let mut a4 = z;
        let mut a5 = z;
        let mut a6 = z;
        let mut a7 = z;

        while rem >= 32 {
            // SAFETY: `rem >= 32` and `xs.len() == ys.len()` ensure `xp..xp.add(32)`
            // and `yp..yp.add(32)` are in-bounds.
            unsafe {
                let dx0 = _mm256_sub_pd(_mm256_loadu_pd(xp), vxm);
                let dy0 = _mm256_sub_pd(_mm256_loadu_pd(yp), vym);
                a0 = _mm256_fmadd_pd(dx0, dy0, a0);
                let dx1 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(4)), vxm);
                let dy1 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(4)), vym);
                a1 = _mm256_fmadd_pd(dx1, dy1, a1);
                let dx2 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(8)), vxm);
                let dy2 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(8)), vym);
                a2 = _mm256_fmadd_pd(dx2, dy2, a2);
                let dx3 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(12)), vxm);
                let dy3 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(12)), vym);
                a3 = _mm256_fmadd_pd(dx3, dy3, a3);
                let dx4 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(16)), vxm);
                let dy4 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(16)), vym);
                a4 = _mm256_fmadd_pd(dx4, dy4, a4);
                let dx5 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(20)), vxm);
                let dy5 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(20)), vym);
                a5 = _mm256_fmadd_pd(dx5, dy5, a5);
                let dx6 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(24)), vxm);
                let dy6 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(24)), vym);
                a6 = _mm256_fmadd_pd(dx6, dy6, a6);
                let dx7 = _mm256_sub_pd(_mm256_loadu_pd(xp.add(28)), vxm);
                let dy7 = _mm256_sub_pd(_mm256_loadu_pd(yp.add(28)), vym);
                a7 = _mm256_fmadd_pd(dx7, dy7, a7);
                xp = xp.add(32);
                yp = yp.add(32);
            }
            rem -= 32;
        }
        while rem >= 4 {
            // SAFETY: `rem >= 4` and `xs.len() == ys.len()` ensure 4-element loads are in-bounds.
            unsafe {
                let dx = _mm256_sub_pd(_mm256_loadu_pd(xp), vxm);
                let dy = _mm256_sub_pd(_mm256_loadu_pd(yp), vym);
                a0 = _mm256_fmadd_pd(dx, dy, a0);
                xp = xp.add(4);
                yp = yp.add(4);
            }
            rem -= 4;
        }
        let mut s = tree_sum8(a0, a1, a2, a3, a4, a5, a6, a7);
        while rem > 0 {
            // SAFETY: `rem > 0` and `xs.len() == ys.len()` ensure `xp` and `yp` are in-bounds.
            unsafe {
                s = (*xp - xm).mul_add(*yp - ym, s);
                xp = xp.add(1);
                yp = yp.add(1);
            }
            rem -= 1;
        }
        s
    }
}

impl Accumulator for f64 {
    const ZERO: Self = 0.0;
    const ONE: Self = 1.0;
    #[inline]
    fn from_f64(x: f64) -> Self {
        x
    }
    #[inline]
    fn from_i64(x: i64) -> Self {
        x as f64
    }
    #[inline]
    fn to_f64(self) -> f64 {
        self
    }
    #[inline]
    fn sqrt(self) -> Self {
        self.sqrt()
    }
    #[inline]
    fn sum_from(self, xs: &[f64]) -> Self {
        #[cfg(target_arch = "x86_64")]
        if xs.len() >= avx2::MIN_LEN && std::arch::is_x86_feature_detected!("avx2") {
            #[allow(unsafe_code)]
            // SAFETY: `is_x86_feature_detected!("avx2")` verified above.
            return unsafe { avx2::sum_from(self, xs) };
        }
        reduce4(xs, self, 0.0, |a, b| a + b, |x| x)
    }
    #[inline]
    fn prod_from(self, xs: &[f64]) -> Self {
        #[cfg(target_arch = "x86_64")]
        if xs.len() >= avx2::MIN_LEN && std::arch::is_x86_feature_detected!("avx2") {
            #[allow(unsafe_code)]
            // SAFETY: `is_x86_feature_detected!("avx2")` verified above.
            return unsafe { avx2::prod_from(self, xs) };
        }
        reduce4(xs, self, 1.0, |a, b| a * b, |x| x)
    }
    #[inline]
    fn sum_dev(self, xs: &[f64]) -> Self {
        #[cfg(target_arch = "x86_64")]
        if xs.len() >= avx2::MIN_LEN && std::arch::is_x86_feature_detected!("avx2") {
            #[allow(unsafe_code)]
            // SAFETY: `is_x86_feature_detected!("avx2")` verified above.
            return unsafe { avx2::sum_dev(self, xs) };
        }
        reduce4(xs, 0.0, 0.0, |a, b| a + b, |x| x - self)
    }
    #[inline]
    fn sum_sq_dev(self, xs: &[f64]) -> Self {
        #[cfg(target_arch = "x86_64")]
        if xs.len() >= avx2::MIN_LEN
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            #[allow(unsafe_code)]
            // SAFETY: `avx2` and `fma` verified above.
            return unsafe { avx2::sum_sq_dev(self, xs) };
        }
        reduce4(
            xs,
            0.0,
            0.0,
            |a, b| a + b,
            |x| {
                let d = x - self;
                d * d
            },
        )
    }
    #[inline]
    fn sum_cross_dev(self, xs: &[f64], ym: Self, ys: &[f64]) -> Self {
        assert_eq!(xs.len(), ys.len());
        #[cfg(target_arch = "x86_64")]
        if xs.len() >= avx2::MIN_LEN
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            #[allow(unsafe_code)]
            // SAFETY: `avx2` and `fma` verified above and `xs.len() == ys.len()` asserted.
            return unsafe { avx2::sum_cross_dev(self, xs, ym, ys) };
        }
        let mut a = [0.0; 4];
        let mut xx = xs.chunks_exact(4);
        let mut yy = ys.chunks_exact(4);
        for (x, y) in xx.by_ref().zip(yy.by_ref()) {
            for j in 0..4 {
                a[j] += (x[j] - self) * (y[j] - ym);
            }
        }
        let mut s = (a[0] + a[1]) + (a[2] + a[3]);
        for (&x, &y) in xx.remainder().iter().zip(yy.remainder()) {
            s += (x - self) * (y - ym);
        }
        s
    }
    #[inline]
    fn cumsum_from(self, xs: &[f64], out: &mut [f64]) -> Self {
        assert!(out.len() >= xs.len());
        let mut s = self;
        for (&x, y) in xs.iter().zip(out) {
            s += x;
            *y = s;
        }
        s
    }
    #[inline]
    fn cumprod_from(self, xs: &[f64], out: &mut [f64]) -> Self {
        assert!(out.len() >= xs.len());
        let mut s = self;
        for (&x, y) in xs.iter().zip(out) {
            s *= x;
            *y = s;
        }
        s
    }
    #[inline]
    fn add_each(acc: &mut [Self], xs: &[f64]) {
        assert!(acc.len() >= xs.len());
        if crate::sse::vec_add_each_f64(acc, xs) {
            return;
        }
        for (a, &x) in acc.iter_mut().zip(xs) {
            *a = crate::sse::add(*a, x);
        }
    }
}
