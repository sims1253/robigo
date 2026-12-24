//! Bit-exact parallel `colSums`, `colMeans`, `rowSums`, and `rowMeans`
//! (`docs/spare-cores-council.md`, lead decision 13).
//!
//! Splits strictly across independent output elements (columns for
//! `colSums`/`colMeans`, rows for `rowSums`/`rowMeans`) so EVERY output sum
//! accumulates its inputs in the EXACT same sequential `LDouble` (exact mode)
//! or `f64` (fast mode) order as GNU R's `array.c:do_colsum`. Never splits
//! within a single output sum.

use crate::pool;
use robigo_numerics::NA_REAL;
use robigo_numerics::policy::Accumulator;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Default total element threshold (`n * p`) for parallelizing col/row sums.
pub const COLSUM_DEFAULT_MIN: usize = 262_144;

/// L1d-resident row tile size (1024 × 16 B = 16 KiB for `LDouble`).
const ROW_TILE: usize = 1024;

struct OutSlot<'a> {
    start: usize,
    re: UnsafeCell<&'a mut [f64]>,
    im: UnsafeCell<&'a mut [f64]>,
}

// SAFETY: the dispatch loops hand out slots by strided index (`wid + k *
// actual_nw`), which partitions `0..slots.len()` uniquely across workers so
// each slot's `UnsafeCell` is accessed by at most one worker at a time.
unsafe impl Sync for OutSlot<'_> {}

fn split_out<'a>(out_re: &'a mut [f64], out_im: &'a mut [f64], nw: usize) -> Vec<OutSlot<'a>> {
    let total = out_re.len();
    let has_im = !out_im.is_empty();
    let mut slots = Vec::with_capacity(nw);
    let mut rest_re = out_re;
    let mut rest_im = out_im;
    let mut start = 0usize;
    for wid in 0..nw {
        let (s, e) = pool::partition_range(total, wid, nw);
        let len = e - s;
        let (h_re, t_re) = rest_re.split_at_mut(len);
        let (h_im, t_im) = if has_im { rest_im.split_at_mut(len) } else { rest_im.split_at_mut(0) };
        slots.push(OutSlot { start, re: UnsafeCell::new(h_re), im: UnsafeCell::new(h_im) });
        rest_re = t_re;
        rest_im = t_im;
        start = e;
    }
    slots
}

#[inline(always)]
fn should_parallelize(n: usize, p: usize, outputs: usize) -> Option<usize> {
    let threads = pool::effective_threads();
    let total = n.saturating_mul(p);
    let min_elems = pool::threshold(COLSUM_DEFAULT_MIN);
    if threads <= 1 || outputs < 2 || total < min_elems { None } else { Some(threads.min(outputs)) }
}

// ---- real (`&[f64]`) -------------------------------------------------------

fn col_sums_real_range<A: Accumulator>(
    x: &[f64],
    n: usize,
    j_start: usize,
    keep_na: bool,
    mean: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    for (rel, slot) in out.iter_mut().enumerate() {
        if let Some(flag) = cancel
            && (rel & 63) == 0
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let off = n * (j_start + rel);
        let (mut sum, mut cnt) = (A::ZERO, n);
        if keep_na {
            sum = A::ZERO.sum_from(&x[off..off + n]);
        } else {
            cnt = 0;
            for &v in &x[off..off + n] {
                if !v.is_nan() {
                    cnt += 1;
                    sum += v;
                }
            }
        }
        if mean {
            sum /= A::from_f64(cnt as f64);
        }
        *slot = sum.to_f64();
    }
    false
}

/// Parallel `colSums`/`colMeans` on `REALSXP` (`n × p` column-major).
/// Returns `true` if cancelled early via `cancel`.
pub fn col_sums_real<A: Accumulator + Send + Sync>(
    x: &[f64],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out.len(), p);
    let Some(nw) = should_parallelize(n, p, p) else {
        return col_sums_real_range::<A>(x, n, 0, keep_na, mean, out, None);
    };
    let mut empty = [];
    let slots = split_out(out, &mut empty, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.re.get() };
            if col_sums_real_range::<A>(x, n, slot.start, keep_na, mean, chunk, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

fn row_sums_real_range<A: Accumulator>(
    x: &[f64],
    n: usize,
    p: usize,
    i_start: usize,
    keep_na: bool,
    mean: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    let rows = out.len();
    let max_tile = rows.min(ROW_TILE);
    let mut r_tile = vec![A::ZERO; max_tile];
    let mut c_tile = if !keep_na { vec![0usize; max_tile] } else { Vec::new() };
    for r0 in (0..rows).step_by(ROW_TILE) {
        if let Some(flag) = cancel
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let r1 = (r0 + ROW_TILE).min(rows);
        let tlen = r1 - r0;
        let i0 = i_start + r0;
        let rt = &mut r_tile[..tlen];
        rt.fill(A::ZERO);
        if keep_na {
            for j in 0..p {
                let off = n * j + i0;
                A::add_each(rt, &x[off..off + tlen]);
            }
            if mean {
                let d = A::from_f64(p as f64);
                for k in 0..tlen {
                    rt[k] /= d;
                    out[r0 + k] = rt[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out[r0 + k] = rt[k].to_f64();
                }
            }
        } else {
            let ct = &mut c_tile[..tlen];
            ct.fill(0);
            for j in 0..p {
                let off = n * j + i0;
                let col = &x[off..off + tlen];
                for k in 0..tlen {
                    let v = col[k];
                    if !v.is_nan() {
                        rt[k] += v;
                        ct[k] += 1;
                    }
                }
            }
            if mean {
                for k in 0..tlen {
                    rt[k] /= A::from_f64(ct[k] as f64);
                    out[r0 + k] = rt[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out[r0 + k] = rt[k].to_f64();
                }
            }
        }
    }
    false
}

/// Parallel `rowSums`/`rowMeans` on `REALSXP` (`n × p` column-major).
/// Returns `true` if cancelled early via `cancel`.
pub fn row_sums_real<A: Accumulator + Send + Sync>(
    x: &[f64],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out.len(), n);
    let Some(nw) = should_parallelize(n, p, n) else {
        return row_sums_real_range::<A>(x, n, p, 0, keep_na, mean, out, None);
    };
    let mut empty = [];
    let slots = split_out(out, &mut empty, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.re.get() };
            if row_sums_real_range::<A>(x, n, p, slot.start, keep_na, mean, chunk, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

// ---- integer / logical (`&[T]` mapped to `i32`) ----------------------------

fn col_sums_i32_range<A: Accumulator, T: Copy>(
    x: &[T],
    n: usize,
    j_start: usize,
    keep_na: bool,
    mean: bool,
    to_i32: impl Fn(T) -> i32,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    for (rel, slot) in out.iter_mut().enumerate() {
        if let Some(flag) = cancel
            && (rel & 63) == 0
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let off = n * (j_start + rel);
        let (mut sum, mut cnt) = (A::ZERO, 0usize);
        for &raw in &x[off..off + n] {
            let v = to_i32(raw);
            if v != i32::MIN {
                cnt += 1;
                sum += v as f64;
            } else if keep_na {
                sum = A::from_f64(NA_REAL);
                break;
            }
        }
        if mean {
            sum /= A::from_f64(cnt as f64);
        }
        *slot = sum.to_f64();
    }
    false
}

/// Parallel `colSums`/`colMeans` on `INTSXP` / `LGLSXP` slices.
#[allow(clippy::too_many_arguments)]
pub fn col_sums_map_i32<A: Accumulator + Send + Sync, T: Copy + Sync>(
    x: &[T],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    to_i32: impl Fn(T) -> i32 + Sync,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out.len(), p);
    let Some(nw) = should_parallelize(n, p, p) else {
        return col_sums_i32_range::<A, T>(x, n, 0, keep_na, mean, to_i32, out, None);
    };
    let mut empty = [];
    let slots = split_out(out, &mut empty, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.re.get() };
            if col_sums_i32_range::<A, T>(x, n, slot.start, keep_na, mean, &to_i32, chunk, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

fn row_sums_i32_range<A: Accumulator, T: Copy>(
    x: &[T],
    n: usize,
    p: usize,
    i_start: usize,
    keep_na: bool,
    mean: bool,
    to_i32: impl Fn(T) -> i32,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    let rows = out.len();
    let max_tile = rows.min(ROW_TILE);
    let mut r_tile = vec![A::ZERO; max_tile];
    let mut c_tile = if !keep_na { vec![0usize; max_tile] } else { Vec::new() };
    for r0 in (0..rows).step_by(ROW_TILE) {
        if let Some(flag) = cancel
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let r1 = (r0 + ROW_TILE).min(rows);
        let tlen = r1 - r0;
        let i0 = i_start + r0;
        let rt = &mut r_tile[..tlen];
        rt.fill(A::ZERO);
        if keep_na {
            for j in 0..p {
                let off = n * j + i0;
                let col = &x[off..off + tlen];
                for k in 0..tlen {
                    let v = to_i32(col[k]);
                    if v != i32::MIN {
                        rt[k] += v as f64;
                    } else {
                        rt[k] = A::from_f64(NA_REAL);
                    }
                }
            }
            if mean {
                let d = A::from_f64(p as f64);
                for k in 0..tlen {
                    rt[k] /= d;
                    out[r0 + k] = rt[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out[r0 + k] = rt[k].to_f64();
                }
            }
        } else {
            let ct = &mut c_tile[..tlen];
            ct.fill(0);
            for j in 0..p {
                let off = n * j + i0;
                let col = &x[off..off + tlen];
                for k in 0..tlen {
                    let v = to_i32(col[k]);
                    if v != i32::MIN {
                        rt[k] += v as f64;
                        ct[k] += 1;
                    }
                }
            }
            if mean {
                for k in 0..tlen {
                    rt[k] /= A::from_f64(ct[k] as f64);
                    out[r0 + k] = rt[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out[r0 + k] = rt[k].to_f64();
                }
            }
        }
    }
    false
}

/// Parallel `rowSums`/`rowMeans` on `INTSXP` / `LGLSXP` slices.
#[allow(clippy::too_many_arguments)]
pub fn row_sums_map_i32<A: Accumulator + Send + Sync, T: Copy + Sync>(
    x: &[T],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    to_i32: impl Fn(T) -> i32 + Sync,
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out.len(), n);
    let Some(nw) = should_parallelize(n, p, n) else {
        return row_sums_i32_range::<A, T>(x, n, p, 0, keep_na, mean, to_i32, out, None);
    };
    let mut empty = [];
    let slots = split_out(out, &mut empty, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let chunk = unsafe { &mut *slot.re.get() };
            if row_sums_i32_range::<A, T>(x, n, p, slot.start, keep_na, mean, &to_i32, chunk, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

// ---- complex (`&[T]` mapped to `(f64, f64)`) -------------------------------

fn col_sums_cplx_range<A: Accumulator, T: Copy>(
    x: &[T],
    n: usize,
    j_start: usize,
    keep_na: bool,
    mean: bool,
    to_ri: impl Fn(T) -> (f64, f64),
    out_re: &mut [f64],
    out_im: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    for rel in 0..out_re.len() {
        if let Some(flag) = cancel
            && (rel & 63) == 0
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let off = n * (j_start + rel);
        let (mut sr, mut si, mut cnt) = (A::ZERO, A::ZERO, n);
        if keep_na {
            for &raw in &x[off..off + n] {
                let (r, i) = to_ri(raw);
                sr += r;
                si += i;
            }
        } else {
            cnt = 0;
            for &raw in &x[off..off + n] {
                let (r, i) = to_ri(raw);
                if !r.is_nan() && !i.is_nan() {
                    cnt += 1;
                    sr += r;
                    si += i;
                }
            }
        }
        if mean {
            let d = A::from_f64(cnt as f64);
            sr /= d;
            si /= d;
        }
        out_re[rel] = sr.to_f64();
        out_im[rel] = si.to_f64();
    }
    false
}

/// Parallel `colSums`/`colMeans` on `CPLXSXP` slices.
#[allow(clippy::too_many_arguments)]
pub fn col_sums_map_cplx<A: Accumulator + Send + Sync, T: Copy + Sync>(
    x: &[T],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    to_ri: impl Fn(T) -> (f64, f64) + Sync,
    out_re: &mut [f64],
    out_im: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out_re.len(), p);
    debug_assert_eq!(out_im.len(), p);
    let Some(nw) = should_parallelize(n, p, p) else {
        return col_sums_cplx_range::<A, T>(x, n, 0, keep_na, mean, to_ri, out_re, out_im, None);
    };
    let slots = split_out(out_re, out_im, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let (re, im) = unsafe { (&mut *slot.re.get(), &mut *slot.im.get()) };
            if col_sums_cplx_range::<A, T>(x, n, slot.start, keep_na, mean, &to_ri, re, im, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}

fn row_sums_cplx_range<A: Accumulator, T: Copy>(
    x: &[T],
    n: usize,
    p: usize,
    i_start: usize,
    keep_na: bool,
    mean: bool,
    to_ri: impl Fn(T) -> (f64, f64),
    out_re: &mut [f64],
    out_im: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    let rows = out_re.len();
    let max_tile = rows.min(ROW_TILE);
    let mut r_tile = vec![A::ZERO; max_tile];
    let mut i_tile = vec![A::ZERO; max_tile];
    let mut c_tile = if !keep_na { vec![0usize; max_tile] } else { Vec::new() };
    for r0 in (0..rows).step_by(ROW_TILE) {
        if let Some(flag) = cancel
            && flag.load(Ordering::Relaxed)
        {
            return true;
        }
        let r1 = (r0 + ROW_TILE).min(rows);
        let tlen = r1 - r0;
        let i0 = i_start + r0;
        let rt = &mut r_tile[..tlen];
        let it = &mut i_tile[..tlen];
        rt.fill(A::ZERO);
        it.fill(A::ZERO);
        if keep_na {
            for j in 0..p {
                let off = n * j + i0;
                let col = &x[off..off + tlen];
                for k in 0..tlen {
                    let (r, i) = to_ri(col[k]);
                    rt[k] += r;
                    it[k] += i;
                }
            }
            if mean {
                let d = A::from_f64(p as f64);
                for k in 0..tlen {
                    rt[k] /= d;
                    it[k] /= d;
                    out_re[r0 + k] = rt[k].to_f64();
                    out_im[r0 + k] = it[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out_re[r0 + k] = rt[k].to_f64();
                    out_im[r0 + k] = it[k].to_f64();
                }
            }
        } else {
            let ct = &mut c_tile[..tlen];
            ct.fill(0);
            for j in 0..p {
                let off = n * j + i0;
                let col = &x[off..off + tlen];
                for k in 0..tlen {
                    let (r, i) = to_ri(col[k]);
                    if !r.is_nan() && !i.is_nan() {
                        rt[k] += r;
                        it[k] += i;
                        ct[k] += 1;
                    }
                }
            }
            if mean {
                for k in 0..tlen {
                    let d = A::from_f64(ct[k] as f64);
                    rt[k] /= d;
                    it[k] /= d;
                    out_re[r0 + k] = rt[k].to_f64();
                    out_im[r0 + k] = it[k].to_f64();
                }
            } else {
                for k in 0..tlen {
                    out_re[r0 + k] = rt[k].to_f64();
                    out_im[r0 + k] = it[k].to_f64();
                }
            }
        }
    }
    false
}

/// Parallel `rowSums`/`rowMeans` on `CPLXSXP` slices.
#[allow(clippy::too_many_arguments)]
pub fn row_sums_map_cplx<A: Accumulator + Send + Sync, T: Copy + Sync>(
    x: &[T],
    n: usize,
    p: usize,
    keep_na: bool,
    mean: bool,
    to_ri: impl Fn(T) -> (f64, f64) + Sync,
    out_re: &mut [f64],
    out_im: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> bool {
    debug_assert_eq!(out_re.len(), n);
    debug_assert_eq!(out_im.len(), n);
    let Some(nw) = should_parallelize(n, p, n) else {
        return row_sums_cplx_range::<A, T>(x, n, p, 0, keep_na, mean, to_ri, out_re, out_im, None);
    };
    let slots = split_out(out_re, out_im, nw);
    let cancelled = AtomicBool::new(false);
    pool::parallel_scope(nw, |wid, actual_nw| {
        let mut idx = wid;
        while idx < slots.len() {
            let slot = &slots[idx];
            // SAFETY: `{wid + k * actual_nw}` partitions `0..slots.len()` uniquely across workers.
            let (re, im) = unsafe { (&mut *slot.re.get(), &mut *slot.im.get()) };
            if row_sums_cplx_range::<A, T>(x, n, p, slot.start, keep_na, mean, &to_ri, re, im, cancel) {
                cancelled.store(true, Ordering::Relaxed);
            }
            idx += actual_nw;
        }
    });
    cancelled.load(Ordering::Relaxed)
}
