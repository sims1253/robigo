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

/// Basic elementwise `f64` operation for [`vec_binary_eq`] and friends (`#512`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VecOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
mod avx2 {
    use super::{VecOp, add, div, mul, sub};
    use core::arch::x86_64::{
        _CMP_UNORD_Q, _mm256_add_pd, _mm256_cmp_pd, _mm256_div_pd, _mm256_loadu_pd, _mm256_movemask_pd, _mm256_mul_pd,
        _mm256_or_pd, _mm256_set1_pd, _mm256_setzero_pd, _mm256_storeu_pd, _mm256_sub_pd,
    };

    #[inline(always)]
    fn scalar_op(op: VecOp, a: f64, b: f64, x_dest: bool) -> f64 {
        match op {
            VecOp::Add => {
                if x_dest {
                    add(a, b)
                } else {
                    add(b, a)
                }
            }
            VecOp::Sub => sub(a, b),
            VecOp::Mul => {
                if x_dest {
                    mul(a, b)
                } else {
                    mul(b, a)
                }
            }
            VecOp::Div => div(a, b),
        }
    }

    #[cold]
    #[inline(never)]
    fn repair_eq(op: VecOp, xs: &[f64], ys: &[f64], out: &mut [f64], x_dest: bool) {
        for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
            if o.is_nan() {
                *o = scalar_op(op, a, b, x_dest);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn repair_scalar_r(op: VecOp, xs: &[f64], s: f64, out: &mut [f64], x_dest: bool) {
        for (o, &a) in out.iter_mut().zip(xs) {
            if o.is_nan() {
                *o = scalar_op(op, a, s, x_dest);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn repair_scalar_l(op: VecOp, s: f64, ys: &[f64], out: &mut [f64], x_dest: bool) {
        for (o, &b) in out.iter_mut().zip(ys) {
            if o.is_nan() {
                *o = scalar_op(op, s, b, x_dest);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn repair_inplace_slice(op: VecOp, dst: &mut [f64], other: &[f64], dst_is_x: bool, x_dest: bool) {
        if dst_is_x {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = scalar_op(op, *d, o, x_dest);
            }
        } else {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = scalar_op(op, o, *d, x_dest);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn repair_inplace_scalar_slice(op: VecOp, dst: &mut [f64], s: f64, dst_is_x: bool, x_dest: bool) {
        if dst_is_x {
            for d in dst.iter_mut() {
                *d = scalar_op(op, *d, s, x_dest);
            }
        } else {
            for d in dst.iter_mut() {
                *d = scalar_op(op, s, *d, x_dest);
            }
        }
    }

    /// Commutative `+` / `*`: LLVM may commute `vaddpd`/`vmulpd` when folding a
    /// memory operand, so we accumulate an unordered-NaN mask in a YMM register
    /// (zero branches in the loop!) and run cold `repair_eq` only if any lane is NaN.
    macro_rules! eq_comm_loop {
        ($fn_name:ident, $intr:ident, $op:expr) => {
            /// # Safety
            /// Caller must ensure CPU supports `avx2` and `xs.len() == ys.len() == out.len()`.
            #[target_feature(enable = "avx2")]
            unsafe fn $fn_name(xs: &[f64], ys: &[f64], out: &mut [core::mem::MaybeUninit<f64>], x_dest: bool) {
                let n = out.len();
                let xp = xs.as_ptr();
                let yp = ys.as_ptr();
                let op = out.as_mut_ptr().cast::<f64>();
                let mut nan_acc = _mm256_setzero_pd();
                let mut i = 0usize;
                while i + 8 <= n {
                    // SAFETY: `i + 8 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), _mm256_loadu_pd(yp.add(i)));
                        let r1 = $intr(_mm256_loadu_pd(xp.add(i + 4)), _mm256_loadu_pd(yp.add(i + 4)));
                        _mm256_storeu_pd(op.add(i), r0);
                        _mm256_storeu_pd(op.add(i + 4), r1);
                        let u0 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0);
                        let u1 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r1, r1);
                        nan_acc = _mm256_or_pd(nan_acc, _mm256_or_pd(u0, u1));
                    }
                    i += 8;
                }
                if i + 4 <= n {
                    // SAFETY: `i + 4 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), _mm256_loadu_pd(yp.add(i)));
                        _mm256_storeu_pd(op.add(i), r0);
                        nan_acc = _mm256_or_pd(nan_acc, _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0));
                    }
                    i += 4;
                }
                if _mm256_movemask_pd(nan_acc) != 0 {
                    // SAFETY: caller guarantees `xs.len() == ys.len() == out.len() == n`, `i <= n`,
                    // and elements `0..i` were just written by `_mm256_storeu_pd`.
                    let (xs_prefix, ys_prefix, init_prefix) = unsafe {
                        (
                            core::slice::from_raw_parts(xp, i),
                            core::slice::from_raw_parts(yp, i),
                            core::slice::from_raw_parts_mut(op, i),
                        )
                    };
                    repair_eq($op, xs_prefix, ys_prefix, init_prefix, x_dest);
                }
                while i < n {
                    // SAFETY: caller guarantees `xs.len() == ys.len() == out.len() == n` and `i < n`.
                    unsafe {
                        op.add(i).write(scalar_op($op, *xp.add(i), *yp.add(i), x_dest));
                    }
                    i += 1;
                }
            }
        };
    }

    /// Non-commutative `-` / `/`: x86 `vsubpd`/`vdivpd` never commute operands,
    /// so their NaN payloads and QNaN indefinite match `sse::sub`/`sse::div` directly.
    macro_rules! eq_noncomm_loop {
        ($fn_name:ident, $intr:ident, $op:expr) => {
            /// # Safety
            /// Caller must ensure CPU supports `avx2` and `xs.len() == ys.len() == out.len()`.
            #[target_feature(enable = "avx2")]
            unsafe fn $fn_name(xs: &[f64], ys: &[f64], out: &mut [core::mem::MaybeUninit<f64>]) {
                let n = out.len();
                let xp = xs.as_ptr();
                let yp = ys.as_ptr();
                let op = out.as_mut_ptr().cast::<f64>();
                let mut i = 0usize;
                while i + 8 <= n {
                    // SAFETY: `i + 8 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), _mm256_loadu_pd(yp.add(i)));
                        let r1 = $intr(_mm256_loadu_pd(xp.add(i + 4)), _mm256_loadu_pd(yp.add(i + 4)));
                        _mm256_storeu_pd(op.add(i), r0);
                        _mm256_storeu_pd(op.add(i + 4), r1);
                    }
                    i += 8;
                }
                if i + 4 <= n {
                    // SAFETY: `i + 4 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), _mm256_loadu_pd(yp.add(i)));
                        _mm256_storeu_pd(op.add(i), r0);
                    }
                    i += 4;
                }
                while i < n {
                    // SAFETY: caller guarantees `xs.len() == ys.len() == out.len() == n` and `i < n`.
                    unsafe {
                        op.add(i).write(scalar_op($op, *xp.add(i), *yp.add(i), true));
                    }
                    i += 1;
                }
            }
        };
    }

    eq_comm_loop!(add_eq, _mm256_add_pd, VecOp::Add);
    eq_comm_loop!(mul_eq, _mm256_mul_pd, VecOp::Mul);
    eq_noncomm_loop!(sub_eq, _mm256_sub_pd, VecOp::Sub);
    eq_noncomm_loop!(div_eq, _mm256_div_pd, VecOp::Div);

    /// # Safety
    /// Caller must ensure the CPU supports `avx2` and `xs.len() == ys.len() == out.len()`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn binary_eq(
        op: VecOp,
        xs: &[f64],
        ys: &[f64],
        out: &mut [core::mem::MaybeUninit<f64>],
        x_dest: bool,
    ) {
        // SAFETY: CPU feature `avx2` guaranteed by caller.
        unsafe {
            match op {
                VecOp::Add => add_eq(xs, ys, out, x_dest),
                VecOp::Mul => mul_eq(xs, ys, out, x_dest),
                VecOp::Sub => sub_eq(xs, ys, out),
                VecOp::Div => div_eq(xs, ys, out),
            }
        }
    }

    #[inline(always)]
    fn scalar_is_safe(op: VecOp, s: f64) -> bool {
        match op {
            VecOp::Add | VecOp::Sub => s.is_finite(),
            VecOp::Mul | VecOp::Div => s.is_finite() && s != 0.0,
        }
    }

    macro_rules! scalar_r_loop {
        ($fn_name:ident, $intr:ident, $op:expr, $comm:expr) => {
            /// # Safety
            /// Caller must ensure CPU supports `avx2` and `xs.len() == out.len()`.
            #[target_feature(enable = "avx2")]
            unsafe fn $fn_name(xs: &[f64], s: f64, out: &mut [core::mem::MaybeUninit<f64>], x_dest: bool) {
                let n = out.len();
                let xp = xs.as_ptr();
                let op = out.as_mut_ptr().cast::<f64>();
                let sv = _mm256_set1_pd(s);
                let need_check = $comm && !scalar_is_safe($op, s);
                let mut nan_acc = _mm256_setzero_pd();
                let mut i = 0usize;
                while i + 8 <= n {
                    // SAFETY: `i + 8 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), sv);
                        let r1 = $intr(_mm256_loadu_pd(xp.add(i + 4)), sv);
                        _mm256_storeu_pd(op.add(i), r0);
                        _mm256_storeu_pd(op.add(i + 4), r1);
                        if need_check {
                            let u0 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0);
                            let u1 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r1, r1);
                            nan_acc = _mm256_or_pd(nan_acc, _mm256_or_pd(u0, u1));
                        }
                    }
                    i += 8;
                }
                if i + 4 <= n {
                    // SAFETY: `i + 4 <= n`.
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(xp.add(i)), sv);
                        _mm256_storeu_pd(op.add(i), r0);
                        if need_check {
                            nan_acc = _mm256_or_pd(nan_acc, _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0));
                        }
                    }
                    i += 4;
                }
                if need_check && _mm256_movemask_pd(nan_acc) != 0 {
                    // SAFETY: caller guarantees `xs.len() == out.len() == n`, `i <= n`,
                    // and elements `0..i` were just written by `_mm256_storeu_pd`.
                    unsafe {
                        let xs_prefix = core::slice::from_raw_parts(xp, i);
                        let init_prefix = core::slice::from_raw_parts_mut(op, i);
                        repair_scalar_r($op, xs_prefix, s, init_prefix, x_dest);
                    }
                }
                while i < n {
                    // SAFETY: caller guarantees `xs.len() == out.len() == n` and `i < n`.
                    unsafe {
                        op.add(i).write(scalar_op($op, *xp.add(i), s, x_dest));
                    }
                    i += 1;
                }
            }
        };
    }

    scalar_r_loop!(add_sr, _mm256_add_pd, VecOp::Add, true);
    scalar_r_loop!(mul_sr, _mm256_mul_pd, VecOp::Mul, true);
    scalar_r_loop!(sub_sr, _mm256_sub_pd, VecOp::Sub, false);
    scalar_r_loop!(div_sr, _mm256_div_pd, VecOp::Div, false);

    /// # Safety
    /// Caller must ensure CPU supports `avx2` and `xs.len() == out.len()`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn binary_scalar_r(
        op: VecOp,
        xs: &[f64],
        s: f64,
        out: &mut [core::mem::MaybeUninit<f64>],
        x_dest: bool,
    ) {
        // SAFETY: CPU feature `avx2` guaranteed by caller.
        unsafe {
            match op {
                VecOp::Add => add_sr(xs, s, out, x_dest),
                VecOp::Mul => mul_sr(xs, s, out, x_dest),
                VecOp::Sub => sub_sr(xs, s, out, x_dest),
                VecOp::Div => div_sr(xs, s, out, x_dest),
            }
        }
    }

    /// # Safety
    /// Caller must ensure CPU supports `avx2` and `ys.len() == out.len()`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn binary_scalar_l(
        op: VecOp,
        s: f64,
        ys: &[f64],
        out: &mut [core::mem::MaybeUninit<f64>],
        x_dest: bool,
    ) {
        let n = out.len();
        let yp = ys.as_ptr();
        let op_p = out.as_mut_ptr().cast::<f64>();
        let sv = _mm256_set1_pd(s);
        // SAFETY: CPU feature `avx2` guaranteed by caller.
        unsafe {
            match op {
                VecOp::Add | VecOp::Mul => {
                    // For `s + y` / `s * y`, `x_dest` true means `s` wins; false means `y` wins.
                    if scalar_is_safe(op, s) {
                        match op {
                            VecOp::Add => add_sr(ys, s, out, !x_dest),
                            VecOp::Mul => mul_sr(ys, s, out, !x_dest),
                            _ => unreachable!(),
                        }
                    } else {
                        let mut nan_acc = _mm256_setzero_pd();
                        let mut i = 0usize;
                        while i + 8 <= n {
                            let b0 = _mm256_loadu_pd(yp.add(i));
                            let b1 = _mm256_loadu_pd(yp.add(i + 4));
                            let (r0, r1) = if op == VecOp::Add {
                                (_mm256_add_pd(sv, b0), _mm256_add_pd(sv, b1))
                            } else {
                                (_mm256_mul_pd(sv, b0), _mm256_mul_pd(sv, b1))
                            };
                            _mm256_storeu_pd(op_p.add(i), r0);
                            _mm256_storeu_pd(op_p.add(i + 4), r1);
                            let u0 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0);
                            let u1 = _mm256_cmp_pd::<_CMP_UNORD_Q>(r1, r1);
                            nan_acc = _mm256_or_pd(nan_acc, _mm256_or_pd(u0, u1));
                            i += 8;
                        }
                        if i + 4 <= n {
                            let b0 = _mm256_loadu_pd(yp.add(i));
                            let r0 = if op == VecOp::Add { _mm256_add_pd(sv, b0) } else { _mm256_mul_pd(sv, b0) };
                            _mm256_storeu_pd(op_p.add(i), r0);
                            nan_acc = _mm256_or_pd(nan_acc, _mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0));
                            i += 4;
                        }
                        if _mm256_movemask_pd(nan_acc) != 0 {
                            // SAFETY: caller guarantees `ys.len() == out.len() == n`, `i <= n`,
                            // and elements `0..i` were just written by `_mm256_storeu_pd`.
                            let ys_prefix = core::slice::from_raw_parts(yp, i);
                            let init_prefix = core::slice::from_raw_parts_mut(op_p, i);
                            repair_scalar_l(op, s, ys_prefix, init_prefix, x_dest);
                        }
                        while i < n {
                            // SAFETY: caller guarantees `ys.len() == out.len() == n` and `i < n`.
                            op_p.add(i).write(scalar_op(op, s, *yp.add(i), x_dest));
                            i += 1;
                        }
                    }
                }
                VecOp::Sub => {
                    let mut i = 0usize;
                    while i + 8 <= n {
                        let b0 = _mm256_loadu_pd(yp.add(i));
                        let b1 = _mm256_loadu_pd(yp.add(i + 4));
                        _mm256_storeu_pd(op_p.add(i), _mm256_sub_pd(sv, b0));
                        _mm256_storeu_pd(op_p.add(i + 4), _mm256_sub_pd(sv, b1));
                        i += 8;
                    }
                    if i + 4 <= n {
                        let b0 = _mm256_loadu_pd(yp.add(i));
                        _mm256_storeu_pd(op_p.add(i), _mm256_sub_pd(sv, b0));
                        i += 4;
                    }
                    while i < n {
                        // SAFETY: caller guarantees `ys.len() == out.len() == n` and `i < n`.
                        op_p.add(i).write(sub(s, *yp.add(i)));
                        i += 1;
                    }
                }
                VecOp::Div => {
                    let mut i = 0usize;
                    while i + 8 <= n {
                        let b0 = _mm256_loadu_pd(yp.add(i));
                        let b1 = _mm256_loadu_pd(yp.add(i + 4));
                        _mm256_storeu_pd(op_p.add(i), _mm256_div_pd(sv, b0));
                        _mm256_storeu_pd(op_p.add(i + 4), _mm256_div_pd(sv, b1));
                        i += 8;
                    }
                    if i + 4 <= n {
                        let b0 = _mm256_loadu_pd(yp.add(i));
                        _mm256_storeu_pd(op_p.add(i), _mm256_div_pd(sv, b0));
                        i += 4;
                    }
                    while i < n {
                        // SAFETY: caller guarantees `ys.len() == out.len() == n` and `i < n`.
                        op_p.add(i).write(div(s, *yp.add(i)));
                        i += 1;
                    }
                }
            }
        }
    }

    macro_rules! inplace_comm_loop {
        ($fn_name:ident, $intr:ident, $op:expr) => {
            /// # Safety
            /// Caller must ensure CPU supports `avx2` and `dst.len() == other.len()`.
            #[target_feature(enable = "avx2")]
            unsafe fn $fn_name(dst: &mut [f64], other: &[f64], dst_is_x: bool, x_dest: bool) {
                let n = dst.len();
                let dp = dst.as_mut_ptr();
                let op = other.as_ptr();
                let mut i = 0usize;
                while i + 8 <= n {
                    // SAFETY: caller guarantees `dst.len() == other.len() == n`, `i + 8 <= n`, and
                    // `&mut [f64]`/`&[f64]` ensure `dp` and `op` are disjoint, non-null, and aligned
                    // (neither slice binding is touched again); check NaN BEFORE overwriting `dst[i..i+8]`
                    // so zero `orig` copy is needed and LLVM commutation can never lose payloads!
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(dp.add(i)), _mm256_loadu_pd(op.add(i)));
                        let r1 = $intr(_mm256_loadu_pd(dp.add(i + 4)), _mm256_loadu_pd(op.add(i + 4)));
                        let u =
                            _mm256_or_pd(_mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0), _mm256_cmp_pd::<_CMP_UNORD_Q>(r1, r1));
                        if _mm256_movemask_pd(u) == 0 {
                            _mm256_storeu_pd(dp.add(i), r0);
                            _mm256_storeu_pd(dp.add(i + 4), r1);
                        } else {
                            repair_inplace_slice(
                                $op,
                                core::slice::from_raw_parts_mut(dp.add(i), 8),
                                core::slice::from_raw_parts(op.add(i), 8),
                                dst_is_x,
                                x_dest,
                            );
                        }
                    }
                    i += 8;
                }
                if i + 4 <= n {
                    // SAFETY: caller guarantees `dst.len() == other.len() == n`, `i + 4 <= n`, and
                    // `&mut [f64]`/`&[f64]` ensure `dp` and `op` are disjoint, non-null, and aligned
                    // (neither slice binding is touched again).
                    unsafe {
                        let r0 = $intr(_mm256_loadu_pd(dp.add(i)), _mm256_loadu_pd(op.add(i)));
                        if _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_UNORD_Q>(r0, r0)) == 0 {
                            _mm256_storeu_pd(dp.add(i), r0);
                        } else {
                            repair_inplace_slice(
                                $op,
                                core::slice::from_raw_parts_mut(dp.add(i), 4),
                                core::slice::from_raw_parts(op.add(i), 4),
                                dst_is_x,
                                x_dest,
                            );
                        }
                    }
                    i += 4;
                }
                if i < n {
                    // SAFETY: caller guarantees `dst.len() == other.len() == n`, `i < n`, and
                    // `&mut [f64]`/`&[f64]` ensure `dp` and `op` are disjoint, non-null, and aligned
                    // (neither slice binding is touched again).
                    unsafe {
                        repair_inplace_slice(
                            $op,
                            core::slice::from_raw_parts_mut(dp.add(i), n - i),
                            core::slice::from_raw_parts(op.add(i), n - i),
                            dst_is_x,
                            x_dest,
                        );
                    }
                }
            }
        };
    }

    macro_rules! inplace_noncomm_loop {
        ($fn_name:ident, $intr:ident, $op:expr) => {
            /// # Safety
            /// Caller must ensure CPU supports `avx2` and `dst.len() == other.len()`.
            #[target_feature(enable = "avx2")]
            unsafe fn $fn_name(dst: &mut [f64], other: &[f64], dst_is_x: bool) {
                let n = dst.len();
                let dp = dst.as_mut_ptr();
                let op = other.as_ptr();
                let mut i = 0usize;
                if dst_is_x {
                    while i + 8 <= n {
                        // SAFETY: `i + 8 <= n`.
                        unsafe {
                            let r0 = $intr(_mm256_loadu_pd(dp.add(i)), _mm256_loadu_pd(op.add(i)));
                            let r1 = $intr(_mm256_loadu_pd(dp.add(i + 4)), _mm256_loadu_pd(op.add(i + 4)));
                            _mm256_storeu_pd(dp.add(i), r0);
                            _mm256_storeu_pd(dp.add(i + 4), r1);
                        }
                        i += 8;
                    }
                    if i + 4 <= n {
                        // SAFETY: `i + 4 <= n`.
                        unsafe {
                            let r0 = $intr(_mm256_loadu_pd(dp.add(i)), _mm256_loadu_pd(op.add(i)));
                            _mm256_storeu_pd(dp.add(i), r0);
                        }
                        i += 4;
                    }
                } else {
                    while i + 8 <= n {
                        // SAFETY: `i + 8 <= n`.
                        unsafe {
                            let r0 = $intr(_mm256_loadu_pd(op.add(i)), _mm256_loadu_pd(dp.add(i)));
                            let r1 = $intr(_mm256_loadu_pd(op.add(i + 4)), _mm256_loadu_pd(dp.add(i + 4)));
                            _mm256_storeu_pd(dp.add(i), r0);
                            _mm256_storeu_pd(dp.add(i + 4), r1);
                        }
                        i += 8;
                    }
                    if i + 4 <= n {
                        // SAFETY: `i + 4 <= n`.
                        unsafe {
                            let r0 = $intr(_mm256_loadu_pd(op.add(i)), _mm256_loadu_pd(dp.add(i)));
                            _mm256_storeu_pd(dp.add(i), r0);
                        }
                        i += 4;
                    }
                }
                if i < n {
                    // SAFETY: caller guarantees `dst.len() == other.len() == n` and `i < n`.
                    unsafe {
                        repair_inplace_slice(
                            $op,
                            core::slice::from_raw_parts_mut(dp.add(i), n - i),
                            core::slice::from_raw_parts(op.add(i), n - i),
                            dst_is_x,
                            true,
                        );
                    }
                }
            }
        };
    }

    inplace_comm_loop!(add_ip_eq, _mm256_add_pd, VecOp::Add);
    inplace_comm_loop!(mul_ip_eq, _mm256_mul_pd, VecOp::Mul);
    inplace_noncomm_loop!(sub_ip_eq, _mm256_sub_pd, VecOp::Sub);
    inplace_noncomm_loop!(div_ip_eq, _mm256_div_pd, VecOp::Div);

    /// # Safety
    /// Caller must ensure CPU supports `avx2` and `dst.len() == other.len()`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn inplace_eq(op: VecOp, dst: &mut [f64], other: &[f64], dst_is_x: bool, x_dest: bool) {
        // SAFETY: CPU feature `avx2` guaranteed by caller.
        unsafe {
            match op {
                VecOp::Add => add_ip_eq(dst, other, dst_is_x, x_dest),
                VecOp::Mul => mul_ip_eq(dst, other, dst_is_x, x_dest),
                VecOp::Sub => sub_ip_eq(dst, other, dst_is_x),
                VecOp::Div => div_ip_eq(dst, other, dst_is_x),
            }
        }
    }

    /// # Safety
    /// Caller must ensure CPU supports `avx2`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn inplace_scalar(op: VecOp, dst: &mut [f64], s: f64, dst_is_x: bool, x_dest: bool) {
        if matches!(op, VecOp::Add | VecOp::Mul) && !scalar_is_safe(op, s) {
            repair_inplace_scalar_slice(op, dst, s, dst_is_x, x_dest);
            return;
        }
        let n = dst.len();
        let dp = dst.as_mut_ptr();
        let sv = _mm256_set1_pd(s);
        let mut i = 0usize;
        // SAFETY: CPU feature `avx2` guaranteed by caller; `s` is safe for `+`/`*`
        // and `-`/`/` are non-commutative so x86 `vsubpd`/`vdivpd` preserve exact NaNs.
        unsafe {
            match (op, dst_is_x) {
                (VecOp::Add, _) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_add_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_add_pd(_mm256_loadu_pd(dp.add(i + 4)), sv));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_add_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        i += 4;
                    }
                }
                (VecOp::Mul, _) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_mul_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_mul_pd(_mm256_loadu_pd(dp.add(i + 4)), sv));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_mul_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        i += 4;
                    }
                }
                (VecOp::Sub, true) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_sub_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_sub_pd(_mm256_loadu_pd(dp.add(i + 4)), sv));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_sub_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        i += 4;
                    }
                }
                (VecOp::Sub, false) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_sub_pd(sv, _mm256_loadu_pd(dp.add(i))));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_sub_pd(sv, _mm256_loadu_pd(dp.add(i + 4))));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_sub_pd(sv, _mm256_loadu_pd(dp.add(i))));
                        i += 4;
                    }
                }
                (VecOp::Div, true) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_div_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_div_pd(_mm256_loadu_pd(dp.add(i + 4)), sv));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_div_pd(_mm256_loadu_pd(dp.add(i)), sv));
                        i += 4;
                    }
                }
                (VecOp::Div, false) => {
                    while i + 8 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_div_pd(sv, _mm256_loadu_pd(dp.add(i))));
                        _mm256_storeu_pd(dp.add(i + 4), _mm256_div_pd(sv, _mm256_loadu_pd(dp.add(i + 4))));
                        i += 8;
                    }
                    if i + 4 <= n {
                        _mm256_storeu_pd(dp.add(i), _mm256_div_pd(sv, _mm256_loadu_pd(dp.add(i))));
                        i += 4;
                    }
                }
            }
        }
        if i < n {
            // SAFETY: `dst.len() == n` and `i < n`.
            unsafe {
                repair_inplace_scalar_slice(op, core::slice::from_raw_parts_mut(dp.add(i), n - i), s, dst_is_x, x_dest);
            }
        }
    }
}

/// Whether the current CPU supports 256-bit AVX2 vector kernels.
#[inline(always)]
pub fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Minimum vector length eligible for [`vec_binary_eq_uninit`] and friends.
pub const AVX2_MIN_LEN: usize = 8;

/// Whether a length-`n` vector is eligible for the `vec_binary_*_uninit` AVX2
/// kernels on this CPU (single source of truth for callers and kernels).
#[inline(always)]
pub fn avx2_binary_eligible(n: usize) -> bool {
    n >= AVX2_MIN_LEN && has_avx2()
}

/// Runtime-dispatched 256-bit AVX2 equal-length `out[i] = xs[i] op ys[i]` into
/// an uninitialized slice, preserving exact x86-64 SSE/AVX NaN operand
/// semantics (`#512`). Returns `Some(initialized)` iff handled by AVX2.
#[inline]
pub fn vec_binary_eq_uninit<'a>(
    op: VecOp,
    xs: &[f64],
    ys: &[f64],
    out: &'a mut [core::mem::MaybeUninit<f64>],
    x_dest: bool,
) -> Option<&'a mut [f64]> {
    #[cfg(target_arch = "x86_64")]
    {
        if avx2_binary_eligible(out.len()) && xs.len() == out.len() && ys.len() == out.len() {
            #[allow(unsafe_code)]
            // SAFETY: `avx2_binary_eligible` verified `avx2`, slice lengths equal,
            // and `avx2::binary_eq` writes every element `0..out.len()`.
            unsafe {
                avx2::binary_eq(op, xs, ys, out, x_dest);
                return Some(core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), out.len()));
            }
        }
    }
    let _ = (op, xs, ys, out, x_dest);
    None
}

/// Runtime-dispatched 256-bit AVX2 `out[i] = xs[i] op s` into an uninitialized
/// slice, preserving exact x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_binary_scalar_r_uninit<'a>(
    op: VecOp,
    xs: &[f64],
    s: f64,
    out: &'a mut [core::mem::MaybeUninit<f64>],
    x_dest: bool,
) -> Option<&'a mut [f64]> {
    #[cfg(target_arch = "x86_64")]
    {
        if avx2_binary_eligible(out.len()) && xs.len() == out.len() {
            #[allow(unsafe_code)]
            // SAFETY: `avx2_binary_eligible` verified `avx2`, slice lengths equal,
            // and `avx2::binary_scalar_r` writes every element `0..out.len()`.
            unsafe {
                avx2::binary_scalar_r(op, xs, s, out, x_dest);
                return Some(core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), out.len()));
            }
        }
    }
    let _ = (op, xs, s, out, x_dest);
    None
}

/// Runtime-dispatched 256-bit AVX2 `out[i] = s op ys[i]` into an uninitialized
/// slice, preserving exact x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_binary_scalar_l_uninit<'a>(
    op: VecOp,
    s: f64,
    ys: &[f64],
    out: &'a mut [core::mem::MaybeUninit<f64>],
    x_dest: bool,
) -> Option<&'a mut [f64]> {
    #[cfg(target_arch = "x86_64")]
    {
        if avx2_binary_eligible(out.len()) && ys.len() == out.len() {
            #[allow(unsafe_code)]
            // SAFETY: `avx2_binary_eligible` verified `avx2`, slice lengths equal,
            // and `avx2::binary_scalar_l` writes every element `0..out.len()`.
            unsafe {
                avx2::binary_scalar_l(op, s, ys, out, x_dest);
                return Some(core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), out.len()));
            }
        }
    }
    let _ = (op, s, ys, out, x_dest);
    None
}

/// Runtime-dispatched 256-bit AVX2 equal-length `out[i] = xs[i] op ys[i]`
/// preserving exact x86-64 SSE/AVX NaN operand semantics (`#512`). Returns
/// `true` iff handled by AVX2.
#[inline]
pub fn vec_binary_eq(op: VecOp, xs: &[f64], ys: &[f64], out: &mut [f64], x_dest: bool) -> bool {
    #[allow(unsafe_code)]
    // SAFETY: `MaybeUninit<f64>` is `repr(transparent)` over `f64`, and
    // `vec_binary_eq_uninit` never writes uninitialized values into `out`.
    let out_uninit =
        unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<core::mem::MaybeUninit<f64>>(), out.len()) };
    vec_binary_eq_uninit(op, xs, ys, out_uninit, x_dest).is_some()
}

/// Runtime-dispatched 256-bit AVX2 `out[i] = xs[i] op s` preserving exact
/// x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_binary_scalar_r(op: VecOp, xs: &[f64], s: f64, out: &mut [f64], x_dest: bool) -> bool {
    #[allow(unsafe_code)]
    // SAFETY: `MaybeUninit<f64>` is `repr(transparent)` over `f64`, and
    // `vec_binary_scalar_r_uninit` never writes uninitialized values into `out`.
    let out_uninit =
        unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<core::mem::MaybeUninit<f64>>(), out.len()) };
    vec_binary_scalar_r_uninit(op, xs, s, out_uninit, x_dest).is_some()
}

/// Runtime-dispatched 256-bit AVX2 `out[i] = s op ys[i]` preserving exact
/// x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_binary_scalar_l(op: VecOp, s: f64, ys: &[f64], out: &mut [f64], x_dest: bool) -> bool {
    #[allow(unsafe_code)]
    // SAFETY: `MaybeUninit<f64>` is `repr(transparent)` over `f64`, and
    // `vec_binary_scalar_l_uninit` never writes uninitialized values into `out`.
    let out_uninit =
        unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<core::mem::MaybeUninit<f64>>(), out.len()) };
    vec_binary_scalar_l_uninit(op, s, ys, out_uninit, x_dest).is_some()
}

/// Runtime-dispatched 256-bit AVX2 equal-length in-place `dst[i] = x op y`
/// preserving exact x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_inplace_eq(op: VecOp, dst: &mut [f64], other: &[f64], dst_is_x: bool, x_dest: bool) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if dst.len() >= 8 && dst.len() == other.len() && std::arch::is_x86_feature_detected!("avx2") {
            #[allow(unsafe_code)]
            // SAFETY: `is_x86_feature_detected!("avx2")` verified and slice lengths equal.
            unsafe {
                avx2::inplace_eq(op, dst, other, dst_is_x, x_dest);
            }
            return true;
        }
    }
    let _ = (op, dst, other, dst_is_x, x_dest);
    false
}

/// Runtime-dispatched 256-bit AVX2 scalar in-place `dst[i] = dst[i] op s` (or
/// `s op dst[i]`) preserving exact x86-64 SSE/AVX NaN operand semantics (`#512`).
#[inline]
pub fn vec_inplace_scalar(op: VecOp, dst: &mut [f64], s: f64, dst_is_x: bool, x_dest: bool) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if dst.len() >= 8 && std::arch::is_x86_feature_detected!("avx2") {
            #[allow(unsafe_code)]
            // SAFETY: `is_x86_feature_detected!("avx2")` verified.
            unsafe {
                avx2::inplace_scalar(op, dst, s, dst_is_x, x_dest);
            }
            return true;
        }
    }
    let _ = (op, dst, s, dst_is_x, x_dest);
    false
}

/// Runtime-dispatched 256-bit AVX2 `acc[i] += xs[i]` for `NumericPolicy::Fast`
/// `rowSums`/`rowMeans` (`#515`).
#[inline]
pub fn vec_add_each_f64(acc: &mut [f64], xs: &[f64]) -> bool {
    let n = xs.len();
    assert!(acc.len() >= n);
    vec_inplace_eq(VecOp::Add, &mut acc[..n], xs, true, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NA: f64 = f64::from_bits(0x7FF0_0000_0000_07A2);

    #[test]
    fn avx2_vector_kernels_match_scalar_sse_bit_for_bit() {
        let vals = [
            0.0,
            -0.0,
            1.5,
            -2.25,
            f64::INFINITY,
            f64::NEG_INFINITY,
            NA,
            f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0042),
            f64::from_bits(0xfff8_0000_0000_0000),
            3.75,
            -0.5,
            1e200,
            1e-200,
            42.0,
            -7.0,
            0.125,
        ];
        // Build cartesian product arrays across multiple lengths (including odd tails).
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for &a in &vals {
            for &b in &vals {
                xs.push(a);
                ys.push(b);
            }
        }
        let ref_op = |op: VecOp, a: f64, b: f64, x_dest: bool| match op {
            VecOp::Add => {
                if x_dest {
                    add(a, b)
                } else {
                    add(b, a)
                }
            }
            VecOp::Sub => sub(a, b),
            VecOp::Mul => {
                if x_dest {
                    mul(a, b)
                } else {
                    mul(b, a)
                }
            }
            VecOp::Div => div(a, b),
        };

        let tail_lens = [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 11, 12, 15, 16, 17];
        // Also build a slice with NA/NaN/Inf near the end so scalar tails exercise special payloads.
        let mut vals_rev = vals;
        vals_rev.reverse();

        for op in [VecOp::Add, VecOp::Sub, VecOp::Mul, VecOp::Div] {
            for x_dest in [true, false] {
                for len in tail_lens.iter().copied().chain([xs.len()]) {
                    let mut out = vec![0.0; len];
                    let handled = vec_binary_eq(op, &xs[..len], &ys[..len], &mut out, x_dest);
                    assert_eq!(handled, avx2_binary_eligible(len), "binary_eq eligibility len={len}");
                    if handled {
                        for i in 0..len {
                            let exp = ref_op(op, xs[i], ys[i], x_dest);
                            assert_eq!(
                                out[i].to_bits(),
                                exp.to_bits(),
                                "binary_eq mismatch op={op:?} x_dest={x_dest} len={len} i={i}"
                            );
                        }
                    }

                    for dst_is_x in [true, false] {
                        let mut dst = if dst_is_x { xs[..len].to_vec() } else { ys[..len].to_vec() };
                        let other = if dst_is_x { &ys[..len] } else { &xs[..len] };
                        let handled = vec_inplace_eq(op, &mut dst, other, dst_is_x, x_dest);
                        assert_eq!(handled, avx2_binary_eligible(len), "inplace_eq eligibility len={len}");
                        if handled {
                            for i in 0..len {
                                let exp = ref_op(op, xs[i], ys[i], x_dest);
                                assert_eq!(
                                    dst[i].to_bits(),
                                    exp.to_bits(),
                                    "inplace_eq mismatch op={op:?} dst_is_x={dst_is_x} x_dest={x_dest} len={len} i={i}"
                                );
                            }
                        }
                    }

                    // Tail-special case: ensure NA/NaN/Inf also appear in the last elements.
                    if len <= vals.len() {
                        let mut out_rev = vec![0.0; len];
                        let rx = &vals_rev[vals.len() - len..];
                        let ry = &vals[vals.len() - len..];
                        let handled_rev = vec_binary_eq(op, rx, ry, &mut out_rev, x_dest);
                        assert_eq!(handled_rev, avx2_binary_eligible(len), "binary_eq rev eligibility len={len}");
                        if handled_rev {
                            for i in 0..len {
                                let exp = ref_op(op, rx[i], ry[i], x_dest);
                                assert_eq!(
                                    out_rev[i].to_bits(),
                                    exp.to_bits(),
                                    "binary_eq rev mismatch op={op:?} x_dest={x_dest} len={len} i={i}"
                                );
                            }
                        }

                        for dst_is_x in [true, false] {
                            let mut dst = if dst_is_x { rx.to_vec() } else { ry.to_vec() };
                            let other = if dst_is_x { ry } else { rx };
                            let handled_ip_rev = vec_inplace_eq(op, &mut dst, other, dst_is_x, x_dest);
                            assert_eq!(
                                handled_ip_rev,
                                avx2_binary_eligible(len),
                                "inplace_eq rev eligibility len={len}"
                            );
                            if handled_ip_rev {
                                for i in 0..len {
                                    let exp = ref_op(op, rx[i], ry[i], x_dest);
                                    assert_eq!(
                                        dst[i].to_bits(),
                                        exp.to_bits(),
                                        "inplace_eq rev mismatch op={op:?} dst_is_x={dst_is_x} x_dest={x_dest} len={len} i={i}"
                                    );
                                }
                            }
                        }
                    }
                }

                for &s in &vals {
                    for &len in &tail_lens {
                        for src in [&vals[..len], &vals_rev[vals.len() - len..]] {
                            let mut out_r = vec![0.0; len];
                            let handled_r = vec_binary_scalar_r(op, src, s, &mut out_r, x_dest);
                            assert_eq!(handled_r, avx2_binary_eligible(len), "scalar_r eligibility len={len}");
                            if handled_r {
                                for i in 0..len {
                                    let exp = ref_op(op, src[i], s, x_dest);
                                    assert_eq!(
                                        out_r[i].to_bits(),
                                        exp.to_bits(),
                                        "scalar_r mismatch op={op:?} x_dest={x_dest} s={s} len={len} i={i}"
                                    );
                                }
                            }
                            let mut out_l = vec![0.0; len];
                            let handled_l = vec_binary_scalar_l(op, s, src, &mut out_l, x_dest);
                            assert_eq!(handled_l, avx2_binary_eligible(len), "scalar_l eligibility len={len}");
                            if handled_l {
                                for i in 0..len {
                                    let exp = ref_op(op, s, src[i], x_dest);
                                    assert_eq!(
                                        out_l[i].to_bits(),
                                        exp.to_bits(),
                                        "scalar_l mismatch op={op:?} x_dest={x_dest} s={s} len={len} i={i}"
                                    );
                                }
                            }
                            for dst_is_x in [true, false] {
                                let mut dst = src.to_vec();
                                let handled_ip = vec_inplace_scalar(op, &mut dst, s, dst_is_x, x_dest);
                                assert_eq!(
                                    handled_ip,
                                    avx2_binary_eligible(len),
                                    "inplace_scalar eligibility len={len}"
                                );
                                if handled_ip {
                                    for i in 0..len {
                                        let exp = if dst_is_x {
                                            ref_op(op, src[i], s, x_dest)
                                        } else {
                                            ref_op(op, s, src[i], x_dest)
                                        };
                                        assert_eq!(
                                            dst[i].to_bits(),
                                            exp.to_bits(),
                                            "inplace_scalar mismatch op={op:?} dst_is_x={dst_is_x} x_dest={x_dest} s={s} len={len} i={i}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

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
