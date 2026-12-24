#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

use robigo_kernels::{Config, blas, colsum, elem};
use robigo_numerics::blas::{BlasMode, Trans};
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::sse::VecOp;
use std::mem::MaybeUninit;

#[cfg(target_os = "linux")]
fn os_thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|it| it.count())
}

#[test]
fn default_config_spawns_zero_worker_threads() {
    assert_eq!(robigo_kernels::effective_threads(), 1);
    assert_eq!(robigo_kernels::spawned_worker_count(), 0);

    #[cfg(target_os = "linux")]
    let threads_before = os_thread_count();

    // Run every kernel family on inputs well above parallelization thresholds.
    let n = 300_000usize;
    let a = vec![1.25f64; n];
    let b = vec![2.5f64; n];
    let mut out_uninit = vec![MaybeUninit::<f64>::uninit(); n];
    let (init, cancelled) = elem::real_binary_eq_uninit(VecOp::Add, &a, &b, &mut out_uninit, true, None);
    assert!(!cancelled);
    assert_eq!(init[0], 3.75);

    let mut out_pow = vec![0.0f64; 70_000];
    let (lost, cancelled) = elem::real_pow(&a[..70_000], &b[..70_000], &mut out_pow, None);
    assert_eq!(lost, 0);
    assert!(!cancelled);

    let mut out_m1 = vec![MaybeUninit::<f64>::uninit(); 70_000];
    let (_, naflag, cancelled) = elem::math1_uninit(elem::Math1Op::Exp, &a[..70_000], &mut out_m1, None);
    assert!(!naflag && !cancelled);

    let m = 120usize;
    let ma = vec![1.0f64; m * m];
    let mut mc = vec![0.0f64; m * m];
    assert!(!blas::dgemm(BlasMode::Finite, Trans::NN, m, m, m, &ma, m, &ma, m, &mut mc, m, None));
    assert!(!blas::dsyrk_upper(BlasMode::Finite, true, m, m, &ma, m, &mut mc, m, None));

    let mut cs = vec![0.0f64; 600];
    let mat = vec![1.0f64; 500 * 600];
    assert!(!colsum::col_sums_real::<LDouble>(&mat, 500, 600, true, false, &mut cs, None));
    let mut rs = vec![0.0f64; 500];
    assert!(!colsum::row_sums_real::<LDouble>(&mat, 500, 600, true, true, &mut rs, None));

    // Re-configuring with threads=1 and par_min=1 still spawns zero threads.
    robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
    assert_eq!(robigo_kernels::effective_threads(), 1);
    assert!(!colsum::col_sums_real::<LDouble>(&mat, 500, 600, true, false, &mut cs, None));

    assert_eq!(robigo_kernels::spawned_worker_count(), 0);
    #[cfg(target_os = "linux")]
    if let (Some(before), Some(after)) = (threads_before, os_thread_count()) {
        assert_eq!(after, before, "default config must not spawn OS threads");
    }
}
