//! Bit-exact parallel elementwise kernels (`+ - * / ^`, `sqrt`, `exp`, `log`,
//! `log1p`, `abs`, `dnorm`, `pnorm`).
//!
//! Binding invariants (`docs/spare-cores-council.md`, item 2):
//! - `x_dest` is computed from WHOLE-VECTOR lengths before chunking, never per slice.
//! - Recycling cursors are absolute (`start % len`), never chunk-relative.
//! - Flag warnings (`"NaNs produced"`) are OR-reduced across workers after join;
//!   `^`'s `"probable complete loss of accuracy in modulus"` count is summed.
//! - Same monomorphized element loop runs sequentially and per worker chunk.

use crate::pool;
use robigo_numerics::arith::{fmod_warns, myfmod};
use robigo_numerics::norm;
use robigo_numerics::sse::{self, VecOp};
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Default length threshold for memory-bound `+ - * /`, `sqrt`, `abs`.
pub const FAST_ELEM_DEFAULT_MIN: usize = 262_144;
/// Default length threshold for compute-bound `^`, `exp`, `log`, `log1p`, `dnorm`, `pnorm`.
pub const COMPUTE_ELEM_DEFAULT_MIN: usize = 65_536;

/// Sub-block stride for checking `cancel` inside a worker's contiguous range.
const CANCEL_BLOCK: usize = 65_536;

/// GNU R's `NA_real_` test (a NaN whose low 32-bit payload is 1954).
#[inline(always)]
fn is_na_real(x: f64) -> bool {
    x.is_nan() && (x.to_bits() as u32) == 1954
}

/// Disjoint mutable chunk wrapper for scoped zero-allocation worker dispatch.
struct ChunkSlot<'a, T> {
    start: usize,
    slice: UnsafeCell<&'a mut [T]>,
}

// SAFETY: the dispatch loops hand out slots by strided index (`wid + k *
// actual_nw`), which partitions `0..slots.len()` uniquely across workers so
// each slot's `UnsafeCell` is accessed by at most one worker at a time.
unsafe impl<T: Send> Sync for ChunkSlot<'_, T> {}

fn split_chunks<'a, T>(buf: &'a mut [T], num_workers: usize) -> Vec<ChunkSlot<'a, T>> {
    let total = buf.len();
    let mut slots = Vec::with_capacity(num_workers);
    let mut rest = buf;
    let mut start = 0usize;
    for wid in 0..num_workers {
        let (s, e) = pool::partition_range(total, wid, num_workers);
        debug_assert_eq!(s, start);
        let (head, tail) = rest.split_at_mut(e - s);
        slots.push(ChunkSlot { start, slice: UnsafeCell::new(head) });
        rest = tail;
        start = e;
    }
    slots
}

// ---- exact scalar primitives ------------------------------------------------

#[inline(always)]
fn scalar_vec_op(op: VecOp, a: f64, b: f64, x_dest: bool) -> f64 {
    match op {
        VecOp::Add => {
            if x_dest {
                sse::add(a, b)
            } else {
                sse::add(b, a)
            }
        }
        VecOp::Sub => sse::sub(a, b),
        VecOp::Mul => {
            if x_dest {
                sse::mul(a, b)
            } else {
                sse::mul(b, a)
            }
        }
        VecOp::Div => sse::div(a, b),
    }
}

#[inline(always)]
fn scalar_needs_no_repair(op: VecOp, s: f64) -> bool {
    match op {
        VecOp::Add | VecOp::Sub => s.is_finite(),
        VecOp::Mul | VecOp::Div => s.is_finite() && s != 0.0,
    }
}

#[cold]
#[inline(never)]
fn repair_eq(op: VecOp, xs: &[f64], ys: &[f64], out: &mut [f64], x_dest: bool) {
    for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
        if o.is_nan() {
            *o = scalar_vec_op(op, a, b, x_dest);
        }
    }
}

#[cold]
#[inline(never)]
fn repair_scalar_r(op: VecOp, xs: &[f64], s: f64, out: &mut [f64], x_dest: bool) {
    for (o, &a) in out.iter_mut().zip(xs) {
        if o.is_nan() {
            *o = scalar_vec_op(op, a, s, x_dest);
        }
    }
}

#[cold]
#[inline(never)]
fn repair_scalar_l(op: VecOp, s: f64, ys: &[f64], out: &mut [f64], x_dest: bool) {
    for (o, &b) in out.iter_mut().zip(ys) {
        if o.is_nan() {
            *o = scalar_vec_op(op, s, b, x_dest);
        }
    }
}

#[cold]
#[inline(never)]
fn repair_inplace_eq(op: VecOp, orig: &[f64], other: &[f64], dst: &mut [f64], dst_is_x: bool, x_dest: bool) {
    if dst_is_x {
        for ((d, &a), &b) in dst.iter_mut().zip(orig).zip(other) {
            if d.is_nan() {
                *d = scalar_vec_op(op, a, b, x_dest);
            }
        }
    } else {
        for ((d, &b), &a) in dst.iter_mut().zip(orig).zip(other) {
            if d.is_nan() {
                *d = scalar_vec_op(op, a, b, x_dest);
            }
        }
    }
}

/// `R_pow(x, y)` and whether its `myfmod(y, 2.0)` for `(-Inf)^y` lost accuracy.
// R: arithmetic.c:R_pow
#[inline]
pub fn r_pow_lost(x: f64, y: f64) -> (f64, bool) {
    (r_pow_inner(x, y), x == f64::NEG_INFINITY && y.is_finite() && y == y.floor() && y >= 0.0 && fmod_warns(y, 2.0))
}

// R: arithmetic.c:R_pow
#[inline]
fn r_pow_inner(x: f64, y: f64) -> f64 {
    if y == 2.0 {
        return x * x;
    }
    if x == 1.0 || y == 0.0 {
        return 1.0;
    }
    if x == 0.0 {
        return if y > 0.0 {
            0.0
        } else if y < 0.0 {
            f64::INFINITY
        } else {
            y
        };
    }
    if (-11.0..=11.0).contains(&x) {
        if y == 4.0 {
            return x * x * x * x;
        }
        if y == 3.0 {
            return x * x * x;
        }
    }
    if x.is_finite() && y.is_finite() {
        return sse::libm2(x.powf(y), x, y);
    }
    if x.is_nan() || y.is_nan() {
        return sse::add(y, x);
    }
    if !x.is_finite() {
        if x > 0.0 {
            return if y < 0.0 { 0.0 } else { f64::INFINITY };
        } else if y.is_finite() && y == y.floor() {
            return if y < 0.0 {
                0.0
            } else if myfmod(y, 2.0) != 0.0 {
                x
            } else {
                -x
            };
        }
    }
    if !y.is_finite() && x >= 0.0 {
        return if y > 0.0 {
            if x >= 1.0 { f64::INFINITY } else { 0.0 }
        } else if x < 1.0 {
            f64::INFINITY
        } else {
            0.0
        };
    }
    f64::NAN
}

// ---- single-chunk binary helpers -------------------------------------------

fn chunk_binary_eq_uninit(op: VecOp, xs: &[f64], ys: &[f64], out: &mut [MaybeUninit<f64>], x_dest: bool) {
    let n = out.len();
    if n == 0 {
        return;
    }
    if sse::vec_binary_eq_uninit(op, xs, ys, out, x_dest).is_some() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    match op {
        VecOp::Sub => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                o.write(a - b);
            }
            return;
        }
        VecOp::Div => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                o.write(a / b);
            }
            return;
        }
        _ => {}
    }
    let mut any_nan = false;
    match op {
        VecOp::Add => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                let r = a + b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Sub => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                let r = a - b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Mul => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                let r = a * b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Div => {
            for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
                let r = a / b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
    }
    if any_nan {
        // SAFETY: every element of `out` was written above.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        repair_eq(op, xs, ys, init, x_dest);
    }
}

fn chunk_binary_scalar_r_uninit(op: VecOp, xs: &[f64], s: f64, out: &mut [MaybeUninit<f64>], x_dest: bool) {
    let n = out.len();
    if n == 0 {
        return;
    }
    if sse::vec_binary_scalar_r_uninit(op, xs, s, out, x_dest).is_some() {
        return;
    }
    if scalar_needs_no_repair(op, s) {
        match op {
            VecOp::Add => {
                for (o, &a) in out.iter_mut().zip(xs) {
                    o.write(a + s);
                }
            }
            VecOp::Sub => {
                for (o, &a) in out.iter_mut().zip(xs) {
                    o.write(a - s);
                }
            }
            VecOp::Mul => {
                for (o, &a) in out.iter_mut().zip(xs) {
                    o.write(a * s);
                }
            }
            VecOp::Div => {
                for (o, &a) in out.iter_mut().zip(xs) {
                    o.write(a / s);
                }
            }
        }
        return;
    }
    let mut any_nan = false;
    match op {
        VecOp::Add => {
            for (o, &a) in out.iter_mut().zip(xs) {
                let r = a + s;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Sub => {
            for (o, &a) in out.iter_mut().zip(xs) {
                let r = a - s;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Mul => {
            for (o, &a) in out.iter_mut().zip(xs) {
                let r = a * s;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Div => {
            for (o, &a) in out.iter_mut().zip(xs) {
                let r = a / s;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
    }
    if any_nan {
        // SAFETY: every element of `out` was written above.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        repair_scalar_r(op, xs, s, init, x_dest);
    }
}

fn chunk_binary_scalar_l_uninit(op: VecOp, s: f64, ys: &[f64], out: &mut [MaybeUninit<f64>], x_dest: bool) {
    let n = out.len();
    if n == 0 {
        return;
    }
    if sse::vec_binary_scalar_l_uninit(op, s, ys, out, x_dest).is_some() {
        return;
    }
    if scalar_needs_no_repair(op, s) {
        match op {
            VecOp::Add => {
                for (o, &b) in out.iter_mut().zip(ys) {
                    o.write(s + b);
                }
            }
            VecOp::Sub => {
                for (o, &b) in out.iter_mut().zip(ys) {
                    o.write(s - b);
                }
            }
            VecOp::Mul => {
                for (o, &b) in out.iter_mut().zip(ys) {
                    o.write(s * b);
                }
            }
            VecOp::Div => {
                for (o, &b) in out.iter_mut().zip(ys) {
                    o.write(s / b);
                }
            }
        }
        return;
    }
    let mut any_nan = false;
    match op {
        VecOp::Add => {
            for (o, &b) in out.iter_mut().zip(ys) {
                let r = s + b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Sub => {
            for (o, &b) in out.iter_mut().zip(ys) {
                let r = s - b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Mul => {
            for (o, &b) in out.iter_mut().zip(ys) {
                let r = s * b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
        VecOp::Div => {
            for (o, &b) in out.iter_mut().zip(ys) {
                let r = s / b;
                any_nan |= r.is_nan();
                o.write(r);
            }
        }
    }
    if any_nan {
        // SAFETY: every element of `out` was written above.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        repair_scalar_l(op, s, ys, init, x_dest);
    }
}

fn chunk_inplace_scalar(op: VecOp, dst: &mut [f64], s: f64, dst_is_x: bool, x_dest: bool) {
    if dst.is_empty() {
        return;
    }
    if sse::vec_inplace_scalar(op, dst, s, dst_is_x, x_dest) {
        return;
    }
    if scalar_needs_no_repair(op, s) {
        match (op, dst_is_x) {
            (VecOp::Add, _) => {
                for d in dst.iter_mut() {
                    *d += s;
                }
            }
            (VecOp::Mul, _) => {
                for d in dst.iter_mut() {
                    *d *= s;
                }
            }
            (VecOp::Sub, true) => {
                for d in dst.iter_mut() {
                    *d -= s;
                }
            }
            (VecOp::Sub, false) => {
                for d in dst.iter_mut() {
                    *d = s - *d;
                }
            }
            (VecOp::Div, true) => {
                for d in dst.iter_mut() {
                    *d /= s;
                }
            }
            (VecOp::Div, false) => {
                for d in dst.iter_mut() {
                    *d = s / *d;
                }
            }
        }
    } else if dst_is_x {
        for d in dst.iter_mut() {
            *d = scalar_vec_op(op, *d, s, x_dest);
        }
    } else {
        for d in dst.iter_mut() {
            *d = scalar_vec_op(op, s, *d, x_dest);
        }
    }
}

fn chunk_inplace_eq(op: VecOp, dst: &mut [f64], other: &[f64], dst_is_x: bool, x_dest: bool) {
    if dst.is_empty() {
        return;
    }
    if sse::vec_inplace_eq(op, dst, other, dst_is_x, x_dest) {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    match (op, dst_is_x) {
        (VecOp::Sub, true) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d -= o;
            }
            return;
        }
        (VecOp::Sub, false) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = o - *d;
            }
            return;
        }
        (VecOp::Div, true) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d /= o;
            }
            return;
        }
        (VecOp::Div, false) => {
            for (d, &o) in dst.iter_mut().zip(other) {
                *d = o / *d;
            }
            return;
        }
        _ => {}
    }
    const CHUNK: usize = 128;
    let mut orig = [0.0f64; CHUNK];
    for (dc, oc) in dst.chunks_mut(CHUNK).zip(other.chunks(CHUNK)) {
        let len = dc.len();
        orig[..len].copy_from_slice(dc);
        let mut any_nan = false;
        match (op, dst_is_x) {
            (VecOp::Add, _) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = *d + o;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
            (VecOp::Mul, _) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = *d * o;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
            (VecOp::Sub, true) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = *d - o;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
            (VecOp::Sub, false) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = o - *d;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
            (VecOp::Div, true) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = *d / o;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
            (VecOp::Div, false) => {
                for (d, &o) in dc.iter_mut().zip(oc) {
                    let r = o / *d;
                    *d = r;
                    any_nan |= r.is_nan();
                }
            }
        }
        if any_nan {
            repair_inplace_eq(op, &orig[..len], oc, dc, dst_is_x, x_dest);
        }
    }
}

fn chunk_recycle_basic(op: VecOp, xs: &[f64], ys: &[f64], start: usize, out: &mut [f64], x_dest: bool) {
    let (n1, n2) = (xs.len(), ys.len());
    debug_assert!(n1 > 0 && n2 > 0, "recycled operands must be non-empty (got {n1} and {n2})");
    let mut i1 = start % n1;
    let mut i2 = start % n2;
    for o in out.iter_mut() {
        *o = scalar_vec_op(op, xs[i1], ys[i2], x_dest);
        i1 += 1;
        if i1 == n1 {
            i1 = 0;
        }
        i2 += 1;
        if i2 == n2 {
            i2 = 0;
        }
    }
}

fn chunk_pow(xs: &[f64], ys: &[f64], start: usize, out: &mut [f64]) -> usize {
    let (n1, n2, n) = (xs.len(), ys.len(), out.len());
    debug_assert!(n == 0 || (n1 > 0 && n2 > 0), "pow operands must be non-empty (got {n1} and {n2})");
    let mut lost = 0usize;
    if n1 == n && start == 0 && n2 == n {
        for ((o, &a), &b) in out.iter_mut().zip(xs).zip(ys) {
            let (v, l) = r_pow_lost(a, b);
            *o = v;
            lost += usize::from(l);
        }
    } else if n2 == 1 && n1 >= start + n {
        let s = ys[0];
        if s == 2.0 {
            for (o, &a) in out.iter_mut().zip(&xs[start..start + n]) {
                *o = a * a;
            }
        } else {
            for (o, &a) in out.iter_mut().zip(&xs[start..start + n]) {
                let (v, l) = r_pow_lost(a, s);
                *o = v;
                lost += usize::from(l);
            }
        }
    } else if n1 == 1 && n2 >= start + n {
        let s = xs[0];
        for (o, &b) in out.iter_mut().zip(&ys[start..start + n]) {
            let (v, l) = r_pow_lost(s, b);
            *o = v;
            lost += usize::from(l);
        }
    } else if n1 >= start + n && n2 >= start + n && n1 == n2 {
        for ((o, &a), &b) in out.iter_mut().zip(&xs[start..start + n]).zip(&ys[start..start + n]) {
            let (v, l) = r_pow_lost(a, b);
            *o = v;
            lost += usize::from(l);
        }
    } else {
        let mut i1 = start % n1;
        let mut i2 = start % n2;
        for o in out.iter_mut() {
            let (v, l) = r_pow_lost(xs[i1], ys[i2]);
            *o = v;
            lost += usize::from(l);
            i1 += 1;
            if i1 == n1 {
                i1 = 0;
            }
            i2 += 1;
            if i2 == n2 {
                i2 = 0;
            }
        }
    }
    lost
}

// ---- public parallel binary entry points -----------------------------------

/// Parallel equal-length `out[i] = xs[i] op ys[i]` into uninitialized storage.
/// Always leaves every element of `out` initialized (filling skipped tails with
/// `0.0` if `cancel` fires). Returns `(initialized_slice, cancelled)`.
pub fn real_binary_eq_uninit<'a>(
    op: VecOp,
    xs: &[f64],
    ys: &[f64],
    out: &'a mut [MaybeUninit<f64>],
    x_dest: bool,
    cancel: Option<&AtomicBool>,
) -> (&'a mut [f64], bool) {
    let n = out.len();
    debug_assert_eq!(xs.len(), n);
    debug_assert_eq!(ys.len(), n);
    let threads = pool::effective_threads();
    let min_n = pool::threshold(FAST_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        chunk_binary_eq_uninit(op, xs, ys, out, x_dest);
        // SAFETY: `chunk_binary_eq_uninit` writes all `n` elements.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        return (init, false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    chunk[off..].fill(MaybeUninit::new(0.0));
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                chunk_binary_eq_uninit(
                    op,
                    &xs[start + off..start + end],
                    &ys[start + off..start + end],
                    &mut chunk[off..end],
                    x_dest,
                );
                off = end;
            }
            idx += actual_nw;
        }
    });
    // SAFETY: every element in every disjoint chunk was written above.
    let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
    (init, cancelled.load(Ordering::Relaxed))
}

/// Parallel `out[i] = xs[i] op s` into uninitialized storage.
pub fn real_binary_scalar_r_uninit<'a>(
    op: VecOp,
    xs: &[f64],
    s: f64,
    out: &'a mut [MaybeUninit<f64>],
    x_dest: bool,
    cancel: Option<&AtomicBool>,
) -> (&'a mut [f64], bool) {
    let n = out.len();
    debug_assert_eq!(xs.len(), n);
    let threads = pool::effective_threads();
    let min_n = pool::threshold(FAST_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        chunk_binary_scalar_r_uninit(op, xs, s, out, x_dest);
        // SAFETY: all `n` elements were written above.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        return (init, false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    chunk[off..].fill(MaybeUninit::new(0.0));
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                chunk_binary_scalar_r_uninit(op, &xs[start + off..start + end], s, &mut chunk[off..end], x_dest);
                off = end;
            }
            idx += actual_nw;
        }
    });
    // SAFETY: all `n` elements were written above.
    let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
    (init, cancelled.load(Ordering::Relaxed))
}

/// Parallel `out[i] = s op ys[i]` into uninitialized storage.
pub fn real_binary_scalar_l_uninit<'a>(
    op: VecOp,
    s: f64,
    ys: &[f64],
    out: &'a mut [MaybeUninit<f64>],
    x_dest: bool,
    cancel: Option<&AtomicBool>,
) -> (&'a mut [f64], bool) {
    let n = out.len();
    debug_assert_eq!(ys.len(), n);
    let threads = pool::effective_threads();
    let min_n = pool::threshold(FAST_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        chunk_binary_scalar_l_uninit(op, s, ys, out, x_dest);
        // SAFETY: all `n` elements were written above.
        let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
        return (init, false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    chunk[off..].fill(MaybeUninit::new(0.0));
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                chunk_binary_scalar_l_uninit(op, s, &ys[start + off..start + end], &mut chunk[off..end], x_dest);
                off = end;
            }
            idx += actual_nw;
        }
    });
    // SAFETY: all `n` elements were written above.
    let init = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<f64>(), n) };
    (init, cancelled.load(Ordering::Relaxed))
}

/// Parallel in-place `+ - * /` when `other.len() == dst.len()` or `other.len() == 1`.
/// Returns `true` if cancelled early via `cancel`.
pub fn real_binary_inplace(
    op: VecOp,
    dst: &mut [f64],
    other: &[f64],
    dst_is_x: bool,
    x_dest: bool,
    cancel: Option<&AtomicBool>,
) -> bool {
    let n = dst.len();
    if n == 0 {
        return false;
    }
    assert!(
        other.len() == n || other.len() == 1,
        "real_binary_inplace requires other.len() == dst.len() or 1 (got {} vs {})",
        other.len(),
        n
    );
    let threads = pool::effective_threads();
    let min_n = pool::threshold(FAST_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        if other.len() == 1 {
            chunk_inplace_scalar(op, dst, other[0], dst_is_x, x_dest);
        } else {
            chunk_inplace_eq(op, dst, other, dst_is_x, x_dest);
        }
        return false;
    }

    let nw = threads.min(n);
    let slots = split_chunks(dst, nw);
    let cancelled = AtomicBool::new(false);
    let is_scalar = other.len() == 1;
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                if is_scalar {
                    chunk_inplace_scalar(op, &mut chunk[off..end], other[0], dst_is_x, x_dest);
                } else {
                    chunk_inplace_eq(op, &mut chunk[off..end], &other[start + off..start + end], dst_is_x, x_dest);
                }
                off = end;
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

/// Parallel general-recycling `+ - * /` for arbitrary `xs.len()` and `ys.len()`.
/// `x_dest` MUST be computed from whole-vector `(xs.len(), ys.len())` by the caller.
pub fn real_binary_recycle(
    op: VecOp,
    xs: &[f64],
    ys: &[f64],
    out: &mut [f64],
    x_dest: bool,
    cancel: Option<&AtomicBool>,
) -> bool {
    let n = out.len();
    if n == 0 {
        return false;
    }
    let threads = pool::effective_threads();
    let min_n = pool::threshold(FAST_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        chunk_recycle_basic(op, xs, ys, 0, out, x_dest);
        return false;
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                chunk_recycle_basic(op, xs, ys, start + off, &mut chunk[off..end], x_dest);
                off = end;
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

/// Parallel `out[i] = xs[i % n1] ^ ys[i % n2]` over recycled `f64` slices.
/// Returns `(accuracy_loss_count, cancelled)`.
pub fn real_pow(xs: &[f64], ys: &[f64], out: &mut [f64], cancel: Option<&AtomicBool>) -> (usize, bool) {
    let n = out.len();
    if n == 0 {
        return (0, false);
    }
    let threads = pool::effective_threads();
    let min_n = pool::threshold(COMPUTE_ELEM_DEFAULT_MIN);
    if threads <= 1 || n < min_n || n < 2 {
        return (chunk_pow(xs, ys, 0, out), false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let total_lost = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        let mut local_lost = 0usize;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                local_lost += chunk_pow(xs, ys, start + off, &mut chunk[off..end]);
                off = end;
            }
            idx += actual_nw;
        }
        if local_lost != 0 {
            total_lost.fetch_add(local_lost, Ordering::Relaxed);
        }
    });
    (total_lost.load(Ordering::Relaxed), cancelled.load(Ordering::Relaxed))
}

// ---- unary Math1 (sqrt, exp, log, log1p, abs) ------------------------------

/// Compute-bound or large unary `f64` math operations safe to parallelize
/// (flag-only `"NaNs produced"`, no per-element nmath warning queue).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Math1Op {
    Sqrt,
    Exp,
    Log,
    Log1p,
    Abs,
}

impl Math1Op {
    #[inline(always)]
    pub const fn default_min(self) -> usize {
        match self {
            Math1Op::Exp | Math1Op::Log | Math1Op::Log1p => COMPUTE_ELEM_DEFAULT_MIN,
            Math1Op::Sqrt | Math1Op::Abs => FAST_ELEM_DEFAULT_MIN,
        }
    }

    #[inline(always)]
    pub fn eval(self, x: f64) -> f64 {
        match self {
            // R: arithmetic.c:Rsqrt
            Math1Op::Sqrt => x.sqrt(),
            // R: arithmetic.c:Rexp
            Math1Op::Exp => {
                if x.abs() <= f64::EPSILON.sqrt() {
                    1.0 + x
                } else {
                    x.exp()
                }
            }
            // R: arithmetic.c:R_log
            Math1Op::Log => {
                if x > 0.0 {
                    x.ln()
                } else if x == 0.0 {
                    f64::NEG_INFINITY
                } else {
                    f64::NAN
                }
            }
            // R: arithmetic.c:Rlog1p
            Math1Op::Log1p => {
                if x.abs() <= f64::EPSILON {
                    if x == 0.0 { 0.0 } else { x }
                } else {
                    x.ln_1p()
                }
            }
            // R: arithmetic.c:do_abs
            Math1Op::Abs => x.abs(),
        }
    }
}

#[cold]
#[inline(never)]
fn repair_math1(src: &[f64], dst: &mut [f64]) -> bool {
    let mut naflag = false;
    for (d, &x) in dst.iter_mut().zip(src) {
        if d.is_nan() {
            if x.is_nan() {
                *d = x;
            } else {
                naflag = true;
            }
        }
    }
    naflag
}

#[inline(always)]
fn chunk_math1_uninit(op: Math1Op, src: &[f64], dst: &mut [MaybeUninit<f64>]) -> bool {
    let n = src.len();
    if op == Math1Op::Abs {
        for (d, &x) in dst.iter_mut().zip(src) {
            d.write(x.abs());
        }
        return false;
    }
    let mut any_nan = false;
    match op {
        Math1Op::Sqrt => {
            for (d, &x) in dst.iter_mut().zip(src) {
                let y = Math1Op::Sqrt.eval(x);
                any_nan |= y.is_nan();
                d.write(y);
            }
        }
        Math1Op::Exp => {
            for (d, &x) in dst.iter_mut().zip(src) {
                let y = Math1Op::Exp.eval(x);
                any_nan |= y.is_nan();
                d.write(y);
            }
        }
        Math1Op::Log => {
            for (d, &x) in dst.iter_mut().zip(src) {
                let y = Math1Op::Log.eval(x);
                any_nan |= y.is_nan();
                d.write(y);
            }
        }
        Math1Op::Log1p => {
            for (d, &x) in dst.iter_mut().zip(src) {
                let y = Math1Op::Log1p.eval(x);
                any_nan |= y.is_nan();
                d.write(y);
            }
        }
        Math1Op::Abs => unreachable!(),
    }
    if any_nan {
        // SAFETY: all `n` elements were written above.
        let init = unsafe { core::slice::from_raw_parts_mut(dst.as_mut_ptr().cast::<f64>(), n) };
        repair_math1(src, init)
    } else {
        false
    }
}

#[inline(always)]
fn chunk_math1_inplace(op: Math1Op, vals: &mut [f64]) -> bool {
    if op == Math1Op::Abs {
        for v in vals.iter_mut() {
            *v = v.abs();
        }
        return false;
    }
    let mut naflag = false;
    macro_rules! run_inplace {
        ($variant:expr) => {
            for slot in vals.iter_mut() {
                let x = *slot;
                let y = $variant.eval(x);
                if y.is_nan() {
                    if !x.is_nan() {
                        naflag = true;
                        *slot = y;
                    }
                } else {
                    *slot = y;
                }
            }
        };
    }
    match op {
        Math1Op::Sqrt => run_inplace!(Math1Op::Sqrt),
        Math1Op::Exp => run_inplace!(Math1Op::Exp),
        Math1Op::Log => run_inplace!(Math1Op::Log),
        Math1Op::Log1p => run_inplace!(Math1Op::Log1p),
        Math1Op::Abs => unreachable!(),
    }
    naflag
}

/// Parallel out-of-place `Math1Op` into uninitialized `dst`.
/// Always initializes all elements of `dst` (filling skipped tails with `0.0`
/// if cancelled). Returns `(initialized_slice, naflag, cancelled)`.
pub fn math1_uninit<'a>(
    op: Math1Op,
    src: &[f64],
    dst: &'a mut [MaybeUninit<f64>],
    cancel: Option<&AtomicBool>,
) -> (&'a mut [f64], bool, bool) {
    let n = src.len();
    debug_assert_eq!(dst.len(), n);
    let threads = pool::effective_threads();
    let min_n = pool::threshold(op.default_min());
    if threads <= 1 || n < min_n || n < 2 {
        let naflag = chunk_math1_uninit(op, src, dst);
        // SAFETY: all `n` elements were written above.
        let init = unsafe { core::slice::from_raw_parts_mut(dst.as_mut_ptr().cast::<f64>(), n) };
        return (init, naflag, false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(dst, nw);
    let naflag = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        let mut local_na = false;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    chunk[off..].fill(MaybeUninit::new(0.0));
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                local_na |= chunk_math1_uninit(op, &src[start + off..start + end], &mut chunk[off..end]);
                off = end;
            }
            idx += actual_nw;
        }
        if local_na {
            naflag.store(true, Ordering::Relaxed);
        }
    });
    // SAFETY: every element in every disjoint chunk was written above.
    let init = unsafe { core::slice::from_raw_parts_mut(dst.as_mut_ptr().cast::<f64>(), n) };
    (init, naflag.load(Ordering::Relaxed), cancelled.load(Ordering::Relaxed))
}

/// Parallel in-place `Math1Op` over `vals`. Returns `(naflag, cancelled)`.
pub fn math1_inplace(op: Math1Op, vals: &mut [f64], cancel: Option<&AtomicBool>) -> (bool, bool) {
    let n = vals.len();
    let threads = pool::effective_threads();
    let min_n = pool::threshold(op.default_min());
    if threads <= 1 || n < min_n || n < 2 {
        return (chunk_math1_inplace(op, vals), false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(vals, nw);
    let naflag = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        let mut local_na = false;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                local_na |= chunk_math1_inplace(op, &mut chunk[off..end]);
                off = end;
            }
            idx += actual_nw;
        }
        if local_na {
            naflag.store(true, Ordering::Relaxed);
        }
    });
    (naflag.load(Ordering::Relaxed), cancelled.load(Ordering::Relaxed))
}

// ---- flag-only normal distributions (dnorm / pnorm / qnorm) & family --------

#[inline(always)]
fn na3(a: f64, b: f64, c: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() || c.is_nan() {
        if is_na_real(a) || is_na_real(b) || is_na_real(c) { Some(robigo_numerics::NA_REAL) } else { Some(f64::NAN) }
    } else {
        None
    }
}

#[inline(always)]
fn run_par_chunks_flag(
    out: &mut [f64],
    min_default: usize,
    cancel: Option<&AtomicBool>,
    chunk_fn: impl Fn(usize, &mut [f64]) -> bool + Sync,
) -> (bool, bool) {
    let n = out.len();
    if n == 0 {
        return (false, false);
    }
    let threads = pool::effective_threads();
    let min_n = pool::threshold(min_default);
    if threads <= 1 || n < min_n || n < 2 {
        return (chunk_fn(0, out), false);
    }

    let nw = threads.min(n);
    let slots = split_chunks(out, nw);
    let naflag = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        let mut local_na = false;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.slice.get() };
            let start = slot.start;
            let mut off = 0usize;
            while off < chunk.len() {
                if let Some(flag) = cancel
                    && flag.load(Ordering::Relaxed)
                {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                let end = (off + CANCEL_BLOCK).min(chunk.len());
                local_na |= chunk_fn(start + off, &mut chunk[off..end]);
                off = end;
            }
            idx += actual_nw;
        }
        if local_na {
            naflag.store(true, Ordering::Relaxed);
        }
    });
    (naflag.load(Ordering::Relaxed), cancelled.load(Ordering::Relaxed))
}

fn chunk_math3(
    a: &[f64],
    b: &[f64],
    c: &[f64],
    start: usize,
    out: &mut [f64],
    f: impl Fn(f64, f64, f64) -> f64,
) -> bool {
    let (na, nb, nc) = (a.len(), b.len(), c.len());
    debug_assert!(na > 0 && nb > 0 && nc > 0, "math3 operands must be non-empty (got {na}, {nb}, {nc})");
    // Fast path: vector `a` with scalar parameters `b` and `c` (the 99% case:
    // `dnorm(x, 0, 1)`, `pnorm(q, 0, 1)`, `qnorm(p, 0, 1)`).
    if nb == 1 && nc == 1 && start + out.len() <= na {
        let b0 = b[0];
        let c0 = c[0];
        let a_slice = &a[start..start + out.len()];
        if b0.is_nan() || c0.is_nan() {
            if is_na_real(b0) || is_na_real(c0) {
                out.fill(robigo_numerics::NA_REAL);
            } else {
                for (yi, &ai) in out.iter_mut().zip(a_slice) {
                    *yi = if is_na_real(ai) { robigo_numerics::NA_REAL } else { f64::NAN };
                }
            }
            return false;
        }
        let mut naflag = false;
        for (yi, &ai) in out.iter_mut().zip(a_slice) {
            if ai.is_nan() {
                *yi = if is_na_real(ai) { robigo_numerics::NA_REAL } else { f64::NAN };
            } else {
                let v = f(ai, b0, c0);
                if v.is_nan() {
                    naflag = true;
                }
                *yi = v;
            }
        }
        return naflag;
    }

    let mut ia = start % na;
    let mut ib = start % nb;
    let mut ic = start % nc;
    let mut naflag = false;
    for yi in out.iter_mut() {
        let (ai, bi, ci) = (a[ia], b[ib], c[ic]);
        *yi = match na3(ai, bi, ci) {
            Some(v) => v,
            None => {
                let v = f(ai, bi, ci);
                if v.is_nan() {
                    naflag = true;
                }
                v
            }
        };
        ia += 1;
        if ia == na {
            ia = 0;
        }
        ib += 1;
        if ib == nb {
            ib = 0;
        }
        ic += 1;
        if ic == nc {
            ic = 0;
        }
    }
    naflag
}

/// Parallel `dnorm(x, mu, sigma, log = give_log)` over recycled double slices.
/// Returns `(naflag, cancelled)`.
pub fn dnorm_real(
    x: &[f64],
    mu: &[f64],
    sigma: &[f64],
    give_log: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> (bool, bool) {
    run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        chunk_math3(x, mu, sigma, start, chunk, |a, b, c| norm::dnorm(a, b, c, give_log))
    })
}

/// Parallel `pnorm(q, mu, sigma, lower.tail = lower_tail, log.p = log_p)` over
/// recycled double slices. Returns `(naflag, cancelled)`.
#[allow(clippy::too_many_arguments)]
pub fn pnorm_real(
    q: &[f64],
    mu: &[f64],
    sigma: &[f64],
    lower_tail: bool,
    log_p: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> (bool, bool) {
    run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        chunk_math3(q, mu, sigma, start, chunk, |a, b, c| norm::pnorm(a, b, c, lower_tail, log_p))
    })
}

/// Parallel `qnorm(p, mu, sigma, lower.tail = lower_tail, log.p = log_p)` over
/// recycled double slices. Returns `(naflag, cancelled)`.
#[allow(clippy::too_many_arguments)]
pub fn qnorm_real(
    p: &[f64],
    mu: &[f64],
    sigma: &[f64],
    lower_tail: bool,
    log_p: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> (bool, bool) {
    run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        chunk_math3(p, mu, sigma, start, chunk, |a, b, c| norm::qnorm(a, b, c, lower_tail, log_p))
    })
}

// ---- stats/src/family.c binomial link & deviance kernels --------------------

const LOGIT_THRESH: f64 = 30.0;
const LOGIT_MTHRESH: f64 = -30.0;
const LOGIT_INVEPS: f64 = 1.0 / f64::EPSILON;

#[inline(always)]
fn y_log_y(y: f64, mu: f64) -> f64 {
    if y != 0.0 { y * (y / mu).ln() } else { 0.0 }
}

/// Parallel `stats::binomial()$linkinv(eta)`. Returns `cancelled`.
// R: stats/src/family.c:logit_linkinv
pub fn logit_linkinv_real(eta: &[f64], out: &mut [f64], cancel: Option<&AtomicBool>) -> bool {
    let (_, cancelled) = run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        let es = &eta[start..start + chunk.len()];
        for (o, &etai) in chunk.iter_mut().zip(es) {
            let tmp = if etai < LOGIT_MTHRESH {
                f64::EPSILON
            } else if etai > LOGIT_THRESH {
                LOGIT_INVEPS
            } else {
                etai.exp()
            };
            *o = tmp / (1.0 + tmp);
        }
        false
    });
    cancelled
}

/// Parallel `stats::binomial()$mu.eta(eta)`. Returns `cancelled`.
// R: stats/src/family.c:logit_mu_eta
pub fn logit_mu_eta_real(eta: &[f64], out: &mut [f64], cancel: Option<&AtomicBool>) -> bool {
    let (_, cancelled) = run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        let es = &eta[start..start + chunk.len()];
        for (o, &etai) in chunk.iter_mut().zip(es) {
            *o = if etai > LOGIT_THRESH || etai < LOGIT_MTHRESH {
                f64::EPSILON
            } else {
                let exp_e = etai.exp();
                let opexp = 1.0 + exp_e;
                exp_e / (opexp * opexp)
            };
        }
        false
    });
    cancelled
}

/// Parallel `stats::binomial()$dev.resids(y, mu, wt)`. Returns `cancelled`.
// R: stats/src/family.c:binomial_dev_resids
pub fn binomial_dev_resids_real(
    y: &[f64],
    mu: &[f64],
    wt: &[f64],
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    let lmu = mu.len();
    let lwt = wt.len();
    let (_, cancelled) = run_par_chunks_flag(out, COMPUTE_ELEM_DEFAULT_MIN, cancel, |start, chunk| {
        let ys = &y[start..start + chunk.len()];
        match (lmu > 1, lwt > 1) {
            (true, true) => {
                let mus = &mu[start..start + chunk.len()];
                let wts = &wt[start..start + chunk.len()];
                for (((o, &yi), &mui), &wi) in chunk.iter_mut().zip(ys).zip(mus).zip(wts) {
                    *o = 2.0 * wi * (y_log_y(yi, mui) + y_log_y(1.0 - yi, 1.0 - mui));
                }
            }
            (true, false) => {
                let mus = &mu[start..start + chunk.len()];
                let w0 = wt[0];
                for ((o, &yi), &mui) in chunk.iter_mut().zip(ys).zip(mus) {
                    *o = 2.0 * w0 * (y_log_y(yi, mui) + y_log_y(1.0 - yi, 1.0 - mui));
                }
            }
            (false, true) => {
                let m0 = mu[0];
                let wts = &wt[start..start + chunk.len()];
                for ((o, &yi), &wi) in chunk.iter_mut().zip(ys).zip(wts) {
                    *o = 2.0 * wi * (y_log_y(yi, m0) + y_log_y(1.0 - yi, 1.0 - m0));
                }
            }
            (false, false) => {
                let m0 = mu[0];
                let w0 = wt[0];
                for (o, &yi) in chunk.iter_mut().zip(ys) {
                    *o = 2.0 * w0 * (y_log_y(yi, m0) + y_log_y(1.0 - yi, 1.0 - m0));
                }
            }
        }
        false
    });
    cancelled
}
