//! complex.c's arithmetic, bit for bit with the C library GNU R runs on:
//! libgcc's `__muldc3`/`__divdc3` for C99's `*` and `/` on `double
//! complex`, glibc's `clog`/`cexp` for `cpow`, and R's own `mycpow`/
//! `R_cpow_n` for `^`. Every operation goes through [`super::nan`], so NaN
//! payloads (NA against NaN) are those of the compiled C; the operand
//! orders below are gcc 14's, measured by the old runtime's oracle tests
//! (`crates/robigo-runtime/src/builtins/complex.rs`, which this ports to
//! safe code) and re-checked on 4.6.2 by this crate's tests.

use super::arith::{ArithOp, r_pow};
use super::nan::{INDEFINITE, add, div, hw_sub, mul, sub};
use super::zip2;
use robigo_rtcore::Rcomplex;

// libgcc2.c's constants for the double complex routines.
const RBIG: f64 = f64::MAX / 2.0;
const RMIN: f64 = f64::MIN_POSITIVE;
const RMIN2: f64 = f64::EPSILON;
const RMINSCAL: f64 = 1.0 / f64::EPSILON;
const RMAX2: f64 = RBIG * RMIN2;

#[inline(always)]
fn c(r: f64, i: f64) -> Rcomplex {
    Rcomplex { r, i }
}

/// complex_binary's `x1 + x2`: gcc commuted the compiled adds, so the
/// second operand's NaN payload wins (`(0/0+1i) + (1+NA)` is NA).
// R: complex.c:complex_binary
#[inline(always)]
pub fn cadd(a: Rcomplex, b: Rcomplex) -> Rcomplex {
    c(add(b.r, a.r), add(b.i, a.i))
}

/// complex_binary's `x1 - x2`.
// R: complex.c:complex_binary
#[inline(always)]
pub fn csub(a: Rcomplex, b: Rcomplex) -> Rcomplex {
    c(sub(a.r, b.r), sub(a.i, b.i))
}

/// complex_binary's `x1 * x2`, which gcc compiles to `__muldc3(x2, x1)`.
// R: complex.c:complex_binary
#[inline(always)]
pub fn ctimes(a: Rcomplex, b: Rcomplex) -> Rcomplex {
    cmul(b, a)
}

/// libgcc's `__muldc3(a, b)`: C99's `a * b`.
// R: libgcc2.c:__muldc3
pub fn cmul(x: Rcomplex, y: Rcomplex) -> Rcomplex {
    let (a, b, cc, d) = (x.r, x.i, y.r, y.i);
    let ac = mul(a, cc);
    let bd = mul(b, d);
    let ad = mul(a, d);
    // gcc 14's compiled __muldc3 computes `c * b` (the destination of its
    // mulsd holds c): with two NaN operands c's payload wins.
    let bc = mul(cc, b);
    let x = sub(ac, bd);
    let y = add(ad, bc);
    let inf = |v: f64| v.is_infinite();
    if x.is_nan() && y.is_nan() && (inf(a) | inf(b) | inf(cc) | inf(d) | inf(ac) | inf(bd) | inf(ad) | inf(bc)) {
        return cmul_recover([a, b, cc, d], [ac, bd, ad, bc], x, y);
    }
    c(x, y)
}

/// `__muldc3`'s recovery of infinities that computed as NaN + iNaN.
#[cold]
#[inline(never)]
fn cmul_recover(
    [mut a, mut b, mut cc, mut d]: [f64; 4],
    [ac, bd, ad, bc]: [f64; 4],
    mut x: f64,
    mut y: f64,
) -> Rcomplex {
    let mut recalc = false;
    let boxed = |v: f64| f64::copysign(if v.is_infinite() { 1.0 } else { 0.0 }, v);
    let zero_nan = |v: f64| if v.is_nan() { f64::copysign(0.0, v) } else { v };
    if a.is_infinite() || b.is_infinite() {
        a = boxed(a);
        b = boxed(b);
        cc = zero_nan(cc);
        d = zero_nan(d);
        recalc = true;
    }
    if cc.is_infinite() || d.is_infinite() {
        cc = boxed(cc);
        d = boxed(d);
        a = zero_nan(a);
        b = zero_nan(b);
        recalc = true;
    }
    if !recalc && (ac.is_infinite() || bd.is_infinite() || ad.is_infinite() || bc.is_infinite()) {
        a = zero_nan(a);
        b = zero_nan(b);
        cc = zero_nan(cc);
        d = zero_nan(d);
        recalc = true;
    }
    if recalc {
        x = mul(f64::INFINITY, sub(mul(a, cc), mul(b, d)));
        y = mul(f64::INFINITY, add(mul(a, d), mul(b, cc)));
    }
    c(x, y)
}

const INDEF_BITS: u64 = INDEFINITE.to_bits();

#[inline(always)]
pub fn other_nan(v: f64) -> bool {
    v.is_nan() & (v.to_bits() != INDEF_BITS)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cmul_sq_recover_rare(
    a: f64,
    b: f64,
    aa: f64,
    bb: f64,
    ab: f64,
    re: f64,
    im: f64,
    a_inf: bool,
    b_inf: bool,
) -> Rcomplex {
    if a_inf | b_inf {
        return match (a_inf, b_inf) {
            (true, false) => c(f64::INFINITY, INDEFINITE),
            (false, true) => c(f64::NEG_INFINITY, INDEFINITE),
            (true, true) => c(INDEFINITE, f64::copysign(f64::INFINITY, a * b)),
            (false, false) => unreachable!(),
        };
    }
    if aa.is_infinite() | bb.is_infinite() | ab.is_infinite() {
        let a0 = if a.is_nan() { f64::copysign(0.0, a) } else { a };
        let b0 = if b.is_nan() { f64::copysign(0.0, b) } else { b };
        let u = a0 * a0 - b0 * b0;
        let v = a0 * b0 + a0 * b0;
        return c(
            if u == 0.0 { INDEFINITE } else { f64::INFINITY * u },
            if v == 0.0 { INDEFINITE } else { f64::INFINITY * v },
        );
    }
    c(re, im)
}

/// Fast `z * z` (same-operand squaring) with inline infinity recovery.
/// Exact on x86-64 whenever `!(z.r.is_nan() && z.i.is_nan())`.
#[inline(always)]
pub fn cmul_sq_fast(z: Rcomplex) -> Rcomplex {
    let (a, b) = (z.r, z.i);
    let aa = a * a;
    let bb = b * b;
    let ab = a * b;
    let re = aa - bb;
    let im = ab + ab;
    if !(re.is_nan() & im.is_nan()) {
        return c(re, im);
    }
    let a_inf = a.abs() == f64::INFINITY;
    let b_inf = b.abs() == f64::INFINITY;
    if a_inf & !b_inf {
        return c(f64::INFINITY, INDEFINITE);
    }
    cmul_sq_recover_rare(a, b, aa, bb, ab, re, im, a_inf, b_inf)
}

/// Fast `x * y` with inline infinity recovery. Exact on x86-64 whenever no
/// operand component is a NaN other than [`INDEFINITE`].
#[inline(always)]
pub fn cmul_fast(x: Rcomplex, y: Rcomplex) -> Rcomplex {
    let (a, b, cc, d) = (x.r, x.i, y.r, y.i);
    let ac = a * cc;
    let bd = b * d;
    let ad = a * d;
    let bc = cc * b;
    let re = ac - bd;
    let im = ad + bc;
    if re.is_nan() && im.is_nan() {
        let a_inf = a.is_infinite() | b.is_infinite();
        let c_inf = cc.is_infinite() | d.is_infinite();
        if a_inf | c_inf | ac.is_infinite() | bd.is_infinite() | ad.is_infinite() | bc.is_infinite() {
            let (mut a, mut b, mut cc, mut d) = (a, b, cc, d);
            let boxed = |v: f64| f64::copysign(if v.is_infinite() { 1.0 } else { 0.0 }, v);
            let zero_nan = |v: f64| if v.is_nan() { f64::copysign(0.0, v) } else { v };
            if a_inf {
                a = boxed(a);
                b = boxed(b);
                cc = zero_nan(cc);
                d = zero_nan(d);
            }
            if c_inf {
                cc = boxed(cc);
                d = boxed(d);
                a = zero_nan(a);
                b = zero_nan(b);
            }
            if !a_inf && !c_inf {
                a = zero_nan(a);
                b = zero_nan(b);
                cc = zero_nan(cc);
                d = zero_nan(d);
            }
            let u = a * cc - b * d;
            let v = a * d + b * cc;
            return c(
                if u == 0.0 { INDEFINITE } else { f64::INFINITY * u },
                if v == 0.0 { INDEFINITE } else { f64::INFINITY * v },
            );
        }
    }
    c(re, im)
}

#[cold]
#[inline(never)]
pub fn repair_cplx_eq(op: ArithOp, xs: &[Rcomplex], ys: &[Rcomplex], out: &mut [Rcomplex]) {
    match op {
        ArithOp::Plus => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                if o.r.is_nan() || o.i.is_nan() {
                    *o = cadd(a, b);
                }
            }
        }
        ArithOp::Minus => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                if o.r.is_nan() || o.i.is_nan() {
                    *o = csub(a, b);
                }
            }
        }
        ArithOp::Times => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                if o.r.is_nan() || o.i.is_nan() {
                    *o = ctimes(a, b);
                }
            }
        }
        _ => unreachable!(),
    }
}

#[cold]
#[inline(never)]
fn repair_cplx_inplace_eq(op: ArithOp, orig: &[Rcomplex], other: &[Rcomplex], dst: &mut [Rcomplex], dst_is_x: bool) {
    match (op, dst_is_x) {
        (ArithOp::Plus, true) => {
            for ((d, &a), &b) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = cadd(a, b);
                }
            }
        }
        (ArithOp::Plus, false) => {
            for ((d, &b), &a) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = cadd(a, b);
                }
            }
        }
        (ArithOp::Minus, true) => {
            for ((d, &a), &b) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = csub(a, b);
                }
            }
        }
        (ArithOp::Minus, false) => {
            for ((d, &b), &a) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = csub(a, b);
                }
            }
        }
        (ArithOp::Times, true) => {
            for ((d, &a), &b) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = ctimes(a, b);
                }
            }
        }
        (ArithOp::Times, false) => {
            for ((d, &b), &a) in dst.iter_mut().zip(orig).zip(other) {
                if d.r.is_nan() || d.i.is_nan() {
                    *d = ctimes(a, b);
                }
            }
        }
        _ => unreachable!(),
    }
}

/// Fallback complex binary kernel for recycling, `/`, and `^`.
pub fn complex_binary(op: ArithOp, xs: &[Rcomplex], ys: &[Rcomplex], out: &mut [Rcomplex]) {
    if out.is_empty() {
        return;
    }
    match op {
        ArithOp::Plus => zip2(xs, ys, out, cadd),
        ArithOp::Minus => zip2(xs, ys, out, csub),
        ArithOp::Times => zip2(xs, ys, out, ctimes),
        ArithOp::Div => zip2(xs, ys, out, cdiv),
        ArithOp::Pow => zip2(xs, ys, out, cpow),
        ArithOp::Mod | ArithOp::IDiv => unreachable!(),
    }
}

/// In-place `complex_binary` for `+ - *` when `dst` is a reusable `CPLXSXP`
/// of length `n` and `other` is a distinct `CPLXSXP` of length `n` or `1`.
pub fn complex_binary_inplace(op: ArithOp, dst: &mut [Rcomplex], other: &[Rcomplex], dst_is_x: bool) {
    let n = dst.len();
    if n == 0 {
        return;
    }
    if other.len() == 1 {
        let s = other[0];
        match (op, dst_is_x) {
            (ArithOp::Plus, true) => {
                for d in dst.iter_mut() {
                    *d = cadd(*d, s);
                }
            }
            (ArithOp::Plus, false) => {
                for d in dst.iter_mut() {
                    *d = cadd(s, *d);
                }
            }
            (ArithOp::Minus, true) => {
                for d in dst.iter_mut() {
                    *d = csub(*d, s);
                }
            }
            (ArithOp::Minus, false) => {
                for d in dst.iter_mut() {
                    *d = csub(s, *d);
                }
            }
            (ArithOp::Times, true) => {
                for d in dst.iter_mut() {
                    *d = ctimes(*d, s);
                }
            }
            (ArithOp::Times, false) => {
                for d in dst.iter_mut() {
                    *d = ctimes(s, *d);
                }
            }
            _ => unreachable!(),
        }
        return;
    }
    debug_assert_eq!(dst.len(), other.len());
    match (op, dst_is_x) {
        #[cfg(target_arch = "x86_64")]
        (ArithOp::Plus, _) => {
            // If `other` contains no NaN, at most one operand per lane can be NaN,
            // so x86-64 addpd/addsd preserves exact NaN payloads in a single pass.
            let mut other_has_nan = false;
            for &o in other {
                other_has_nan |= o.r.is_nan() | o.i.is_nan();
            }
            if !other_has_nan {
                for (d, &o) in dst.iter_mut().zip(other) {
                    d.r += o.r;
                    d.i += o.i;
                }
                return;
            }
        }
        #[cfg(target_arch = "x86_64")]
        (ArithOp::Minus, true) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = c(d.r - o.r, d.i - o.i);
            }
            return;
        }
        #[cfg(target_arch = "x86_64")]
        (ArithOp::Minus, false) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = c(o.r - d.r, o.i - d.i);
            }
            return;
        }
        _ => {}
    }
    const CHUNK: usize = 64;
    let mut orig = [c(0.0, 0.0); CHUNK];
    for (dc, oc) in dst.chunks_mut(CHUNK).zip(other.chunks(CHUNK)) {
        let len = dc.len();
        let mut need_repair = false;
        match op {
            ArithOp::Plus => {
                #[cfg(target_arch = "x86_64")]
                {
                    let mut chunk_both_nan = false;
                    for (&d, &o) in dc.iter().zip(oc) {
                        chunk_both_nan |= (d.r.is_nan() & o.r.is_nan()) | (d.i.is_nan() & o.i.is_nan());
                    }
                    if chunk_both_nan {
                        orig[..len].copy_from_slice(dc);
                        need_repair = true;
                    }
                    for (d, &o) in dc.iter_mut().zip(oc) {
                        *d = c(o.r + d.r, o.i + d.i);
                    }
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    orig[..len].copy_from_slice(dc);
                    for (d, &o) in dc.iter_mut().zip(oc) {
                        let r = o.r + d.r;
                        let i = o.i + d.i;
                        *d = c(r, i);
                        need_repair |= r.is_nan() | i.is_nan();
                    }
                }
            }
            ArithOp::Minus => {
                orig[..len].copy_from_slice(dc);
                if dst_is_x {
                    for (d, &o) in dc.iter_mut().zip(oc) {
                        let r = d.r - o.r;
                        let i = d.i - o.i;
                        *d = c(r, i);
                        need_repair |= r.is_nan() | i.is_nan();
                    }
                } else {
                    for (d, &o) in dc.iter_mut().zip(oc) {
                        let r = o.r - d.r;
                        let i = o.i - d.i;
                        *d = c(r, i);
                        need_repair |= r.is_nan() | i.is_nan();
                    }
                }
            }
            ArithOp::Times => {
                orig[..len].copy_from_slice(dc);
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let (a, b) = if dst_is_x { (*d, o) } else { (o, *d) };
                    let r = cmul_fast(b, a);
                    *d = r;
                    #[cfg(target_arch = "x86_64")]
                    {
                        need_repair |= other_nan(a.r) | other_nan(a.i) | other_nan(b.r) | other_nan(b.i);
                    }
                    #[cfg(not(target_arch = "x86_64"))]
                    {
                        need_repair |= r.r.is_nan() | r.i.is_nan();
                    }
                }
            }
            _ => unreachable!(),
        }
        if need_repair {
            repair_cplx_inplace_eq(op, &orig[..len], oc, dc, dst_is_x);
        }
    }
}

/// libgcc's `__divdc3(a, b)`: C99's `a / b` (gcc 12+'s scaled Smith
/// algorithm).
// R: libgcc2.c:__divdc3
pub fn cdiv(x: Rcomplex, y: Rcomplex) -> Rcomplex {
    let (mut a, mut b, mut cc, mut d) = (x.r, x.i, y.r, y.i);
    let (mut re, mut im);
    if cc.abs() < d.abs() {
        // Prevent underflow when the denominator is near the largest value.
        if d.abs() >= RBIG {
            a = div(a, 2.0);
            b = div(b, 2.0);
            cc = div(cc, 2.0);
            d = div(d, 2.0);
        }
        // Avoid overflow and underflow when c and d are small.
        if d.abs() < RMIN2
            || (a.abs() < RMIN && b.abs() < RMAX2 && d.abs() < RMAX2)
            || (b.abs() < RMIN && a.abs() < RMAX2 && d.abs() < RMAX2)
        {
            a = mul(a, RMINSCAL);
            b = mul(b, RMINSCAL);
            cc = mul(cc, RMINSCAL);
            d = mul(d, RMINSCAL);
        }
        let ratio = div(cc, d);
        let denom = add(mul(cc, ratio), d);
        if ratio.abs() > RMIN {
            re = div(add(mul(a, ratio), b), denom);
            im = div(sub(mul(b, ratio), a), denom);
        } else {
            // gcc 14 emits `(a/d) * c`, not the source's `c * (a/d)`.
            re = div(add(mul(div(a, d), cc), b), denom);
            im = div(sub(mul(div(b, d), cc), a), denom);
        }
    } else {
        if cc.abs() >= RBIG {
            a = div(a, 2.0);
            b = div(b, 2.0);
            cc = div(cc, 2.0);
            d = div(d, 2.0);
        }
        if cc.abs() < RMIN2
            || (a.abs() < RMIN && b.abs() < RMAX2 && cc.abs() < RMAX2)
            || (b.abs() < RMIN && a.abs() < RMAX2 && cc.abs() < RMAX2)
        {
            a = mul(a, RMINSCAL);
            b = mul(b, RMINSCAL);
            cc = mul(cc, RMINSCAL);
            d = mul(d, RMINSCAL);
        }
        let ratio = div(d, cc);
        let denom = add(mul(d, ratio), cc);
        if ratio.abs() > RMIN {
            re = div(add(mul(b, ratio), a), denom);
            im = div(sub(b, mul(a, ratio)), denom);
        } else {
            // gcc 14 emits `(b/c) * d` with the product as destination.
            re = div(add(mul(div(b, cc), d), a), denom);
            im = div(sub(b, mul(div(a, cc), d)), denom);
        }
    }
    // Recover infinities and zeros that computed as NaN + iNaN: nonzero
    // over zero, infinite over finite, finite over infinite.
    if re.is_nan() && im.is_nan() {
        if cc == 0.0 && d == 0.0 && (!a.is_nan() || !b.is_nan()) {
            re = mul(f64::copysign(f64::INFINITY, cc), a);
            im = mul(f64::copysign(f64::INFINITY, cc), b);
        } else if (a.is_infinite() || b.is_infinite()) && cc.is_finite() && d.is_finite() {
            let a2 = f64::copysign(if a.is_infinite() { 1.0 } else { 0.0 }, a);
            let b2 = f64::copysign(if b.is_infinite() { 1.0 } else { 0.0 }, b);
            re = mul(f64::INFINITY, add(mul(a2, cc), mul(b2, d)));
            im = mul(f64::INFINITY, sub(mul(b2, cc), mul(a2, d)));
        } else if (cc.is_infinite() || d.is_infinite()) && a.is_finite() && b.is_finite() {
            let c2 = f64::copysign(if cc.is_infinite() { 1.0 } else { 0.0 }, cc);
            let d2 = f64::copysign(if d.is_infinite() { 1.0 } else { 0.0 }, d);
            re = mul(0.0, add(mul(a, c2), mul(b, d2)));
            im = mul(0.0, sub(mul(b, c2), mul(a, d2)));
        }
    }
    c(re, im)
}

/// `R_cpow_n(X, k)`: `X^k` for an integer `k` by binary powering.
// R: complex.c:R_cpow_n
fn r_cpow_n(mut x: Rcomplex, mut k: i32) -> Rcomplex {
    if k == 0 {
        return c(1.0, 0.0);
    } else if k == 1 {
        return x;
    } else if k < 0 {
        return cdiv(c(1.0, 0.0), r_cpow_n(x, -k));
    }
    let mut z = c(1.0, 0.0);
    while k > 0 {
        if k & 1 != 0 {
            z = cmul(z, x);
        }
        if k == 1 {
            break;
        }
        k >>= 1;
        x = cmul(x, x);
    }
    z
}

/// C's `(int)` of a double on x86-64 (`cvttsd2si`): out of range and NaN
/// give `INT_MIN`.
fn c_int(x: f64) -> i32 {
    if (-2147483648.0..2147483648.0).contains(&x) { x as i32 } else { i32::MIN }
}

/// `mycpow(X, Y)`: complex.c's `^`.
// R: complex.c:mycpow
pub fn cpow(x: Rcomplex, y: Rcomplex) -> Rcomplex {
    let (yr, yi) = (y.r, y.i);
    if x.r == 0.0 && x.i == 0.0 {
        if yi == 0.0 { c(r_pow(0.0, yr), 0.0) } else { c(f64::NAN, f64::NAN) }
    } else {
        let k = c_int(yr);
        if yi == 0.0 && yr == k as f64 && k.unsigned_abs() <= 65536 {
            r_cpow_n(x, k)
        } else {
            // glibc: cpow(x, y) = cexp(y * clog(x))
            cexp(cmul(y, clog(x)))
        }
    }
}

/// `x^2 + y^2 - 1` without large cancellation: glibc's `__x2y2m1`, built
/// for x86-64 without `__FP_FAST_FMA` (Dekker multiplication).
// R: glibc dbl-64/x2y2m1.c:__x2y2m1
fn x2y2m1(x: f64, y: f64) -> f64 {
    fn mul_split(x: f64, y: f64) -> (f64, f64) {
        let hi = x * y;
        const C: f64 = ((1u64 << (f64::MANTISSA_DIGITS as u64).div_ceil(2)) + 1) as f64;
        let mut x1 = x * C;
        let mut y1 = y * C;
        x1 = (x - x1) + x1;
        y1 = (y - y1) + y1;
        let x2 = x - x1;
        let y2 = y - y1;
        let lo = (((x1 * y1 - hi) + x1 * y2) + x2 * y1) + x2 * y2;
        (hi, lo)
    }
    let (hi1, lo1) = mul_split(x, x);
    let (hi2, lo2) = mul_split(y, y);
    let mut vals = [lo1, hi1, lo2, hi2, -1.0];
    let cmp = |p: &f64, q: &f64| p.abs().partial_cmp(&q.abs()).unwrap_or(std::cmp::Ordering::Equal);
    vals.sort_by(cmp);
    for i in 0..=3usize {
        let hi = vals[i + 1] + vals[i];
        let lo = (vals[i + 1] - hi) + vals[i];
        vals[i] = lo;
        vals[i + 1] = hi;
        vals[i..].sort_by(cmp);
    }
    vals[4] + vals[3] + vals[2] + vals[1] + vals[0]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FpClass {
    Nan,
    Infinite,
    Zero,
    Subnormal,
    Normal,
}

/// glibc's `fpclassify`.
fn classify(x: f64) -> FpClass {
    if x.is_nan() {
        FpClass::Nan
    } else if x.is_infinite() {
        FpClass::Infinite
    } else if x == 0.0 {
        FpClass::Zero
    } else if x.abs() < f64::MIN_POSITIVE {
        FpClass::Subnormal
    } else {
        FpClass::Normal
    }
}

/// glibc's `clog`.
// R: glibc math/s_clog_template.c:__clog
pub fn clog(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    if rcls == FpClass::Zero && icls == FpClass::Zero {
        let im = f64::copysign(if x.r.is_sign_negative() { std::f64::consts::PI } else { 0.0 }, x.i);
        return c(-1.0 / x.r.abs(), im);
    }
    if rcls == FpClass::Nan || icls == FpClass::Nan {
        let re = if rcls == FpClass::Infinite || icls == FpClass::Infinite { f64::INFINITY } else { f64::NAN };
        return c(re, f64::NAN);
    }
    let mut absx = x.r.abs();
    let mut absy = x.i.abs();
    let mut scale = 0i32;
    if absx < absy {
        std::mem::swap(&mut absx, &mut absy);
    }
    if absx > f64::MAX / 2.0 {
        scale = -1;
        absx = robigo_numerics::ldexp(absx, scale);
        absy = if absy >= f64::MIN_POSITIVE * 2.0 { robigo_numerics::ldexp(absy, scale) } else { 0.0 };
    } else if absx < f64::MIN_POSITIVE && absy < f64::MIN_POSITIVE {
        scale = f64::MANTISSA_DIGITS as i32;
        absx = robigo_numerics::ldexp(absx, scale);
        absy = robigo_numerics::ldexp(absy, scale);
    }
    let re = if absx == 1.0 && scale == 0 {
        (absy * absy).ln_1p() / 2.0
    } else if absx > 1.0 && absx < 2.0 && absy < 1.0 && scale == 0 {
        let mut d2m1 = (absx - 1.0) * (absx + 1.0);
        if absy >= f64::EPSILON {
            d2m1 += absy * absy;
        }
        d2m1.ln_1p() / 2.0
    } else if (0.5..1.0).contains(&absx) && absy < f64::EPSILON / 2.0 && scale == 0 {
        ((absx - 1.0) * (absx + 1.0)).ln_1p() / 2.0
    } else if (0.5..1.0).contains(&absx) && scale == 0 && absx * absx + absy * absy >= 0.5 {
        x2y2m1(absx, absy).ln_1p() / 2.0
    } else {
        absx.hypot(absy).ln() - scale as f64 * std::f64::consts::LN_2
    };
    c(re, x.i.atan2(x.r))
}

/// glibc's `cexp`.
// R: glibc math/s_cexp_template.c:__cexp
pub fn cexp(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let finite = |k: FpClass| k != FpClass::Nan && k != FpClass::Infinite;
    let sincos = |im: f64| if im.abs() > f64::MIN_POSITIVE { (im.sin(), im.cos()) } else { (im, 1.0) };
    if finite(rcls) {
        if !finite(icls) {
            return c(f64::NAN, f64::NAN);
        }
        let t = ((f64::MAX_EXP - 1) as f64 * std::f64::consts::LN_2) as i32;
        let mut re = x.r;
        let (mut sinix, mut cosix) = sincos(x.i);
        if re > t as f64 {
            let exp_t = (t as f64).exp();
            re -= t as f64;
            sinix *= exp_t;
            cosix *= exp_t;
            if re > t as f64 {
                re -= t as f64;
                sinix *= exp_t;
                cosix *= exp_t;
            }
        }
        if re > t as f64 {
            // overflow: the original real part exceeded 3t
            c(f64::MAX * cosix, f64::MAX * sinix)
        } else {
            let e = re.exp();
            c(e * cosix, e * sinix)
        }
    } else if rcls == FpClass::Infinite {
        if finite(icls) {
            let value = if x.r.is_sign_negative() { 0.0 } else { f64::INFINITY };
            if icls == FpClass::Zero {
                c(value, x.i)
            } else {
                let (sinix, cosix) = sincos(x.i);
                c(f64::copysign(value, cosix), f64::copysign(value, sinix))
            }
        } else if !x.r.is_sign_negative() {
            c(f64::INFINITY, hw_sub(x.i, x.i))
        } else {
            c(0.0, f64::copysign(0.0, x.i))
        }
    } else {
        // the real part is NaN: NaN + iNaN unless the imaginary part is 0
        c(f64::NAN, if icls == FpClass::Zero { x.i } else { f64::NAN })
    }
}

const T_709: i32 = ((f64::MAX_EXP - 1) as f64 * std::f64::consts::LN_2) as i32;
const T_354: i32 = ((f64::MAX_EXP - 1) as f64 * std::f64::consts::LN_2 / 2.0) as i32;

/// glibc's `csqrt`.
// R: glibc math/s_csqrt_template.c:__csqrt
pub fn csqrt(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let mut res = c(0.0, 0.0);
    if rcls == FpClass::Nan || rcls == FpClass::Infinite || icls == FpClass::Nan || icls == FpClass::Infinite {
        if icls == FpClass::Infinite {
            res.r = f64::INFINITY;
            res.i = x.i;
        } else if rcls == FpClass::Infinite {
            if x.r < 0.0 {
                res.r = if icls == FpClass::Nan { f64::NAN } else { 0.0 };
                res.i = f64::copysign(f64::INFINITY, x.i);
            } else {
                res.r = x.r;
                res.i = if icls == FpClass::Nan { f64::NAN } else { f64::copysign(0.0, x.i) };
            }
        } else {
            res.r = f64::NAN;
            res.i = f64::NAN;
        }
    } else if icls == FpClass::Zero {
        if x.r < 0.0 {
            res.r = 0.0;
            res.i = f64::copysign((-x.r).sqrt(), x.i);
        } else {
            res.r = x.r.sqrt().abs();
            res.i = f64::copysign(0.0, x.i);
        }
    } else if rcls == FpClass::Zero {
        let r = if x.i.abs() >= 2.0 * f64::MIN_POSITIVE {
            (0.5 * x.i.abs()).sqrt()
        } else {
            0.5 * (2.0 * x.i.abs()).sqrt()
        };
        res.r = r;
        res.i = f64::copysign(r, x.i);
    } else {
        let mut xre = x.r;
        let mut xim = x.i;
        let mut scale = 0i32;
        if xre.abs() > f64::MAX / 4.0 {
            scale = 1;
            xre = robigo_numerics::ldexp(xre, -2 * scale);
            xim = robigo_numerics::ldexp(xim, -2 * scale);
        } else if xim.abs() > f64::MAX / 4.0 {
            scale = 1;
            if xre.abs() >= 4.0 * f64::MIN_POSITIVE {
                xre = robigo_numerics::ldexp(xre, -2 * scale);
            } else {
                xre = 0.0;
            }
            xim = robigo_numerics::ldexp(xim, -2 * scale);
        } else if xre.abs() < 2.0 * f64::MIN_POSITIVE && xim.abs() < 2.0 * f64::MIN_POSITIVE {
            scale = -((f64::MANTISSA_DIGITS as i32 + 1) / 2);
            xre = robigo_numerics::ldexp(xre, -2 * scale);
            xim = robigo_numerics::ldexp(xim, -2 * scale);
        }
        let d = xre.hypot(xim);
        let (mut r, mut s);
        if xre > 0.0 {
            r = (0.5 * (d + xre)).sqrt();
            if scale == 1 && xim.abs() < 1.0 {
                s = xim / r;
                r = robigo_numerics::ldexp(r, scale);
                scale = 0;
            } else {
                s = 0.5 * (xim / r);
            }
        } else {
            s = (0.5 * (d - xre)).sqrt();
            if scale == 1 && xim.abs() < 1.0 {
                r = (xim / s).abs();
                s = robigo_numerics::ldexp(s, scale);
                scale = 0;
            } else {
                r = (0.5 * (xim / s)).abs();
            }
        }
        if scale != 0 {
            r = robigo_numerics::ldexp(r, scale);
            s = robigo_numerics::ldexp(s, scale);
        }
        res.r = r;
        res.i = f64::copysign(s, x.i);
    }
    res
}

/// glibc's `ccosh`.
// R: glibc math/s_ccosh_template.c:__ccosh
pub fn ccosh(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let mut retval = c(0.0, 0.0);
    if rcls != FpClass::Nan && rcls != FpClass::Infinite {
        if icls != FpClass::Nan && icls != FpClass::Infinite {
            let t = T_709;
            let (mut sinix, mut cosix) =
                if x.i.abs() > f64::MIN_POSITIVE { (x.i.sin(), x.i.cos()) } else { (x.i, 1.0) };
            if x.r.abs() > t as f64 {
                let exp_t = (t as f64).exp();
                let mut rx = x.r.abs();
                if x.r.is_sign_negative() {
                    sinix = -sinix;
                }
                rx -= t as f64;
                sinix *= exp_t / 2.0;
                cosix *= exp_t / 2.0;
                if rx > t as f64 {
                    rx -= t as f64;
                    sinix *= exp_t;
                    cosix *= exp_t;
                }
                if rx > t as f64 {
                    retval.r = f64::MAX * cosix;
                    retval.i = f64::MAX * sinix;
                } else {
                    let exp_val = rx.exp();
                    retval.r = exp_val * cosix;
                    retval.i = exp_val * sinix;
                }
            } else {
                retval.r = x.r.cosh() * cosix;
                retval.i = x.r.sinh() * sinix;
            }
        } else {
            retval.i = if x.r == 0.0 { 0.0 } else { f64::NAN };
            retval.r = hw_sub(x.i, x.i);
        }
    } else if rcls == FpClass::Infinite {
        if icls != FpClass::Nan && icls != FpClass::Infinite && icls != FpClass::Zero {
            let (sinix, cosix) = if x.i.abs() > f64::MIN_POSITIVE { (x.i.sin(), x.i.cos()) } else { (x.i, 1.0) };
            retval.r = f64::copysign(f64::INFINITY, cosix);
            retval.i = f64::copysign(f64::INFINITY, sinix) * f64::copysign(1.0, x.r);
        } else if icls == FpClass::Zero {
            retval.r = f64::INFINITY;
            retval.i = x.i * f64::copysign(1.0, x.r);
        } else {
            retval.r = f64::INFINITY;
            retval.i = hw_sub(x.i, x.i);
        }
    } else {
        retval.r = f64::NAN;
        retval.i = if x.i == 0.0 { x.i } else { f64::NAN };
    }
    retval
}

/// glibc's `ccos`.
// R: glibc math/s_ccos_template.c:__ccos
pub fn ccos(x: Rcomplex) -> Rcomplex {
    ccosh(c(-x.i, x.r))
}

/// glibc's `csin`.
// R: glibc math/s_csin_template.c:__csin
pub fn csin(x: Rcomplex) -> Rcomplex {
    let negate = x.r.is_sign_negative();
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let xre = x.r.abs();
    let mut retval = c(0.0, 0.0);
    if icls != FpClass::Nan && icls != FpClass::Infinite {
        if rcls != FpClass::Nan && rcls != FpClass::Infinite {
            let t = T_709;
            let (mut sinix, mut cosix) = if xre > f64::MIN_POSITIVE { (xre.sin(), xre.cos()) } else { (xre, 1.0) };
            if negate {
                sinix = -sinix;
            }
            if x.i.abs() > t as f64 {
                let exp_t = (t as f64).exp();
                let mut ix = x.i.abs();
                if x.i.is_sign_negative() {
                    cosix = -cosix;
                }
                ix -= t as f64;
                sinix *= exp_t / 2.0;
                cosix *= exp_t / 2.0;
                if ix > t as f64 {
                    ix -= t as f64;
                    sinix *= exp_t;
                    cosix *= exp_t;
                }
                if ix > t as f64 {
                    retval.r = f64::MAX * sinix;
                    retval.i = f64::MAX * cosix;
                } else {
                    let exp_val = ix.exp();
                    retval.r = exp_val * sinix;
                    retval.i = exp_val * cosix;
                }
            } else {
                retval.r = x.i.cosh() * sinix;
                retval.i = x.i.sinh() * cosix;
            }
        } else if icls == FpClass::Zero {
            retval.r = hw_sub(xre, xre);
            retval.i = x.i;
        } else {
            retval.r = f64::NAN;
            retval.i = f64::NAN;
        }
    } else if icls == FpClass::Infinite {
        if rcls == FpClass::Zero {
            retval.r = f64::copysign(0.0, if negate { -1.0 } else { 1.0 });
            retval.i = x.i;
        } else if rcls != FpClass::Nan && rcls != FpClass::Infinite {
            let (sinix, cosix) = if xre > f64::MIN_POSITIVE { (xre.sin(), xre.cos()) } else { (xre, 1.0) };
            retval.r = f64::copysign(f64::INFINITY, sinix);
            retval.i = f64::copysign(f64::INFINITY, cosix);
            if negate {
                retval.r = -retval.r;
            }
            if x.i.is_sign_negative() {
                retval.i = -retval.i;
            }
        } else {
            retval.r = hw_sub(xre, xre);
            retval.i = f64::INFINITY;
        }
    } else {
        if rcls == FpClass::Zero {
            retval.r = f64::copysign(0.0, if negate { -1.0 } else { 1.0 });
        } else {
            retval.r = f64::NAN;
        }
        retval.i = f64::NAN;
    }
    retval
}

/// glibc's `csinh`.
// R: glibc math/s_csinh_template.c:__csinh
pub fn csinh(x: Rcomplex) -> Rcomplex {
    let negate = x.r.is_sign_negative();
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let xre = x.r.abs();
    let mut retval = c(0.0, 0.0);
    if rcls != FpClass::Nan && rcls != FpClass::Infinite {
        if icls != FpClass::Nan && icls != FpClass::Infinite {
            let t = T_709;
            let (mut sinix, mut cosix) =
                if x.i.abs() > f64::MIN_POSITIVE { (x.i.sin(), x.i.cos()) } else { (x.i, 1.0) };
            if negate {
                cosix = -cosix;
            }
            if xre > t as f64 {
                let exp_t = (t as f64).exp();
                let mut rx = xre;
                rx -= t as f64;
                sinix *= exp_t / 2.0;
                cosix *= exp_t / 2.0;
                if rx > t as f64 {
                    rx -= t as f64;
                    sinix *= exp_t;
                    cosix *= exp_t;
                }
                if rx > t as f64 {
                    retval.r = f64::MAX * cosix;
                    retval.i = f64::MAX * sinix;
                } else {
                    let exp_val = rx.exp();
                    retval.r = exp_val * cosix;
                    retval.i = exp_val * sinix;
                }
            } else {
                retval.r = xre.sinh() * cosix;
                retval.i = xre.cosh() * sinix;
            }
        } else if rcls == FpClass::Zero {
            retval.r = f64::copysign(0.0, if negate { -1.0 } else { 1.0 });
            retval.i = hw_sub(x.i, x.i);
        } else {
            retval.r = f64::NAN;
            retval.i = f64::NAN;
        }
    } else if rcls == FpClass::Infinite {
        if icls != FpClass::Nan && icls != FpClass::Infinite && icls != FpClass::Zero {
            let (sinix, cosix) = if x.i.abs() > f64::MIN_POSITIVE { (x.i.sin(), x.i.cos()) } else { (x.i, 1.0) };
            retval.r = f64::copysign(f64::INFINITY, cosix);
            retval.i = f64::copysign(f64::INFINITY, sinix);
            if negate {
                retval.r = -retval.r;
            }
        } else if icls == FpClass::Zero {
            retval.r = if negate { -f64::INFINITY } else { f64::INFINITY };
            retval.i = x.i;
        } else {
            retval.r = f64::INFINITY;
            retval.i = hw_sub(x.i, x.i);
        }
    } else {
        retval.r = f64::NAN;
        retval.i = if x.i == 0.0 { x.i } else { f64::NAN };
    }
    retval
}

/// glibc's `ctan`.
// R: glibc math/s_ctan_template.c:__ctan
pub fn ctan(x: Rcomplex) -> Rcomplex {
    let mut res = c(0.0, 0.0);
    if !x.r.is_finite() || !x.i.is_finite() {
        if x.i.is_infinite() {
            if x.r.is_finite() && x.r.abs() > 1.0 {
                let (sinrx, cosrx) = (x.r.sin(), x.r.cos());
                res.r = f64::copysign(0.0, sinrx * cosrx);
            } else {
                res.r = f64::copysign(0.0, x.r);
            }
            res.i = f64::copysign(1.0, x.i);
        } else if x.r == 0.0 {
            res = x;
        } else {
            res.r = f64::NAN;
            res.i = if x.i == 0.0 { x.i } else { f64::NAN };
        }
    } else {
        let t = T_354;
        let (sinrx, cosrx) = if x.r.abs() > f64::MIN_POSITIVE { (x.r.sin(), x.r.cos()) } else { (x.r, 1.0) };
        if x.i.abs() > t as f64 {
            let exp_2t = (2.0 * t as f64).exp();
            res.i = f64::copysign(1.0, x.i);
            res.r = 4.0 * sinrx * cosrx;
            let mut im = x.i.abs();
            im -= t as f64;
            res.r /= exp_2t;
            if im > t as f64 {
                res.r /= exp_2t;
            } else {
                res.r /= (2.0 * im).exp();
            }
        } else {
            let (sinhix, coshix) = if x.i.abs() > f64::MIN_POSITIVE { (x.i.sinh(), x.i.cosh()) } else { (x.i, 1.0) };
            let den =
                if sinhix.abs() > cosrx.abs() * f64::EPSILON { cosrx * cosrx + sinhix * sinhix } else { cosrx * cosrx };
            res.r = sinrx * cosrx / den;
            res.i = sinhix * coshix / den;
        }
    }
    res
}

/// glibc's `ctanh`.
// R: glibc math/s_ctanh_template.c:__ctanh
pub fn ctanh(x: Rcomplex) -> Rcomplex {
    let mut res = c(0.0, 0.0);
    if !x.r.is_finite() || !x.i.is_finite() {
        if x.r.is_infinite() {
            res.r = f64::copysign(1.0, x.r);
            if x.i.is_finite() && x.i.abs() > 1.0 {
                let (sinix, cosix) = (x.i.sin(), x.i.cos());
                res.i = f64::copysign(0.0, sinix * cosix);
            } else {
                res.i = f64::copysign(0.0, x.i);
            }
        } else if x.i == 0.0 {
            res = x;
        } else {
            res.r = if x.r == 0.0 { x.r } else { f64::NAN };
            res.i = f64::NAN;
        }
    } else {
        let t = T_354;
        let (sinix, cosix) = if x.i.abs() > f64::MIN_POSITIVE { (x.i.sin(), x.i.cos()) } else { (x.i, 1.0) };
        if x.r.abs() > t as f64 {
            let exp_2t = (2.0 * t as f64).exp();
            res.r = f64::copysign(1.0, x.r);
            res.i = 4.0 * sinix * cosix;
            let mut re = x.r.abs();
            re -= t as f64;
            res.i /= exp_2t;
            if re > t as f64 {
                res.i /= exp_2t;
            } else {
                res.i /= (2.0 * re).exp();
            }
        } else {
            let (sinhrx, coshrx) = if x.r.abs() > f64::MIN_POSITIVE { (x.r.sinh(), x.r.cosh()) } else { (x.r, 1.0) };
            let den =
                if sinhrx.abs() > cosix.abs() * f64::EPSILON { sinhrx * sinhrx + cosix * cosix } else { cosix * cosix };
            res.r = sinhrx * coshrx / den;
            res.i = sinix * cosix / den;
        }
    }
    res
}

// R: glibc math/k_casinh_template.c:__kernel_casinh
fn kernel_casinh(x: Rcomplex, adj: bool) -> Rcomplex {
    let mut res = c(0.0, 0.0);
    let rx = x.r.abs();
    let ix = x.i.abs();
    if rx >= 1.0 / f64::EPSILON || ix >= 1.0 / f64::EPSILON {
        let mut yv = c(rx, ix);
        if adj {
            let t = yv.r;
            yv.r = f64::copysign(yv.i, x.i);
            yv.i = t;
        }
        res = clog(yv);
        res.r += std::f64::consts::LN_2;
    } else if rx >= 0.5 && ix < f64::EPSILON / 8.0 {
        let s = 1.0f64.hypot(rx);
        res.r = (rx + s).ln();
        res.i = if adj { f64::atan2(s, x.i) } else { f64::atan2(ix, s) };
    } else if rx < f64::EPSILON / 8.0 && ix >= 1.5 {
        let s = ((ix + 1.0) * (ix - 1.0)).sqrt();
        res.r = (ix + s).ln();
        res.i = if adj { f64::atan2(rx, f64::copysign(s, x.i)) } else { f64::atan2(s, rx) };
    } else if ix > 1.0 && ix < 1.5 && rx < 0.5 {
        if rx < f64::EPSILON * f64::EPSILON {
            let ix2m1 = (ix + 1.0) * (ix - 1.0);
            let s = ix2m1.sqrt();
            res.r = (2.0 * (ix2m1 + ix * s)).ln_1p() / 2.0;
            res.i = if adj { f64::atan2(rx, f64::copysign(s, x.i)) } else { f64::atan2(s, rx) };
        } else {
            let ix2m1 = (ix + 1.0) * (ix - 1.0);
            let rx2 = rx * rx;
            let f = rx2 * (2.0 + rx2 + 2.0 * ix * ix);
            let d = (ix2m1 * ix2m1 + f).sqrt();
            let dp = d + ix2m1;
            let dm = f / dp;
            let r1 = ((dm + rx2) / 2.0).sqrt();
            let r2 = rx * ix / r1;
            res.r = (rx2 + dp + 2.0 * (rx * r1 + ix * r2)).ln_1p() / 2.0;
            res.i = if adj { f64::atan2(rx + r1, f64::copysign(ix + r2, x.i)) } else { f64::atan2(ix + r2, rx + r1) };
        }
    } else if ix == 1.0 && rx < 0.5 {
        if rx < f64::EPSILON / 8.0 {
            res.r = (2.0 * (rx + rx.sqrt())).ln_1p() / 2.0;
            res.i = if adj { f64::atan2(rx.sqrt(), f64::copysign(1.0, x.i)) } else { f64::atan2(1.0, rx.sqrt()) };
        } else {
            let d = rx * (4.0 + rx * rx).sqrt();
            let s1 = ((d + rx * rx) / 2.0).sqrt();
            let s2 = ((d - rx * rx) / 2.0).sqrt();
            res.r = (rx * rx + d + 2.0 * (rx * s1 + s2)).ln_1p() / 2.0;
            res.i = if adj { f64::atan2(rx + s1, f64::copysign(1.0 + s2, x.i)) } else { f64::atan2(1.0 + s2, rx + s1) };
        }
    } else if ix < 1.0 && rx < 0.5 {
        if ix >= f64::EPSILON {
            if rx < f64::EPSILON * f64::EPSILON {
                let onemix2 = (1.0 + ix) * (1.0 - ix);
                let s = onemix2.sqrt();
                res.r = (2.0 * rx / s).ln_1p() / 2.0;
                res.i = if adj { f64::atan2(s, x.i) } else { f64::atan2(ix, s) };
            } else {
                let onemix2 = (1.0 + ix) * (1.0 - ix);
                let rx2 = rx * rx;
                let f = rx2 * (2.0 + rx2 + 2.0 * ix * ix);
                let d = (onemix2 * onemix2 + f).sqrt();
                let dp = d + onemix2;
                let dm = f / dp;
                let r1 = ((dp + rx2) / 2.0).sqrt();
                let r2 = rx * ix / r1;
                res.r = (rx2 + dm + 2.0 * (rx * r1 + ix * r2)).ln_1p() / 2.0;
                res.i =
                    if adj { f64::atan2(rx + r1, f64::copysign(ix + r2, x.i)) } else { f64::atan2(ix + r2, rx + r1) };
            }
        } else {
            let s = 1.0f64.hypot(rx);
            res.r = (2.0 * rx * (rx + s)).ln_1p() / 2.0;
            res.i = if adj { f64::atan2(s, x.i) } else { f64::atan2(ix, s) };
        }
    } else {
        let mut yv = c((rx - ix) * (rx + ix) + 1.0, 2.0 * rx * ix);
        yv = csqrt(yv);
        yv.r += rx;
        yv.i += ix;
        if adj {
            let t = yv.r;
            yv.r = f64::copysign(yv.i, x.i);
            yv.i = t;
        }
        res = clog(yv);
    }
    res.r = f64::copysign(res.r, x.r);
    res.i = f64::copysign(res.i, if adj { 1.0 } else { x.i });
    res
}

/// glibc's `casinh`.
// R: glibc math/s_casinh_template.c:__casinh
pub fn casinh(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let mut res = c(0.0, 0.0);
    if rcls == FpClass::Nan || rcls == FpClass::Infinite || icls == FpClass::Nan || icls == FpClass::Infinite {
        if icls == FpClass::Infinite {
            res.r = f64::copysign(f64::INFINITY, x.r);
            if rcls == FpClass::Nan {
                res.i = f64::NAN;
            } else {
                res.i = f64::copysign(
                    if rcls != FpClass::Nan && rcls != FpClass::Infinite {
                        std::f64::consts::FRAC_PI_2
                    } else {
                        std::f64::consts::FRAC_PI_4
                    },
                    x.i,
                );
            }
        } else if rcls == FpClass::Nan || rcls == FpClass::Infinite {
            res.r = x.r;
            if (rcls == FpClass::Infinite && icls != FpClass::Nan && icls != FpClass::Infinite)
                || (rcls == FpClass::Nan && icls == FpClass::Zero)
            {
                res.i = f64::copysign(0.0, x.i);
            } else {
                res.i = f64::NAN;
            }
        } else {
            res.r = f64::NAN;
            res.i = f64::NAN;
        }
    } else if rcls == FpClass::Zero && icls == FpClass::Zero {
        res = x;
    } else {
        res = kernel_casinh(x, false);
    }
    res
}

/// glibc's `casin`.
// R: glibc math/s_casin_template.c:__casin
pub fn casin(x: Rcomplex) -> Rcomplex {
    let mut res = c(0.0, 0.0);
    if x.r.is_nan() || x.i.is_nan() {
        if x.r == 0.0 {
            res = x;
        } else if x.r.is_infinite() || x.i.is_infinite() {
            res.r = f64::NAN;
            res.i = f64::copysign(f64::INFINITY, x.i);
        } else {
            res.r = f64::NAN;
            res.i = f64::NAN;
        }
    } else {
        let y = casinh(c(-x.i, x.r));
        res.r = y.i;
        res.i = -y.r;
    }
    res
}

/// glibc's `cacos`.
// R: glibc math/s_cacos_template.c:__cacos
pub fn cacos(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let mut res = c(0.0, 0.0);
    if rcls == FpClass::Nan
        || rcls == FpClass::Infinite
        || icls == FpClass::Nan
        || icls == FpClass::Infinite
        || (rcls == FpClass::Zero && icls == FpClass::Zero)
    {
        let y = casin(x);
        res.r = std::f64::consts::FRAC_PI_2 - y.r;
        if res.r == 0.0 {
            res.r = 0.0;
        }
        res.i = -y.i;
    } else {
        let y = kernel_casinh(c(-x.i, x.r), true);
        res.r = y.i;
        res.i = y.r;
    }
    res
}

/// glibc's `catan`.
// R: glibc math/s_catan_template.c:__catan
pub fn catan(x: Rcomplex) -> Rcomplex {
    let rcls = classify(x.r);
    let icls = classify(x.i);
    let mut res = c(0.0, 0.0);
    if rcls == FpClass::Nan || rcls == FpClass::Infinite || icls == FpClass::Nan || icls == FpClass::Infinite {
        if rcls == FpClass::Infinite {
            res.r = f64::copysign(std::f64::consts::FRAC_PI_2, x.r);
            res.i = f64::copysign(0.0, x.i);
        } else if icls == FpClass::Infinite {
            if rcls != FpClass::Nan && rcls != FpClass::Infinite {
                res.r = f64::copysign(std::f64::consts::FRAC_PI_2, x.r);
            } else {
                res.r = f64::NAN;
            }
            res.i = f64::copysign(0.0, x.i);
        } else if icls == FpClass::Zero {
            res.r = f64::NAN;
            res.i = f64::copysign(0.0, x.i);
        } else {
            res.r = f64::NAN;
            res.i = f64::NAN;
        }
    } else if rcls == FpClass::Zero && icls == FpClass::Zero {
        res = x;
    } else if x.r.abs() >= 16.0 / f64::EPSILON || x.i.abs() >= 16.0 / f64::EPSILON {
        res.r = f64::copysign(std::f64::consts::FRAC_PI_2, x.r);
        if x.r.abs() <= 1.0 {
            res.i = 1.0 / x.i;
        } else if x.i.abs() <= 1.0 {
            res.i = x.i / x.r / x.r;
        } else {
            let h = (x.r / 2.0).hypot(x.i / 2.0);
            res.i = x.i / h / h / 4.0;
        }
    } else {
        let mut den;
        let mut absx = x.r.abs();
        let mut absy = x.i.abs();
        if absx < absy {
            std::mem::swap(&mut absx, &mut absy);
        }
        if absy < f64::EPSILON / 2.0 {
            den = (1.0 - absx) * (1.0 + absx);
            if den == 0.0 {
                den = 0.0;
            }
        } else if absx >= 1.0 {
            den = (1.0 - absx) * (1.0 + absx) - absy * absy;
        } else if absx >= 0.75 || absy >= 0.5 {
            den = -x2y2m1(absx, absy);
        } else {
            den = (1.0 - absx) * (1.0 + absx) - absy * absy;
        }
        res.r = 0.5 * f64::atan2(2.0 * x.r, den);
        if x.i.abs() == 1.0 && x.r.abs() < f64::EPSILON * f64::EPSILON {
            res.i = f64::copysign(0.5, x.i) * (std::f64::consts::LN_2 - x.r.abs().ln());
        } else {
            let mut r2 = 0.0f64;
            if x.r.abs() >= f64::EPSILON * f64::EPSILON {
                r2 = x.r * x.r;
            }
            let mut num = x.i + 1.0;
            num = r2 + num * num;
            den = x.i - 1.0;
            den = r2 + den * den;
            let f = num / den;
            if f < 0.5 {
                res.i = 0.25 * f.ln();
            } else {
                num = 4.0 * x.i;
                res.i = 0.25 * (num / den).ln_1p();
            }
        }
    }
    res
}

// R: complex.c:z_tan
pub fn z_tan(x: Rcomplex) -> Rcomplex {
    let y = x.i;
    let mut r = ctan(x);
    if y.is_finite() && y.abs() > 25.0 {
        r.i = if y < 0.0 { -1.0 } else { 1.0 };
    }
    r
}

// R: complex.c:z_asin
pub fn z_asin(x: Rcomplex) -> Rcomplex {
    if x.i == 0.0 && x.r.abs() > 1.0 {
        let xr = x.r;
        let t1 = 0.5 * (xr + 1.0).abs();
        let t2 = 0.5 * (xr - 1.0).abs();
        let alpha = t1 + t2;
        let mut ri = (alpha + (alpha * alpha - 1.0).sqrt()).ln();
        if xr > 1.0 {
            ri *= -1.0;
        }
        cadd(c((t1 - t2).asin(), 0.0), cmul(c(ri, 0.0), c(0.0, 1.0)))
    } else {
        casin(x)
    }
}

// R: complex.c:z_acos
pub fn z_acos(x: Rcomplex) -> Rcomplex {
    if x.i == 0.0 && x.r.abs() > 1.0 { csub(c(std::f64::consts::FRAC_PI_2, 0.0), z_asin(x)) } else { cacos(x) }
}

// R: complex.c:z_atan
pub fn z_atan(x: Rcomplex) -> Rcomplex {
    if x.r == 0.0 && x.i.abs() > 1.0 {
        let y = x.i;
        let rr = if y > 0.0 { std::f64::consts::FRAC_PI_2 } else { -std::f64::consts::FRAC_PI_2 };
        let ri = 0.25 * (((y + 1.0) * (y + 1.0)) / ((y - 1.0) * (y - 1.0))).ln();
        cadd(c(rr, 0.0), cmul(c(ri, 0.0), c(0.0, 1.0)))
    } else {
        catan(x)
    }
}

// R: complex.c:z_acosh
pub fn z_acosh(x: Rcomplex) -> Rcomplex {
    cmul(z_acos(x), c(0.0, 1.0))
}

// R: complex.c:z_asinh
pub fn z_asinh(x: Rcomplex) -> Rcomplex {
    cmul(c(-0.0, -1.0), z_asin(cmul(x, c(0.0, 1.0))))
}

// R: complex.c:z_atanh
pub fn z_atanh(x: Rcomplex) -> Rcomplex {
    cmul(c(-0.0, -1.0), z_atan(cmul(x, c(0.0, 1.0))))
}

// R: complex.c:z_logbase
pub fn z_logbase(z: Rcomplex, base: Rcomplex) -> Rcomplex {
    cdiv(clog(z), clog(base))
}

// R: complex.c:z_atan2
pub fn z_atan2(csn: Rcomplex, ccs: Rcomplex) -> Rcomplex {
    if ccs.r == 0.0 && ccs.i == 0.0 {
        if csn.r == 0.0 && csn.i == 0.0 {
            return c(robigo_text::NA_REAL, robigo_text::NA_REAL);
        }
        let y = csn.r;
        c(
            if y.is_nan() {
                y
            } else if y >= 0.0 {
                std::f64::consts::FRAC_PI_2
            } else {
                -std::f64::consts::FRAC_PI_2
            },
            0.0,
        )
    } else {
        let mut d = catan(cdiv(csn, ccs));
        if ccs.r < 0.0 {
            d.r += std::f64::consts::PI;
        }
        if d.r > std::f64::consts::PI {
            d.r -= 2.0 * std::f64::consts::PI;
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn products_and_quotients() {
        let r = cmul(c(1.0, 2.0), c(3.0, 4.0));
        assert_eq!((r.r, r.i), (-5.0, 10.0));
        let q = cdiv(c(-5.0, 10.0), c(3.0, 4.0));
        assert_eq!((q.r, q.i), (1.0, 2.0));
        let p = cpow(c(0.0, 1.0), c(2.0, 0.0));
        assert_eq!((p.r, p.i), (-1.0, 0.0));
        // nonzero over zero recovers an infinity
        let z = cdiv(c(1.0, 0.0), c(0.0, 0.0));
        assert!(z.r.is_infinite());
    }
}
