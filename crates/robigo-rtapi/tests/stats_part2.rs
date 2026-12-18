//! Integration tests for `pkgs::stats_part2` (Wave 8D-2b: 28 C files + 14 Fortran wrappers).
//!
//! Invokes the ported `extern "C" fn` entry points directly through `Cx::call_native65`
//! (the exact ABI path used by `.Call`, `.C`, and `.Fortran`) and verifies parity
//! against GNU R reference values, error handling, and `ROBIGO_GC_MOVE=young:16` safety.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]
#![allow(clippy::undocumented_unsafe_blocks)]

use robigo_rtcore::{Cx, OwnedIsolate, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{CString, c_int, c_void};

fn find_entry(table: &[(&[u8], *const c_void, i32)], name: &[u8]) -> (*const c_void, i32) {
    table
        .iter()
        .find(|&&(n, _, _)| n == name)
        .map(|&(_, f, a)| (f, a))
        .unwrap_or_else(|| panic!("missing entry {:?}", std::str::from_utf8(name)))
}

fn call_sym<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8], args: &[Root<'_>]) -> RResult<Root<'s>> {
    let (_, call_tbl, _, _) = robigo_rtapi::stats_part2_tables();
    let (fun, arity) = find_entry(call_tbl, name);
    assert_eq!(arity as usize, args.len(), "arity mismatch for {:?}", std::str::from_utf8(name));
    let mut raw = [std::ptr::null_mut(); 65];
    for (i, a) in args.iter().enumerate() {
        raw[i] = a.bind(cx).sexp().as_ptr().cast();
    }
    let nil = s.root(cx, cx.nil());
    let ret = unsafe { cx.call_native65(nil, nil, fun, &mut raw, args.len(), robigo_rtcore::Ret65::Object) }?;
    let sp = unsafe { Sexp::from_ptr(ret.cast()) };
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

fn call_c_raw(cx: &mut Cx, s: Scope<'_>, name: &[u8], ptrs: &mut [*mut c_void]) -> RResult<()> {
    let (c_tbl, _, _, _) = robigo_rtapi::stats_part2_tables();
    let (fun, arity) = find_entry(c_tbl, name);
    assert_eq!(arity as usize, ptrs.len(), "arity mismatch for {:?}", std::str::from_utf8(name));
    let mut buf = [std::ptr::null_mut(); 65];
    buf[..ptrs.len()].copy_from_slice(ptrs);
    let nil = s.root(cx, cx.nil());
    unsafe { cx.call_native65(nil, nil, fun, &mut buf, ptrs.len(), robigo_rtcore::Ret65::Void) }?;
    Ok(())
}

fn call_fort_raw(cx: &mut Cx, s: Scope<'_>, name: &[u8], ptrs: &mut [*mut c_void]) -> RResult<()> {
    let (_, _, fort_tbl, _) = robigo_rtapi::stats_part2_tables();
    let (fun, arity) = find_entry(fort_tbl, name);
    assert_eq!(arity as usize, ptrs.len(), "arity mismatch for {:?}", std::str::from_utf8(name));
    let mut buf = [std::ptr::null_mut(); 65];
    buf[..ptrs.len()].copy_from_slice(ptrs);
    let nil = s.root(cx, cx.nil());
    unsafe { cx.call_native65(nil, nil, fun, &mut buf, ptrs.len(), robigo_rtcore::Ret65::Void) }?;
    Ok(())
}

fn mk_real<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[f64]) -> Root<'s> {
    let sp = {
        let mut v = cx.alloc_rooted::<f64>(vals.len()).unwrap();
        v.as_mut_slice().copy_from_slice(vals);
        v.finish().as_ref().sexp()
    };
    s.root(cx, unsafe { Ref::from_sexp(sp, cx) })
}

fn mk_int<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[i32]) -> Root<'s> {
    let sp = {
        let mut v = cx.alloc_rooted::<i32>(vals.len()).unwrap();
        v.as_mut_slice().copy_from_slice(vals);
        v.finish().as_ref().sexp()
    };
    s.root(cx, unsafe { Ref::from_sexp(sp, cx) })
}

fn mk_lgl<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[bool]) -> Root<'s> {
    let sp = {
        let mut v = cx.alloc_rooted::<robigo_rtcore::Lgl>(vals.len()).unwrap();
        for (dst, &b) in v.as_mut_slice().iter_mut().zip(vals.iter()) {
            *dst = robigo_rtcore::Lgl(i32::from(b));
        }
        v.finish().as_ref().sexp()
    };
    s.root(cx, unsafe { Ref::from_sexp(sp, cx) })
}

fn mk_real_mat<'s>(cx: &mut Cx, s: Scope<'s>, nrow: i32, ncol: i32, vals: &[f64]) -> Root<'s> {
    let r = mk_real(cx, s, vals);
    let d = mk_int(cx, s, &[nrow, ncol]);
    robigo_rtbuiltins::attrib::set_attrib(cx, r, b"dim", d).unwrap();
    r
}

fn mk_int_mat<'s>(cx: &mut Cx, s: Scope<'s>, nrow: i32, ncol: i32, vals: &[i32]) -> Root<'s> {
    let r = mk_int(cx, s, vals);
    let d = mk_int(cx, s, &[nrow, ncol]);
    robigo_rtbuiltins::attrib::set_attrib(cx, r, b"dim", d).unwrap();
    r
}

fn mk_empty_list<'s>(cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
    let sp = cx.alloc_rooted::<Ref<'_>>(0).unwrap().finish().as_ref().sexp();
    s.root(cx, unsafe { Ref::from_sexp(sp, cx) })
}

fn get_reals(cx: &Cx, r: Root<'_>) -> Vec<f64> {
    let v = r.bind(cx).as_vector::<f64>().expect("expected REALSXP");
    (0..v.len()).map(|i| v.get(i)).collect()
}

fn get_ints(cx: &Cx, r: Root<'_>) -> Vec<i32> {
    let v = r.bind(cx).as_vector::<i32>().expect("expected INTSXP");
    (0..v.len()).map(|i| v.get(i)).collect()
}

fn assert_close(a: f64, b: f64, tol: f64, label: &str) {
    assert!(
        (a - b).abs() <= tol,
        "{label}: got {a:.17}, expected {b:.17} (diff = {:.3e}, tol = {tol:.1e})",
        (a - b).abs()
    );
}

fn assert_vec_close(got: &[f64], exp: &[f64], tol: f64, label: &str) {
    assert_eq!(got.len(), exp.len(), "{label}: length mismatch");
    for (i, (&a, &b)) in got.iter().zip(exp.iter()).enumerate() {
        assert_close(a, b, tol, &format!("{label}[{i}]"));
    }
}

fn with_iso(f: impl FnOnce(&mut Cx, Scope<'_>)) {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    robigo_rtapi::install(cx);
    cx.scope(|cx, s| f(cx, s));
}

fn set_seed(cx: &mut Cx, seed: i32) {
    robigo_rtbuiltins::rng::with_rng(cx, |r| {
        let _ = r.init(robigo_numerics::rng::RngKind::MersenneTwister, seed as u32, &mut || unreachable!("no fix-up"));
    });
    robigo_rtbuiltins::rng::put_rng_state(cx).unwrap();
}

#[test]
fn tables_match_init_c_entries() {
    let (c, call, fort, ext) = robigo_rtapi::stats_part2_tables();
    fn pairs<'a>(tbl: &[(&'a [u8], *const c_void, i32)]) -> Vec<(&'a [u8], i32)> {
        tbl.iter().map(|&(name, _, arity)| (name, arity)).collect()
    }

    let expected_c: &[(&[u8], i32)] = &[
        (b"loess_raw", 24),
        (b"loess_dfit", 13),
        (b"loess_dfitse", 16),
        (b"loess_ifit", 8),
        (b"loess_ise", 15),
        (b"multi_burg", 11),
        (b"multi_yw", 10),
        (b"HoltWinters", 17),
        (b"kmeans_Lloyd", 9),
        (b"kmeans_MacQueen", 9),
    ];
    let expected_call: &[(&[u8], i32)] = &[
        (b"cutree", 2),
        (b"setup_starma", 8),
        (b"free_starma", 1),
        (b"set_trans", 2),
        (b"arma0fa", 2),
        (b"get_s2", 1),
        (b"get_resid", 1),
        (b"Dotrans", 2),
        (b"arma0_kfore", 4),
        (b"Starma_method", 2),
        (b"Invtrans", 2),
        (b"Gradtrans", 2),
        (b"ARMAtoMA", 3),
        (b"KalmanLike", 5),
        (b"KalmanFore", 3),
        (b"KalmanSmooth", 3),
        (b"ARIMA_undoPars", 2),
        (b"ARIMA_transPars", 3),
        (b"ARIMA_Invtrans", 2),
        (b"ARIMA_Gradtrans", 2),
        (b"ARIMA_Like", 4),
        (b"ARIMA_CSS", 6),
        (b"TSconv", 2),
        (b"getQ0", 2),
        (b"getQ0bis", 3),
        (b"port_ivset", 3),
        (b"port_nlminb", 9),
        (b"port_nlsb", 7),
        (b"rWishart", 3),
        (b"Cdqrls", 4),
        (b"Cdist", 4),
        (b"cfilter", 4),
        (b"rfilter", 3),
        (b"DoubleCentre", 1),
        (b"influence", 3),
        (b"pkolmogorov_two_exact", 2),
        (b"pkolmogorov_two_limit", 3),
        (b"psmirnov_exact", 6),
        (b"pAnsari", 3),
        (b"qAnsari", 3),
        (b"pKendall", 2),
        (b"pRho", 3),
        (b"SWilk", 1),
        (b"acf", 3),
        (b"pacf1", 2),
        (b"ar2ma", 2),
        (b"Burg", 2),
        (b"intgrt_vec", 3),
        (b"pp_sum", 2),
        (b"Fexact", 4),
        (b"Fisher_sim", 3),
        (b"chisq_sim", 4),
        (b"d2x2xk", 5),
        (b"Smirnov_sim", 4),
        (b"dpermdist1", 1),
        (b"dpermdist2", 2),
    ];
    let expected_fort: &[(&[u8], i32)] = &[
        (b"lowesw", 4),
        (b"lowesp", 7),
        (b"setppr", 6),
        (b"smart", 16),
        (b"pppred", 5),
        (b"setsmu", 1),
        (b"rbart", 20),
        (b"bvalus", 7),
        (b"supsmu", 10),
        (b"hclust", 10),
        (b"hcass2", 6),
        (b"kmns", 17),
        (b"eureka", 6),
        (b"stl", 17),
    ];

    assert_eq!(pairs(c), expected_c, "Part 2 CEntries");
    assert_eq!(pairs(call), expected_call, "Part 2 CallEntries");
    assert_eq!(pairs(fort), expected_fort, "Part 2 FortEntries");
    assert!(ext.is_empty(), "Part 2 ExtEntries must be empty");
}

#[test]
fn group1_rank_and_exact_tests_parity() {
    with_iso(|cx, s| {
        // pAnsari / qAnsari
        let q = mk_real(cx, s, &[6.0, 10.0, 15.0, 20.0]);
        let m = mk_int(cx, s, &[4]);
        let n = mk_int(cx, s, &[5]);
        let res = call_sym(cx, s, b"pAnsari", &[q, m, n]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[0.007936507936507936, 0.3968253968253968, 0.9841269841269841, 1.0],
            1e-14,
            "pAnsari",
        );

        let p = mk_real(cx, s, &[0.0, 0.25, 0.5, 0.9, 1.0]);
        let res = call_sym(cx, s, b"qAnsari", &[p, m, n]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[6.0, 10.0, 11.0, 14.0, 16.0], 1e-14, "qAnsari");

        let bad_p = mk_real(cx, s, &[1.5]);
        assert!(call_sym(cx, s, b"qAnsari", &[bad_p, m, n]).is_err());

        // pKendall
        let qk = mk_real(cx, s, &[0.0, 3.0, 5.0, 10.0]);
        let nk = mk_int(cx, s, &[5]);
        let res = call_sym(cx, s, b"pKendall", &[qk, nk]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[0.008333333333333333, 0.24166666666666667, 0.5916666666666667, 1.0],
            1e-14,
            "pKendall",
        );

        // pRho (small exact & large Edgeworth)
        let s10 = mk_real(cx, s, &[10.0]);
        let n6 = mk_int(cx, s, &[6]);
        let l1 = mk_int(cx, s, &[1]);
        let l0 = mk_int(cx, s, &[0]);
        let r1 = call_sym(cx, s, b"pRho", &[s10, n6, l1]).unwrap();
        let r2 = call_sym(cx, s, b"pRho", &[s10, n6, l0]).unwrap();
        assert_close(get_reals(cx, r1)[0], 0.05138888888888889, 1e-14, "pRho small lower");
        assert_close(get_reals(cx, r2)[0], 0.9486111111111111, 1e-14, "pRho small upper");

        let s120 = mk_real(cx, s, &[120.0]);
        let n12 = mk_int(cx, s, &[12]);
        let r3 = call_sym(cx, s, b"pRho", &[s120, n12, l1]).unwrap();
        let r4 = call_sym(cx, s, b"pRho", &[s120, n12, l0]).unwrap();
        assert_close(get_reals(cx, r3)[0], 0.02442242915464787, 1e-14, "pRho large lower");
        assert_close(get_reals(cx, r4)[0], 0.9755775708453521, 1e-14, "pRho large upper");

        // SWilk
        let xs = mk_real(cx, s, &[0.1, 0.5, 0.8, 1.2, 1.5, 2.0, 2.3, 3.1]);
        let res = call_sym(cx, s, b"SWilk", &[xs]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.9801298274068806, 0.9635439453844428], 1e-13, "SWilk");

        // Fexact 2x2 and 3x3
        let t22 = mk_int_mat(cx, s, 2, 2, &[1, 9, 11, 3]);
        let pars = mk_real(cx, s, &[-1.0, 80.0, 1.0]);
        let ws = mk_int(cx, s, &[200_000]);
        let mult = mk_int(cx, s, &[30]);
        let res = call_sym(cx, s, b"Fexact", &[t22, pars, ws, mult]).unwrap();
        assert_close(get_reals(cx, res)[0], 0.0027594561852200545, 1e-13, "Fexact 2x2");

        let t33 = mk_int_mat(cx, s, 3, 3, &[1, 2, 3, 4, 1, 0, 0, 3, 2]);
        let res = call_sym(cx, s, b"Fexact", &[t33, pars, ws, mult]).unwrap();
        assert_close(get_reals(cx, res)[0], 0.10555714127142686, 1e-13, "Fexact 3x3");

        // d2x2xk
        let k2 = mk_int(cx, s, &[2]);
        let dm = mk_real(cx, s, &[5.0, 6.0]);
        let dn = mk_real(cx, s, &[5.0, 4.0]);
        let dt = mk_real(cx, s, &[4.0, 5.0]);
        let rn = mk_int(cx, s, &[9]);
        let res = call_sym(cx, s, b"d2x2xk", &[k2, dm, dn, dt, rn]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[
                0.0005668934240362809,
                0.011337868480725623,
                0.07936507936507939,
                0.2380952380952381,
                0.3412698412698412,
                0.2380952380952381,
                0.07936507936507938,
                0.011337868480725622,
                0.0005668934240362809,
            ],
            1e-14,
            "d2x2xk",
        );

        // dpermdist1 & dpermdist2
        let p1 = mk_int(cx, s, &[1, 2, 3, 4]);
        let res = call_sym(cx, s, b"dpermdist1", &[p1]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[0.0625, 0.0625, 0.0625, 0.125, 0.125, 0.125, 0.125, 0.125, 0.0625, 0.0625, 0.0625],
            1e-15,
            "dpermdist1",
        );
        let p2 = mk_int(cx, s, &[1, 2, 3, 4, 5]);
        let m2 = mk_int(cx, s, &[2]);
        let res = call_sym(cx, s, b"dpermdist2", &[p2, m2]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.0, 0.0, 0.1, 0.1, 0.2, 0.2, 0.2, 0.1, 0.1], 1e-15, "dpermdist2");

        // KS: pkolmogorov_two_exact, pkolmogorov_two_limit, psmirnov_exact
        let qks = mk_real(cx, s, &[0.1, 0.3, 0.5]);
        let n10 = mk_int(cx, s, &[10]);
        let res = call_sym(cx, s, b"pkolmogorov_two_exact", &[qks, n10]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.00036288, 0.7294644252, 0.99222259], 1e-12, "K2x");

        let qlim = mk_real(cx, s, &[0.5, 1.0, 1.5]);
        let tol = mk_real(cx, s, &[1e-6]);
        let res = call_sym(cx, s, b"pkolmogorov_two_limit", &[qlim, l1, tol]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[0.03605475633512492, 0.7300003283226202, 0.9777820373834748],
            1e-12,
            "K2l",
        );

        let qsm = mk_real(cx, s, &[0.2, 0.5]);
        let nil = s.root(cx, cx.nil());
        let res = call_sym(cx, s, b"psmirnov_exact", &[qsm, nk, n6, nil, l1, l1]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.0021645021645021645, 0.6428571428571428], 1e-14, "psmirnov_exact");

        // RNG-backed: Fisher_sim, chisq_sim, Smirnov_sim
        set_seed(cx, 42);
        let sr = mk_int(cx, s, &[5, 5]);
        let sc = mk_int(cx, s, &[4, 6]);
        let sb = mk_int(cx, s, &[3]);
        let res = call_sym(cx, s, b"Fisher_sim", &[sr, sc, sb]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[-5.662960480135945, -5.662960480135945, -4.969813299576],
            1e-12,
            "Fisher_sim",
        );

        set_seed(cx, 42);
        let exp_e = mk_real(cx, s, &[2.0, 2.0, 3.0, 3.0]);
        let res = call_sym(cx, s, b"chisq_sim", &[sr, sc, sb, exp_e]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[1.6666666666666665, 1.6666666666666665, 0.0], 1e-12, "chisq_sim");

        set_seed(cx, 42);
        let sr3 = mk_int(cx, s, &[2, 3, 5]);
        let res = call_sym(cx, s, b"Smirnov_sim", &[sr3, sc, sb, l1]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.8333333333333334, 0.41666666666666663, 0.5], 1e-12, "Smirnov_sim");
    });
}

#[test]
fn group2_time_series_parity() {
    with_iso(|cx, s| {
        // cfilter
        let x = mk_real(cx, s, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let flt = mk_real(cx, s, &[0.25, 0.5, 0.25]);
        let sides = mk_int(cx, s, &[2]);
        let circ = mk_lgl(cx, s, &[false]);
        let res = call_sym(cx, s, b"cfilter", &[x, flt, sides, circ]).unwrap();
        let rv = get_reals(cx, res);
        assert!(rv[0].is_nan() && rv[5].is_nan());
        assert_vec_close(&rv[1..5], &[2.0, 3.0, 4.0, 5.0], 1e-14, "cfilter");

        // rfilter
        let xr = mk_real(cx, s, &[1.0, 2.0, 3.0, 4.0]);
        let fr = mk_real(cx, s, &[0.5]);
        let out_r = mk_real(cx, s, &[0.0, 0.0, 0.0, 0.0, 0.0]);
        let res = call_sym(cx, s, b"rfilter", &[xr, fr, out_r]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.0, 1.0, 2.5, 4.25, 6.125], 1e-14, "rfilter");

        // acf & pacf1
        let xm = mk_real_mat(cx, s, 6, 1, &[1.0, 2.0, 3.0, 2.0, 1.0, 2.0]);
        let l3 = mk_int(cx, s, &[3]);
        let t_lgl = mk_lgl(cx, s, &[true]);
        let res = call_sym(cx, s, b"acf", &[xm, l3, t_lgl]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[1.0, 0.7826086956521738, 0.6086956521739131, 0.43478260869565216],
            1e-14,
            "acf",
        );

        let acf_v = mk_real(cx, s, &[1.0, 0.5, 0.25, 0.125]);
        let res = call_sym(cx, s, b"pacf1", &[acf_v, l3]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.5, 0.0, 0.0], 1e-14, "pacf1");

        // ARMAtoMA & ar2ma
        let ar = mk_real(cx, s, &[0.5, -0.2]);
        let ma = mk_real(cx, s, &[0.3]);
        let l5 = mk_int(cx, s, &[5]);
        let res = call_sym(cx, s, b"ARMAtoMA", &[ar, ma, l5]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.8, 0.2, -0.06, -0.07, -0.023], 1e-14, "ARMAtoMA");

        let res = call_sym(cx, s, b"ar2ma", &[ar, l5]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.5, 0.05, -0.075, -0.0475, -0.00875], 1e-14, "ar2ma");

        // TSconv, pp_sum, intgrt_vec
        let a = mk_real(cx, s, &[1.0, 2.0, 3.0]);
        let b = mk_real(cx, s, &[4.0, 5.0]);
        let res = call_sym(cx, s, b"TSconv", &[a, b]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[4.0, 13.0, 22.0, 15.0], 1e-14, "TSconv");

        let u = mk_real(cx, s, &[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);
        let l2 = mk_int(cx, s, &[2]);
        let res = call_sym(cx, s, b"pp_sum", &[u, l2]).unwrap();
        assert_close(get_reals(cx, res)[0], -3.1111111111111112, 1e-14, "pp_sum");

        let xi = mk_real(cx, s, &[10.0]);
        let l1 = mk_int(cx, s, &[1]);
        let res = call_sym(cx, s, b"intgrt_vec", &[a, xi, l1]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[10.0, 11.0, 13.0, 16.0], 1e-14, "intgrt_vec");

        // Burg
        let xb = mk_real(cx, s, &[1.0, 2.0, 1.0, 3.0, 2.0, 4.0, 3.0, 5.0]);
        let res = call_sym(cx, s, b"Burg", &[xb, l2]).unwrap();
        let var1 = {
            let lv = res.bind(cx).as_vector::<Ref<'_>>().unwrap();
            s.root(cx, lv.get(1))
        };
        assert_vec_close(&get_reals(cx, var1), &[8.625, 2.2882653061224496, 0.7753472640411097], 1e-13, "Burg var1");

        // getQ0, ARIMA_undoPars, ARIMA_CSS
        let res = call_sym(cx, s, b"getQ0", &[ar, ma]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[1.6890756302521008, 0.10924369747899158, 0.10924369747899158, 0.15756302521008403],
            1e-13,
            "getQ0",
        );

        let sin = mk_real(cx, s, &[0.5, 0.3]);
        let arma = mk_int(cx, s, &[1, 1, 0, 0, 1, 0, 0]);
        let res = call_sym(cx, s, b"ARIMA_undoPars", &[sin, arma]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[0.46211715726000974, 0.3], 1e-14, "ARIMA_undoPars");

        let ycss = mk_real(cx, s, &[1.0, 2.0, 1.5, 2.5, 2.0, 3.0, 2.5, 3.5]);
        let phi1 = mk_real(cx, s, &[0.5]);
        let f_lgl = mk_lgl(cx, s, &[false]);
        let res = call_sym(cx, s, b"ARIMA_CSS", &[ycss, arma, phi1, ma, l1, f_lgl]).unwrap();
        assert_close(get_reals(cx, res)[0], 1.9617467868767502, 1e-13, "ARIMA_CSS");

        // starma lifecycle: setup_starma -> arma0fa -> get_s2 -> get_resid -> free_starma
        let na = mk_int(cx, s, &[1, 0, 0, 0, 1]);
        let n8 = mk_int(cx, s, &[8]);
        let xreg = mk_real(cx, s, &[0.0]);
        let m0 = mk_int(cx, s, &[0]);
        let dt = mk_real(cx, s, &[0.01]);
        let ptr = call_sym(cx, s, b"setup_starma", &[na, ycss, n8, xreg, m0, dt, m0, l1]).unwrap();
        let ll = call_sym(cx, s, b"arma0fa", &[ptr, phi1]).unwrap();
        assert!(get_reals(cx, ll)[0].is_finite());
        let s2 = call_sym(cx, s, b"get_s2", &[ptr]).unwrap();
        assert!(get_reals(cx, s2)[0] > 0.0);
        let resid = call_sym(cx, s, b"get_resid", &[ptr]).unwrap();
        assert_eq!(get_reals(cx, resid).len(), 8);
        let _ = call_sym(cx, s, b"free_starma", &[ptr]).unwrap();

        // HoltWinters (.C): exact R buffer sizes — season has length (xl - start_time + 1 + period),
        // and s.start is a 1-element scalar when doseasonal == 0 even if period > 1.
        let hw_x = [10.0, 12.0, 13.0, 16.0, 19.0, 23.0];
        let mut xl = hw_x.len() as c_int;
        let mut alpha = 0.5;
        let mut beta = 0.3;
        let mut gamma = 0.0;
        let mut start_time: c_int = 2;
        let mut seasonal: c_int = 1;
        let mut period: c_int = 4;
        let mut dotrend: c_int = 1;
        let mut doseasonal: c_int = 0;
        let mut a0 = 10.0;
        let mut b0 = 2.0;
        let mut s0 = [0.0]; // scalar placeholder for gamma = FALSE with period = 4
        let mut sse: f64 = 0.0;
        let mut level = [0.0; 6];
        let mut trend = [0.0; 6];
        let mut season = [0.0; 9]; // xl - start_time + 1 + period = 6 - 2 + 1 + 4 = 9
        let mut ptrs: [*mut c_void; 17] = [
            hw_x.as_ptr() as *mut c_void,
            (&mut xl) as *mut c_int as *mut c_void,
            (&mut alpha) as *mut f64 as *mut c_void,
            (&mut beta) as *mut f64 as *mut c_void,
            (&mut gamma) as *mut f64 as *mut c_void,
            (&mut start_time) as *mut c_int as *mut c_void,
            (&mut seasonal) as *mut c_int as *mut c_void,
            (&mut period) as *mut c_int as *mut c_void,
            (&mut dotrend) as *mut c_int as *mut c_void,
            (&mut doseasonal) as *mut c_int as *mut c_void,
            (&mut a0) as *mut f64 as *mut c_void,
            (&mut b0) as *mut f64 as *mut c_void,
            s0.as_mut_ptr() as *mut c_void,
            (&mut sse) as *mut f64 as *mut c_void,
            level.as_mut_ptr() as *mut c_void,
            trend.as_mut_ptr() as *mut c_void,
            season.as_mut_ptr() as *mut c_void,
        ];
        call_c_raw(cx, s, b"HoltWinters", &mut ptrs).unwrap();
        assert!(sse > 0.0 && sse.is_finite());

        // HoltWinters (.C) with seasonality enabled (`doseasonal = 1, period = 4`),
        // exercising the exact `len_r + period` seasonal output slice.
        let hw_sx = [10.0, 12.0, 8.0, 11.0, 11.0, 13.0, 9.0, 12.0];
        let mut s_xl = hw_sx.len() as c_int;
        let mut s_alpha = 0.4;
        let mut s_beta = 0.2;
        let mut s_gamma = 0.3;
        let mut s_st: c_int = 5; // start after 1st period (len_r = 8 - 5 + 1 = 4)
        let mut s_seas_kind: c_int = 1; // additive
        let mut s_per: c_int = 4;
        let mut s_dotrend: c_int = 1;
        let mut s_doseas: c_int = 1;
        let mut s_a0 = 10.25;
        let mut s_b0 = 0.25;
        let mut s_s0 = [-0.25, 1.75, -2.25, 0.75];
        let mut s_sse: f64 = 0.0;
        let mut s_level = [0.0; 5]; // len_r + 1 = 5
        let mut s_trend = [0.0; 5]; // len_r + 1 = 5
        let mut s_season = [0.0f64; 8]; // len_r + period = 4 + 4 = 8
        let mut s_ptrs: [*mut c_void; 17] = [
            hw_sx.as_ptr() as *mut c_void,
            (&mut s_xl) as *mut c_int as *mut c_void,
            (&mut s_alpha) as *mut f64 as *mut c_void,
            (&mut s_beta) as *mut f64 as *mut c_void,
            (&mut s_gamma) as *mut f64 as *mut c_void,
            (&mut s_st) as *mut c_int as *mut c_void,
            (&mut s_seas_kind) as *mut c_int as *mut c_void,
            (&mut s_per) as *mut c_int as *mut c_void,
            (&mut s_dotrend) as *mut c_int as *mut c_void,
            (&mut s_doseas) as *mut c_int as *mut c_void,
            (&mut s_a0) as *mut f64 as *mut c_void,
            (&mut s_b0) as *mut f64 as *mut c_void,
            s_s0.as_mut_ptr() as *mut c_void,
            (&mut s_sse) as *mut f64 as *mut c_void,
            s_level.as_mut_ptr() as *mut c_void,
            s_trend.as_mut_ptr() as *mut c_void,
            s_season.as_mut_ptr() as *mut c_void,
        ];
        call_c_raw(cx, s, b"HoltWinters", &mut s_ptrs).unwrap();
        assert!(s_sse.is_finite() && s_season.iter().all(|v| v.is_finite()));

        // HoltWinters (.C) with `start_time == xl + 1` (1-element level/trend) and
        // `dotrend == 0` with empty/null `b` pointer (`beta = FALSE`).
        let hw_short = [1.0, 2.0];
        let mut sh_xl: c_int = 2;
        let mut sh_st: c_int = 3;
        let mut sh_per: c_int = 1;
        let mut sh_dotrend: c_int = 0;
        let mut sh_doseas: c_int = 0;
        let mut sh_a0 = 2.0;
        let mut sh_sse = 0.0;
        let mut sh_level = [0.0; 1];
        let mut sh_trend = [0.0; 1];
        let mut sh_season = [0.0; 1];
        let mut sh_ptrs: [*mut c_void; 17] = [
            hw_short.as_ptr() as *mut c_void,
            (&mut sh_xl) as *mut c_int as *mut c_void,
            (&mut alpha) as *mut f64 as *mut c_void,
            (&mut beta) as *mut f64 as *mut c_void,
            (&mut gamma) as *mut f64 as *mut c_void,
            (&mut sh_st) as *mut c_int as *mut c_void,
            (&mut seasonal) as *mut c_int as *mut c_void,
            (&mut sh_per) as *mut c_int as *mut c_void,
            (&mut sh_dotrend) as *mut c_int as *mut c_void,
            (&mut sh_doseas) as *mut c_int as *mut c_void,
            (&mut sh_a0) as *mut f64 as *mut c_void,
            std::ptr::null_mut(), // b = double(0) when beta = FALSE
            s0.as_mut_ptr() as *mut c_void,
            (&mut sh_sse) as *mut f64 as *mut c_void,
            sh_level.as_mut_ptr() as *mut c_void,
            sh_trend.as_mut_ptr() as *mut c_void,
            sh_season.as_mut_ptr() as *mut c_void,
        ];
        call_c_raw(cx, s, b"HoltWinters", &mut sh_ptrs).unwrap();
        assert_eq!(sh_level[0], 2.0);
        assert_eq!(sh_sse, 0.0);

        // STL (.Fortran)
        let y_stl: Vec<f64> =
            (1..=24).map(|i| (2.0 * std::f64::consts::PI * i as f64 / 4.0).sin() + 0.1 * i as f64).collect();
        let mut n_stl: c_int = 24;
        let mut np: c_int = 4;
        let mut ns: c_int = 7;
        let mut nt: c_int = 9;
        let mut nl: c_int = 5;
        let mut isdeg: c_int = 0;
        let mut itdeg: c_int = 1;
        let mut ildeg: c_int = 1;
        let mut nsjump: c_int = 1;
        let mut ntjump: c_int = 1;
        let mut nljump: c_int = 1;
        let mut ni: c_int = 2;
        let mut no: c_int = 0;
        let mut rw = vec![0.0; 24];
        let mut seas = vec![0.0; 24];
        let mut tr = vec![0.0; 24];
        let mut fptrs: [*mut c_void; 17] = [
            y_stl.as_ptr() as *mut c_void,
            (&mut n_stl) as *mut c_int as *mut c_void,
            (&mut np) as *mut c_int as *mut c_void,
            (&mut ns) as *mut c_int as *mut c_void,
            (&mut nt) as *mut c_int as *mut c_void,
            (&mut nl) as *mut c_int as *mut c_void,
            (&mut isdeg) as *mut c_int as *mut c_void,
            (&mut itdeg) as *mut c_int as *mut c_void,
            (&mut ildeg) as *mut c_int as *mut c_void,
            (&mut nsjump) as *mut c_int as *mut c_void,
            (&mut ntjump) as *mut c_int as *mut c_void,
            (&mut nljump) as *mut c_int as *mut c_void,
            (&mut ni) as *mut c_int as *mut c_void,
            (&mut no) as *mut c_int as *mut c_void,
            rw.as_mut_ptr() as *mut c_void,
            seas.as_mut_ptr() as *mut c_void,
            tr.as_mut_ptr() as *mut c_void,
        ];
        call_fort_raw(cx, s, b"stl", &mut fptrs).unwrap();
        assert_vec_close(
            &seas[..4],
            &[0.9959295968733615, -0.0003434023027981785, -1.0013866050234592, 0.004698439806618779],
            1e-12,
            "stl seasonal",
        );
        assert_vec_close(
            &tr[..4],
            &[0.10187139308422108, 0.20139380763883988, 0.30102055689081847, 0.40069259712244126],
            1e-12,
            "stl trend",
        );
    });
}

#[test]
fn group3_clustering_and_distance_parity() {
    with_iso(|cx, s| {
        let m = mk_real_mat(cx, s, 3, 2, &[1.0, 2.0, 4.0, 2.0, 3.0, 7.0]);
        let attrs = mk_empty_list(cx, s);
        let p2 = mk_real(cx, s, &[2.0]);
        let m_euc = mk_int(cx, s, &[1]);
        let m_man = mk_int(cx, s, &[3]);
        let res = call_sym(cx, s, b"Cdist", &[m, m_euc, attrs, p2]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[1.4142135623730951, 5.830951894845301, 4.47213595499958],
            1e-14,
            "Cdist euclidean",
        );
        let res = call_sym(cx, s, b"Cdist", &[m, m_man, attrs, p2]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[2.0, 8.0, 6.0], 1e-14, "Cdist manhattan");

        let m_bad = mk_int(cx, s, &[99]);
        assert!(call_sym(cx, s, b"Cdist", &[m, m_bad, attrs, p2]).is_err());

        // DoubleCentre
        let dc = mk_real_mat(cx, s, 3, 3, &[0.0, 1.0, 4.0, 1.0, 0.0, 1.0, 4.0, 1.0, 0.0]);
        let res = call_sym(cx, s, b"DoubleCentre", &[dc]).unwrap();
        assert_vec_close(&get_reals(cx, res), &[-2.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0, -2.0], 1e-14, "DoubleCentre");

        // cutree
        let merge = mk_int_mat(cx, s, 2, 2, &[-1, -3, -2, 1]);
        let which = mk_int(cx, s, &[1, 2, 3]);
        let res = call_sym(cx, s, b"cutree", &[merge, which]).unwrap();
        assert_eq!(get_ints(cx, res), vec![1, 1, 1, 1, 1, 2, 1, 2, 3]);

        // kmeans_Lloyd (.C)
        let xk = [0.0, 0.1, 10.0, 10.1];
        let mut nk: c_int = 4;
        let mut pk: c_int = 1;
        let mut cen = [0.0, 10.0];
        let mut kk: c_int = 2;
        let mut cl = [0 as c_int; 4];
        let mut maxit: c_int = 10;
        let mut nc = [0 as c_int; 2];
        let mut wss = [0.0; 2];
        let mut ptrs: [*mut c_void; 9] = [
            xk.as_ptr() as *mut c_void,
            (&mut nk) as *mut c_int as *mut c_void,
            (&mut pk) as *mut c_int as *mut c_void,
            cen.as_mut_ptr() as *mut c_void,
            (&mut kk) as *mut c_int as *mut c_void,
            cl.as_mut_ptr() as *mut c_void,
            (&mut maxit) as *mut c_int as *mut c_void,
            nc.as_mut_ptr() as *mut c_void,
            wss.as_mut_ptr() as *mut c_void,
        ];
        call_c_raw(cx, s, b"kmeans_Lloyd", &mut ptrs).unwrap();
        assert_eq!(cl, [1, 1, 2, 2]);
        assert_vec_close(&cen, &[0.05, 10.05], 1e-14, "kmeans_Lloyd centers");
    });
}

#[test]
fn group4_lm_influence_wishart_parity() {
    with_iso(|cx, s| {
        // Cdqrls + influence
        let x = mk_real_mat(cx, s, 5, 2, &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        let y = mk_real(cx, s, &[2.1, 3.9, 6.2, 7.8, 10.1]);
        let tol = mk_real(cx, s, &[1e-7]);
        let chk = mk_lgl(cx, s, &[true]);
        let qrfit = call_sym(cx, s, b"Cdqrls", &[x, y, tol, chk]).unwrap();

        let (coef, rsd) = {
            let lv = qrfit.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (s.root(cx, lv.get(1)), s.root(cx, lv.get(2)))
        };
        assert_vec_close(&get_reals(cx, coef), &[0.05, 1.99], 1e-12, "Cdqrls coef");

        let e_mat = mk_real_mat(cx, s, 5, 1, &get_reals(cx, rsd));
        let infl = call_sym(cx, s, b"influence", &[qrfit, e_mat, tol]).unwrap();
        let (hat, sigma) = {
            let lv = infl.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (s.root(cx, lv.get(0)), s.root(cx, lv.get(1)))
        };
        assert_vec_close(&get_reals(cx, hat), &[0.6, 0.3, 0.2, 0.3, 0.6], 1e-14, "influence hat");
        assert_vec_close(
            &get_reals(cx, sigma),
            &[0.22135943621178683, 0.20354009783964305, 0.1823458252881057, 0.14832396974191422, 0.2024845673131663],
            1e-13,
            "influence sigma",
        );

        // rWishart exact RNG parity with GNU R
        set_seed(cx, 42);
        let ns = mk_int(cx, s, &[1]);
        let nu = mk_real(cx, s, &[5.0]);
        let scal = mk_real_mat(cx, s, 2, 2, &[2.0, 0.5, 0.5, 1.0]);
        let res = call_sym(cx, s, b"rWishart", &[ns, nu, scal]).unwrap();
        assert_vec_close(
            &get_reals(cx, res),
            &[17.63483918142192, 4.596808964196045, 4.596808964196045, 2.752425542278784],
            1e-12,
            "rWishart",
        );

        // non-PD scale matrix errors
        let bad_scal = mk_real_mat(cx, s, 2, 2, &[1.0, 2.0, 2.0, 1.0]);
        assert!(call_sym(cx, s, b"rWishart", &[ns, nu, bad_scal]).is_err());
    });
}

#[test]
fn group5_loess_port_and_fortran_abi() {
    with_iso(|cx, s| {
        // loess_raw (.C) on y = 2*x + 1, passing scalar `1.0` for the unused weight vector
        // just as `loess.R` does on every fit.
        let n_pts = 20usize;
        let x: Vec<f64> = (1..=n_pts).map(|i| i as f64).collect();
        let y: Vec<f64> = x.iter().map(|&v| 2.0 * v + 1.0).collect();
        let w_scalar = [1.0f64];
        let rob = vec![1.0; n_pts];
        let mut d: c_int = 1;
        let mut n: c_int = n_pts as c_int;
        let mut span = 0.75;
        let mut deg: c_int = 2;
        let mut nonparam: c_int = 1;
        let mut drop_sq: c_int = 2; // degree per predictor (2 = quadratic, 1 = drop square)
        let mut sum_drop: c_int = 0;
        let mut cell = 0.2;
        let ss_cstr = CString::new("direct/none").unwrap();
        let mut ss_ptr = ss_cstr.as_ptr();
        let mut surf = vec![0.0; n_pts];
        let mut param = [0 as c_int; 7];
        let mut a = vec![0 as c_int; 200];
        let mut xi = vec![0.0; 200];
        let mut vert = vec![0.0; 2];
        let mut vval = vec![0.0; 400];
        let mut diag = vec![0.0; n_pts];
        let mut tr_l = 0.0;
        let mut d1 = 0.0;
        let mut d2 = 0.0;
        let mut set_lf: c_int = 0;
        let mut ptrs: [*mut c_void; 24] = [
            y.as_ptr() as *mut c_void,
            x.as_ptr() as *mut c_void,
            w_scalar.as_ptr() as *mut c_void,
            rob.as_ptr() as *mut c_void,
            (&mut d) as *mut c_int as *mut c_void,
            (&mut n) as *mut c_int as *mut c_void,
            (&mut span) as *mut f64 as *mut c_void,
            (&mut deg) as *mut c_int as *mut c_void,
            (&mut nonparam) as *mut c_int as *mut c_void,
            (&mut drop_sq) as *mut c_int as *mut c_void,
            (&mut sum_drop) as *mut c_int as *mut c_void,
            (&mut cell) as *mut f64 as *mut c_void,
            (&mut ss_ptr) as *mut *const std::ffi::c_char as *mut c_void,
            surf.as_mut_ptr() as *mut c_void,
            param.as_mut_ptr() as *mut c_void,
            a.as_mut_ptr() as *mut c_void,
            xi.as_mut_ptr() as *mut c_void,
            vert.as_mut_ptr() as *mut c_void,
            vval.as_mut_ptr() as *mut c_void,
            diag.as_mut_ptr() as *mut c_void,
            (&mut tr_l) as *mut f64 as *mut c_void,
            (&mut d1) as *mut f64 as *mut c_void,
            (&mut d2) as *mut f64 as *mut c_void,
            (&mut set_lf) as *mut c_int as *mut c_void,
        ];
        call_c_raw(cx, s, b"loess_raw", &mut ptrs).unwrap();
        assert_vec_close(&surf, &y, 1e-11, "loess_raw linear fit");

        // port_ivset + port_nlminb optimizing f(x) = (x[1] - 3)^2 + (x[2] + 2)^2
        let kind = mk_int(cx, s, &[2]);
        let iv = mk_int(cx, s, &vec![0; 60]);
        let v = mk_real(cx, s, &vec![0.0; 130]);
        let _ = call_sym(cx, s, b"port_ivset", &[kind, iv, v]).unwrap();
        assert_eq!(get_ints(cx, iv)[0], 12, "port_ivset sets iv[1] = 12");

        // Create an environment rho with .par = c(0, 0) and evaluate fn/gr via R
        fn parse_one<'s>(cx: &mut Cx, s: Scope<'s>, code: &str) -> Root<'s> {
            let o = s.out(cx);
            let exprs = o.root();
            robigo_rt::reader::parse_bytes(cx, code.as_bytes(), 1, o).unwrap();
            let elem = exprs.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0);
            s.root(cx, elem)
        }
        fn eval_r<'s>(cx: &mut Cx, s: Scope<'s>, code: &str, env: Root<'_>) -> Root<'s> {
            let expr = parse_one(cx, s, code);
            let o = s.out(cx);
            let r = o.root();
            robigo_rt::eval(cx, expr, env, o).unwrap();
            r
        }
        let global = s.root(cx, cx.global_env());
        let rho = eval_r(cx, s, ".Internal(new.env(TRUE, baseenv(), 29L))", global);
        let _ = eval_r(cx, s, ".par <- c(0.0, 0.0)", rho);
        let fn_expr = parse_one(cx, s, "(.par[1L] - 3.0)^2 + (.par[2L] + 2.0)^2");
        let gr_expr = parse_one(cx, s, "c(2.0 * (.par[1L] - 3.0), 2.0 * (.par[2L] + 2.0))");
        let nil = s.root(cx, cx.nil());
        let d_scale = mk_real(cx, s, &[1.0, 1.0]);
        let lb = mk_real(cx, s, &[]);
        let ub = mk_real(cx, s, &[]);
        let _ = call_sym(cx, s, b"port_nlminb", &[fn_expr, gr_expr, nil, rho, lb, ub, d_scale, iv, v]).unwrap();
        let par_final = eval_r(cx, s, ".par", rho);
        assert_vec_close(&get_reals(cx, par_final), &[3.0, -2.0], 1e-6, "port_nlminb optimum");

        // Fortran ABI: lowesw, eureka, hclust + hcass2, setsmu
        let res_in = [0.0, 0.1, -0.2, 5.0];
        let mut n4: c_int = 4;
        let mut rw = [0.0; 4];
        let mut pi = [0 as c_int; 4];
        let mut fptrs: [*mut c_void; 4] = [
            res_in.as_ptr() as *mut c_void,
            (&mut n4) as *mut c_int as *mut c_void,
            rw.as_mut_ptr() as *mut c_void,
            pi.as_mut_ptr() as *mut c_void,
        ];
        call_fort_raw(cx, s, b"lowesw", &mut fptrs).unwrap();
        assert_close(rw[0], 1.0, 1e-14, "lowesw zero residual");
        assert!(rw[3] < 0.01, "lowesw outlier downweighted");

        let mut tr_flag: c_int = 0;
        let mut f_tr: [*mut c_void; 1] = [(&mut tr_flag) as *mut c_int as *mut c_void];
        call_fort_raw(cx, s, b"setsmu", &mut f_tr).unwrap();

        // Fortran ABI: setppr -> smart -> pppred (both full smod from ppr() and compact smod from predict.ppr())
        let mut ppr_span = 0.0f64;
        let mut ppr_alpha = 0.0f64;
        let mut ppr_opt: c_int = 2;
        let mut ppr_ism: c_int = 0;
        let mut ppr_df = 5.0f64;
        let mut ppr_gcv = 1.0f64;
        let mut setppr_ptrs: [*mut c_void; 6] = [
            (&mut ppr_span) as *mut f64 as *mut c_void,
            (&mut ppr_alpha) as *mut f64 as *mut c_void,
            (&mut ppr_opt) as *mut c_int as *mut c_void,
            (&mut ppr_ism) as *mut c_int as *mut c_void,
            (&mut ppr_df) as *mut f64 as *mut c_void,
            (&mut ppr_gcv) as *mut f64 as *mut c_void,
        ];
        call_fort_raw(cx, s, b"setppr", &mut setppr_ptrs).unwrap();

        let (ml, mu, p_ppr, q_ppr, n_ppr) = (2usize, 1usize, 2usize, 1usize, 15usize);
        let mut m_c = ml as c_int;
        let mut mu_c = mu as c_int;
        let mut p_c = p_ppr as c_int;
        let mut q_c = q_ppr as c_int;
        let mut n_c = n_ppr as c_int;
        let w_ppr = vec![1.0f64; n_ppr];
        let x_ppr: Vec<f64> = (0..n_ppr)
            .map(|i| (i as f64 + 1.0) / n_ppr as f64)
            .chain((0..n_ppr).map(|i| ((i as f64) * 0.7).sin()))
            .collect();
        let y_ppr: Vec<f64> = (0..n_ppr).map(|i| 2.0 * x_ppr[i] - x_ppr[n_ppr + i]).collect();
        let ww_ppr = vec![1.0f64; q_ppr];
        let nsmod_full = ml * (p_ppr + q_ppr + 2 * n_ppr) + q_ppr + 7 + ml;
        let mut nsmod_c = nsmod_full as c_int;
        let mut smod_full = vec![0.0f64; nsmod_full];
        let nsp = n_ppr * (q_ppr + 15) + q_ppr + 3 * p_ppr;
        let mut nsp_c = nsp as c_int;
        let mut sp_buf = vec![0.0f64; nsp];
        let ndp = p_ppr * (p_ppr + 1) / 2 + 6 * p_ppr;
        let mut ndp_c = ndp as c_int;
        let mut dp_buf = vec![0.0f64; ndp];
        let mut edf_buf = vec![0.0f64; ml];
        let mut smart_ptrs: [*mut c_void; 16] = [
            (&mut m_c) as *mut c_int as *mut c_void,
            (&mut mu_c) as *mut c_int as *mut c_void,
            (&mut p_c) as *mut c_int as *mut c_void,
            (&mut q_c) as *mut c_int as *mut c_void,
            (&mut n_c) as *mut c_int as *mut c_void,
            w_ppr.as_ptr() as *mut c_void,
            x_ppr.as_ptr() as *mut c_void,
            y_ppr.as_ptr() as *mut c_void,
            ww_ppr.as_ptr() as *mut c_void,
            smod_full.as_mut_ptr() as *mut c_void,
            (&mut nsmod_c) as *mut c_int as *mut c_void,
            sp_buf.as_mut_ptr() as *mut c_void,
            (&mut nsp_c) as *mut c_int as *mut c_void,
            dp_buf.as_mut_ptr() as *mut c_void,
            (&mut ndp_c) as *mut c_int as *mut c_void,
            edf_buf.as_mut_ptr() as *mut c_void,
        ];
        call_fort_raw(cx, s, b"smart", &mut smart_ptrs).unwrap();

        // pppred with full smod (as in ppr.R fitting) and sc of length 2 * n
        let mut np_fit = n_ppr as c_int;
        let mut y_fit = vec![0.0f64; n_ppr * q_ppr];
        let mut sc_ppr = vec![0.0f64; 2 * n_ppr];
        let mut pred_ptrs: [*mut c_void; 5] = [
            (&mut np_fit) as *mut c_int as *mut c_void,
            x_ppr.as_ptr() as *mut c_void,
            smod_full.as_mut_ptr() as *mut c_void,
            y_fit.as_mut_ptr() as *mut c_void,
            sc_ppr.as_mut_ptr() as *mut c_void,
        ];
        call_fort_raw(cx, s, b"pppred", &mut pred_ptrs).unwrap();
        assert!(y_fit.iter().all(|v| v.is_finite()), "pppred full smod produced finite predictions");

        // pppred with compact smod (length q + 6 + m * (p + q + 2 * n), as in predict.ppr())
        let nsmod_compact = ml * (p_ppr + q_ppr + 2 * n_ppr) + q_ppr + 6;
        let mut smod_compact = smod_full[..nsmod_compact].to_vec();
        let mut np_new: c_int = 3;
        let x_new = [0.2, 0.5, 0.8, 0.1, -0.2, 0.3];
        let mut y_new = vec![0.0f64; 3 * q_ppr];
        let mut sc_new = vec![0.0f64; 2 * n_ppr];
        let mut pred_compact_ptrs: [*mut c_void; 5] = [
            (&mut np_new) as *mut c_int as *mut c_void,
            x_new.as_ptr() as *mut c_void,
            smod_compact.as_mut_ptr() as *mut c_void,
            y_new.as_mut_ptr() as *mut c_void,
            sc_new.as_mut_ptr() as *mut c_void,
        ];
        call_fort_raw(cx, s, b"pppred", &mut pred_compact_ptrs).unwrap();
        assert!(y_new.iter().all(|v| v.is_finite()), "pppred compact smod produced finite predictions");

        // Fortran ABI: rbart with exact smooth.spline() scratch size (9 + 2*ld4 + ldnk)*nk + 1
        // and 1-element lev when iparms[0] == 0 (cv = NA).
        let n_sp = 10usize;
        let nk_sp = 12usize; // n + 2
        let xs_sp: Vec<f64> = (0..n_sp).map(|i| i as f64 / (n_sp - 1) as f64).collect();
        let ys_sp: Vec<f64> = xs_sp.iter().map(|&v| v * v).collect();
        let mut ws_sp = vec![1.0f64; n_sp];
        let mut knot_sp = vec![0.0f64; nk_sp + 4];
        for i in 0..4 {
            knot_sp[i] = 0.0;
            knot_sp[nk_sp + i] = 1.0;
        }
        knot_sp[3..(n_sp + 3)].copy_from_slice(&xs_sp[..n_sp]);
        let mut penalt = 1.0f64;
        let mut dofoff = 0.0f64;
        let mut ssw = 0.0f64;
        let mut n_sp_c = n_sp as c_int;
        let mut nk_sp_c = nk_sp as c_int;
        let mut coef_sp = vec![0.0f64; nk_sp];
        let mut sz_sp = vec![0.0f64; n_sp];
        let mut lev_sp = [0.0f64; 1]; // 1-element buffer for iparms[0] == 0 (cv = NA)
        let mut crit_sp = 0.0f64;
        let mut iparms_sp: [c_int; 4] = [0, 1, 500, 0]; // icrit = 0 (cv = NA), ispar = 1 (fixed spar)
        let mut spar_sp = 0.5f64;
        let mut parms_sp: [f64; 5] = [-1.5, 1.5, 1e-4, 2e-4, 0.0];
        let mut ld4_sp: c_int = 4;
        let mut ldnk_sp: c_int = 1;
        let mut scrtch_sp = vec![0.0f64; (9 + 2 * 4 + 1) * nk_sp + 1]; // 18 * nk + 1
        let mut ier_sp: c_int = 0;
        let mut rbart_ptrs: [*mut c_void; 20] = [
            (&mut penalt) as *mut f64 as *mut c_void,
            (&mut dofoff) as *mut f64 as *mut c_void,
            xs_sp.as_ptr() as *mut c_void,
            ys_sp.as_ptr() as *mut c_void,
            ws_sp.as_mut_ptr() as *mut c_void,
            (&mut ssw) as *mut f64 as *mut c_void,
            (&mut n_sp_c) as *mut c_int as *mut c_void,
            knot_sp.as_ptr() as *mut c_void,
            (&mut nk_sp_c) as *mut c_int as *mut c_void,
            coef_sp.as_mut_ptr() as *mut c_void,
            sz_sp.as_mut_ptr() as *mut c_void,
            lev_sp.as_mut_ptr() as *mut c_void,
            (&mut crit_sp) as *mut f64 as *mut c_void,
            iparms_sp.as_mut_ptr() as *mut c_void,
            (&mut spar_sp) as *mut f64 as *mut c_void,
            parms_sp.as_mut_ptr() as *mut c_void,
            scrtch_sp.as_mut_ptr() as *mut c_void,
            (&mut ld4_sp) as *mut c_int as *mut c_void,
            (&mut ldnk_sp) as *mut c_int as *mut c_void,
            (&mut ier_sp) as *mut c_int as *mut c_void,
        ];
        call_fort_raw(cx, s, b"rbart", &mut rbart_ptrs).unwrap();
        assert_eq!(ier_sp, 0, "rbart succeeded with exact 18*nk+1 scratch and 1-elem lev");
        assert!(sz_sp.iter().all(|v| v.is_finite()), "rbart fitted values are finite");
    });
}
