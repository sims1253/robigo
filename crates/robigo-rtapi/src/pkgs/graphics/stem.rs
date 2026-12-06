//! `C_StemLeaf` and `C_BinCount` (`stem.c`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/stem.c`.

use super::helpers::{as_integer, as_logical, as_real, mk_int_vec, sexp_type};
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Cx, RResult, Root, Sexp};

fn r_pow_di(mut x: f64, mut n: i32) -> f64 {
    if x.is_nan() {
        return x;
    }
    if n == 0 {
        return 1.0;
    }
    if n < 0 {
        n = -n;
        x = 1.0 / x;
    }
    let mut xn = 1.0;
    loop {
        if (n & 1) != 0 {
            xn *= x;
        }
        n >>= 1;
        if n == 0 {
            break;
        }
        x *= x;
    }
    xn
}

fn rprintf(cx: &mut Cx, s: &str) {
    cx.write_console_out(s.as_bytes());
}

fn stem_print(cx: &mut Cx, close: i32, dist: i32, ndigits: usize) {
    if close / 10 == 0 && dist < 0 {
        rprintf(cx, &format!("  {:>width$} | ", "-0", width = ndigits));
    } else {
        rprintf(cx, &format!("  {:>width$} | ", close / 10, width = ndigits));
    }
}

#[inline]
fn rnd(u: f64, c: f64) -> f64 {
    if u < 0.0 { u * c - 0.5 } else { u * c + 0.5 }
}

// R: stem.c:stem_leaf
fn stem_leaf(cx: &mut Cx, x: &mut [f64], scale: f64, width: i32, atom: f64) {
    let n = x.len();
    x.sort_by(|a, b| a.total_cmp(b));

    rprintf(cx, "\n");
    let mut mu: f64 = 10.0;
    let mut c: f64;
    if x[n - 1] > x[0] {
        let r = atom + (x[n - 1] - x[0]) / scale;
        c = r_pow_di(10.0, (1.0 - r.log10().floor()) as i32);
        let mm = ((r * c / 25.0) as i32).clamp(0, 2);
        let k = 3 * mm + 2 - 150 / (n as i32 + 50);
        if (k - 1) * (k - 2) * (k - 5) == 0 {
            c *= 10.0;
        }
        let x1 = x[0].abs().max(x[n - 1].abs());
        while x1 * c > i32::MAX as f64 {
            c /= 10.0;
        }
        if k * (k - 4) * (k - 8) == 0 {
            mu = 5.0;
        }
        if (k - 1) * (k - 5) * (k - 6) == 0 {
            mu = 20.0;
        }
    } else {
        let r = atom + x[0].abs() / scale;
        c = r_pow_di(10.0, (1.0 - r.log10().floor()) as i32);
    }

    let xlow = rnd(x[0], c);
    let xhigh = rnd(x[n - 1], c);
    let lo_nd = (xlow / mu).floor() * mu;
    let hi_nd = (xhigh / mu).floor() * mu;

    let ldigits = if lo_nd < 0.0 { ((-lo_nd).log10().floor() as i32) + 1 } else { 0 };
    let hdigits = if hi_nd > 0.0 { hi_nd.log10().floor() as i32 } else { 0 };
    let ndigits = ldigits.max(hdigits).max(0) as usize;

    let mut lo = (x[0] * c / mu).floor() * mu;
    if lo < 0.0 && (x[0] * c).floor() == lo {
        lo -= mu;
    }
    let mut hi = lo + mu;
    if (x[0] * c + 0.5).floor() > hi {
        lo = hi;
        hi = lo + mu;
    }

    let pdigits = 1 - (c.log10() + 0.5).floor() as i32;
    rprintf(cx, "  The decimal point is ");
    if pdigits == 0 {
        rprintf(cx, "at the |\n\n");
    } else {
        rprintf(
            cx,
            &format!("{} digit(s) to the {} of the |\n\n", pdigits.abs(), if pdigits > 0 { "right" } else { "left" }),
        );
    }

    let mut i = 0usize;
    loop {
        if lo < 0.0 {
            stem_print(cx, hi as i32, lo as i32, ndigits);
        } else {
            stem_print(cx, lo as i32, hi as i32, ndigits);
        }
        let mut j = 0i32;
        loop {
            let xi = rnd(x[i], c) as i32;
            if (hi == 0.0 && x[i] >= 0.0) || (lo < 0.0 && xi > hi as i32) || (lo >= 0.0 && xi >= hi as i32) {
                break;
            }
            j += 1;
            if j <= width - 12 {
                rprintf(cx, &format!("{}", xi.unsigned_abs() % 10));
            }
            i += 1;
            if i >= n {
                break;
            }
        }
        if j > width {
            rprintf(cx, &format!("+{}", j - width));
        }
        rprintf(cx, "\n");
        if i >= n {
            break;
        }
        hi += mu;
        lo += mu;
    }
    rprintf(cx, "\n");
}

/// `stem.c:C_StemLeaf(x, scale, swidth, atom)`.
// R: stem.c:C_StemLeaf
pub fn c_stem_leaf(cx: &mut Cx, x: Root<'_>, scale: Root<'_>, swidth: Root<'_>, atom: Root<'_>) -> RResult<Sexp> {
    if sexp_type(x.bind(cx)) != REALSXP || sexp_type(scale.bind(cx)) != REALSXP {
        return Err(cx.error("invalid input"));
    }
    let n = x.bind(cx).len().unwrap_or(0);
    if n > i32::MAX as usize {
        return Err(cx.error("long vector 'x' is not supported"));
    }
    let width = as_integer(cx, swidth.bind(cx));
    if width == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'width' argument"));
    }
    let sc = as_real(cx, scale.bind(cx));
    let sa = as_real(cx, atom.bind(cx));
    if !sc.is_finite() {
        return Err(cx.error("invalid 'scale' argument"));
    }
    if !sa.is_finite() {
        return Err(cx.error("invalid 'atom' argument"));
    }
    if n > 0 {
        let mut vals: Vec<f64> = {
            let rv = x.bind(cx).as_vector::<f64>().expect("real");
            (0..n).map(|i| rv.get(i)).collect()
        };
        stem_leaf(cx, &mut vals, sc, width, sa);
    }
    Ok(cx.nil().sexp())
}

/// `stem.c:C_BinCount(x, breaks, right, lowest)`.
// R: stem.c:C_BinCount
pub fn c_bin_count(cx: &mut Cx, x: Root<'_>, breaks: Root<'_>, right: Root<'_>, lowest: Root<'_>) -> RResult<Sexp> {
    let sr = as_logical(cx, right.bind(cx));
    let sl = as_logical(cx, lowest.bind(cx));
    if sr == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'right' argument"));
    }
    if sl == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'include.lowest' argument"));
    }
    cx.scope(|cx, s| {
        let xr = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, REALSXP, o))?;
        let br = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, breaks, REALSXP, o))?;
        let xv = xr.bind(cx).as_vector::<f64>().expect("real");
        let bv = br.bind(cx).as_vector::<f64>().expect("real");
        let n = xv.len();
        let nb = bv.len();
        if nb == 0 {
            return Err(cx.error("negative length vectors are not allowed"));
        }
        let nb1 = nb - 1;
        let mut counts = vec![0i32; nb1];
        if nb1 > 0 {
            let b_lo = bv.get(0);
            let b_hi = bv.get(nb1);
            let right_b = sr != 0;
            let inc_b = sl != 0;
            for i in 0..n {
                let xi = xv.get(i);
                if xi.is_finite() && b_lo <= xi && (xi < b_hi || (xi == b_hi && inc_b)) {
                    let mut lo = 0usize;
                    let mut hi = nb1;
                    while hi - lo >= 2 {
                        let mid = (hi + lo) / 2;
                        let bm = bv.get(mid);
                        if xi > bm || (!right_b && xi == bm) {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    if counts[lo] == i32::MAX {
                        return Err(cx.error("count for a bin exceeds INT_MAX"));
                    }
                    counts[lo] += 1;
                }
            }
        }
        mk_int_vec(cx, &counts)
    })
}
