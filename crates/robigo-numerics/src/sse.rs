//! Double operations with the NaN payload x86-64 SSE gives the compiled C.
//!
//! When an operand is NaN, an SSE operation returns it quieted; when both
//! are, the destination operand's (the left one of `addsd d, s`). Which
//! operand gcc made the destination of a commutative `+` or `*` therefore
//! shows in R as NA (payload 1954) against NaN: `NA_real_ + NaN`. An
//! invalid operation on numbers (`Inf - Inf`, `0 * Inf`) gives the "QNaN
//! indefinite", `0xfff8000000000000`. LLVM may commute `+` and `*`, and it
//! folds an invalid operation on constants to the positive default NaN, so
//! [`add`], [`sub`], [`mul`] and [`div`] take the destination explicitly
//! and set any NaN result to what the hardware gives (no `unsafe`: the
//! repair is a branch taken only for NaN results).
//!
//! Elsewhere the hardware's NaN differs: aarch64 gives the positive default
//! NaN `0x7ff8000000000000` for an invalid operation, and a signalling NaN
//! operand (R's `NA_real_`) wins over a quiet one wherever it is. A ported
//! C operation whose NaN result GNU R shows, where x86-64 can rely on the
//! hardware, goes through [`hw_div`] or [`libm2`]: the bare operation on
//! x86-64 (no cost there), the x86-64 result elsewhere.

/// SSE quiets a propagated signalling NaN (R's `NA_real_` is one) by
/// setting the quiet bit.
#[inline(always)]
pub fn quiet(x: f64) -> f64 {
    f64::from_bits(x.to_bits() | 0x0008_0000_0000_0000)
}

/// The x86-64 SSE "QNaN indefinite" an invalid operation on numbers gives.
pub const INDEFINITE: f64 = f64::from_bits(0xfff8_0000_0000_0000);

/// The NaN an SSE operation on `d` (destination) and `s` returns.
#[cold]
#[inline(never)]
fn nan_result(d: f64, s: f64) -> f64 {
    if d.is_nan() {
        quiet(d)
    } else if s.is_nan() {
        quiet(s)
    } else {
        INDEFINITE
    }
}

/// `d + s`, `d` the destination operand.
#[inline(always)]
pub fn add(d: f64, s: f64) -> f64 {
    let r = d + s;
    if r.is_nan() { nan_result(d, s) } else { r }
}

/// `d * s`, `d` the destination operand.
#[inline(always)]
pub fn mul(d: f64, s: f64) -> f64 {
    let r = d * s;
    if r.is_nan() { nan_result(d, s) } else { r }
}

/// `d - s` (not commutative: `d` is always the destination).
#[inline(always)]
pub fn sub(d: f64, s: f64) -> f64 {
    let r = d - s;
    if r.is_nan() { nan_result(d, s) } else { r }
}

/// `d / s` (not commutative: `d` is always the destination).
#[inline(always)]
pub fn div(d: f64, s: f64) -> f64 {
    let r = d / s;
    if r.is_nan() { nan_result(d, s) } else { r }
}

macro_rules! hw {
    ($(#[$doc:meta])* $name:ident, $op:tt, $exact:ident) => {
        $(#[$doc])*
        #[inline(always)]
        pub fn $name(d: f64, s: f64) -> f64 {
            #[cfg(target_arch = "x86_64")]
            {
                d $op s
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                $exact(d, s)
            }
        }
    };
}

hw!(
    /// C's `d / s` as GNU R's compiled code on x86-64 gives it: the bare
    /// division there, [`div`] elsewhere.
    hw_div, /, div
);
hw!(
    /// `d * s` as the compiled code on x86-64 gives it, `d` the
    /// destination: the bare product there, [`mul`] elsewhere.
    hw_mul, *, mul
);
hw!(
    /// `d + s` as [`hw_mul`] is.
    hw_add, +, add
);
hw!(
    /// `d - s` as [`hw_div`] is.
    hw_sub, -, sub
);

/// `r`, the result of a libm function of `x` and `y` (glibc's `pow`), with
/// the NaN glibc gives on x86-64: a NaN operand's, quieted, else the QNaN
/// indefinite of its invalid operation (glibc returns `x + y` and computes
/// `(x - x) / (x - x)` there). `r` itself on x86-64.
#[inline(always)]
pub fn libm2(r: f64, x: f64, y: f64) -> f64 {
    #[cfg(target_arch = "x86_64")]
    {
        let _ = (x, y);
        r
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        if r.is_nan() { nan_result(x, y) } else { r }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NA: f64 = f64::from_bits(0x7FF0_0000_0000_07A2);

    #[test]
    fn the_destination_payload_wins() {
        let nan = f64::NAN;
        assert_eq!(add(NA, nan).to_bits(), quiet(NA).to_bits());
        assert_eq!(add(nan, NA).to_bits(), nan.to_bits());
        assert_eq!(mul(NA, 1.0).to_bits(), quiet(NA).to_bits());
        assert_eq!(mul(1.0, NA).to_bits(), quiet(NA).to_bits());
        assert_eq!(sub(f64::INFINITY, f64::INFINITY).to_bits(), 0xfff8_0000_0000_0000);
        assert_eq!(add(1.0, 2.0), 3.0);
    }

    /// The x86-64 results on every target (aarch64's hardware gives the
    /// positive default NaN, and a signalling NaN wins there).
    #[test]
    fn hw_div_and_libm2_give_x86s_nans() {
        // (opaque operands: LLVM folds an invalid operation on constants to
        // the positive default NaN)
        use std::hint::black_box as b;
        let hw_div = |x: f64, y: f64| hw_div(b(x), b(y));
        let libm2 = |r: f64, x: f64, y: f64| libm2(b(r), b(x), b(y));
        let nan = f64::NAN;
        assert_eq!(hw_div(0.0, 0.0).to_bits(), INDEFINITE.to_bits());
        assert_eq!(hw_div(f64::INFINITY, f64::INFINITY).to_bits(), INDEFINITE.to_bits());
        assert_eq!(hw_div(nan, NA).to_bits(), nan.to_bits());
        assert_eq!(hw_div(NA, nan).to_bits(), quiet(NA).to_bits());
        assert_eq!(hw_div(6.0, 3.0), 2.0);
        let pow = |x: f64, y: f64| libm2(b(x).powf(b(y)), x, y);
        assert_eq!(pow(-8.0, 0.5).to_bits(), INDEFINITE.to_bits());
        assert_eq!(pow(nan, 0.5).to_bits(), nan.to_bits());
        assert_eq!(pow(4.0, 0.5), 2.0);
    }
}
