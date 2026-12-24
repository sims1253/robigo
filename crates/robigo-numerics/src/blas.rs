//! The reference BLAS routines GNU R's `%*%`, `crossprod` and `tcrossprod`
//! call for finite operands (array.c's `matprod` and friends, with
//! `options(matprod = "default")`): netlib's LAPACK 3.12.1 BLAS, which the
//! 4.6.2 oracle links (`/usr/lib/x86_64-linux-gnu/blas/libblas.so.3.12.1`;
//! GNU R ships the same Fortran as `src/extra/blas`). Only the forms
//! array.c uses, with ALPHA = 1 and BETA = 0 as it passes them, ported loop
//! by loop so that each sum is formed in the Fortran's order. A complex
//! product is Fortran's (gfortran's `-fcx-fortran-rules`: no rescue of a
//! NaN result), not C99's. Only finite operands reach these routines under
//! the default `matprod`; under `"blas"` NaN and infinite ones do, and the
//! real and complex routines' NaN results are the x86-64 oracle's on every
//! target ([`Sums`], [`ZSums`]).
//!
//! The reference BLAS is under LAPACK's modified BSD licence
//! (`LICENSE-LAPACK` at the repository's root).

/// Which operands `dgemm`/`zgemm` transpose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trans {
    /// `C := A*B`
    NN,
    /// `C := A**T*B`
    TN,
    /// `C := A*B**T`
    NT,
}

/// Precision / NaN-repair mode for column-panel BLAS helpers ([`dgemm_cols`],
/// [`dsyrk_upper_cols`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlasMode {
    /// Arbitrary inputs (may contain NaN/Inf); repairs NaN payloads to match x86-64 reference BLAS.
    Full,
    /// Caller guarantees all inputs are finite; exact IEEE-754 order (no FMA contraction).
    Finite,
    /// Caller guarantees all inputs are finite and `NumericPolicy::Fast` (allows FMA contraction).
    Fast,
}

/// Microkernel column width (`NR`) and default column-panel width (`NC`) of the
/// blocked AVX2 GEMM/SYRK kernels. Choosing panel widths as multiples of
/// [`DGEMM_PANEL_NR`] maximizes full microkernel tiles.
pub const DGEMM_PANEL_NR: usize = 6;
pub const DGEMM_PANEL_NC: usize = 120;

/// Reusable packing scratch buffers for repeated calls to [`dgemm_cols`] or
/// [`dsyrk_upper_cols`] on one worker thread.
#[derive(Default, Debug)]
pub struct GemmScratch {
    #[cfg(target_arch = "x86_64")]
    pa: Vec<f64>,
    #[cfg(target_arch = "x86_64")]
    pb: Vec<f64>,
}

impl GemmScratch {
    /// Create empty packing scratch buffers (no heap allocation until first use).
    pub const fn new() -> Self {
        Self {
            #[cfg(target_arch = "x86_64")]
            pa: Vec::new(),
            #[cfg(target_arch = "x86_64")]
            pb: Vec::new(),
        }
    }
}

/// The sums of the real routines' loops. Each routine runs them [`Bare`],
/// and a result with a NaN again with [`X86`], so that each NaN is the one
/// the oracle's x86-64 build keeps on every target, whatever operand order
/// the compiler picks for the bare sums (LLVM's vectorized x86-64 loops
/// kept `C(I,J)`'s NaN, its scalar ones the product's). A NaN-free product
/// costs a scan of the result: the bare loops vectorize, and the NaN rules
/// per element cost them six times as much.
trait Sums {
    /// `c + t*a`, dgemm.f's `C(I,J) + TEMP*A(I,L)`.
    fn axpy(c: f64, t: f64, a: f64) -> f64;
    /// `s + p*q`, dgemm.f's `TEMP + A(L,I)*B(L,J)`.
    fn dot(s: f64, p: f64, q: f64) -> f64;
    /// `y + t`, dgemv.f's `Y(JY) + ALPHA*TEMP`.
    fn acc(y: f64, t: f64) -> f64;
}

/// The plain sums.
struct Bare;

impl Sums for Bare {
    #[inline(always)]
    fn axpy(c: f64, t: f64, a: f64) -> f64 {
        c + t * a
    }
    #[inline(always)]
    fn dot(s: f64, p: f64, q: f64) -> f64 {
        s + p * q
    }
    #[inline(always)]
    fn acc(y: f64, t: f64) -> f64 {
        y + t
    }
}

/// The sums with the NaN the oracle's x86-64 build gives (dgemm, dgemv and
/// dsyrk disassembled): `C(I,J) + TEMP*A(I,L)` multiplies into `A(I,L)` and
/// adds `C(I,J)` into the product, so the product's NaN wins over
/// `C(I,J)`'s and `A(I,L)`'s over `TEMP`'s; `TEMP + P*Q` multiplies into `P`
/// and adds the product into `TEMP`; `Y(JY) + TEMP` adds `Y(JY)` into
/// `TEMP`.
struct X86;

impl Sums for X86 {
    #[inline(always)]
    fn axpy(c: f64, t: f64, a: f64) -> f64 {
        crate::sse::add(crate::sse::mul(a, t), c)
    }
    #[inline(always)]
    fn dot(s: f64, p: f64, q: f64) -> f64 {
        crate::sse::add(s, crate::sse::mul(p, q))
    }
    #[inline(always)]
    fn acc(y: f64, t: f64) -> f64 {
        crate::sse::add(t, y)
    }
}

/// Whether columns `jc..jc+nc` of `c_panel` (`m` rows, leading dimension `ldc`),
/// or only their upper triangle (`row <= jc + j_rel`), hold a NaN.
fn has_nan_cols(c_panel: &[f64], m: usize, jc: usize, nc: usize, ldc: usize, upper: bool) -> bool {
    if !upper && ldc == m {
        return c_panel[..m * nc].iter().fold(false, |s, v| s | v.is_nan());
    }
    // (no early exit: the fold vectorizes)
    (0..nc).fold(false, |seen, j_rel| {
        let rows = if upper { (jc + j_rel + 1).min(m) } else { m };
        seen | c_panel[j_rel * ldc..j_rel * ldc + rows].iter().fold(false, |s, v| s | v.is_nan())
    })
}

/// Whether the `m` by `n` block of `c` (leading dimension `ldc`), or only
/// its upper triangle, holds a NaN.
fn has_nan(c: &[f64], m: usize, n: usize, ldc: usize, upper: bool) -> bool {
    has_nan_cols(c, m, 0, n, ldc, upper)
}

/// `DGEMM(transa, transb, m, n, k, 1, a, lda, b, ldb, 0, c, ldc)`.
// reference BLAS 3.12.1: dgemm.f
#[allow(clippy::too_many_arguments)]
pub fn dgemm(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemm_avx2(t, m, n, k, a, lda, b, ldb, c, ldc, false) {
        dgemm_with::<Bare>(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
    if has_nan(c, m, n, ldc, false) {
        dgemm_x86(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
}

/// [`dgemm`] when the caller guarantees every input element in `a` and `b` is
/// finite (not NaN, not Inf). On x86-64, finite arithmetic can only create the
/// single hardware indefinite NaN (`0xfff8_0000_0000_0000`), identical to `X86`,
/// so no output NaN scan is needed; off x86-64, still repairs any NaN output.
#[allow(clippy::too_many_arguments)]
pub fn dgemm_finite(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemm_avx2(t, m, n, k, a, lda, b, ldb, c, ldc, false) {
        dgemm_with::<Bare>(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(c, m, n, ldc, false) {
        dgemm_x86(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
}

/// [`dgemm_finite`] under `NumericPolicy::Fast`: allows AVX2+FMA contraction.
#[allow(clippy::too_many_arguments)]
pub fn dgemm_fast(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemm_avx2(t, m, n, k, a, lda, b, ldb, c, ldc, true) {
        dgemm_with::<Bare>(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(c, m, n, ldc, false) {
        dgemm_x86(t, m, n, k, a, lda, b, ldb, c, ldc);
    }
}

/// Compute columns `jc..jc+nc` of `DGEMM(transa, transb, m, n, k, 1, a, lda, b, ldb, 0, c, ldc)`
/// into `c_panel` (whose column `0` corresponds to column `jc` of `C`, stride `ldc`).
///
/// Produces bit-for-bit identical results to the full-matrix entry point of the
/// same mode ([`dgemm`] for [`BlasMode::Full`], [`dgemm_finite`] for
/// [`BlasMode::Finite`], [`dgemm_fast`] for [`BlasMode::Fast`]) for every
/// element in those columns because each `(i, j)` still accumulates `l = 0..k`
/// strictly sequentially in ascending order.
#[allow(clippy::too_many_arguments)]
pub fn dgemm_cols(
    mode: BlasMode,
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c_panel: &mut [f64],
    ldc: usize,
    scratch: &mut GemmScratch,
) {
    if m == 0 || nc == 0 {
        return;
    }
    assert!(jc.checked_add(nc).is_some_and(|end| end <= n), "column panel [{jc}, +{nc}) out of range for n = {n}");
    let (a_rows, a_cols) = match t {
        Trans::NN | Trans::NT => (m, k),
        Trans::TN => (k, m),
    };
    let (b_rows, b_cols) = match t {
        Trans::NN | Trans::TN => (k, n),
        Trans::NT => (n, k),
    };
    assert!(ldc >= m);
    if k > 0 {
        assert!(lda >= a_rows && ldb >= b_rows);
        assert!(a.len() >= (a_cols - 1) * lda + a_rows);
        assert!(b.len() >= (b_cols - 1) * ldb + b_rows);
    }
    assert!(c_panel.len() >= (nc - 1) * ldc + m);
    let allow_fma = mode == BlasMode::Fast;
    if !try_dgemm_cols_avx2(t, m, n, k, jc, nc, a, lda, b, ldb, c_panel, ldc, allow_fma, scratch) {
        dgemm_cols_with::<Bare>(t, m, k, jc, nc, a, lda, b, ldb, c_panel, ldc);
    }
    let check_nan = match mode {
        BlasMode::Full => true,
        BlasMode::Finite | BlasMode::Fast => cfg!(not(target_arch = "x86_64")),
    };
    if check_nan && has_nan_cols(c_panel, m, jc, nc, ldc, false) {
        dgemm_cols_x86(t, m, k, jc, nc, a, lda, b, ldb, c_panel, ldc);
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dgemm_cols_x86(
    t: Trans,
    m: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c_panel: &mut [f64],
    ldc: usize,
) {
    dgemm_cols_with::<X86>(t, m, k, jc, nc, a, lda, b, ldb, c_panel, ldc);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dgemm_x86(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
) {
    dgemm_with::<X86>(t, m, n, k, a, lda, b, ldb, c, ldc);
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn dgemm_cols_with<S: Sums>(
    t: Trans,
    m: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c_panel: &mut [f64],
    ldc: usize,
) {
    // (ALPHA == 1, so ALPHA*B(L,J) and ALPHA*TEMP are exact)
    match t {
        Trans::NN => {
            for j_rel in 0..nc {
                let j = jc + j_rel;
                let col_off = j_rel * ldc;
                for i in 0..m {
                    c_panel[i + col_off] = 0.0;
                }
                for l in 0..k {
                    let temp = b[l + j * ldb];
                    for i in 0..m {
                        c_panel[i + col_off] = S::axpy(c_panel[i + col_off], temp, a[i + l * lda]);
                    }
                }
            }
        }
        Trans::TN => {
            for j_rel in 0..nc {
                let j = jc + j_rel;
                let col_off = j_rel * ldc;
                for i in 0..m {
                    let mut temp = 0.0;
                    for l in 0..k {
                        temp = S::dot(temp, a[l + i * lda], b[l + j * ldb]);
                    }
                    c_panel[i + col_off] = temp;
                }
            }
        }
        Trans::NT => {
            for j_rel in 0..nc {
                let j = jc + j_rel;
                let col_off = j_rel * ldc;
                for i in 0..m {
                    c_panel[i + col_off] = 0.0;
                }
                for l in 0..k {
                    let temp = b[j + l * ldb];
                    for i in 0..m {
                        c_panel[i + col_off] = S::axpy(c_panel[i + col_off], temp, a[i + l * lda]);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn dgemm_with<S: Sums>(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
) {
    dgemm_cols_with::<S>(t, m, k, 0, n, a, lda, b, ldb, c, ldc);
}

/// `DGEMV(trans, m, n, 1, a, lda, x, 1, 0, y, 1)`, `trans` for 'T'.
// reference BLAS 3.12.1: dgemv.f
pub fn dgemv(trans: bool, m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemv_avx2(trans, m, n, a, lda, x, y, false) {
        dgemv_with::<Bare>(trans, m, n, a, lda, x, y);
    }
    if has_nan(y, if trans { n } else { m }, 1, 0, false) {
        dgemv_x86(trans, m, n, a, lda, x, y);
    }
}

/// [`dgemv`] when every input element in `a` and `x` is finite (see [`dgemm_finite`]).
pub fn dgemv_finite(trans: bool, m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemv_avx2(trans, m, n, a, lda, x, y, false) {
        dgemv_with::<Bare>(trans, m, n, a, lda, x, y);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(y, if trans { n } else { m }, 1, 0, false) {
        dgemv_x86(trans, m, n, a, lda, x, y);
    }
}

/// [`dgemv_finite`] under `NumericPolicy::Fast`: allows AVX2+FMA contraction.
pub fn dgemv_fast(trans: bool, m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
    if m == 0 || n == 0 {
        return;
    }
    if !try_dgemv_avx2(trans, m, n, a, lda, x, y, true) {
        dgemv_with::<Bare>(trans, m, n, a, lda, x, y);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(y, if trans { n } else { m }, 1, 0, false) {
        dgemv_x86(trans, m, n, a, lda, x, y);
    }
}

#[cold]
#[inline(never)]
fn dgemv_x86(trans: bool, m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
    dgemv_with::<X86>(trans, m, n, a, lda, x, y);
}

#[inline(always)]
fn dgemv_with<S: Sums>(trans: bool, m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
    let leny = if trans { n } else { m };
    // First form y := beta*y (BETA == 0)
    for v in y.iter_mut().take(leny) {
        *v = 0.0;
    }
    if !trans {
        // Form y := alpha*A*x + y
        for j in 0..n {
            let temp = x[j];
            for i in 0..m {
                y[i] = S::axpy(y[i], temp, a[i + j * lda]);
            }
        }
    } else {
        // Form y := alpha*A**T*x + y
        for j in 0..n {
            let mut temp = 0.0;
            for i in 0..m {
                temp = S::dot(temp, a[i + j * lda], x[i]);
            }
            y[j] = S::acc(y[j], temp);
        }
    }
}

/// `DSYRK('U', trans, n, k, 1, a, lda, 0, c, ldc)`, `trans` for 'T': the
/// upper triangle of `A*A**T` (`A**T*A`).
// reference BLAS 3.12.1: dsyrk.f
pub fn dsyrk_upper(trans: bool, n: usize, k: usize, a: &[f64], lda: usize, c: &mut [f64], ldc: usize) {
    if n == 0 {
        return;
    }
    if !try_dsyrk_upper_avx2(trans, n, k, a, lda, c, ldc, false) {
        dsyrk_upper_with::<Bare>(trans, n, k, a, lda, c, ldc);
    }
    if has_nan(c, n, n, ldc, true) {
        dsyrk_upper_x86(trans, n, k, a, lda, c, ldc);
    }
}

/// [`dsyrk_upper`] when every input element in `a` is finite (see [`dgemm_finite`]).
pub fn dsyrk_upper_finite(trans: bool, n: usize, k: usize, a: &[f64], lda: usize, c: &mut [f64], ldc: usize) {
    if n == 0 {
        return;
    }
    if !try_dsyrk_upper_avx2(trans, n, k, a, lda, c, ldc, false) {
        dsyrk_upper_with::<Bare>(trans, n, k, a, lda, c, ldc);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(c, n, n, ldc, true) {
        dsyrk_upper_x86(trans, n, k, a, lda, c, ldc);
    }
}

/// [`dsyrk_upper_finite`] under `NumericPolicy::Fast`: allows AVX2+FMA contraction.
pub fn dsyrk_upper_fast(trans: bool, n: usize, k: usize, a: &[f64], lda: usize, c: &mut [f64], ldc: usize) {
    if n == 0 {
        return;
    }
    if !try_dsyrk_upper_avx2(trans, n, k, a, lda, c, ldc, true) {
        dsyrk_upper_with::<Bare>(trans, n, k, a, lda, c, ldc);
    }
    #[cfg(not(target_arch = "x86_64"))]
    if has_nan(c, n, n, ldc, true) {
        dsyrk_upper_x86(trans, n, k, a, lda, c, ldc);
    }
}

/// Compute upper-triangle columns `jc..jc+nc` of
/// `DSYRK('U', trans, n, k, 1, a, lda, 0, c, ldc)` into `c_panel` (whose column
/// `0` corresponds to column `jc` of `C`, stride `ldc`).
///
/// Produces bit-for-bit identical results to the full-matrix entry point of the
/// same mode ([`dsyrk_upper`] for [`BlasMode::Full`], [`dsyrk_upper_finite`]
/// for [`BlasMode::Finite`], [`dsyrk_upper_fast`] for [`BlasMode::Fast`]) for
/// every upper-triangle entry `(i, j)` with `j in jc..jc+nc`.
#[allow(clippy::too_many_arguments)]
pub fn dsyrk_upper_cols(
    mode: BlasMode,
    trans: bool,
    n: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    c_panel: &mut [f64],
    ldc: usize,
    scratch: &mut GemmScratch,
) {
    if n == 0 || nc == 0 {
        return;
    }
    assert!(jc.checked_add(nc).is_some_and(|end| end <= n), "column panel [{jc}, +{nc}) out of range for n = {n}");
    let (a_rows, a_cols) = if trans { (k, n) } else { (n, k) };
    assert!(ldc >= n);
    if k > 0 {
        assert!(lda >= a_rows);
        assert!(a.len() >= (a_cols - 1) * lda + a_rows);
    }
    assert!(c_panel.len() >= (nc - 1) * ldc + (jc + nc).min(n));
    let allow_fma = mode == BlasMode::Fast;
    if !try_dsyrk_upper_cols_avx2(trans, n, k, jc, nc, a, lda, c_panel, ldc, allow_fma, scratch) {
        dsyrk_upper_cols_with::<Bare>(trans, k, jc, nc, a, lda, c_panel, ldc);
    }
    let check_nan = match mode {
        BlasMode::Full => true,
        BlasMode::Finite | BlasMode::Fast => cfg!(not(target_arch = "x86_64")),
    };
    if check_nan && has_nan_cols(c_panel, n, jc, nc, ldc, true) {
        dsyrk_upper_cols_x86(trans, k, jc, nc, a, lda, c_panel, ldc);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_dgemm_cols_avx2(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c_panel: &mut [f64],
    ldc: usize,
    allow_fma: bool,
    scratch: &mut GemmScratch,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if k >= 8 && (m as u128) * (n as u128) * (k as u128) >= 4_096 && std::arch::is_x86_feature_detected!("avx2") {
            let use_fma = allow_fma && std::arch::is_x86_feature_detected!("fma");
            avx2_blas::gemm_blocked_cols(t, m, n, k, jc, nc, a, lda, b, ldb, c_panel, ldc, false, use_fma, scratch);
            return true;
        }
    }
    let _ = (t, m, n, k, jc, nc, a, lda, b, ldb, c_panel, ldc, allow_fma, scratch);
    false
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_dgemm_avx2(
    t: Trans,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    b: &[f64],
    ldb: usize,
    c: &mut [f64],
    ldc: usize,
    allow_fma: bool,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        avx2_blas::with_tls_scratch(|scratch| {
            try_dgemm_cols_avx2(t, m, n, k, 0, n, a, lda, b, ldb, c, ldc, allow_fma, scratch)
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (t, m, n, k, a, lda, b, ldb, c, ldc, allow_fma);
        false
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_dsyrk_upper_cols_avx2(
    trans: bool,
    n: usize,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    c_panel: &mut [f64],
    ldc: usize,
    allow_fma: bool,
    scratch: &mut GemmScratch,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if k >= 8 && (n as u128) * (n as u128) * (k as u128) >= 8_192 && std::arch::is_x86_feature_detected!("avx2") {
            let use_fma = allow_fma && std::arch::is_x86_feature_detected!("fma");
            let t = if trans { Trans::TN } else { Trans::NT };
            avx2_blas::gemm_blocked_cols(t, n, n, k, jc, nc, a, lda, a, lda, c_panel, ldc, true, use_fma, scratch);
            return true;
        }
    }
    let _ = (trans, n, k, jc, nc, a, lda, c_panel, ldc, allow_fma, scratch);
    false
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_dsyrk_upper_avx2(
    trans: bool,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    c: &mut [f64],
    ldc: usize,
    allow_fma: bool,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        avx2_blas::with_tls_scratch(|scratch| {
            try_dsyrk_upper_cols_avx2(trans, n, k, 0, n, a, lda, c, ldc, allow_fma, scratch)
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (trans, n, k, a, lda, c, ldc, allow_fma);
        false
    }
}

#[inline]
fn try_dgemv_avx2(
    trans: bool,
    m: usize,
    n: usize,
    a: &[f64],
    lda: usize,
    x: &[f64],
    y: &mut [f64],
    allow_fma: bool,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if m >= 16 && n >= 16 && std::arch::is_x86_feature_detected!("avx2") {
            let use_fma = allow_fma && std::arch::is_x86_feature_detected!("fma");
            avx2_blas::gemv(trans, m, n, a, lda, x, y, use_fma);
            return true;
        }
    }
    let _ = (trans, m, n, a, lda, x, y, allow_fma);
    false
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
mod avx2_blas {
    //! Cache-blocked, packed 8×6 AVX2 BLAS kernels.
    //!
    //! In exact mode (`use_fma == false`), every element `(i, j)` executes
    //! `c = c + a[i, l] * b[l, j]` strictly in ascending order `l = 0..k`
    //! using separate `vmulpd` and `vaddpd` (no FMA contraction), producing
    //! bit-for-bit identical results to netlib reference BLAS on every finite
    //! input. In fast mode (`use_fma == true`), uses `vfmadd231pd`.
    //! Exactness relies on the toolchain not contracting `vmulpd`+`vaddpd`
    //! into FMA (true for rustc's default codegen and `#[target_feature(enable = "avx2")]`
    //! without `fma`; builds overriding LLVM's fp-contract settings void it).
    use super::{DGEMM_PANEL_NC, DGEMM_PANEL_NR, GemmScratch, Trans};
    use crate::policy::fast::avx2::{hsum256, tree_sum8};
    use core::arch::x86_64::*;
    use std::cell::RefCell;

    thread_local! {
        static PACK_SCRATCH: RefCell<GemmScratch> = const { RefCell::new(GemmScratch::new()) };
    }

    /// Borrow thread-local packing scratch buffers without per-call heap
    /// allocation or repeated zero-fill; falls back to fresh buffers on
    /// reentrant borrow.
    pub(super) fn with_tls_scratch<R>(f: impl FnOnce(&mut GemmScratch) -> R) -> R {
        PACK_SCRATCH.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                f(&mut guard)
            } else {
                let mut scratch = GemmScratch::new();
                f(&mut scratch)
            }
        })
    }

    const MR: usize = 8;
    const NR: usize = DGEMM_PANEL_NR;
    const MC: usize = 96;
    const KC: usize = 256;
    const NC: usize = DGEMM_PANEL_NC;

    fn pack_a(t: Trans, a: &[f64], lda: usize, ic: usize, mc: usize, pc: usize, kc: usize, dst: &mut [f64]) {
        let mut idx = 0usize;
        let mut ir = 0usize;
        while ir < mc {
            let mr = (mc - ir).min(MR);
            match t {
                Trans::NN | Trans::NT => {
                    for l in 0..kc {
                        let col = (pc + l) * lda + ic + ir;
                        dst[idx..(mr + idx)].copy_from_slice(&a[col..(mr + col)]);
                        dst[(idx + mr)..(idx + MR)].fill(0.0);
                        idx += MR;
                    }
                }
                Trans::TN => {
                    for l in 0..kc {
                        let row = pc + l;
                        for ii in 0..mr {
                            dst[idx + ii] = a[row + (ic + ir + ii) * lda];
                        }
                        for ii in mr..MR {
                            dst[idx + ii] = 0.0;
                        }
                        idx += MR;
                    }
                }
            }
            ir += MR;
        }
    }

    fn pack_b(t: Trans, b: &[f64], ldb: usize, pc: usize, kc: usize, jc: usize, nc: usize, dst: &mut [f64]) {
        let mut idx = 0usize;
        let mut jr = 0usize;
        while jr < nc {
            let nr = (nc - jr).min(NR);
            match t {
                Trans::NN | Trans::TN => {
                    for l in 0..kc {
                        let row = pc + l;
                        for jj in 0..nr {
                            dst[idx + jj] = b[row + (jc + jr + jj) * ldb];
                        }
                        for jj in nr..NR {
                            dst[idx + jj] = 0.0;
                        }
                        idx += NR;
                    }
                }
                Trans::NT => {
                    for l in 0..kc {
                        let col = (pc + l) * ldb + jc + jr;
                        dst[idx..(nr + idx)].copy_from_slice(&b[col..(nr + col)]);
                        dst[(idx + nr)..(idx + NR)].fill(0.0);
                        idx += NR;
                    }
                }
            }
            jr += NR;
        }
    }

    macro_rules! mul_add_exact {
        ($a:expr, $b:expr, $c:expr) => {
            _mm256_add_pd($c, _mm256_mul_pd($a, $b))
        };
    }

    macro_rules! mul_add_fma {
        ($a:expr, $b:expr, $c:expr) => {
            _mm256_fmadd_pd($a, $b, $c)
        };
    }

    macro_rules! define_micro_8x6 {
        ($name:ident, $feat:literal, $acc_op:ident) => {
            /// # Safety
            /// Caller guarantees CPU supports `$feat`, `pa` has `kc * 8` readable
            /// `f64`s, `pb` has `kc * 6` readable `f64`s, and `c_ptr` covers an
            /// `8 × 6` column-major tile with stride `ldc >= 8`.
            #[target_feature(enable = $feat)]
            unsafe fn $name(
                kc: usize,
                mut pa: *const f64,
                mut pb: *const f64,
                c_ptr: *mut f64,
                ldc: usize,
                first_k: bool,
            ) {
                // SAFETY: caller's contract on CPU features and buffer bounds.
                unsafe {
                    let (
                        mut c00,
                        mut c10,
                        mut c01,
                        mut c11,
                        mut c02,
                        mut c12,
                        mut c03,
                        mut c13,
                        mut c04,
                        mut c14,
                        mut c05,
                        mut c15,
                    ) = if first_k {
                        let z = _mm256_setzero_pd();
                        (z, z, z, z, z, z, z, z, z, z, z, z)
                    } else {
                        (
                            _mm256_loadu_pd(c_ptr),
                            _mm256_loadu_pd(c_ptr.add(4)),
                            _mm256_loadu_pd(c_ptr.add(ldc)),
                            _mm256_loadu_pd(c_ptr.add(ldc + 4)),
                            _mm256_loadu_pd(c_ptr.add(2 * ldc)),
                            _mm256_loadu_pd(c_ptr.add(2 * ldc + 4)),
                            _mm256_loadu_pd(c_ptr.add(3 * ldc)),
                            _mm256_loadu_pd(c_ptr.add(3 * ldc + 4)),
                            _mm256_loadu_pd(c_ptr.add(4 * ldc)),
                            _mm256_loadu_pd(c_ptr.add(4 * ldc + 4)),
                            _mm256_loadu_pd(c_ptr.add(5 * ldc)),
                            _mm256_loadu_pd(c_ptr.add(5 * ldc + 4)),
                        )
                    };
                    for _ in 0..kc {
                        let a0 = _mm256_loadu_pd(pa);
                        let a1 = _mm256_loadu_pd(pa.add(4));
                        let b0 = _mm256_broadcast_sd(&*pb);
                        c00 = $acc_op!(a0, b0, c00);
                        c10 = $acc_op!(a1, b0, c10);
                        let b1 = _mm256_broadcast_sd(&*pb.add(1));
                        c01 = $acc_op!(a0, b1, c01);
                        c11 = $acc_op!(a1, b1, c11);
                        let b2 = _mm256_broadcast_sd(&*pb.add(2));
                        c02 = $acc_op!(a0, b2, c02);
                        c12 = $acc_op!(a1, b2, c12);
                        let b3 = _mm256_broadcast_sd(&*pb.add(3));
                        c03 = $acc_op!(a0, b3, c03);
                        c13 = $acc_op!(a1, b3, c13);
                        let b4 = _mm256_broadcast_sd(&*pb.add(4));
                        c04 = $acc_op!(a0, b4, c04);
                        c14 = $acc_op!(a1, b4, c14);
                        let b5 = _mm256_broadcast_sd(&*pb.add(5));
                        c05 = $acc_op!(a0, b5, c05);
                        c15 = $acc_op!(a1, b5, c15);
                        pa = pa.add(MR);
                        pb = pb.add(NR);
                    }
                    _mm256_storeu_pd(c_ptr, c00);
                    _mm256_storeu_pd(c_ptr.add(4), c10);
                    _mm256_storeu_pd(c_ptr.add(ldc), c01);
                    _mm256_storeu_pd(c_ptr.add(ldc + 4), c11);
                    _mm256_storeu_pd(c_ptr.add(2 * ldc), c02);
                    _mm256_storeu_pd(c_ptr.add(2 * ldc + 4), c12);
                    _mm256_storeu_pd(c_ptr.add(3 * ldc), c03);
                    _mm256_storeu_pd(c_ptr.add(3 * ldc + 4), c13);
                    _mm256_storeu_pd(c_ptr.add(4 * ldc), c04);
                    _mm256_storeu_pd(c_ptr.add(4 * ldc + 4), c14);
                    _mm256_storeu_pd(c_ptr.add(5 * ldc), c05);
                    _mm256_storeu_pd(c_ptr.add(5 * ldc + 4), c15);
                }
            }
        };
    }

    define_micro_8x6!(micro_8x6_exact, "avx2", mul_add_exact);
    define_micro_8x6!(micro_8x6_fma, "avx2,fma", mul_add_fma);

    #[allow(clippy::too_many_arguments)]
    pub(super) fn gemm_blocked_cols(
        t: Trans,
        m: usize,
        n: usize,
        k: usize,
        jc_start: usize,
        nc_total: usize,
        a: &[f64],
        lda: usize,
        b: &[f64],
        ldb: usize,
        c_panel: &mut [f64],
        ldc: usize,
        upper_only: bool,
        use_fma: bool,
        scratch: &mut GemmScratch,
    ) {
        if m == 0 || nc_total == 0 {
            return;
        }
        // Validate input slice bounds once up front so the microkernel's raw
        // pointer accesses are guaranteed in-bounds.
        let (a_rows, a_cols) = match t {
            Trans::NN | Trans::NT => (m, k),
            Trans::TN => (k, m),
        };
        let (b_rows, b_cols) = match t {
            Trans::NN | Trans::TN => (k, n),
            Trans::NT => (n, k),
        };
        assert!(jc_start + nc_total <= n);
        assert!(lda >= a_rows && ldb >= b_rows && ldc >= m);
        assert!(a.len() >= (a_cols - 1) * lda + a_rows);
        assert!(b.len() >= (b_cols - 1) * ldb + b_rows);
        let c_need_rows = if upper_only { (jc_start + nc_total).min(m) } else { m };
        assert!(c_panel.len() >= (nc_total - 1) * ldc + c_need_rows);

        let max_mc = m.min(MC).next_multiple_of(MR);
        let max_nc = nc_total.min(NC).next_multiple_of(NR);
        let max_kc = k.min(KC);
        let pa_need = max_mc * max_kc;
        let pb_need = max_nc * max_kc;
        if scratch.pa.len() < pa_need {
            scratch.pa.resize(pa_need, 0.0);
        }
        if scratch.pb.len() < pb_need {
            scratch.pb.resize(pb_need, 0.0);
        }
        let pa_buf = &mut scratch.pa[..pa_need];
        let pb_buf = &mut scratch.pb[..pb_need];
        let mut edge = [0.0f64; MR * NR];

        let mut j_off = 0usize;
        while j_off < nc_total {
            let nc = (nc_total - j_off).min(NC);
            let jc = jc_start + j_off;
            let mut pc = 0usize;
            while pc < k {
                let kc = (k - pc).min(KC);
                let first_k = pc == 0;
                pack_b(t, b, ldb, pc, kc, jc, nc, pb_buf);

                let m_lim = if upper_only { (jc + nc).min(m) } else { m };
                let mut ic = 0usize;
                while ic < m_lim {
                    let mc = (m_lim - ic).min(MC);
                    pack_a(t, a, lda, ic, mc, pc, kc, pa_buf);

                    let mut jr = 0usize;
                    let mut pb_off = 0usize;
                    while jr < nc {
                        let nr = (nc - jr).min(NR);
                        let col_start = jc + jr;
                        let col_rel = j_off + jr;
                        let col_end = col_start + nr - 1;
                        let mut ir = 0usize;
                        let mut pa_off = 0usize;
                        while ir < mc {
                            let mr = (mc - ir).min(MR);
                            let row_start = ic + ir;
                            if upper_only && row_start > col_end {
                                break;
                            }
                            let row_end = row_start + mr - 1;
                            let full_tile = mr == MR && nr == NR && (!upper_only || row_end <= col_start);
                            if full_tile {
                                // SAFETY: `avx2` (and `fma` when `use_fma`) checked by caller;
                                // `pa_buf`/`pb_buf`/`c_panel` bounds verified above and `ldc >= m >= 8`.
                                unsafe {
                                    let pa_ptr = pa_buf.as_ptr().add(pa_off);
                                    let pb_ptr = pb_buf.as_ptr().add(pb_off);
                                    let c_ptr = c_panel.as_mut_ptr().add(row_start + col_rel * ldc);
                                    if use_fma {
                                        micro_8x6_fma(kc, pa_ptr, pb_ptr, c_ptr, ldc, first_k);
                                    } else {
                                        micro_8x6_exact(kc, pa_ptr, pb_ptr, c_ptr, ldc, first_k);
                                    }
                                }
                            } else {
                                if !first_k {
                                    for jj in 0..nr {
                                        let gcol = col_start + jj;
                                        let lcol = col_rel + jj;
                                        let i_lim = if upper_only {
                                            if gcol < row_start { 0 } else { (gcol - row_start + 1).min(mr) }
                                        } else {
                                            mr
                                        };
                                        for ii in 0..i_lim {
                                            edge[ii + jj * MR] = c_panel[row_start + ii + lcol * ldc];
                                        }
                                    }
                                }
                                // SAFETY: `edge` is `[f64; 48]` (`8 × 6`, stride `MR = 8`);
                                // `pa_buf`/`pb_buf` bounds verified above.
                                unsafe {
                                    let pa_ptr = pa_buf.as_ptr().add(pa_off);
                                    let pb_ptr = pb_buf.as_ptr().add(pb_off);
                                    if use_fma {
                                        micro_8x6_fma(kc, pa_ptr, pb_ptr, edge.as_mut_ptr(), MR, first_k);
                                    } else {
                                        micro_8x6_exact(kc, pa_ptr, pb_ptr, edge.as_mut_ptr(), MR, first_k);
                                    }
                                }
                                for jj in 0..nr {
                                    let gcol = col_start + jj;
                                    let lcol = col_rel + jj;
                                    let i_lim = if upper_only {
                                        if gcol < row_start { 0 } else { (gcol - row_start + 1).min(mr) }
                                    } else {
                                        mr
                                    };
                                    for ii in 0..i_lim {
                                        c_panel[row_start + ii + lcol * ldc] = edge[ii + jj * MR];
                                    }
                                }
                            }
                            pa_off += MR * kc;
                            ir += MR;
                        }
                        pb_off += NR * kc;
                        jr += NR;
                    }
                    ic += MC;
                }
                pc += KC;
            }
            j_off += NC;
        }
    }

    macro_rules! define_gemv_n {
        ($name:ident, $feat:literal, $acc_op:ident) => {
            /// # Safety
            /// Caller guarantees CPU supports `$feat` and slice bounds hold.
            #[target_feature(enable = $feat)]
            unsafe fn $name(m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
                y[..m].fill(0.0);
                let ap = a.as_ptr();
                let yp = y.as_mut_ptr();
                let mut j = 0usize;
                while j + 4 <= n {
                    // SAFETY: `j + 4 <= n` and `a`/`y` bounds validated by caller.
                    unsafe {
                        let x0 = _mm256_set1_pd(*x.get_unchecked(j));
                        let x1 = _mm256_set1_pd(*x.get_unchecked(j + 1));
                        let x2 = _mm256_set1_pd(*x.get_unchecked(j + 2));
                        let x3 = _mm256_set1_pd(*x.get_unchecked(j + 3));
                        let c0 = ap.add(j * lda);
                        let c1 = ap.add((j + 1) * lda);
                        let c2 = ap.add((j + 2) * lda);
                        let c3 = ap.add((j + 3) * lda);
                        let mut i = 0usize;
                        while i + 8 <= m {
                            let mut y0 = _mm256_loadu_pd(yp.add(i));
                            let mut y1 = _mm256_loadu_pd(yp.add(i + 4));
                            y0 = $acc_op!(_mm256_loadu_pd(c0.add(i)), x0, y0);
                            y1 = $acc_op!(_mm256_loadu_pd(c0.add(i + 4)), x0, y1);
                            y0 = $acc_op!(_mm256_loadu_pd(c1.add(i)), x1, y0);
                            y1 = $acc_op!(_mm256_loadu_pd(c1.add(i + 4)), x1, y1);
                            y0 = $acc_op!(_mm256_loadu_pd(c2.add(i)), x2, y0);
                            y1 = $acc_op!(_mm256_loadu_pd(c2.add(i + 4)), x2, y1);
                            y0 = $acc_op!(_mm256_loadu_pd(c3.add(i)), x3, y0);
                            y1 = $acc_op!(_mm256_loadu_pd(c3.add(i + 4)), x3, y1);
                            _mm256_storeu_pd(yp.add(i), y0);
                            _mm256_storeu_pd(yp.add(i + 4), y1);
                            i += 8;
                        }
                        if i + 4 <= m {
                            let mut y0 = _mm256_loadu_pd(yp.add(i));
                            y0 = $acc_op!(_mm256_loadu_pd(c0.add(i)), x0, y0);
                            y0 = $acc_op!(_mm256_loadu_pd(c1.add(i)), x1, y0);
                            y0 = $acc_op!(_mm256_loadu_pd(c2.add(i)), x2, y0);
                            y0 = $acc_op!(_mm256_loadu_pd(c3.add(i)), x3, y0);
                            _mm256_storeu_pd(yp.add(i), y0);
                            i += 4;
                        }
                        while i < m {
                            let mut acc = *yp.add(i);
                            acc += *x.get_unchecked(j) * *c0.add(i);
                            acc += *x.get_unchecked(j + 1) * *c1.add(i);
                            acc += *x.get_unchecked(j + 2) * *c2.add(i);
                            acc += *x.get_unchecked(j + 3) * *c3.add(i);
                            *yp.add(i) = acc;
                            i += 1;
                        }
                    }
                    j += 4;
                }
                while j < n {
                    // SAFETY: `j < n` and bounds validated by caller.
                    unsafe {
                        let x0 = _mm256_set1_pd(*x.get_unchecked(j));
                        let c0 = ap.add(j * lda);
                        let mut i = 0usize;
                        while i + 4 <= m {
                            let mut y0 = _mm256_loadu_pd(yp.add(i));
                            y0 = $acc_op!(_mm256_loadu_pd(c0.add(i)), x0, y0);
                            _mm256_storeu_pd(yp.add(i), y0);
                            i += 4;
                        }
                        while i < m {
                            *yp.add(i) += *x.get_unchecked(j) * *c0.add(i);
                            i += 1;
                        }
                    }
                    j += 1;
                }
            }
        };
    }

    /// Drain `accs` (`COLS = 4 * accs.len()`) through the scalar row remainder
    /// `i..m` into `y[j..j + COLS]`, keeping the exact-mode invariant (strictly
    /// ascending `i`, separate mul/add, `0.0 +` zero normalization) in one place.
    ///
    /// # Safety
    /// Caller guarantees CPU supports `avx2`, `4 * accs.len() == COLS`,
    /// `base.add(k * lda + i..m)` is readable for `k in 0..COLS`, `xp.add(i..m)`
    /// is readable, and `j + COLS <= y.len()`.
    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    unsafe fn gemv_t_exact_tail<const COLS: usize>(
        accs: &[__m256d],
        base: *const f64,
        lda: usize,
        xp: *const f64,
        m: usize,
        mut i: usize,
        y: &mut [f64],
        j: usize,
    ) {
        debug_assert_eq!(4 * accs.len(), COLS);
        // SAFETY: caller's contract on readable slices and `y[j..j + COLS]` bounds.
        unsafe {
            let mut lane = [0.0f64; COLS];
            for (g, &acc) in accs.iter().enumerate() {
                _mm256_storeu_pd(lane.as_mut_ptr().add(4 * g), acc);
            }
            while i < m {
                let xv = *xp.add(i);
                for (k, slot) in lane.iter_mut().enumerate() {
                    *slot += *base.add(k * lda + i) * xv;
                }
                i += 1;
            }
            for (k, &val) in lane.iter().enumerate() {
                *y.get_unchecked_mut(j + k) = 0.0 + val;
            }
        }
    }

    /// Process 4 consecutive rows `i..i+4` of 4 consecutive columns starting at
    /// `p0` in strictly ascending `i` order with separate `vmulpd` + `vaddpd`
    /// (no FMA contraction), matching `dgemv_with::<Bare>` bit-for-bit.
    ///
    /// # Safety
    /// Caller guarantees CPU supports `avx2` and `p0.add(k * lda + 0..4)` is
    /// readable for `k in 0..4`.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn gemv_t_exact_step4(
        p0: *const f64,
        lda: usize,
        lda2: usize,
        lda3: usize,
        vx0: __m256d,
        vx1: __m256d,
        vx2: __m256d,
        vx3: __m256d,
        mut acc: __m256d,
    ) -> __m256d {
        // SAFETY: caller's contract on readable column slices.
        unsafe {
            let a0 = _mm256_loadu_pd(p0);
            let a1 = _mm256_loadu_pd(p0.add(lda));
            let a2 = _mm256_loadu_pd(p0.add(lda2));
            let a3 = _mm256_loadu_pd(p0.add(lda3));
            let t0 = _mm256_unpacklo_pd(a0, a1);
            let t1 = _mm256_unpackhi_pd(a0, a1);
            let t2 = _mm256_unpacklo_pd(a2, a3);
            let t3 = _mm256_unpackhi_pd(a2, a3);
            let r0 = _mm256_permute2f128_pd::<0x20>(t0, t2);
            acc = _mm256_add_pd(acc, _mm256_mul_pd(r0, vx0));
            let r1 = _mm256_permute2f128_pd::<0x20>(t1, t3);
            acc = _mm256_add_pd(acc, _mm256_mul_pd(r1, vx1));
            let r2 = _mm256_permute2f128_pd::<0x31>(t0, t2);
            acc = _mm256_add_pd(acc, _mm256_mul_pd(r2, vx2));
            let r3 = _mm256_permute2f128_pd::<0x31>(t1, t3);
            acc = _mm256_add_pd(acc, _mm256_mul_pd(r3, vx3));
            acc
        }
    }

    /// Exact `y = A^T x` (`ROBIGO_NUMERIC=exact`, 0-ULP bit-for-bit identical
    /// to `dgemv_with::<Bare>`). Tiles across 16 output columns simultaneously
    /// (4 independent `ymm` accumulators) to hide `vaddpd` latency while
    /// keeping `i = 0..m` strictly sequential per output column.
    ///
    /// # Safety
    /// Caller guarantees CPU supports `avx2` and slice bounds hold.
    #[target_feature(enable = "avx2")]
    unsafe fn gemv_t_exact(m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
        let ap = a.as_ptr();
        let xp = x.as_ptr();
        let lda2 = 2 * lda;
        let lda3 = 3 * lda;
        let mut j = 0usize;
        while j + 16 <= n {
            // SAFETY: `j + 16 <= n` and `a`/`x`/`y` bounds validated by caller.
            unsafe {
                let base = ap.add(j * lda);
                let g0 = base;
                let g1 = base.add(4 * lda);
                let g2 = base.add(8 * lda);
                let g3 = base.add(12 * lda);
                let mut acc0 = _mm256_setzero_pd();
                let mut acc1 = _mm256_setzero_pd();
                let mut acc2 = _mm256_setzero_pd();
                let mut acc3 = _mm256_setzero_pd();
                let mut i = 0usize;
                while i + 4 <= m {
                    let vx0 = _mm256_broadcast_sd(&*xp.add(i));
                    let vx1 = _mm256_broadcast_sd(&*xp.add(i + 1));
                    let vx2 = _mm256_broadcast_sd(&*xp.add(i + 2));
                    let vx3 = _mm256_broadcast_sd(&*xp.add(i + 3));
                    acc0 = gemv_t_exact_step4(g0.add(i), lda, lda2, lda3, vx0, vx1, vx2, vx3, acc0);
                    acc1 = gemv_t_exact_step4(g1.add(i), lda, lda2, lda3, vx0, vx1, vx2, vx3, acc1);
                    acc2 = gemv_t_exact_step4(g2.add(i), lda, lda2, lda3, vx0, vx1, vx2, vx3, acc2);
                    acc3 = gemv_t_exact_step4(g3.add(i), lda, lda2, lda3, vx0, vx1, vx2, vx3, acc3);
                    i += 4;
                }
                gemv_t_exact_tail::<16>(&[acc0, acc1, acc2, acc3], base, lda, xp, m, i, y, j);
            }
            j += 16;
        }
        while j + 4 <= n {
            // SAFETY: `j + 4 <= n` and `a`/`x`/`y` bounds validated by caller.
            unsafe {
                let base = ap.add(j * lda);
                let mut acc = _mm256_setzero_pd();
                let mut i = 0usize;
                while i + 4 <= m {
                    let vx0 = _mm256_broadcast_sd(&*xp.add(i));
                    let vx1 = _mm256_broadcast_sd(&*xp.add(i + 1));
                    let vx2 = _mm256_broadcast_sd(&*xp.add(i + 2));
                    let vx3 = _mm256_broadcast_sd(&*xp.add(i + 3));
                    acc = gemv_t_exact_step4(base.add(i), lda, lda2, lda3, vx0, vx1, vx2, vx3, acc);
                    i += 4;
                }
                gemv_t_exact_tail::<4>(&[acc], base, lda, xp, m, i, y, j);
            }
            j += 4;
        }
        while j < n {
            let mut temp = 0.0;
            let col = j * lda;
            for i in 0..m {
                temp += a[col + i] * x[i];
            }
            y[j] = 0.0 + temp;
            j += 1;
        }
    }

    /// Fast `y = A^T x` (`ROBIGO_NUMERIC=fast`): contiguous column dot products
    /// with multi-accumulator AVX2+FMA (no 4x4 transpose shuffles). Processes 4
    /// columns at a time (8 independent `ymm` FMA accumulators, reusing `x`
    /// loads from L1 across 4 columns), then 1 column at a time with 8
    /// independent `ymm` FMA accumulators.
    ///
    /// # Safety
    /// Caller guarantees CPU supports `avx2` and `fma`, and slice bounds hold.
    #[target_feature(enable = "avx2,fma")]
    unsafe fn gemv_t_fma(m: usize, n: usize, a: &[f64], lda: usize, x: &[f64], y: &mut [f64]) {
        let ap = a.as_ptr();
        let xp0 = x.as_ptr();
        let mut j = 0usize;
        while j + 4 <= n {
            // SAFETY: `j + 4 <= n` and `a`/`x`/`y` bounds validated by caller.
            unsafe {
                let mut p0 = ap.add(j * lda);
                let mut p1 = ap.add((j + 1) * lda);
                let mut p2 = ap.add((j + 2) * lda);
                let mut p3 = ap.add((j + 3) * lda);
                let mut xp = xp0;
                let mut rem = m;
                let z = _mm256_setzero_pd();
                let mut c0_lo = z;
                let mut c0_hi = z;
                let mut c1_lo = z;
                let mut c1_hi = z;
                let mut c2_lo = z;
                let mut c2_hi = z;
                let mut c3_lo = z;
                let mut c3_hi = z;

                while rem >= 8 {
                    let x0 = _mm256_loadu_pd(xp);
                    let x1 = _mm256_loadu_pd(xp.add(4));
                    c0_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p0), x0, c0_lo);
                    c0_hi = _mm256_fmadd_pd(_mm256_loadu_pd(p0.add(4)), x1, c0_hi);
                    c1_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p1), x0, c1_lo);
                    c1_hi = _mm256_fmadd_pd(_mm256_loadu_pd(p1.add(4)), x1, c1_hi);
                    c2_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p2), x0, c2_lo);
                    c2_hi = _mm256_fmadd_pd(_mm256_loadu_pd(p2.add(4)), x1, c2_hi);
                    c3_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p3), x0, c3_lo);
                    c3_hi = _mm256_fmadd_pd(_mm256_loadu_pd(p3.add(4)), x1, c3_hi);
                    p0 = p0.add(8);
                    p1 = p1.add(8);
                    p2 = p2.add(8);
                    p3 = p3.add(8);
                    xp = xp.add(8);
                    rem -= 8;
                }
                if rem >= 4 {
                    let x0 = _mm256_loadu_pd(xp);
                    c0_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p0), x0, c0_lo);
                    c1_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p1), x0, c1_lo);
                    c2_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p2), x0, c2_lo);
                    c3_lo = _mm256_fmadd_pd(_mm256_loadu_pd(p3), x0, c3_lo);
                    p0 = p0.add(4);
                    p1 = p1.add(4);
                    p2 = p2.add(4);
                    p3 = p3.add(4);
                    xp = xp.add(4);
                    rem -= 4;
                }
                let mut s0 = hsum256(_mm256_add_pd(c0_lo, c0_hi));
                let mut s1 = hsum256(_mm256_add_pd(c1_lo, c1_hi));
                let mut s2 = hsum256(_mm256_add_pd(c2_lo, c2_hi));
                let mut s3 = hsum256(_mm256_add_pd(c3_lo, c3_hi));
                while rem > 0 {
                    let xv = *xp;
                    s0 = (*p0).mul_add(xv, s0);
                    s1 = (*p1).mul_add(xv, s1);
                    s2 = (*p2).mul_add(xv, s2);
                    s3 = (*p3).mul_add(xv, s3);
                    p0 = p0.add(1);
                    p1 = p1.add(1);
                    p2 = p2.add(1);
                    p3 = p3.add(1);
                    xp = xp.add(1);
                    rem -= 1;
                }
                *y.get_unchecked_mut(j) = 0.0 + s0;
                *y.get_unchecked_mut(j + 1) = 0.0 + s1;
                *y.get_unchecked_mut(j + 2) = 0.0 + s2;
                *y.get_unchecked_mut(j + 3) = 0.0 + s3;
            }
            j += 4;
        }
        while j < n {
            // SAFETY: `j < n` and `a`/`x`/`y` bounds validated by caller.
            unsafe {
                let mut p = ap.add(j * lda);
                let mut xp = xp0;
                let mut rem = m;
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
                    a0 = _mm256_fmadd_pd(_mm256_loadu_pd(p), _mm256_loadu_pd(xp), a0);
                    a1 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(4)), _mm256_loadu_pd(xp.add(4)), a1);
                    a2 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(8)), _mm256_loadu_pd(xp.add(8)), a2);
                    a3 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(12)), _mm256_loadu_pd(xp.add(12)), a3);
                    a4 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(16)), _mm256_loadu_pd(xp.add(16)), a4);
                    a5 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(20)), _mm256_loadu_pd(xp.add(20)), a5);
                    a6 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(24)), _mm256_loadu_pd(xp.add(24)), a6);
                    a7 = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(28)), _mm256_loadu_pd(xp.add(28)), a7);
                    p = p.add(32);
                    xp = xp.add(32);
                    rem -= 32;
                }
                while rem >= 4 {
                    a0 = _mm256_fmadd_pd(_mm256_loadu_pd(p), _mm256_loadu_pd(xp), a0);
                    p = p.add(4);
                    xp = xp.add(4);
                    rem -= 4;
                }
                let mut s = tree_sum8(a0, a1, a2, a3, a4, a5, a6, a7);
                while rem > 0 {
                    s = (*p).mul_add(*xp, s);
                    p = p.add(1);
                    xp = xp.add(1);
                    rem -= 1;
                }
                *y.get_unchecked_mut(j) = 0.0 + s;
            }
            j += 1;
        }
    }

    define_gemv_n!(gemv_n_exact, "avx2", mul_add_exact);
    define_gemv_n!(gemv_n_fma, "avx2,fma", mul_add_fma);

    pub(super) fn gemv(
        trans: bool,
        m: usize,
        n: usize,
        a: &[f64],
        lda: usize,
        x: &[f64],
        y: &mut [f64],
        use_fma: bool,
    ) {
        assert!(lda >= m);
        assert!(a.len() >= (n - 1) * lda + m);
        assert!(x.len() >= if trans { m } else { n });
        assert!(y.len() >= if trans { n } else { m });
        // SAFETY: CPU feature verified by caller and slice bounds asserted above.
        unsafe {
            match (trans, use_fma) {
                (false, false) => gemv_n_exact(m, n, a, lda, x, y),
                (false, true) => gemv_n_fma(m, n, a, lda, x, y),
                (true, false) => gemv_t_exact(m, n, a, lda, x, y),
                (true, true) => gemv_t_fma(m, n, a, lda, x, y),
            }
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dsyrk_upper_cols_x86(
    trans: bool,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    c_panel: &mut [f64],
    ldc: usize,
) {
    dsyrk_upper_cols_with::<X86>(trans, k, jc, nc, a, lda, c_panel, ldc);
}

#[cold]
#[inline(never)]
fn dsyrk_upper_x86(trans: bool, n: usize, k: usize, a: &[f64], lda: usize, c: &mut [f64], ldc: usize) {
    dsyrk_upper_with::<X86>(trans, n, k, a, lda, c, ldc);
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn dsyrk_upper_cols_with<S: Sums>(
    trans: bool,
    k: usize,
    jc: usize,
    nc: usize,
    a: &[f64],
    lda: usize,
    c_panel: &mut [f64],
    ldc: usize,
) {
    if !trans {
        // Form C := alpha*A*A**T + beta*C
        for j_rel in 0..nc {
            let j = jc + j_rel;
            let col_off = j_rel * ldc;
            for i in 0..=j {
                c_panel[i + col_off] = 0.0;
            }
            for l in 0..k {
                if a[j + l * lda] != 0.0 {
                    let temp = a[j + l * lda];
                    for i in 0..=j {
                        c_panel[i + col_off] = S::axpy(c_panel[i + col_off], temp, a[i + l * lda]);
                    }
                }
            }
        }
    } else {
        // Form C := alpha*A**T*A + beta*C
        for j_rel in 0..nc {
            let j = jc + j_rel;
            let col_off = j_rel * ldc;
            for i in 0..=j {
                let mut temp = 0.0;
                for l in 0..k {
                    temp = S::dot(temp, a[l + i * lda], a[l + j * lda]);
                }
                c_panel[i + col_off] = temp;
            }
        }
    }
}

#[inline(always)]
fn dsyrk_upper_with<S: Sums>(trans: bool, n: usize, k: usize, a: &[f64], lda: usize, c: &mut [f64], ldc: usize) {
    dsyrk_upper_cols_with::<S>(trans, k, 0, n, a, lda, c, ldc);
}

/// The complex operations of `zgemm`'s NN, NT and TN loops (reference BLAS
/// 3.12.1-6 `zgemm_` disassembled at `0x56800`, #1253). `zgemm` runs the loops
/// [`Bare`], and when any output lane holds a NaN, runs them again with [`X86`]
/// so every target keeps the oracle's x86-64 NaN payloads.
trait ZSums {
    /// `alpha * z` with `alpha = (1, 0)`: `ALPHA*B(L,J)` (NN), `ALPHA*B(J,L)`
    /// (NT), and `ALPHA*TEMP` (TN).
    fn scale_one(z: (f64, f64)) -> (f64, f64);
    /// `c + temp * a` in NN/NT (`0x56e40` / `0x57aa0`).
    fn zaxpy(c: (f64, f64), temp: (f64, f64), a: (f64, f64)) -> (f64, f64);
    /// `acc + a * b` in TN (`0x578b0`).
    fn zdot(acc: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64);
}

impl ZSums for Bare {
    #[inline(always)]
    fn scale_one((zr, zi): (f64, f64)) -> (f64, f64) {
        (1.0 * zr - 0.0 * zi, zi * 1.0 + zr * 0.0)
    }
    #[inline(always)]
    fn zaxpy((cr, ci): (f64, f64), (tr, ti): (f64, f64), (ar, ai): (f64, f64)) -> (f64, f64) {
        (cr + (ar * tr - ai * ti), ci + (ai * tr + ar * ti))
    }
    #[inline(always)]
    fn zdot((sr, si): (f64, f64), (ar, ai): (f64, f64), (br, bi): (f64, f64)) -> (f64, f64) {
        (sr + (br * ar - ai * bi), si + (ai * br + bi * ar))
    }
}

impl ZSums for X86 {
    #[inline(always)]
    fn scale_one((zr, zi): (f64, f64)) -> (f64, f64) {
        use crate::sse::{add, mul, sub};
        // libblas.so.3 3.12.1-6: 0x56e17..0x56e2d (NN), 0x57a76..0x57a8c (NT),
        // 0x57914..0x5792a (TN):
        //   re = (1.0 * zr) - (0.0 * zi)
        //   im = (zi * 1.0) + (zr * 0.0)
        let re = sub(mul(1.0, zr), mul(0.0, zi));
        let im = add(mul(zi, 1.0), mul(zr, 0.0));
        (re, im)
    }
    #[inline(always)]
    fn zaxpy((cr, ci): (f64, f64), (tr, ti): (f64, f64), (ar, ai): (f64, f64)) -> (f64, f64) {
        use crate::sse::{add, mul, sub};
        // libblas.so.3 3.12.1-6: 0x56e40..0x56e88 (NN), 0x57aa0..0x57ae8 (NT):
        //   xmm12 = [ar * tr, ar * ti]   (dst = [ar, ar], src = [tr, ti])
        //   xmm10 = [ai * ti, ai * tr]   (dst = [ai, ai], src = [ti, tr])
        //   re    = sub(ar * tr, ai * ti)
        //   im    = add(ai * tr, ar * ti)  (addpd xmm12, xmm10 -> dst = ai*tr)
        //   C     = add(C, [re, im])       (addpd xmm11, xmm6  -> dst = C)
        let ar_tr = mul(ar, tr);
        let ar_ti = mul(ar, ti);
        let ai_ti = mul(ai, ti);
        let ai_tr = mul(ai, tr);
        let re = sub(ar_tr, ai_ti);
        let im = add(ai_tr, ar_ti);
        (add(cr, re), add(ci, im))
    }
    #[inline(always)]
    fn zdot((sr, si): (f64, f64), (ar, ai): (f64, f64), (br, bi): (f64, f64)) -> (f64, f64) {
        use crate::sse::{add, mul, sub};
        // libblas.so.3 3.12.1-6: 0x578b0..0x578fa (TN):
        //   xmm14 = [ai * br, ai * bi]   (dst = [ai, ai], src = [br, bi])
        //   xmm3  = [bi * ar, br * ar]   (dst = [bi, br], src = [ar, ar])
        //   im    = add(ai * br, bi * ar)  (addpd xmm3, xmm5 -> dst = ai*br)
        //   re    = sub(br * ar, ai * bi)  (subpd xmm14, xmm3 -> dst = br*ar)
        //   acc   = [add(si, im), add(sr, re)]
        let ai_br = mul(ai, br);
        let ai_bi = mul(ai, bi);
        let bi_ar = mul(bi, ar);
        let br_ar = mul(br, ar);
        let im = add(ai_br, bi_ar);
        let re = sub(br_ar, ai_bi);
        (add(sr, re), add(si, im))
    }
}

/// `ZGEMM(transa, transb, m, n, k, (1,0), a, lda, b, ldb, (0,0), c, ldc)`
/// over a complex type `T` read by `get` and made by `mk`.
// reference BLAS 3.12.1: zgemm.f
#[allow(clippy::too_many_arguments)]
pub fn zgemm<T: Copy>(
    t: Trans,
    (m, n, k): (usize, usize, usize),
    a: &[T],
    lda: usize,
    b: &[T],
    ldb: usize,
    c: &mut [T],
    ldc: usize,
    get: impl Fn(T) -> (f64, f64),
    mk: impl Fn(f64, f64) -> T,
) {
    if m == 0 || n == 0 {
        return;
    }
    zgemm_with::<Bare, T>(t, (m, n, k), a, lda, b, ldb, c, ldc, &get, &mk);
    if zhas_nan(c, m, n, ldc, &get) {
        zgemm_x86(t, (m, n, k), a, lda, b, ldb, c, ldc, &get, &mk);
    }
}

/// [`zgemm`] when every input element in `a` and `b` is finite (see [`dgemm_finite`]).
#[allow(clippy::too_many_arguments)]
pub fn zgemm_finite<T: Copy>(
    t: Trans,
    (m, n, k): (usize, usize, usize),
    a: &[T],
    lda: usize,
    b: &[T],
    ldb: usize,
    c: &mut [T],
    ldc: usize,
    get: impl Fn(T) -> (f64, f64),
    mk: impl Fn(f64, f64) -> T,
) {
    if m == 0 || n == 0 {
        return;
    }
    zgemm_with::<Bare, T>(t, (m, n, k), a, lda, b, ldb, c, ldc, &get, &mk);
    #[cfg(not(target_arch = "x86_64"))]
    if zhas_nan(c, m, n, ldc, &get) {
        zgemm_x86(t, (m, n, k), a, lda, b, ldb, c, ldc, &get, &mk);
    }
}

fn zhas_nan<T: Copy>(c: &[T], m: usize, n: usize, ldc: usize, get: &impl Fn(T) -> (f64, f64)) -> bool {
    if ldc == m {
        return c[..m * n].iter().fold(false, |s, &v| {
            let (r, i) = get(v);
            s | r.is_nan() | i.is_nan()
        });
    }
    (0..n).fold(false, |seen, j| {
        seen | c[j * ldc..j * ldc + m].iter().fold(false, |s, &v| {
            let (r, i) = get(v);
            s | r.is_nan() | i.is_nan()
        })
    })
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn zgemm_x86<T: Copy>(
    t: Trans,
    (m, n, k): (usize, usize, usize),
    a: &[T],
    lda: usize,
    b: &[T],
    ldb: usize,
    c: &mut [T],
    ldc: usize,
    get: &impl Fn(T) -> (f64, f64),
    mk: &impl Fn(f64, f64) -> T,
) {
    zgemm_with::<X86, T>(t, (m, n, k), a, lda, b, ldb, c, ldc, get, mk);
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn zgemm_with<S: ZSums, T: Copy>(
    t: Trans,
    (m, n, k): (usize, usize, usize),
    a: &[T],
    lda: usize,
    b: &[T],
    ldb: usize,
    c: &mut [T],
    ldc: usize,
    get: &impl Fn(T) -> (f64, f64),
    mk: &impl Fn(f64, f64) -> T,
) {
    match t {
        Trans::NN | Trans::NT => {
            let mut col = vec![(0.0, 0.0); m];
            for j in 0..n {
                col.fill((0.0, 0.0));
                for l in 0..k {
                    let bl = if t == Trans::NN { b[l + j * ldb] } else { b[j + l * ldb] };
                    let temp = S::scale_one(get(bl));
                    for (i, ci) in col.iter_mut().enumerate() {
                        *ci = S::zaxpy(*ci, temp, get(a[i + l * lda]));
                    }
                }
                for (i, &ci) in col.iter().enumerate() {
                    c[i + j * ldc] = mk(ci.0, ci.1);
                }
            }
        }
        Trans::TN => {
            for j in 0..n {
                for i in 0..m {
                    let mut temp = (0.0, 0.0);
                    for l in 0..k {
                        temp = S::zdot(temp, get(a[l + i * lda]), get(b[l + j * ldb]));
                    }
                    let r = S::scale_one(temp);
                    c[i + j * ldc] = mk(r.0, r.1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // GNU R 4.6.2's results (sprintf("%a")) for the matrices below, on the
    // oracle's reference BLAS (scripts in the PR that added this file)
    const MM: &[&str] = &[
        "0x1.20bb816b9ebc3p+2",
        "-0x1.21911ac694849p+3",
        "-0x1.dd8e6dd8e6dd7p-2",
        "-0x1.b5a1eb851fcb4p+9",
        "0x1.11f11eb851eb9p+11",
        "0x1.1bfd9b3222d7bp+6",
    ];
    const XTX: &[&str] = &[
        "0x1.da4fa4fa4fa51p+2",
        "0x1.5a35a362cca94p-1",
        "0x1.976d8976d8978p-2",
        "-0x1.feb851eb851ebp+0",
        "0x1.5a35a362cca94p-1",
        "0x1.e6f05397829ccp+4",
        "0x1.84725e66e33c9p+3",
        "-0x1.1e49247ed2fb1p+4",
        "0x1.976d8976d8978p-2",
        "0x1.84725e66e33c9p+3",
        "0x1.6a210144f8ce8p+2",
        "-0x1.b75fe235fe236p+3",
        "-0x1.feb851eb851ebp+0",
        "-0x1.1e49247ed2fb1p+4",
        "-0x1.b75fe235fe236p+3",
        "0x1.fe8p+5",
    ];
    const XXT: &[&str] = &[
        "0x1.ab0f5c28f5c29p+5",
        "-0x1.9df258b061f9bp+4",
        "0x1.ffc46c057ad86p+1",
        "-0x1.9df258b061f9bp+4",
        "0x1.70ba987654321p+5",
        "-0x1.4a9b101767dc8p-2",
        "0x1.ffc46c057ad86p+1",
        "-0x1.4a9b101767dc8p-2",
        "0x1.f5e24fa303418p+2",
    ];
    const XTY: &[&str] = &[
        "-0x1.745dc0bd53834p+0",
        "-0x1.e2a6c404a88bbp+2",
        "-0x1.92bc0b2bc0b2cp+1",
        "0x1.69718cdb5d11fp+2",
        "-0x1.51669d0369d03p+11",
        "0x1.ac4be2bf87c73p+8",
        "0x1.4e094f2094f2p+6",
        "0x1.4971eb851eb85p+9",
    ];
    const XYT: &[&str] = &[
        "0x1.0495f161c5234p+6",
        "-0x1.d35a35a35a35cp+2",
        "0x1.9cf2094f2094ep+2",
        "0x1.d6d3a08b4a9bbp+0",
        "-0x1.63628814065f9p-1",
        "0x1.0630c7963fac9p+0",
    ];
    const MV: &[&str] = &["0x1.c5bbbbb65d58p+4", "-0x1.6705b05b05b06p+4", "0x1.6c0d4c77b0352p-1"];
    const VM: &[&str] =
        &["-0x1.5aba453ded787p+2", "0x1.249249f2bad8p-4", "-0x1.9c2072e699779p-2", "0x1.ec57c57c57c58p+1"];
    const ZMM: &[&str] = &[
        "0x1.775d75d75d75fp+1",
        "-0x1.5fbc622c892fp+2",
        "-0x1.019ce075f6fd3p+3",
        "0x1.0399c06fa767bp+1",
        "-0x1.c6f8af8af8af9p+3",
        "0x1.ee2be2be2be2cp+4",
        "0x1.624962fc962fcp+5",
        "-0x1.aead65b7a3285p+3",
    ];
    const ZXTY: &[&str] = &[
        "-0x1.598f328cc265cp-2",
        "0x1.08f08f08f08f1p-1",
        "-0x1.36f235cb4c528p+3",
        "0x1.1fe76c8b43958p+2",
        "0x1.063f63f63f63fp+1",
        "-0x1.2618618618619p+1",
        "0x1.429eb851eb852p+5",
        "-0x1.f624dd2f1a9fcp+3",
    ];
    const ZXYT: &[&str] = &[
        "-0x1.cbd5bd5bd5bd5p+1",
        "-0x1.dda9da9da9dabp+0",
        "0x1.92f1a9fbe76c9p+0",
        "0x1.551cbf73380ep+2",
        "-0x1.c9d41d41d41d5p+3",
        "0x1.e936202ecfb9dp+4",
        "0x1.5ca8f5c28f5c2p+5",
        "-0x1.a9e098ead65b8p+3",
    ];

    /// A `%a` string's double.
    fn hexf(s: &str) -> f64 {
        let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
        let s = s.strip_prefix("0x").unwrap();
        let (mant, exp) = s.split_once('p').unwrap();
        let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
        let mut m = u64::from_str_radix(int, 16).unwrap() as f64;
        let mut scale = 1.0 / 16.0;
        for d in frac.chars() {
            m += d.to_digit(16).unwrap() as f64 * scale;
            scale /= 16.0;
        }
        let v = m * 2f64.powi(exp.parse().unwrap());
        if neg { -v } else { v }
    }

    fn same(got: &[f64], want: &[&str]) {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g.to_bits(), hexf(w).to_bits(), "{g:e} against {w}");
        }
    }

    const A: [f64; 12] = [0.1, 1.0 / 3.0, -2.7, 1e-8, 5.5, 3.0 / 7.0, -0.9, 2.2, 1.0 / 11.0, 7.25, -3.3, 0.6];
    const B: [f64; 8] = [1.0 / 9.0, -1.4, 0.37, 2.0 / 3.0, 8.1, -0.05, 1e3, 3.3];

    #[test]
    fn dgemm_and_dgemv_give_the_oracles_products() {
        let mut c = [0.0; 6];
        dgemm(Trans::NN, 3, 2, 4, &A, 3, &B, 4, &mut c, 3);
        same(&c, MM);
        // crossprod(a, b[1:3, ])
        let b3 = [B[0], B[1], B[2], B[4], B[5], B[6]];
        let mut c = [0.0; 8];
        dgemm(Trans::TN, 4, 2, 3, &A, 3, &b3, 3, &mut c, 4);
        same(&c, XTY);
        // tcrossprod(a, y), y 2 x 4
        let y = [0.25, -1.0 / 3.0, 4.0, 0.7, 1.0 / 7.0, -2.0, 9.0, 0.01];
        let mut c = [0.0; 6];
        dgemm(Trans::NT, 3, 2, 4, &A, 3, &y, 2, &mut c, 3);
        same(&c, XYT);
        let mut v = [0.0; 3];
        dgemv(false, 3, 4, &A, 3, &[1.0 / 3.0, -2.0, 0.75, 4.0], &mut v);
        same(&v, MV);
        let mut v = [0.0; 4];
        dgemv(true, 3, 4, &A, 3, &[0.3, -1.0 / 7.0, 2.0], &mut v);
        same(&v, VM);
    }

    #[test]
    fn dsyrk_gives_the_oracles_triangle() {
        let mirror = |c: &mut [f64], n: usize| {
            for i in 1..n {
                for j in 0..i {
                    c[i + n * j] = c[j + n * i];
                }
            }
        };
        let mut c = [0.0; 16];
        dsyrk_upper(true, 4, 3, &A, 3, &mut c, 4);
        mirror(&mut c, 4);
        same(&c, XTX);
        let mut c = [0.0; 9];
        dsyrk_upper(false, 3, 4, &A, 3, &mut c, 3);
        mirror(&mut c, 3);
        same(&c, XXT);
    }

    #[test]
    fn zgemm_gives_the_oracles_products() {
        let z = [(0.1, 1.0 / 7.0), (1.0 / 3.0, -0.2), (-2.7, 3.0), (5.5, 1e-3)];
        let w = [(2.0 / 3.0, -1.0 / 9.0), (-1.5, 0.4), (0.25, 1.0), (8.0, -2.5)];
        for (t, want) in [(Trans::NN, ZMM), (Trans::TN, ZXTY), (Trans::NT, ZXYT)] {
            let mut c = [(0.0, 0.0); 4];
            zgemm(t, (2, 2, 2), &z, 2, &w, 2, &mut c, 2, |x| x, |r, i| (r, i));
            // (R printed each element's real and imaginary parts in turn)
            let got: Vec<f64> = c.iter().flat_map(|x| [x.0, x.1]).collect();
            same(&got, want);
        }
    }

    /// The non-x86-64 sums keep the NaN the oracle's x86-64 build does
    /// (tests/rt/arith/matprod-blas-nan.R's `A %*% B` and
    /// `crossprod(t(A), B)`, element [3, 3], and `c(1, 1, 1) %*% I`'s first).
    #[test]
    fn the_exact_sums_keep_the_oracles_nans() {
        use std::hint::black_box as b;
        const NA: u64 = 0x7FF0_0000_0000_07A2;
        let na = f64::from_bits(NA);
        let nan = f64::NAN;
        // dgemm NN: C(3,3) over L = 1, 2 with B(.,3) = (NaN, 5), A(3,.) = (7, NA)
        let c = X86::axpy(X86::axpy(0.0, b(nan), b(7.0)), b(5.0), b(na));
        assert_eq!(c.to_bits(), NA | 0x0008_0000_0000_0000);
        // dgemm TN: the same products summed into TEMP
        let s = X86::dot(X86::dot(0.0, b(7.0), b(nan)), b(na), b(5.0));
        assert_eq!(s.to_bits(), nan.to_bits());
        // dgemv T: Inf + 1 - Inf, x86-64's QNaN indefinite
        let s = X86::dot(X86::dot(X86::dot(0.0, b(f64::INFINITY), 1.0), b(1.0), 1.0), b(f64::NEG_INFINITY), 1.0);
        assert_eq!(s.to_bits(), crate::sse::INDEFINITE.to_bits());
    }

    /// Issue #1253: `zgemm` keeps the oracle's x86-64 NaN payloads across NN,
    /// TN and NT on every target.
    #[test]
    fn zgemm_keeps_the_oracles_nans() {
        const NA_S: u64 = 0x7ff0_0000_0000_07a2;
        const NA_Q: u64 = 0x7ff8_0000_0000_07a2;
        const P: u64 = 0x7ff8_0000_0000_1234;
        const M: u64 = 0xfff8_0000_0000_5678;
        let na = f64::from_bits(NA_S);
        let p = f64::from_bits(P);
        let m = f64::from_bits(M);
        // Issue #1253 reproducer: A (4x2), B (2x2), element [0, 0] of A %*% B
        let a = [(na, 1.0), (1.0, m), (2.0, 0.0), (p, 2.0), (4.0, f64::NAN), (5.0, 1.0), (6.0, 1.0), (7.0, 1.0)];
        let b = [(1.0, p), (f64::NAN, 1.0), (2.0, na), (m, 3.0)];
        let mut c = [(0.0, 0.0); 8];
        zgemm(Trans::NN, (4, 2, 2), &a, 4, &b, 2, &mut c, 4, |x| x, |r, i| (r, i));
        // Oracle element [1,1]: re = NA (quieted 7ff8...07a2), im = P (7ff8...1234)
        assert_eq!(c[0].0.to_bits(), NA_Q);
        assert_eq!(c[0].1.to_bits(), P);
        // NT with transposed B must produce identical bits for every element.
        let bt = [b[0], b[2], b[1], b[3]];
        let mut c_nt = [(0.0, 0.0); 8];
        zgemm(Trans::NT, (4, 2, 2), &a, 4, &bt, 2, &mut c_nt, 4, |x| x, |r, i| (r, i));
        for i in 0..8 {
            assert_eq!(c_nt[i].0.to_bits(), c[i].0.to_bits());
            assert_eq!(c_nt[i].1.to_bits(), c[i].1.to_bits());
        }
        // TN with transposed A: element [0,0] has A[0,0]=(na,1)*B[0,0]=(1,p) + ...
        let at = [a[0], a[4], a[1], a[5], a[2], a[6], a[3], a[7]];
        let mut c_tn = [(0.0, 0.0); 8];
        zgemm(Trans::TN, (4, 2, 2), &at, 2, &b, 2, &mut c_tn, 4, |x| x, |r, i| (r, i));
        // In TN, br*ar has B as dst (1*na=NA_Q) and ai*bi has A as dst (1*p=P);
        // re = sub(NA_Q, P) = NA_Q; im = add(ai*br=1, bi*ar=p*na=P) = P.
        assert_eq!(c_tn[0].0.to_bits(), NA_Q);
        assert_eq!(c_tn[0].1.to_bits(), P);
    }

    #[test]
    fn avx2_blas_matches_bare_bit_for_bit() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            match seed & 31 {
                0 => 0.0,
                1 => -0.0,
                _ => ((seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 1e3,
            }
        };

        // Test odd/prime dimensions that cross MC=96, NC=120, KC=256 and MR=8, NR=6 edges.
        for &(m, n, k) in &[(17, 19, 23), (32, 30, 16), (97, 121, 259)] {
            for &t in &[Trans::NN, Trans::TN, Trans::NT] {
                let (a_len, lda) = match t {
                    Trans::NN | Trans::NT => (m * k, m),
                    Trans::TN => (k * m, k),
                };
                let (b_len, ldb) = match t {
                    Trans::NN | Trans::TN => (k * n, k),
                    Trans::NT => (n * k, n),
                };
                let a: Vec<f64> = (0..a_len).map(|_| rnd()).collect();
                let b: Vec<f64> = (0..b_len).map(|_| rnd()).collect();
                let mut c_ref = vec![0.0; m * n];
                let mut c_got = vec![0.0; m * n];
                dgemm_with::<Bare>(t, m, n, k, &a, lda, &b, ldb, &mut c_ref, m);
                dgemm_finite(t, m, n, k, &a, lda, &b, ldb, &mut c_got, m);
                for idx in 0..m * n {
                    assert_eq!(
                        c_got[idx].to_bits(),
                        c_ref[idx].to_bits(),
                        "dgemm {t:?} ({m}x{n}x{k}) mismatch at {idx}: got {} vs ref {}",
                        c_got[idx],
                        c_ref[idx]
                    );
                }
            }
        }

        // Test dsyrk_upper (both trans = false and true) crossing block boundaries.
        for &(n, k) in &[(19, 25), (103, 261)] {
            for &trans in &[false, true] {
                let lda = if trans { k } else { n };
                let a: Vec<f64> = (0..n * k).map(|_| rnd()).collect();
                let mut c_ref = vec![f64::NAN; n * n];
                let mut c_got = vec![f64::NAN; n * n];
                dsyrk_upper_with::<Bare>(trans, n, k, &a, lda, &mut c_ref, n);
                dsyrk_upper_finite(trans, n, k, &a, lda, &mut c_got, n);
                for j in 0..n {
                    for i in 0..=j {
                        let idx = i + j * n;
                        assert_eq!(
                            c_got[idx].to_bits(),
                            c_ref[idx].to_bits(),
                            "dsyrk trans={trans} ({n}x{k}) mismatch at ({i},{j})"
                        );
                    }
                    for i in (j + 1)..n {
                        let idx = i + j * n;
                        assert_eq!(
                            c_got[idx].to_bits(),
                            f64::NAN.to_bits(),
                            "dsyrk trans={trans} ({n}x{k}) clobbered lower entry ({i},{j})"
                        );
                    }
                }
            }
        }

        // Test dgemv (both trans = false and true) across sizes crossing
        // 4/8/12/16-column tile boundaries, `m` remainders, and `lda > m`.
        for &(m, n, extra_lda) in &[(17, 19, 0), (31, 37, 0), (65, 73, 0), (129, 25, 0), (35, 39, 5)] {
            let lda = m + extra_lda;
            for &trans in &[false, true] {
                let a: Vec<f64> = (0..lda * n).map(|_| rnd()).collect();
                let x: Vec<f64> = (0..if trans { m } else { n }).map(|_| rnd()).collect();
                let leny = if trans { n } else { m };
                let mut y_ref = vec![0.0; leny];
                let mut y_got = vec![0.0; leny];
                dgemv_with::<Bare>(trans, m, n, &a, lda, &x, &mut y_ref);
                dgemv_finite(trans, m, n, &a, lda, &x, &mut y_got);
                for i in 0..leny {
                    assert_eq!(
                        y_got[i].to_bits(),
                        y_ref[i].to_bits(),
                        "dgemv trans={trans} ({m}x{n}, lda={lda}) mismatch at {i}"
                    );
                }

                // Fast mode (`dgemv_fast`) must match within <= 1e-12 relative error.
                let mut y_fast = vec![0.0; leny];
                dgemv_fast(trans, m, n, &a, lda, &x, &mut y_fast);
                for i in 0..leny {
                    let denom = y_ref[i].abs().max(1.0);
                    let rel = (y_fast[i] - y_ref[i]).abs() / denom;
                    assert!(
                        rel <= 1e-12,
                        "dgemv_fast trans={trans} ({m}x{n}, lda={lda}) rel err {rel:e} at {i}: got {} vs ref {}",
                        y_fast[i],
                        y_ref[i]
                    );
                }
            }
        }

        // Exact signed-zero behavior for `dgemv_finite` and `dgemv_fast` on all -0.0 / 0.0 inputs.
        for &(m, n) in &[(17, 19), (33, 35)] {
            let a = vec![-0.0f64; m * n];
            let x = vec![1.0f64; m];
            let mut y_ref = vec![-0.0; n];
            let mut y_exact = vec![-0.0; n];
            let mut y_fast = vec![-0.0; n];
            dgemv_with::<Bare>(true, m, n, &a, m, &x, &mut y_ref);
            dgemv_finite(true, m, n, &a, m, &x, &mut y_exact);
            dgemv_fast(true, m, n, &a, m, &x, &mut y_fast);
            for j in 0..n {
                assert_eq!(y_exact[j].to_bits(), y_ref[j].to_bits(), "signed-zero exact mismatch at {j}");
                assert_eq!(y_fast[j].to_bits(), 0.0f64.to_bits(), "signed-zero fast mismatch at {j}");
            }
        }

        // Test non-finite inputs (Inf * 0.0, NaN payload preservation) in full `dgemm`/`dsyrk_upper`/`dgemv`.
        let (m, n, k) = (17, 19, 21);
        let mut a: Vec<f64> = (0..m * k).map(|_| rnd()).collect();
        let mut b: Vec<f64> = (0..k * n).map(|_| rnd()).collect();
        a[0] = f64::INFINITY;
        b[0] = 0.0;
        a[5] = f64::from_bits(0x7ff8_0000_0000_07a2);
        let mut c_ref = vec![0.0; m * n];
        let mut c_got = vec![0.0; m * n];
        dgemm_x86(Trans::NN, m, n, k, &a, m, &b, k, &mut c_ref, m);
        dgemm(Trans::NN, m, n, k, &a, m, &b, k, &mut c_got, m);
        for idx in 0..m * n {
            assert_eq!(c_got[idx].to_bits(), c_ref[idx].to_bits(), "nonfinite dgemm mismatch at {idx}");
        }
        let mut s_ref = vec![f64::NAN; m * m];
        let mut s_got = vec![f64::NAN; m * m];
        dsyrk_upper_x86(false, m, k, &a, m, &mut s_ref, m);
        dsyrk_upper(false, m, k, &a, m, &mut s_got, m);
        for j in 0..m {
            for i in 0..=j {
                let idx = i + j * m;
                assert_eq!(s_got[idx].to_bits(), s_ref[idx].to_bits(), "nonfinite dsyrk mismatch at ({i},{j})");
            }
        }
        // Non-finite `dgemv(true, ...)` across 16-col tile + 1-col tail with Inf*0.0 and NaN payload.
        let mut x_nf: Vec<f64> = (0..m).map(|_| rnd()).collect();
        x_nf[0] = 0.0;
        let mut a_nf = a[..m * n].to_vec();
        a_nf[0] = f64::INFINITY;
        a_nf[17 * m + 3] = f64::from_bits(0x7ff8_0000_0000_07a2);
        let mut y_nf_ref = vec![0.0; n];
        let mut y_nf_got = vec![0.0; n];
        dgemv_x86(true, m, n, &a_nf, m, &x_nf, &mut y_nf_ref);
        dgemv(true, m, n, &a_nf, m, &x_nf, &mut y_nf_got);
        for j in 0..n {
            assert_eq!(y_nf_got[j].to_bits(), y_nf_ref[j].to_bits(), "nonfinite dgemv T mismatch at {j}");
        }
    }

    /// What the x86-64 NaN rules cost a 200 x 200 `dgemm` on the target that
    /// runs it (`cargo test --release -p robigo-numerics --lib
    /// dgemm_nan_rules_cost -- --ignored --nocapture`): the bare loops alone,
    /// with the scan for a NaN (`dgemm` of NaN-free operands), and the loops
    /// with the NaN rules (`dgemm` again when the result has a NaN). Best of 30 runs, in
    /// microseconds. (`nn_bare` and `nn_rules` are functions of their own so
    /// that a disassembly shows whether each loop vectorized.)
    #[test]
    #[ignore]
    fn dgemm_nan_rules_cost() {
        use std::hint::black_box as bb;
        use std::time::Instant;
        const N: usize = 200;
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        let a: Vec<f64> = (0..N * N).map(|_| rnd()).collect();
        let b: Vec<f64> = (0..N * N).map(|_| rnd()).collect();
        let mut c = vec![0.0; N * N];
        let mut time = |f: &dyn Fn(&mut [f64])| {
            (0..30)
                .map(|_| {
                    let t0 = Instant::now();
                    f(bb(&mut c));
                    t0.elapsed().as_secs_f64() * 1e6
                })
                .fold(f64::INFINITY, f64::min)
        };
        #[inline(never)]
        fn nn_bare(a: &[f64], b: &[f64], c: &mut [f64]) {
            dgemm_with::<Bare>(Trans::NN, N, N, N, a, N, b, N, c, N);
        }
        #[inline(never)]
        fn nn_rules(a: &[f64], b: &[f64], c: &mut [f64]) {
            dgemm_with::<X86>(Trans::NN, N, N, N, a, N, b, N, c, N);
        }
        let bare = time(&|c| nn_bare(bb(&a), &b, c));
        let scan = time(&|c| {
            nn_bare(bb(&a), &b, c);
            assert!(!bb(has_nan(c, N, N, N, false)));
        });
        let rules = time(&|c| nn_rules(bb(&a), &b, c));
        println!(
            "dgemm NN 200x200 on {}: bare {bare:.0} us, bare + scan {scan:.0} us ({:+.1}%), NaN rules {rules:.0} us ({:+.1}%)",
            std::env::consts::ARCH,
            (scan / bare - 1.0) * 100.0,
            (rules / bare - 1.0) * 100.0
        );
    }
}
