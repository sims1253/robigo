//! `round(x, digits)` and `signif(x, digits)`: fround.c, fprec.c.

use super::*;

/// The parts of R's fround that depend only on the digits argument.
pub struct Round {
    digits: f64,
    dig: i32,
    scale: f64,
    extra: f64,
}

impl Round {
    pub fn new(digits: f64) -> Self {
        let dig = (digits + 0.5).floor() as i32;
        let (scale, extra) =
            if digits == 0.0 || !(-(DBL_MAX_10_EXP as f64)..=(DBL_MAX_10_EXP + DBL_DIG) as f64).contains(&digits) {
                (1.0, 1.0)
            } else if dig <= DBL_MAX_10_EXP {
                (r_pow_di(10.0, dig), 1.0)
            } else {
                (r_pow_di(10.0, DBL_MAX_10_EXP), r_pow_di(10.0, dig - DBL_MAX_10_EXP))
            };
        Self { digits, dig, scale, extra }
    }

    /// R: nmath/fround.c:fround (R >= 4.0.0 algorithm)
    #[inline]
    pub fn apply(&self, x: f64) -> f64 {
        let digits = self.digits;
        if x.is_nan() || digits.is_nan() {
            return x + digits;
        }
        if !x.is_finite() || digits > (DBL_MAX_10_EXP + DBL_DIG) as f64 || x == 0.0 {
            return x;
        } else if digits < -(DBL_MAX_10_EXP as f64) {
            return 0.0;
        } else if digits == 0.0 {
            return x.round_ties_even();
        }
        let a = x.abs();
        // logb for a positive normal is the unbiased exponent.
        let exp = (a.to_bits() >> 52) as i32;
        let exponent = if exp == 0 { logb(a) } else { (exp - 1023) as f64 };
        if M_LOG10_2 * (0.5 + exponent) + self.dig as f64 > DBL_DIG as f64 {
            return x;
        }
        let (x10, xd, xu);
        if self.dig <= DBL_MAX_10_EXP {
            x10 = a * self.scale;
            xd = x10.floor() / self.scale;
            xu = x10.ceil() / self.scale;
        } else {
            x10 = (a * self.scale) * self.extra;
            xd = x10.floor() / self.scale / self.extra;
            xu = x10.ceil() / self.scale / self.extra;
        }
        let du = xu - a;
        let dd = a - xd;
        // x10 is nonnegative. Integers at and above 2^53 are even.
        let up = du < dd || (du == dd && x10 < 9007199254740992.0 && (x10 as u64) & 1 != 0);
        (if up { xu } else { xd }).copysign(x)
    }
}

pub fn fround(x: f64, digits: f64) -> f64 {
    Round::new(digits).apply(x)
}

// All integer powers through 10^22 are exactly representable. Beyond
// that use R's precise order of squarings, even for powers that fit.
#[inline]
fn positive_pow10(e: i32) -> f64 {
    const POWERS: [f64; 23] = [
        1., 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19,
        1e20, 1e21, 1e22,
    ];
    POWERS.get(e as usize).copied().unwrap_or_else(|| r_pow_di(10.0, e))
}

/// R: nmath/fprec.c:fprec
pub fn fprec(x: f64, digits: f64) -> f64 {
    signif(digits)(x)
}

/// Prepare signif's digit count once. Its scale still depends on x.
#[inline]
pub fn signif(digits: f64) -> impl Fn(f64) -> f64 {
    const MAX_DIGITS: i32 = 22;
    const MAX10E: i32 = DBL_MAX_10_EXP;

    // C's (int): INT_MIN out of range (cvttsd2si), so huge finite
    // digits and -Inf give 1. +Inf leaves the input unchanged.
    let dig = if digits == f64::INFINITY { MAX_DIGITS + 1 } else { c_int_cast(c_round(digits)).max(1) };
    move |x| {
        if x.is_nan() || digits.is_nan() {
            return x + digits;
        }
        if !x.is_finite() || x == 0.0 || dig > MAX_DIGITS {
            return x;
        }
        let mut x = x;
        let mut sgn = 1.0;
        if x < 0.0 {
            sgn = -sgn;
            x = -x;
        }
        let l10 = x.log10();
        let mut e10 = dig - 1 - c_int_cast(l10.floor());
        if l10.abs() < (MAX10E - 2) as f64 {
            let mut p10 = 1.0;
            if e10 > MAX10E {
                p10 = r_pow_di(10.0, e10 - MAX10E);
                e10 = MAX10E;
            }
            if e10 > 0 {
                let pow10 = positive_pow10(e10);
                sgn * (((x * pow10) * p10).round_ties_even() / pow10) / p10
            } else {
                let pow10 = positive_pow10(-e10);
                sgn * ((x / pow10).round_ties_even() * pow10)
            }
        } else {
            // log10(DBL_MAX), not max10e: e.g. signif(1.09e308, 2)
            let do_round = f64::MAX.log10() - l10 >= r_pow_di(10.0, -dig);
            let e2 = dig + (if e10 > 0 { 1 } else { -1 }) * MAX_DIGITS;
            let p10 = r_pow_di(10.0, e2);
            x *= p10;
            let pp10 = r_pow_di(10.0, e10 - e2);
            x *= pp10;
            if do_round {
                x += 0.5;
            }
            x = x.floor() / p10;
            sgn * x / pp10
        }
    }
}

/// Truncation toward zero (Rmath's `Rf_ftrunc`; C code calls it).
// R: ftrunc.c:ftrunc
pub fn ftrunc(x: f64) -> f64 {
    x.trunc()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_digits_preserve_zero_and_extreme_scales() {
        for d in [-300., -5., 0., 2., 15., 300., 308., 309., 323., f64::NEG_INFINITY, f64::INFINITY] {
            for x in [-0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY] {
                assert_eq!(Round::new(d).apply(x).to_bits(), x.to_bits());
                assert_eq!(fprec(x, d).to_bits(), x.to_bits());
            }
        }
        for d in [-0.0, 0.0] {
            let round = Round::new(d);
            for x in [-2.5, -1.5, -0.5, 0.5, 1.5, 2.5, f64::from_bits(1), -f64::from_bits(1)] {
                assert_eq!(round.apply(x).to_bits(), nearbyint(x).to_bits());
            }
        }
        for e in 0..=DBL_MAX_10_EXP {
            assert_eq!(positive_pow10(e).to_bits(), r_pow_di(10., e).to_bits());
        }
    }

    #[test]
    fn rounding() {
        assert_eq!(fround(0.15, 1.0), 0.1);
        assert_eq!(fround(2.5, 0.0), 2.0);
        assert_eq!(fround(-2.5, 0.0), -2.0);
        assert_eq!(fround(0.125, 2.0), 0.12);
        assert_eq!(fround(2.675, 2.0), 2.67);
        assert_eq!(fround(1234.5678, -2.0), 1200.0);
        assert_eq!(fprec(123456.0, 2.0), 120000.0);
        assert_eq!(fprec(0.000123456, 3.0), 0.000123);
        assert_eq!(fprec(-1.5e300, 1.0), -1.0000000000000006e+300);
    }
}
