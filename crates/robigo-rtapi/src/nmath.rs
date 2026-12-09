//! GNU R 4.6.2's `Rmath.h` (nmath) and `R_ext/Random.h` (RNG.c) C API exports,
//! backed by `robigo-numerics` and the isolate's RNG state (`robigo_rtbuiltins::rng`).
//!
//! Every distribution and special function that may emit a `MATHLIB_WARNING` or
//! allocation error is entered through `entry!` so warnings/errors go through
//! `Cx` with C frames properly closed. Pure arithmetic helpers and direct RNG
//! draws (`unif_rand`, `norm_rand`, `exp_rand`, `R_unif_index`) neither
//! allocate nor exit, so they are leaves.

use crate::entry;
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::rng::Rng;
use robigo_numerics::{
    bessel, beta, binom, dist as nd, fdist, fround, gamma, hyper, nbeta, nbinom, nchisq, nf, norm, nt, pgamma,
    polygamma, rand as nr, signrank, tdist, tukey, wilcox,
};
use robigo_rtbuiltins::rng::{get_rng_state, put_rng_state, with_rng};
use robigo_rtcore::{Cx, RResult};
use std::ffi::c_int;

/// Per-isolate `R_num_math_threads` (`Defn.h`, default 1): read by `stats/src/distance.c`
/// via `#define R_num_math_threads (robigo_rtapi_num_math_threads())` in `internal/Defn.h`.
///
/// # Safety
/// Called from C code of the thread's isolate.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_num_math_threads() -> c_int {
    // SAFETY: called from C code of the thread's isolate; reads without allocating.
    unsafe { robigo_rtcore::enter_leaf(|cx| robigo_rtbuiltins::maththreads::num_math_threads(cx) as c_int) }
}

/// Flush any warnings or allocation errors queued by `robigo-numerics` onto `cx`.
// R: nmath/nmath.h:MATHLIB_WARNING
#[inline]
fn flush_nmath(cx: &mut Cx) -> RResult<()> {
    if !robigo_numerics::pending() {
        return Ok(());
    }
    let alloc_err = robigo_numerics::take_alloc_error();
    let warnings = robigo_numerics::take_warnings();
    for w in warnings {
        cx.warning(w.strip_suffix('\n').unwrap_or(&w))?;
    }
    if let Some(err) = alloc_err {
        return Err(cx.error(&err));
    }
    Ok(())
}

/// R 4.6.2: `nmath/rhyper.c:rhyper` large-population branch (`N > INT_MAX || k >= INT_MAX`).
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

/// Safe slice length for `bessel_*_ex` caller-supplied work arrays.
#[inline]
unsafe fn bessel_work_slice<'a>(alpha: f64, max_alpha: f64, buf: *mut f64) -> &'a mut [f64] {
    if buf.is_null() || !alpha.is_finite() || alpha.abs() > max_alpha {
        return &mut [];
    }
    let nb = 1 + alpha.abs().floor() as usize;
    // SAFETY: caller's contract per Rmath.h: `buf` has at least `1 + floor(|alpha|)` doubles.
    unsafe { std::slice::from_raw_parts_mut(buf, nb) }
}

// ---- Leaf exports (no allocation, no exit) ----------------------------------

/// `unif_rand()`: uniform deviate on `[0, 1)` from the isolate's RNG.
// R: RNG.c:unif_rand
#[unsafe(no_mangle)]
pub extern "C" fn unif_rand() -> f64 {
    // SAFETY: called from C on this isolate's thread; mutates only isolate RNG state.
    unsafe { robigo_rtcore::enter_leaf_mut(|cx| with_rng(cx, |r| r.unif_rand())) }
}

/// `norm_rand()`: standard normal deviate from the isolate's RNG.
// R: RNG.c:norm_rand
#[unsafe(no_mangle)]
pub extern "C" fn norm_rand() -> f64 {
    // SAFETY: called from C on this isolate's thread; mutates only isolate RNG state.
    unsafe { robigo_rtcore::enter_leaf_mut(|cx| with_rng(cx, |r| r.norm_rand())) }
}

/// `exp_rand()`: standard exponential deviate from the isolate's RNG.
// R: RNG.c:exp_rand
#[unsafe(no_mangle)]
pub extern "C" fn exp_rand() -> f64 {
    // SAFETY: called from C on this isolate's thread; mutates only isolate RNG state.
    unsafe { robigo_rtcore::enter_leaf_mut(|cx| with_rng(cx, |r| r.exp_rand())) }
}

/// `R_unif_index(dn)`: uniform integer index in `0..dn` from the isolate's RNG.
// R: RNG.c:R_unif_index
#[unsafe(no_mangle)]
pub extern "C" fn R_unif_index(dn: f64) -> f64 {
    // SAFETY: called from C on this isolate's thread; mutates only isolate RNG state.
    unsafe { robigo_rtcore::enter_leaf_mut(|cx| with_rng(cx, |r| r.unif_index(dn))) }
}

/// `Rf_sign(x)` (`nmath/sign.c`).
// R: nmath/sign.c:sign
#[unsafe(no_mangle)]
pub extern "C" fn Rf_sign(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x > 0.0 {
        1.0
    } else if x == 0.0 {
        0.0
    } else {
        -1.0
    }
}

/// `Rf_fsign(x, y)` (`nmath/fsign.c`).
// R: nmath/fsign.c:fsign
#[unsafe(no_mangle)]
pub extern "C" fn Rf_fsign(x: f64, y: f64) -> f64 {
    robigo_numerics::fsign(x, y)
}

/// `Rf_fround(x, digits)` (`nmath/fround.c`).
// R: nmath/fround.c:fround
#[unsafe(no_mangle)]
pub extern "C" fn Rf_fround(x: f64, digits: f64) -> f64 {
    fround::fround(x, digits)
}

/// `Rf_fprec(x, digits)` (`nmath/fprec.c`).
// R: nmath/fprec.c:fprec
#[unsafe(no_mangle)]
pub extern "C" fn Rf_fprec(x: f64, digits: f64) -> f64 {
    fround::fprec(x, digits)
}

/// `Rf_ftrunc(x)` (`nmath/ftrunc.c`).
// R: nmath/ftrunc.c:ftrunc
#[unsafe(no_mangle)]
pub extern "C" fn Rf_ftrunc(x: f64) -> f64 {
    fround::ftrunc(x)
}

/// `Rf_pythag(a, b)` (legacy Rmath.h alias for `hypot`).
#[unsafe(no_mangle)]
pub extern "C" fn Rf_pythag(a: f64, b: f64) -> f64 {
    a.hypot(b)
}

/// `R_log1pexp(x)` / `Rf_log1pexp(x)` (`nmath/plogis.c`).
// R: nmath/plogis.c:log1pexp
#[unsafe(no_mangle)]
pub extern "C" fn R_log1pexp(x: f64) -> f64 {
    nd::log1pexp(x)
}

#[unsafe(no_mangle)]
pub extern "C" fn Rf_log1pexp(x: f64) -> f64 {
    nd::log1pexp(x)
}

/// `R_log1pmx(x)` / `Rf_log1pmx(x)` (`nmath/pgamma.c`).
// R: nmath/pgamma.c:log1pmx
#[unsafe(no_mangle)]
pub extern "C" fn R_log1pmx(x: f64) -> f64 {
    pgamma::log1pmx(x)
}

#[unsafe(no_mangle)]
pub extern "C" fn Rf_log1pmx(x: f64) -> f64 {
    pgamma::log1pmx(x)
}

/// `R_lgamma1p(a)` / `Rf_lgamma1p(a)` (`nmath/pgamma.c`).
// R: nmath/pgamma.c:lgamma1p
#[unsafe(no_mangle)]
pub extern "C" fn R_lgamma1p(a: f64) -> f64 {
    pgamma::lgamma1p(a)
}

#[unsafe(no_mangle)]
pub extern "C" fn Rf_lgamma1p(a: f64) -> f64 {
    pgamma::lgamma1p(a)
}

/// `Rf_logspace_add(logx, logy)`: `log(exp(logx) + exp(logy))`.
// R: nmath/pgamma.c:logspace_add
#[unsafe(no_mangle)]
pub extern "C" fn Rf_logspace_add(logx: f64, logy: f64) -> f64 {
    pgamma::logspace_add(logx, logy)
}

/// `Rf_logspace_sub(logx, logy)`: `log(exp(logx) - exp(logy))`.
// R: nmath/pgamma.c:logspace_sub
#[unsafe(no_mangle)]
pub extern "C" fn Rf_logspace_sub(logx: f64, logy: f64) -> f64 {
    pgamma::logspace_sub(logx, logy)
}

/// `Rf_log1mexp(x)`: `log(1 - exp(-x))`.
// R: nmath/plogis.c:log1mexp
#[unsafe(no_mangle)]
pub extern "C" fn Rf_log1mexp(x: f64) -> f64 {
    robigo_numerics::r_log1_exp(-x)
}

/// `Rf_pow1p(x, y)`: `(1 + x)^y`.
// R: nmath/pow1p.c:pow1p
#[unsafe(no_mangle)]
pub extern "C" fn Rf_pow1p(x: f64, y: f64) -> f64 {
    binom::pow1p(x, y)
}

/// `Rf_dpois_raw(x, lambda, give_log)`.
// R: nmath/dpois.c:dpois_raw
#[unsafe(no_mangle)]
pub extern "C" fn Rf_dpois_raw(x: f64, lambda: f64, give_log: c_int) -> f64 {
    pgamma::dpois_raw(x, lambda, give_log != 0)
}

/// `Rf_dpsifn(x, n, kode, m, ans, nz, ierr)`: the derivatives of the
/// digamma function, `m` of them into `ans`; it neither warns nor errs
/// (`ierr` says what went wrong), so a leaf.
///
/// # Safety
/// `ans` holds `m` doubles, `nz` and `ierr` one int each.
// R: nmath/polygamma.c:dpsifn
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_dpsifn(
    x: f64,
    n: c_int,
    kode: c_int,
    m: c_int,
    ans: *mut f64,
    nz: *mut c_int,
    ierr: *mut c_int,
) {
    // C's storage, written before it is read: no Rust reference to it
    struct CSlots(*mut f64);
    impl polygamma::Slots for CSlots {
        fn get(&self, i: usize) -> f64 {
            // SAFETY: the caller's contract (`ans` holds `m` doubles), and
            // dpsifn reads only elements it wrote.
            unsafe { self.0.add(i).read() }
        }
        fn set(&mut self, i: usize, v: f64) {
            // SAFETY: the caller's contract: `i < m`.
            unsafe { self.0.add(i).write(v) }
        }
    }
    let mut z = 0;
    let e = polygamma::dpsifn(x, n, kode, m, &mut CSlots(ans), &mut z);
    // SAFETY: the caller's contract: `nz` and `ierr` hold one int each.
    unsafe {
        nz.write(z);
        ierr.write(e);
    }
}

/// `signrank_free()`: robigo-numerics uses stack/per-call buffers, nothing to free.
// R: nmath/signrank.c:signrank_free
#[unsafe(no_mangle)]
pub extern "C" fn signrank_free() {}

/// `wilcox_free()`: robigo-numerics uses stack/per-call buffers, nothing to free.
// R: nmath/wilcox.c:wilcox_free
#[unsafe(no_mangle)]
pub extern "C" fn wilcox_free() {}

// ---- Entries (may warn, error, or allocate) ---------------------------------

entry! {
    /// `GetRNGstate()`.
    // R: RNG.c:GetRNGstate
    [0] fn GetRNGstate() -> () => |cx, _s| {
        get_rng_state(cx)
    }

    /// `PutRNGstate()`.
    // R: RNG.c:PutRNGstate
    [0] fn PutRNGstate() -> () => |cx, _s| {
        put_rng_state(cx)
    }

    // ---- Special math functions ---------------------------------------------

    [0] fn Rf_choose(n: f64, k: f64) -> f64 => |cx, _s| {
        let r = gamma::choose(n, k);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_lchoose(n: f64, k: f64) -> f64 => |cx, _s| {
        let r = gamma::lchoose(n, k);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_beta(a: f64, b: f64) -> f64 => |cx, _s| {
        let r = gamma::beta(a, b);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_lbeta(a: f64, b: f64) -> f64 => |cx, _s| {
        let r = gamma::lbeta(a, b);
        flush_nmath(cx)?;
        Ok(r)
    }

    /// `Rtanpi(x)`: GNU R's own `tan(pi * x)` (not the C library's).
    // R: nmath/cospi.c:Rtanpi
    [0] fn Rtanpi(x: f64) -> f64 => |cx, _s| {
        let r = robigo_numerics::r_tanpi(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_gammafn(x: f64) -> f64 => |cx, _s| {
        let r = gamma::gammafn(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_lgammafn(x: f64) -> f64 => |cx, _s| {
        let r = gamma::lgammafn(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_lgammafn_sign(x: f64, sgn: *mut c_int) -> f64 => |cx, _s| {
        let r = if sgn.is_null() {
            gamma::lgammafn_sign(x, None)
        } else {
            // SAFETY: caller provides a valid pointer to `c_int`.
            gamma::lgammafn_sign(x, Some(unsafe { &mut *sgn }))
        };
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_digamma(x: f64) -> f64 => |cx, _s| {
        let r = polygamma::digamma(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_trigamma(x: f64) -> f64 => |cx, _s| {
        let r = polygamma::trigamma(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_tetragamma(x: f64) -> f64 => |cx, _s| {
        let r = polygamma::tetragamma(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_pentagamma(x: f64) -> f64 => |cx, _s| {
        let r = polygamma::pentagamma(x);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_psigamma(x: f64, deriv: f64) -> f64 => |cx, _s| {
        let r = polygamma::psigamma(x, deriv);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_bessel_i(x: f64, alpha: f64, expo: f64) -> f64 => |cx, _s| {
        let r = bessel::bessel_i(x, alpha, expo);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_bessel_j(x: f64, alpha: f64) -> f64 => |cx, _s| {
        let r = bessel::bessel_j(x, alpha);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_bessel_k(x: f64, alpha: f64, expo: f64) -> f64 => |cx, _s| {
        let r = bessel::bessel_k(x, alpha, expo);
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_bessel_y(x: f64, alpha: f64) -> f64 => |cx, _s| {
        let r = bessel::bessel_y(x, alpha);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_bessel_i_ex(x: f64, alpha: f64, expo: f64, bi: *mut f64) -> f64 => |cx, _s| {
        // SAFETY: caller supplies work array of length >= 1 + floor(|alpha|).
        let buf = unsafe { bessel_work_slice(alpha, 1e7, bi) };
        let r = bessel::bessel_i_ex(x, alpha, expo, buf);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_bessel_j_ex(x: f64, alpha: f64, bj: *mut f64) -> f64 => |cx, _s| {
        // SAFETY: caller supplies work array of length >= 1 + floor(|alpha|).
        let buf = unsafe { bessel_work_slice(alpha, 1e9, bj) };
        let r = bessel::bessel_j_ex_462(x, alpha, buf);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_bessel_k_ex(x: f64, alpha: f64, expo: f64, bk: *mut f64) -> f64 => |cx, _s| {
        // SAFETY: caller supplies work array of length >= 1 + floor(|alpha|).
        let buf = unsafe { bessel_work_slice(alpha, 1e7, bk) };
        let r = bessel::bessel_k_ex(x, alpha, expo, buf);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_bessel_y_ex(x: f64, alpha: f64, by: *mut f64) -> f64 => |cx, _s| {
        // SAFETY: caller supplies work array of length >= 1 + floor(|alpha|).
        let buf = unsafe { bessel_work_slice(alpha, 1e9, by) };
        let r = bessel::bessel_y_ex_462(x, alpha, buf);
        flush_nmath(cx)?;
        Ok(r)
    }

    // ---- Densities (d*) -----------------------------------------------------

    [1] fn Rf_dbeta(x: f64, a: f64, b: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = beta::dbeta(x, a, b, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dbinom(x: f64, n: f64, p: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = binom::dbinom(x, n, p, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dbinom_raw(x: f64, n: f64, p: f64, q: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = binom::dbinom_raw_462(x, n, p, q, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dcauchy(x: f64, location: f64, scale: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dcauchy(x, location, scale, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dchisq(x: f64, df: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = pgamma::dchisq(x, df, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dexp(x: f64, scale: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dexp(x, scale, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_df(x: f64, m: f64, n: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = fdist::df_462(x, m, n, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dgamma(x: f64, shape: f64, scale: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = pgamma::dgamma(x, shape, scale, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dgeom(x: f64, p: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dgeom(x, p, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dhyper(x: f64, r: f64, b: f64, n: f64, give_log: c_int) -> f64 => |cx, _s| {
        let res = hyper::dhyper_462(x, r, b, n, give_log != 0);
        flush_nmath(cx)?;
        Ok(res)
    }

    [1] fn Rf_dlnorm(x: f64, meanlog: f64, sdlog: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dlnorm(x, meanlog, sdlog, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dlogis(x: f64, location: f64, scale: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dlogis(x, location, scale, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnbeta(x: f64, a: f64, b: f64, ncp: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nbeta::dnbeta(x, a, b, ncp, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnbinom(x: f64, size: f64, prob: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nbinom::dnbinom(x, size, prob, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnbinom_mu(x: f64, size: f64, mu: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nbinom::dnbinom_mu_462(x, size, mu, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnchisq(x: f64, df: f64, ncp: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nchisq::dnchisq(x, df, ncp, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnf(x: f64, df1: f64, df2: f64, ncp: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nf::dnf(x, df1, df2, ncp, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnorm4(x: f64, mu: f64, sigma: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = norm::dnorm(x, mu, sigma, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dnt(x: f64, df: f64, ncp: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nt::dnt(x, df, ncp, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dpois(x: f64, lambda: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = pgamma::dpois(x, lambda, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dsignrank(x: f64, n: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = signrank::dsignrank(x, n, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dt(x: f64, n: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = tdist::dt(x, n, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dunif(x: f64, a: f64, b: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dunif(x, a, b, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dweibull(x: f64, shape: f64, scale: f64, give_log: c_int) -> f64 => |cx, _s| {
        let r = nd::dweibull(x, shape, scale, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [1] fn Rf_dwilcox(x: f64, m: f64, n: f64, give_log: c_int) -> f64 => |cx, _s| {
        // R 4.6.2: nmath/wilcox.c:dwilcox checks m, n, x > INT_MAX before narrowing.
        if !(x.is_nan() || m.is_nan() || n.is_nan()) {
            let mf = robigo_numerics::r_forceint(m);
            let nf = robigo_numerics::r_forceint(n);
            if mf > 0.0 && nf > 0.0 && !robigo_numerics::r_nonint(x) {
                let xf = robigo_numerics::r_forceint(x);
                if xf >= 0.0 && xf <= mf * nf {
                    if mf > i32::MAX as f64 {
                        return Err(cx.error(&format!("m({}) > INT_MAX", robigo_numerics::fmt_g(mf))));
                    }
                    if nf > i32::MAX as f64 {
                        return Err(cx.error(&format!("n({}) > INT_MAX", robigo_numerics::fmt_g(nf))));
                    }
                    if xf > i32::MAX as f64 {
                        return Err(cx.error(&format!("x({}) > INT_MAX", robigo_numerics::fmt_g(xf))));
                    }
                }
            }
        }
        let r = wilcox::dwilcox(x, m, n, give_log != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    // ---- Cumulative distributions (p*) --------------------------------------

    [2] fn Rf_pbeta(x: f64, pin: f64, qin: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = beta::pbeta(x, pin, qin, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pbinom(x: f64, n: f64, p: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = binom::pbinom(x, n, p, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pcauchy(x: f64, location: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::pcauchy(x, location, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pchisq(x: f64, df: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::pchisq(x, df, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pexp(x: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::pexp(x, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pf(x: f64, df1: f64, df2: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = fdist::pf(x, df1, df2, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pgamma(x: f64, alph: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::pgamma(x, alph, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pgeom(x: f64, p: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::pgeom(x, p, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_phyper(x: f64, nr_in: f64, nb_in: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = hyper::phyper_462(x, nr_in, nb_in, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_plnorm(x: f64, meanlog: f64, sdlog: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::plnorm(x, meanlog, sdlog, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_plogis(x: f64, location: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::plogis(x, location, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnbeta(x: f64, a: f64, b: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbeta::pnbeta(x, a, b, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnbinom(x: f64, size: f64, prob: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbinom::pnbinom(x, size, prob, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnbinom_mu(x: f64, size: f64, mu: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbinom::pnbinom_mu(x, size, mu, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnchisq(x: f64, df: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nchisq::pnchisq(x, df, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnf(x: f64, df1: f64, df2: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nf::pnf(x, df1, df2, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pnorm5(x: f64, mu: f64, sigma: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = norm::pnorm(x, mu, sigma, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [4] fn Rf_pnorm_both(x: f64, cum: *mut f64, ccum: *mut f64, i_tail: c_int, log_p: c_int) -> () => |cx, _s| {
        if !cum.is_null() && cum == ccum {
            let shared = std::cell::Cell::new(None);
            norm::pnorm_both_cell(x, &shared, &shared, i_tail, log_p != 0);
            if let Some(v) = shared.get() {
                // SAFETY: caller guarantees `cum` is a valid writable `f64` pointer.
                unsafe { cum.write(v) };
            }
        } else {
            let c = std::cell::Cell::new(None);
            let cc = std::cell::Cell::new(None);
            norm::pnorm_both_cell(x, &c, &cc, i_tail, log_p != 0);
            if let Some(v) = c.get()
                && !cum.is_null()
            {
                // SAFETY: caller guarantees `cum` is a valid writable `f64` pointer.
                unsafe { cum.write(v) };
            }
            if let Some(v) = cc.get()
                && !ccum.is_null()
            {
                // SAFETY: caller guarantees `ccum` is a valid writable `f64` pointer.
                unsafe { ccum.write(v) };
            }
        }
        flush_nmath(cx)
    }

    [2] fn Rf_pnt(t: f64, df: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nt::pnt(t, df, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_ppois(x: f64, lambda: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::ppois(x, lambda, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_psignrank(x: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        // R 4.6.2: nmath/signrank.c:psignrank floors `x + 1e-7`.
        let x = if x.is_finite() { (x + 1e-7).floor() } else { x };
        let r = signrank::psignrank(x, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pt(x: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = tdist::pt(x, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_ptukey(q: f64, rr: f64, cc: f64, df: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = tukey::ptukey(q, rr, cc, df, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_punif(x: f64, a: f64, b: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::punif(x, a, b, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pweibull(x: f64, shape: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::pweibull(x, shape, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_pwilcox(q: f64, m: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = wilcox::pwilcox(q, m, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    // ---- Quantile functions (q*) --------------------------------------------

    [2] fn Rf_qbeta(alpha: f64, p: f64, q: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = beta::qbeta(alpha, p, q, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qbinom(p: f64, n: f64, pr: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = binom::qbinom(p, n, pr, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qcauchy(p: f64, location: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qcauchy(p, location, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qchisq(p: f64, df: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::qchisq(p, df, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qexp(p: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qexp(p, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qf(p: f64, df1: f64, df2: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = fdist::qf(p, df1, df2, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qgamma(p: f64, alpha: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::qgamma(p, alpha, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qgeom(p: f64, prob: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qgeom(p, prob, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qhyper(p: f64, nr_in: f64, nb_in: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = hyper::qhyper(p, nr_in, nb_in, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qlnorm(p: f64, meanlog: f64, sdlog: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qlnorm(p, meanlog, sdlog, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qlogis(p: f64, location: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qlogis(p, location, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnbeta(p: f64, a: f64, b: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbeta::qnbeta(p, a, b, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnbinom(p: f64, size: f64, prob: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbinom::qnbinom(p, size, prob, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnbinom_mu(p: f64, size: f64, mu: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nbinom::qnbinom_mu(p, size, mu, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnchisq(p: f64, df: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nchisq::qnchisq(p, df, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnf(p: f64, df1: f64, df2: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nf::qnf(p, df1, df2, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnorm5(p: f64, mu: f64, sigma: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = norm::qnorm(p, mu, sigma, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qnt(p: f64, df: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nt::qnt(p, df, ncp, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qpois(p: f64, lambda: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = pgamma::qpois(p, lambda, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qsignrank(x: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = signrank::qsignrank(x, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qt(p: f64, ndf: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = tdist::qt(p, ndf, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qtukey(p: f64, rr: f64, cc: f64, df: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = tukey::qtukey(p, rr, cc, df, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qunif(p: f64, a: f64, b: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qunif(p, a, b, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qweibull(p: f64, shape: f64, scale: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = nd::qweibull(p, shape, scale, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    [2] fn Rf_qwilcox(x: f64, m: f64, n: f64, lower_tail: c_int, log_p: c_int) -> f64 => |cx, _s| {
        let r = wilcox::qwilcox(x, m, n, lower_tail != 0, log_p != 0);
        flush_nmath(cx)?;
        Ok(r)
    }

    // ---- Random variate generators (r*) -------------------------------------

    [0] fn Rf_rbeta(aa: f64, bb: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rbeta(rng, aa, bb));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rbinom(nin: f64, pp: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rbinom(rng, nin, pp));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rcauchy(location: f64, scale: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rcauchy(rng, location, scale));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rchisq(df: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rchisq(rng, df));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rexp(scale: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rexp(rng, scale));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rf(n1: f64, n2: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rf(rng, n1, n2));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rgamma(a: f64, scale: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rgamma(rng, a, scale));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rgeom(p: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rgeom(rng, p));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rhyper(nn1: f64, nn2: f64, kk: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| rhyper_462(rng, nn1, nn2, kk));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rlnorm(meanlog: f64, sdlog: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rlnorm(rng, meanlog, sdlog));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rlogis(location: f64, scale: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rlogis(rng, location, scale));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rnbinom(size: f64, prob: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rnbinom(rng, size, prob));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rnbinom_mu(size: f64, mu: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rnbinom_mu(rng, size, mu));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rnchisq(df: f64, lambda: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rnchisq(rng, df, lambda));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rnorm(mu: f64, sigma: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rnorm(rng, mu, sigma));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rpois(mu: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rpois(rng, mu));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rsignrank(n: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rsignrank(rng, n));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rt(df: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rt(rng, df));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_runif(a: f64, b: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::runif(rng, a, b));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rweibull(shape: f64, scale: f64) -> f64 => |cx, _s| {
        let r = with_rng(cx, |rng| nr::rweibull(rng, shape, scale));
        flush_nmath(cx)?;
        Ok(r)
    }

    [0] fn Rf_rwilcox(m: f64, n: f64) -> f64 => |cx, _s| {
        // R 4.6.2: nmath/wilcox.c:rwilcox: NaN -> negative -> zero -> overflow (incl. Inf)
        if !m.is_nan() && !n.is_nan() {
            let mf = robigo_numerics::r_forceint(m);
            let nf = robigo_numerics::r_forceint(n);
            if mf >= 0.0 && nf >= 0.0 {
                if mf == 0.0 || nf == 0.0 {
                    return Ok(0.0);
                }
                if mf + nf > i32::MAX as f64 {
                    return Err(cx.error(&format!("m+n({}) > INT_MAX", robigo_numerics::fmt_g(mf + nf))));
                }
            }
        }
        let r = with_rng(cx, |rng| nr::rwilcox(rng, m, n));
        flush_nmath(cx)?;
        Ok(r)
    }

    /// `Rf_rmultinom(n, prob, K, rN)` (`nmath/rmultinom.c`).
    // R: nmath/rmultinom.c:rmultinom
    [4] fn Rf_rmultinom(n: c_int, prob: *mut f64, k: c_int, rn: *mut c_int) -> () => |cx, _s| {
        let mut n = n;
        if k == i32::MIN || k < 1 {
            robigo_numerics::ml_warning(robigo_numerics::ME_DOMAIN, "rmultinom");
            return flush_nmath(cx);
        }
        if n == i32::MIN || n < 0 {
            robigo_numerics::ml_warning(robigo_numerics::ME_DOMAIN, "rmultinom");
            // SAFETY: k >= 1, so rn[0] is valid per Rmath.h contract.
            unsafe { *rn = i32::MIN };
            return flush_nmath(cx);
        }
        let k = k as usize;
        // SAFETY: caller provides `prob` and `rn` of length `k`.
        let (prob, rn) = unsafe { (std::slice::from_raw_parts(prob, k), std::slice::from_raw_parts_mut(rn, k)) };
        let mut p_tot = LDouble::from_f64(0.0);
        for j in 0..k {
            let pp = prob[j];
            if !pp.is_finite() || !(0.0..=1.0).contains(&pp) {
                robigo_numerics::ml_warning(robigo_numerics::ME_DOMAIN, "rmultinom");
                rn[j] = i32::MIN;
                return flush_nmath(cx);
            }
            p_tot += pp;
            rn[j] = 0;
        }
        if (p_tot.to_f64() - 1.0).abs() > 1e-7 {
            return Err(cx.error(&format!(
                "rbinom: probability sum should be 1, but is {}",
                robigo_numerics::fmt_g(p_tot.to_f64())
            )));
        }
        if n == 0 || (k == 1 && p_tot.to_f64() == 0.0) {
            return Ok(());
        }
        for j in 0..k - 1 {
            if prob[j] != 0.0 {
                let pp = (LDouble::from_f64(prob[j]) / p_tot).to_f64();
                rn[j] = if pp < 1.0 {
                    with_rng(cx, |rng| nr::rbinom(rng, n as f64, pp)) as i32
                } else {
                    n
                };
                n -= rn[j];
            } else {
                rn[j] = 0;
            }
            if n <= 0 {
                return flush_nmath(cx);
            }
            p_tot -= prob[j];
        }
        rn[k - 1] = n;
        flush_nmath(cx)
    }
}
