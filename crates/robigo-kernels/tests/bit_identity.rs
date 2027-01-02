#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

use robigo_kernels::{Config, blas, colsum, elem, fp};
use robigo_numerics::NA_REAL;
use robigo_numerics::blas::{BlasMode, Trans};
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::sse::VecOp;
use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Serialize tests in this binary that switch the process-global pool config
/// between `threads=1` and `threads=4`.
static CFG_LOCK: Mutex<()> = Mutex::new(());

/// 13 special f64 values forming a 13×13 = 169-element pair matrix (and
/// 169×169 tiled arrays across chunk boundaries).
fn special_values() -> [f64; 13] {
    [
        0.0,
        -0.0,
        1.0,
        -1.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        NA_REAL,
        f64::from_bits(0x7ff8_0000_0000_1234), // distinct quiet NaN payload A
        f64::from_bits(0xfff8_0000_0000_5678), // distinct negative quiet NaN payload B
        f64::from_bits(1),                     // smallest positive subnormal
        f64::MAX,
        f64::MIN_POSITIVE,
    ]
}

/// Build the 169×169 pair vectors (28,561 elements: every ordered pair of
/// special values repeated across offsets so every pair lands on chunk
/// boundaries for threads=1, 2, 3, 4).
fn special_pair_vectors() -> (Vec<f64>, Vec<f64>) {
    let vals = special_values();
    let mut xs = Vec::with_capacity(169 * 169);
    let mut ys = Vec::with_capacity(169 * 169);
    for shift in 0..169 {
        for i in 0..13 {
            for j in 0..13 {
                let a = vals[(i + shift) % 13];
                let b = vals[(j + shift * 7) % 13];
                xs.push(a);
                ys.push(b);
            }
        }
    }
    assert_eq!(xs.len(), 169 * 169);
    (xs, ys)
}

fn assert_bits_eq(got: &[f64], expected: &[f64], label: &str) {
    assert_eq!(got.len(), expected.len(), "{label}: length mismatch");
    for (idx, (&g, &e)) in got.iter().zip(expected).enumerate() {
        assert_eq!(
            g.to_bits(),
            e.to_bits(),
            "{label}: bit mismatch at index {idx}: got {g:?} ({:#018x}) vs expected {e:?} ({:#018x})",
            g.to_bits(),
            e.to_bits()
        );
    }
}

#[test]
fn parse_config_specs() {
    assert_eq!(robigo_kernels::parse_threads_spec(b"", || 8).unwrap(), 1);
    assert_eq!(robigo_kernels::parse_threads_spec(b"1", || 8).unwrap(), 1);
    assert_eq!(robigo_kernels::parse_threads_spec(b"4", || 8).unwrap(), 4);
    assert_eq!(robigo_kernels::parse_threads_spec(b"auto", || 6).unwrap(), 6);
    assert_eq!(robigo_kernels::parse_threads_spec(b"AUTO", || 3).unwrap(), 3);
    assert!(robigo_kernels::parse_threads_spec(b"0", || 8).is_err());
    assert!(robigo_kernels::parse_threads_spec(b"-2", || 8).is_err());
    assert!(robigo_kernels::parse_threads_spec(b"fast", || 8).is_err());

    assert_eq!(robigo_kernels::parse_par_min(b"").unwrap(), None);
    assert_eq!(robigo_kernels::parse_par_min(b"1").unwrap(), Some(1));
    assert_eq!(robigo_kernels::parse_par_min(b"65536").unwrap(), Some(65536));
    assert!(robigo_kernels::parse_par_min(b"0").is_err());
    assert!(robigo_kernels::parse_par_min(b"abc").is_err());
}

#[test]
fn fp_env_propagates_to_workers() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let main_env = fp::FpEnv::capture();
    robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
    robigo_kernels::pool::parallel_scope(4, |_wid, _nw| {
        assert_eq!(fp::FpEnv::capture(), main_env);
    });
}

#[test]
fn binary_arith_and_pow_bit_identical_169x169() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (xs, ys) = special_pair_vectors();
    let n = xs.len();

    for op in [VecOp::Add, VecOp::Sub, VecOp::Mul, VecOp::Div] {
        for x_dest in [true, false] {
            // 1. Equal-length uninit
            robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
            let mut seq_buf = vec![MaybeUninit::<f64>::uninit(); n];
            let (seq, _) = elem::real_binary_eq_uninit(op, &xs, &ys, &mut seq_buf, x_dest, None);

            robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
            let mut par_buf = vec![MaybeUninit::<f64>::uninit(); n];
            let (par, _) = elem::real_binary_eq_uninit(op, &xs, &ys, &mut par_buf, x_dest, None);
            assert_bits_eq(par, seq, &format!("eq_uninit {op:?} x_dest={x_dest}"));

            // 2. In-place eq (both dst_is_x = true and false)
            for dst_is_x in [true, false] {
                robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
                let mut seq_dst = if dst_is_x { xs.clone() } else { ys.clone() };
                let other = if dst_is_x { &ys } else { &xs };
                elem::real_binary_inplace(op, &mut seq_dst, other, dst_is_x, x_dest, None);

                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                let mut par_dst = if dst_is_x { xs.clone() } else { ys.clone() };
                elem::real_binary_inplace(op, &mut par_dst, other, dst_is_x, x_dest, None);
                assert_bits_eq(&par_dst, &seq_dst, &format!("inplace_eq {op:?} dst_is_x={dst_is_x} x_dest={x_dest}"));
            }

            // 3. Scalar right & left (every special scalar)
            for &s in &special_values() {
                let sub = &xs[..169 * 3];
                robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
                let mut seq_r = vec![MaybeUninit::<f64>::uninit(); sub.len()];
                let (sr, _) = elem::real_binary_scalar_r_uninit(op, sub, s, &mut seq_r, x_dest, None);
                let mut seq_l = vec![MaybeUninit::<f64>::uninit(); sub.len()];
                let (sl, _) = elem::real_binary_scalar_l_uninit(op, s, sub, &mut seq_l, x_dest, None);
                let mut seq_ip = sub.to_vec();
                elem::real_binary_inplace(op, &mut seq_ip, &[s], true, x_dest, None);

                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                let mut par_r = vec![MaybeUninit::<f64>::uninit(); sub.len()];
                let (pr, _) = elem::real_binary_scalar_r_uninit(op, sub, s, &mut par_r, x_dest, None);
                let mut par_l = vec![MaybeUninit::<f64>::uninit(); sub.len()];
                let (pl, _) = elem::real_binary_scalar_l_uninit(op, s, sub, &mut par_l, x_dest, None);
                let mut par_ip = sub.to_vec();
                elem::real_binary_inplace(op, &mut par_ip, &[s], true, x_dest, None);

                assert_bits_eq(pr, sr, &format!("scalar_r {op:?} s={s:?}"));
                assert_bits_eq(pl, sl, &format!("scalar_l {op:?} s={s:?}"));
                assert_bits_eq(&par_ip, &seq_ip, &format!("inplace_scalar {op:?} s={s:?}"));
            }

            // 4. General recycling with non-multiple lengths (absolute cursors)
            let short_y = &ys[..17];
            robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
            let mut seq_rec = vec![0.0f64; 1003];
            elem::real_binary_recycle(op, &xs[..1003], short_y, &mut seq_rec, x_dest, None);

            robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
            let mut par_rec = vec![0.0f64; 1003];
            elem::real_binary_recycle(op, &xs[..1003], short_y, &mut par_rec, x_dest, None);
            assert_bits_eq(&par_rec, &seq_rec, &format!("recycle {op:?} x_dest={x_dest}"));
        }
    }

    // 5. Pow (`^`) including `(-Inf)^y` accuracy-loss counts across chunk boundaries
    let mut pow_xs = xs.clone();
    let mut pow_ys = ys.clone();
    for k in [0usize, 13, 169, 7140, 14280, 21420, n - 1] {
        pow_xs[k] = f64::NEG_INFINITY;
        pow_ys[k] = 1e20;
    }
    robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
    let mut seq_pow = vec![0.0f64; n];
    let (seq_lost, _) = elem::real_pow(&pow_xs, &pow_ys, &mut seq_pow, None);
    assert!(seq_lost >= 7);

    robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
    let mut par_pow = vec![0.0f64; n];
    let (par_lost, _) = elem::real_pow(&pow_xs, &pow_ys, &mut par_pow, None);
    assert_eq!(par_lost, seq_lost, "pow accuracy-loss warning count must match");
    assert_bits_eq(&par_pow, &seq_pow, "pow 169x169");
}

#[test]
fn unary_math1_and_norm_bit_identical_169x169() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut xs, ys) = special_pair_vectors();
    // Mix in sub-epsilon values and finite positives/negatives across chunk boundaries.
    for (i, v) in xs.iter_mut().enumerate() {
        if i % 19 == 0 {
            *v = (i as f64 - 5000.0) * 1e-10;
        } else if i % 23 == 0 {
            *v = ((i as f64) * 0.013).sin() * 5.0;
        }
    }
    let n = xs.len();

    for op in [elem::Math1Op::Sqrt, elem::Math1Op::Exp, elem::Math1Op::Log, elem::Math1Op::Log1p, elem::Math1Op::Abs] {
        robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
        let mut seq_buf = vec![MaybeUninit::<f64>::uninit(); n];
        let (seq, seq_na, _) = elem::math1_uninit(op, &xs, &mut seq_buf, None);
        let mut seq_ip = xs.clone();
        let (seq_ip_na, _) = elem::math1_inplace(op, &mut seq_ip, None);

        robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
        let mut par_buf = vec![MaybeUninit::<f64>::uninit(); n];
        let (par, par_na, _) = elem::math1_uninit(op, &xs, &mut par_buf, None);
        let mut par_ip = xs.clone();
        let (par_ip_na, _) = elem::math1_inplace(op, &mut par_ip, None);

        assert_eq!(par_na, seq_na, "math1 {op:?} naflag mismatch");
        assert_eq!(par_ip_na, seq_ip_na, "math1_inplace {op:?} naflag mismatch");
        assert_bits_eq(par, seq, &format!("math1_uninit {op:?}"));
        assert_bits_eq(&par_ip, &seq_ip, &format!("math1_inplace {op:?}"));
    }

    // dnorm and pnorm with recycled parameters across special values.
    let mu = &ys[..19];
    let sigma = [1.0, 0.0, -1.0, 2.5, f64::INFINITY, NA_REAL, f64::NAN];
    for give_log in [false, true] {
        robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
        let mut seq_d = vec![0.0f64; n];
        let (seq_na, _) = elem::dnorm_real(&xs, mu, &sigma, give_log, &mut seq_d, None);

        robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
        let mut par_d = vec![0.0f64; n];
        let (par_na, _) = elem::dnorm_real(&xs, mu, &sigma, give_log, &mut par_d, None);
        assert_eq!(par_na, seq_na, "dnorm naflag mismatch");
        assert_bits_eq(&par_d, &seq_d, &format!("dnorm give_log={give_log}"));
    }
    for lower_tail in [true, false] {
        for log_p in [false, true] {
            robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
            let mut seq_p = vec![0.0f64; n];
            let (seq_na, _) = elem::pnorm_real(&xs, mu, &sigma, lower_tail, log_p, &mut seq_p, None);

            robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
            let mut par_p = vec![0.0f64; n];
            let (par_na, _) = elem::pnorm_real(&xs, mu, &sigma, lower_tail, log_p, &mut par_p, None);
            assert_eq!(par_na, seq_na, "pnorm naflag mismatch");
            assert_bits_eq(&par_p, &seq_p, &format!("pnorm lower={lower_tail} log_p={log_p}"));
        }
    }
}

#[test]
fn blas_dgemm_and_dsyrk_bit_identical_across_modes_and_specials() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let vals = special_values();

    // 1. Finite matrices crossing AVX2 microkernel & panel boundaries (Exact + Fast)
    for &(m, n, k) in &[(13, 13, 13), (17, 29, 23), (105, 137, 41)] {
        for mode in [BlasMode::Finite, BlasMode::Fast] {
            for t in [Trans::NN, Trans::TN, Trans::NT] {
                let (a_len, lda) = match t {
                    Trans::NN | Trans::NT => (m * k, m),
                    Trans::TN => (k * m, k),
                };
                let (b_len, ldb) = match t {
                    Trans::NN | Trans::TN => (k * n, k),
                    Trans::NT => (n * k, n),
                };
                let a: Vec<f64> = (0..a_len).map(|i| ((i as f64) * 0.173 + 0.1).sin()).collect();
                let b: Vec<f64> = (0..b_len).map(|i| ((i as f64) * 0.291 - 0.2).cos()).collect();

                robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
                let mut seq = vec![0.0f64; m * n];
                blas::dgemm(mode, t, m, n, k, &a, lda, &b, ldb, &mut seq, m, None);

                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                let mut par = vec![0.0f64; m * n];
                blas::dgemm(mode, t, m, n, k, &a, lda, &b, ldb, &mut par, m, None);
                assert_bits_eq(&par, &seq, &format!("dgemm {mode:?} {t:?} {m}x{n}x{k}"));
            }
        }
    }

    // 2. Non-finite 13×13 special-value matrices (BlasMode::Full, NaN payload preservation)
    let m = 13usize;
    let n = 13usize;
    let k = 13usize;
    let a: Vec<f64> = (0..m * k).map(|idx| vals[(idx + idx / 13) % 13]).collect();
    let b: Vec<f64> = (0..k * n).map(|idx| vals[(idx * 5 + 3) % 13]).collect();
    for t in [Trans::NN, Trans::TN, Trans::NT] {
        robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
        let mut seq = vec![0.0f64; m * n];
        blas::dgemm(BlasMode::Full, t, m, n, k, &a, m, &b, k, &mut seq, m, None);

        robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
        let mut par = vec![0.0f64; m * n];
        blas::dgemm(BlasMode::Full, t, m, n, k, &a, m, &b, k, &mut par, m, None);
        assert_bits_eq(&par, &seq, &format!("dgemm Full special {t:?}"));
    }

    // 3. dsyrk_upper (Finite, Fast, and Full with specials)
    for &(n, k) in &[(13, 13), (31, 19), (133, 45)] {
        for mode in [BlasMode::Finite, BlasMode::Fast, BlasMode::Full] {
            for trans in [false, true] {
                let lda = if trans { k } else { n };
                let a: Vec<f64> = if mode == BlasMode::Full {
                    (0..n * k).map(|i| vals[(i * 3 + i / 7) % 13]).collect()
                } else {
                    (0..n * k).map(|i| ((i as f64) * 0.193).sin()).collect()
                };
                robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
                let mut seq = vec![0.0f64; n * n];
                blas::dsyrk_upper(mode, trans, n, k, &a, lda, &mut seq, n, None);

                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                let mut par = vec![0.0f64; n * n];
                blas::dsyrk_upper(mode, trans, n, k, &a, lda, &mut par, n, None);
                assert_bits_eq(&par, &seq, &format!("dsyrk_upper {mode:?} trans={trans} {n}x{k}"));
            }
        }
    }
}

#[test]
fn colsums_and_rowsums_bit_identical_exact_and_fast() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let vals = special_values();

    // Test matrices:
    // - 169×169 filled with special values + cancellation triples (1e16, 1, -1e16)
    // - 1050×19 crossing ROW_TILE=1024 boundary
    for &(n, p) in &[(169usize, 169usize), (1050, 19), (19, 1050)] {
        let data: Vec<f64> = (0..n * p)
            .map(|idx| match idx % 17 {
                0 => 1e16,
                1 => 1.0,
                2 => -1e16,
                _ => vals[(idx * 7 + idx / n) % 13],
            })
            .collect();

        for keep_na in [true, false] {
            for mean in [false, true] {
                // Exact (LDouble) colSums/colMeans & rowSums/rowMeans
                robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
                let mut seq_c_ex = vec![0.0f64; p];
                colsum::col_sums_real::<LDouble>(&data, n, p, keep_na, mean, &mut seq_c_ex, None);
                let mut seq_r_ex = vec![0.0f64; n];
                colsum::row_sums_real::<LDouble>(&data, n, p, keep_na, mean, &mut seq_r_ex, None);

                // Fast (f64)
                let mut seq_c_fa = vec![0.0f64; p];
                colsum::col_sums_real::<f64>(&data, n, p, keep_na, mean, &mut seq_c_fa, None);
                let mut seq_r_fa = vec![0.0f64; n];
                colsum::row_sums_real::<f64>(&data, n, p, keep_na, mean, &mut seq_r_fa, None);

                robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
                let mut par_c_ex = vec![0.0f64; p];
                colsum::col_sums_real::<LDouble>(&data, n, p, keep_na, mean, &mut par_c_ex, None);
                let mut par_r_ex = vec![0.0f64; n];
                colsum::row_sums_real::<LDouble>(&data, n, p, keep_na, mean, &mut par_r_ex, None);
                let mut par_c_fa = vec![0.0f64; p];
                colsum::col_sums_real::<f64>(&data, n, p, keep_na, mean, &mut par_c_fa, None);
                let mut par_r_fa = vec![0.0f64; n];
                colsum::row_sums_real::<f64>(&data, n, p, keep_na, mean, &mut par_r_fa, None);

                assert_bits_eq(
                    &par_c_ex,
                    &seq_c_ex,
                    &format!("col_real LDouble {n}x{p} keep_na={keep_na} mean={mean}"),
                );
                assert_bits_eq(
                    &par_r_ex,
                    &seq_r_ex,
                    &format!("row_real LDouble {n}x{p} keep_na={keep_na} mean={mean}"),
                );
                assert_bits_eq(&par_c_fa, &seq_c_fa, &format!("col_real f64 {n}x{p} keep_na={keep_na} mean={mean}"));
                assert_bits_eq(&par_r_fa, &seq_r_fa, &format!("row_real f64 {n}x{p} keep_na={keep_na} mean={mean}"));
            }
        }
    }

    // Integer & complex matrices
    let (n, p) = (173usize, 131usize);
    let ints: Vec<i32> = (0..n * p).map(|i| if i % 41 == 0 { i32::MIN } else { (i as i32 % 97) - 48 }).collect();
    let cplx: Vec<(f64, f64)> = (0..n * p).map(|i| (vals[i % 13], vals[(i * 5 + 1) % 13])).collect();
    for keep_na in [true, false] {
        for mean in [false, true] {
            robigo_kernels::configure(Config { threads: 1, par_min: Some(1) });
            let mut seq_ic = vec![0.0f64; p];
            let mut seq_ir = vec![0.0f64; n];
            colsum::col_sums_map_i32::<LDouble, i32>(&ints, n, p, keep_na, mean, |v| v, &mut seq_ic, None);
            colsum::row_sums_map_i32::<LDouble, i32>(&ints, n, p, keep_na, mean, |v| v, &mut seq_ir, None);
            let (mut seq_cre, mut seq_cim) = (vec![0.0f64; p], vec![0.0f64; p]);
            let (mut seq_rre, mut seq_rim) = (vec![0.0f64; n], vec![0.0f64; n]);
            colsum::col_sums_map_cplx::<LDouble, (f64, f64)>(
                &cplx,
                n,
                p,
                keep_na,
                mean,
                |z| z,
                &mut seq_cre,
                &mut seq_cim,
                None,
            );
            colsum::row_sums_map_cplx::<LDouble, (f64, f64)>(
                &cplx,
                n,
                p,
                keep_na,
                mean,
                |z| z,
                &mut seq_rre,
                &mut seq_rim,
                None,
            );

            robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
            let mut par_ic = vec![0.0f64; p];
            let mut par_ir = vec![0.0f64; n];
            colsum::col_sums_map_i32::<LDouble, i32>(&ints, n, p, keep_na, mean, |v| v, &mut par_ic, None);
            colsum::row_sums_map_i32::<LDouble, i32>(&ints, n, p, keep_na, mean, |v| v, &mut par_ir, None);
            let (mut par_cre, mut par_cim) = (vec![0.0f64; p], vec![0.0f64; p]);
            let (mut par_rre, mut par_rim) = (vec![0.0f64; n], vec![0.0f64; n]);
            colsum::col_sums_map_cplx::<LDouble, (f64, f64)>(
                &cplx,
                n,
                p,
                keep_na,
                mean,
                |z| z,
                &mut par_cre,
                &mut par_cim,
                None,
            );
            colsum::row_sums_map_cplx::<LDouble, (f64, f64)>(
                &cplx,
                n,
                p,
                keep_na,
                mean,
                |z| z,
                &mut par_rre,
                &mut par_rim,
                None,
            );

            assert_bits_eq(&par_ic, &seq_ic, "col_i32");
            assert_bits_eq(&par_ir, &seq_ir, "row_i32");
            assert_bits_eq(&par_cre, &seq_cre, "col_cplx_re");
            assert_bits_eq(&par_cim, &seq_cim, "col_cplx_im");
            assert_bits_eq(&par_rre, &seq_rre, "row_cplx_re");
            assert_bits_eq(&par_rim, &seq_rim, "row_cplx_im");
        }
    }
}

#[test]
fn interrupt_cancellation_stops_parallel_kernels() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });
    let cancel = AtomicBool::new(true);

    let a = vec![1.0f64; 1024];
    let mut out = vec![MaybeUninit::<f64>::uninit(); 1024];
    let (init, cancelled) = elem::real_binary_eq_uninit(VecOp::Add, &a, &a, &mut out, true, Some(&cancel));
    assert!(cancelled);
    // Uninit buffer must still be 100% initialized (filled with 0.0 on cancel).
    assert!(init.iter().all(|&v| v == 0.0));

    let mut c = vec![0.0f64; 64 * 64];
    let m = vec![1.0f64; 64 * 64];
    assert!(blas::dgemm(BlasMode::Finite, Trans::NN, 64, 64, 64, &m, 64, &m, 64, &mut c, 64, Some(&cancel)));

    let mut cs = vec![0.0f64; 64];
    assert!(colsum::col_sums_real::<LDouble>(&m, 64, 64, true, false, &mut cs, Some(&cancel)));

    cancel.store(false, Ordering::Relaxed);
    assert!(!colsum::col_sums_real::<LDouble>(&m, 64, 64, true, false, &mut cs, Some(&cancel)));
}

#[test]
fn reentrant_parallel_scope_falls_back_sequentially() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    robigo_kernels::configure(Config { threads: 4, par_min: Some(1) });

    let outer_calls = AtomicUsize::new(0);
    let inner_calls = AtomicUsize::new(0);
    robigo_kernels::pool::parallel_scope(4, |_wid, nw| {
        assert_eq!(nw, 4);
        outer_calls.fetch_add(1, Ordering::Relaxed);
        robigo_kernels::pool::parallel_scope(4, |inner_wid, inner_nw| {
            assert_eq!(inner_wid, 0);
            assert_eq!(inner_nw, 1);
            inner_calls.fetch_add(1, Ordering::Relaxed);
        });
    });
    assert_eq!(outer_calls.load(Ordering::Relaxed), 4);
    assert_eq!(inner_calls.load(Ordering::Relaxed), 4);
}

#[test]
fn r_pow_small_integer_exponents_match_gnur_462() {
    let _g = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Issue #1415: GNU R 4.6.2 R_pow uses x*x*x and x*x*x*x for -11 <= x <= 11.
    let (v4, l4) = elem::r_pow_lost(0.1, 4.0);
    assert!(!l4);
    assert_eq!(v4.to_bits(), (0.1_f64 * 0.1 * 0.1 * 0.1).to_bits());
    assert_eq!(v4.to_bits(), 0x3f1a_36e2_eb1c_432f);

    let (v3, l3) = elem::r_pow_lost(0.3, 3.0);
    assert!(!l3);
    assert_eq!(v3.to_bits(), (0.3_f64 * 0.3 * 0.3).to_bits());
    assert_eq!(v3.to_bits(), 0x3f9b_a5e3_53f7_ced9);

    let xs = [
        -12.1,
        (-11.0_f64).next_down(),
        -11.0,
        -7.3,
        -0.3,
        -0.1,
        -0.0,
        0.0,
        0.1,
        0.3,
        3.7,
        11.0,
        11.0_f64.next_up(),
        12.1,
        NA_REAL,
    ];
    for &x in &xs {
        for &y in &[3.0, 4.0] {
            let (got, lost) = elem::r_pow_lost(x, y);
            assert!(!lost);
            if x.is_nan() {
                assert!(got.is_nan());
                assert_eq!(got.to_bits(), x.to_bits() | (1u64 << 51), "quieted NA/NaN payload for {x:?}^{y}");
            } else if x == 0.0 {
                assert_eq!(got.to_bits(), 0.0_f64.to_bits(), "(-0.0)^{y} must be +0.0");
            } else if (-11.0..=11.0).contains(&x) {
                let want = if y == 4.0 { x * x * x * x } else { x * x * x };
                assert_eq!(got.to_bits(), want.to_bits(), "{x}^{y}");
            } else {
                assert_eq!(got.to_bits(), x.powf(y).to_bits(), "{x}^{y}");
            }
        }
    }

    // Vectorized real_pow matches scalar r_pow_lost for scalar-right y = 3, 4 and equal-length.
    robigo_kernels::configure(Config { threads: 2, par_min: Some(1) });
    for &y in &[3.0, 4.0] {
        let mut out_scalar_r = vec![0.0; xs.len()];
        let (lost, cancelled) = elem::real_pow(&xs, &[y], &mut out_scalar_r, None);
        assert_eq!(lost, 0);
        assert!(!cancelled);
        let ys = vec![y; xs.len()];
        let mut out_eq = vec![0.0; xs.len()];
        elem::real_pow(&xs, &ys, &mut out_eq, None);
        let expected: Vec<f64> = xs.iter().map(|&x| elem::r_pow_lost(x, y).0).collect();
        assert_bits_eq(&out_scalar_r, &expected, &format!("real_pow scalar_r y={y}"));
        assert_bits_eq(&out_eq, &expected, &format!("real_pow eq y={y}"));
    }
}
