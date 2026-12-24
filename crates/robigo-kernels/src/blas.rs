//! Bit-exact parallel blocked `dgemm` and `dsyrk_upper` over independent
//! output column panels (`robigo_numerics::blas::dgemm_cols` /
//! `dsyrk_upper_cols`).
//!
//! Every output element `(i, j)` accumulates `k = 0..K` strictly sequentially
//! in ascending order using the exact same blocked AVX2/scalar microkernels as
//! `robigo_numerics::blas`, guaranteeing 100% bit-for-bit identity between
//! `ROBIGO_THREADS=1` and `ROBIGO_THREADS=N`.

use crate::pool;
use robigo_numerics::blas::{
    self, BlasMode, DGEMM_PANEL_NC, DGEMM_PANEL_NR, GemmScratch, Trans, dgemm_cols, dsyrk_upper_cols,
};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const DGEMM_DEFAULT_MIN_WORK: u128 = 1_000_000;
const DSYRK_DEFAULT_MIN_WORK: u128 = 2_000_000;
/// Finer panel cap for `dsyrk_upper`: half of `DGEMM_PANEL_NC` and a multiple
/// of `DGEMM_PANEL_NR`, giving descending-`jc` LPT scheduling ~2x more
/// NR-aligned panels for triangular work balance.
const DSYRK_PANEL_NC_CAP: usize = 60;

/// One disjoint column-panel output slice owned by the unique worker that
/// claims its index via an atomic counter.
struct PanelSlot<'a> {
    jc: usize,
    nc: usize,
    slice: UnsafeCell<&'a mut [f64]>,
}

// SAFETY: each `PanelSlot` is accessed by at most one worker thread, enforced
// by monotonic `AtomicUsize::fetch_add(1)` claiming each index once.
unsafe impl Sync for PanelSlot<'_> {}

fn build_column_panels<'a>(
    c: &'a mut [f64],
    n: usize,
    ldc: usize,
    panel_w: usize,
    reverse: bool,
) -> Vec<PanelSlot<'a>> {
    let mut panels = Vec::with_capacity(n.div_ceil(panel_w));
    let mut rest = c;
    let mut jc = 0usize;
    while jc < n {
        let nc = (n - jc).min(panel_w);
        let take_len = if jc + nc < n { nc * ldc } else { rest.len() };
        let (head, tail) = rest.split_at_mut(take_len);
        panels.push(PanelSlot { jc, nc, slice: UnsafeCell::new(head) });
        rest = tail;
        jc += nc;
    }
    if reverse {
        panels.reverse();
    }
    panels
}

/// Parallel `DGEMM(transa, transb, m, n, k, 1, a, lda, b, ldb, 0, c, ldc)`.
///
/// Returns `true` if cancelled early via `cancel` (caller should check user
/// interrupts and discard the partial output).
#[allow(clippy::too_many_arguments)]
pub fn dgemm(
    mode: BlasMode,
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
    cancel: Option<&AtomicBool>,
) -> bool {
    if m == 0 || n == 0 {
        return false;
    }
    let threads = pool::effective_threads();
    let par_over = pool::par_min_override();
    let min_work = if par_over > 0 { par_over as u128 } else { DGEMM_DEFAULT_MIN_WORK };
    let work = (m as u128) * (n as u128) * (k as u128);
    if threads <= 1 || n < 2 || k == 0 || work < min_work {
        match mode {
            BlasMode::Full => blas::dgemm(t, m, n, k, a, lda, b, ldb, c, ldc),
            BlasMode::Finite => blas::dgemm_finite(t, m, n, k, a, lda, b, ldb, c, ldc),
            BlasMode::Fast => blas::dgemm_fast(t, m, n, k, a, lda, b, ldb, c, ldc),
        }
        return false;
    }

    let target_panels = threads * 4;
    let panel_w = if n >= 2 * DGEMM_PANEL_NR {
        (n.div_ceil(target_panels).div_ceil(DGEMM_PANEL_NR) * DGEMM_PANEL_NR).min(DGEMM_PANEL_NC)
    } else {
        (n / threads).max(1)
    };
    let panels = build_column_panels(c, n, ldc, panel_w, false);
    let num_panels = panels.len();
    let next_panel = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);

    pool::parallel_scope(threads.min(num_panels), |_wid, _nw| {
        let mut scratch = GemmScratch::default();
        loop {
            if let Some(flag) = cancel
                && flag.load(Ordering::Relaxed)
            {
                cancelled.store(true, Ordering::Relaxed);
                break;
            }
            let idx = next_panel.fetch_add(1, Ordering::Relaxed);
            if idx >= num_panels {
                break;
            }
            let slot = &panels[idx];
            // SAFETY: `idx` is uniquely claimed by this worker via `fetch_add(1)`.
            let c_panel = unsafe { &mut *slot.slice.get() };
            dgemm_cols(mode, t, m, n, k, slot.jc, slot.nc, a, lda, b, ldb, c_panel, ldc, &mut scratch);
        }
    });

    cancelled.load(Ordering::Relaxed)
}

/// Parallel upper-triangle `DSYRK('U', trans, n, k, 1, a, lda, 0, c, ldc)`.
///
/// Column panels are claimed largest-first (descending `jc`) so triangular
/// column work balances evenly across worker threads. Returns `true` if
/// cancelled early via `cancel`.
#[allow(clippy::too_many_arguments)]
pub fn dsyrk_upper(
    mode: BlasMode,
    trans: bool,
    n: usize,
    k: usize,
    a: &[f64],
    lda: usize,
    c: &mut [f64],
    ldc: usize,
    cancel: Option<&AtomicBool>,
) -> bool {
    if n == 0 {
        return false;
    }
    let threads = pool::effective_threads();
    let par_over = pool::par_min_override();
    let min_work = if par_over > 0 { par_over as u128 } else { DSYRK_DEFAULT_MIN_WORK };
    let work = (n as u128) * (n as u128) * (k as u128);
    if threads <= 1 || n < 2 || k == 0 || work < min_work {
        match mode {
            BlasMode::Full => blas::dsyrk_upper(trans, n, k, a, lda, c, ldc),
            BlasMode::Finite => blas::dsyrk_upper_finite(trans, n, k, a, lda, c, ldc),
            BlasMode::Fast => blas::dsyrk_upper_fast(trans, n, k, a, lda, c, ldc),
        }
        return false;
    }

    // Finer panels than dgemm + descending jc (LPT scheduling) balances the
    // triangular per-column work across workers.
    let target_panels = threads * 6;
    let panel_w = if n >= 2 * DGEMM_PANEL_NR {
        (n.div_ceil(target_panels).div_ceil(DGEMM_PANEL_NR) * DGEMM_PANEL_NR).min(DSYRK_PANEL_NC_CAP)
    } else {
        (n / threads).max(1)
    };
    let panels = build_column_panels(c, n, ldc, panel_w, true);
    let num_panels = panels.len();
    let next_panel = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);

    pool::parallel_scope(threads.min(num_panels), |_wid, _nw| {
        let mut scratch = GemmScratch::default();
        loop {
            if let Some(flag) = cancel
                && flag.load(Ordering::Relaxed)
            {
                cancelled.store(true, Ordering::Relaxed);
                break;
            }
            let idx = next_panel.fetch_add(1, Ordering::Relaxed);
            if idx >= num_panels {
                break;
            }
            let slot = &panels[idx];
            // SAFETY: `idx` is uniquely claimed by this worker via `fetch_add(1)`.
            let c_panel = unsafe { &mut *slot.slice.get() };
            dsyrk_upper_cols(mode, trans, n, k, slot.jc, slot.nc, a, lda, c_panel, ldc, &mut scratch);
        }
    });

    cancelled.load(Ordering::Relaxed)
}
