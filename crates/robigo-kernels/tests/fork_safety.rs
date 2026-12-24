#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

#[cfg(unix)]
#[test]
fn fork_after_parallel_work_runs_child_sequentially_without_deadlock() {
    use robigo_kernels::{Config, blas, colsum, elem};
    use robigo_numerics::blas::{BlasMode, Trans};
    use robigo_numerics::ldouble::LDouble;
    use robigo_numerics::sse::VecOp;
    use std::mem::MaybeUninit;

    // 1. Compute sequential reference outputs before enabling threads.
    let n = 64usize;
    let a: Vec<f64> = (0..n * n).map(|i| ((i as f64) * 0.137).sin()).collect();
    let b: Vec<f64> = (0..n * n).map(|i| ((i as f64) * 0.271).cos()).collect();
    let mut ref_gemm = vec![0.0f64; n * n];
    blas::dgemm(BlasMode::Finite, Trans::NN, n, n, n, &a, n, &b, n, &mut ref_gemm, n, None);
    let mut ref_syrk = vec![0.0f64; n * n];
    blas::dsyrk_upper(BlasMode::Finite, true, n, n, &a, n, &mut ref_syrk, n, None);
    let mut ref_exp = vec![MaybeUninit::<f64>::uninit(); a.len()];
    let (ref_exp_slice, ref_exp_na, _) = elem::math1_uninit(elem::Math1Op::Exp, &a, &mut ref_exp, None);
    let ref_exp_bits: Vec<u64> = ref_exp_slice.iter().map(|v| v.to_bits()).collect();
    let mut ref_cs = vec![0.0f64; n];
    colsum::col_sums_real::<LDouble>(&a, n, n, true, true, &mut ref_cs, None);

    // 2. Enable 4 threads with par_min=1 and run parallel jobs so workers spawn.
    robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
    assert_eq!(robigo_kernels::effective_threads(), 4);
    let mut par_gemm = vec![0.0f64; n * n];
    blas::dgemm(BlasMode::Finite, Trans::NN, n, n, n, &a, n, &b, n, &mut par_gemm, n, None);
    assert_eq!(robigo_kernels::spawned_worker_count(), 3);
    assert_eq!(
        par_gemm.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        ref_gemm.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );

    // 3. Test BOTH a coordinated fork (`fork_prepare` / `fork_release`) and a
    //    bare `libc::fork()` (relying on pid detection) after parallel work.
    for coordinated in [true, false] {
        let guard = if coordinated { Some(robigo_kernels::fork_prepare()) } else { None };
        // SAFETY: single active test thread; child executes pure computation and `_exit`s.
        let pid = unsafe { libc::fork() };
        if let Some(g) = guard {
            robigo_kernels::fork_release(g);
        }
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let ok = (|| -> bool {
                if !robigo_kernels::is_forked_child() {
                    return false;
                }
                if robigo_kernels::effective_threads() != 1 {
                    return false;
                }
                // Attempting to re-enable threads in a forked child must stay at 1.
                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                if robigo_kernels::effective_threads() != 1 {
                    return false;
                }
                let mut c_gemm = vec![0.0f64; n * n];
                blas::dgemm(BlasMode::Finite, Trans::NN, n, n, n, &a, n, &b, n, &mut c_gemm, n, None);
                if c_gemm.iter().zip(&ref_gemm).any(|(x, y)| x.to_bits() != y.to_bits()) {
                    return false;
                }
                let mut c_syrk = vec![0.0f64; n * n];
                blas::dsyrk_upper(BlasMode::Finite, true, n, n, &a, n, &mut c_syrk, n, None);
                if c_syrk.iter().zip(&ref_syrk).any(|(x, y)| x.to_bits() != y.to_bits()) {
                    return false;
                }
                let mut c_add = vec![MaybeUninit::<f64>::uninit(); a.len()];
                let (add_slice, _) = elem::real_binary_eq_uninit(VecOp::Add, &a, &b, &mut c_add, true, None);
                if add_slice.len() != a.len() {
                    return false;
                }
                let mut c_exp = vec![MaybeUninit::<f64>::uninit(); a.len()];
                let (exp_slice, exp_na, _) = elem::math1_uninit(elem::Math1Op::Exp, &a, &mut c_exp, None);
                if exp_na != ref_exp_na || exp_slice.iter().zip(&ref_exp_bits).any(|(x, &bits)| x.to_bits() != bits) {
                    return false;
                }
                let mut c_cs = vec![0.0f64; n];
                colsum::col_sums_real::<LDouble>(&a, n, n, true, true, &mut c_cs, None);
                c_cs.iter().zip(&ref_cs).all(|(x, y)| x.to_bits() == y.to_bits())
            })();
            // SAFETY: child exits directly without running parent destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status: libc::c_int = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let waited = loop {
            // SAFETY: `pid` is our child from `fork()`.
            let w = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if w == pid || (w < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)) {
                break w;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child {pid} did not exit within 30s (forked child deadlocked?)"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(waited, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "child failed (status={status:#x})");

        // Parent continues using 4 threads cleanly after child exits.
        assert!(!robigo_kernels::is_forked_child());
        assert_eq!(robigo_kernels::effective_threads(), 4);
        let mut after_gemm = vec![0.0f64; n * n];
        blas::dgemm(BlasMode::Finite, Trans::NN, n, n, n, &a, n, &b, n, &mut after_gemm, n, None);
        assert_eq!(
            after_gemm.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            ref_gemm.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }
}
