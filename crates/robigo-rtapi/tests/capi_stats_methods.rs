//! Integration tests for M5 Wave 2c-prep: `nmath` + RNG, `linpack`, `appl`
//! (`optim`/`lbfgsb`/`uncmin`/`integrate`), `sort`, and `stats`/`methods`
//! runtime C API exports, exercised from a C shared object compiled against
//! robigo-rt's headers and checked against GNU R 4.6.2 values.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
use common::*;
use robigo_rt::Profile;

fn load_probe(s: &mut Session) {
    let so = support_object("stats_methods_probe.c", "stats_methods_probe", &[]);
    s.val(&format!("dyn.load({})", lit(&so)));
}

fn assert_close(got: f64, exp: f64, tol: f64, label: &str) {
    let diff = (got - exp).abs();
    assert!(diff <= tol, "{label}: got {got:.17e}, expected {exp:.17e} (diff {diff:.3e} > tol {tol:.3e})");
}

#[test]
fn stats_and_methods_capi_surface() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        load_probe(&mut s);

        // 1. nmath + special functions (reference values from GNU R 4.6.2)
        let Val::Real(nm) = s.val(".Call('probe_nmath')") else { panic!("expected real vector from probe_nmath") };
        let expected_nmath: [f64; 31] = [
            0.35206532676429952,
            0.97500210485177963,
            1.9599639845400536,
            2.1608999999999998,
            0.57982500000000015,
            0.26444998329565994,
            0.21499084800000001,
            0.38228060159999988,
            4.0,
            0.15620571147598625,
            0.15063144384932489,
            4.0110904705853407,
            0.1274447942870916,
            0.9177463367772799,
            1.8124611228116756,
            0.18881228540881964,
            0.72544495330960468,
            4.0,
            0.88490699203505818,
            0.03125,
            0.047619047619047616,
            120.0,
            -3.3018352699620528,
            24.0,
            0.70315664064524341,
            0.49035775610023491,
            -0.23620405164172742,
            0.5767248077568734,
            -0.10703243154093756,
            1.5906368546373291,
            0.13986588181652246,
        ];
        for (i, &exp) in expected_nmath.iter().enumerate() {
            assert_close(nm[i], exp, 1e-12, &format!("nmath[{i}]"));
        }
        assert!(nm[31].is_finite() && nm[31] > 8.0, "combined math helpers: {}", nm[31]);

        // 2. RNG C API (exact parity with GNU R 4.6.2 after set.seed(42))
        let Val::Real(rng1) = s.val("set.seed(42); .Call('probe_rng')") else { panic!("expected real vector") };
        let Val::Real(rng2) = s.val("set.seed(42); .Call('probe_rng')") else { panic!("expected real vector") };
        assert_eq!(rng1, rng2, "RNG must be deterministic across set.seed(42)");
        assert_close(rng1[0], 0.91480604349635541, 1e-15, "unif_rand");
        assert_close(rng1[1], 1.5306772336372865, 1e-14, "norm_rand");
        assert_close(rng1[2], 0.66089525213465095, 1e-14, "exp_rand");
        assert!(rng1[3] >= 0.0 && rng1[3] < 100.0 && rng1[3].fract() == 0.0, "R_unif_index: {}", rng1[3]);
        assert_eq!(rng1[5] + rng1[6] + rng1[7], 100.0, "rmultinom counts must sum to 100");

        // 3. LINPACK + d1mach + findInterval
        let Val::Real(lp) = s.val(".Call('probe_linpack')") else { panic!("expected real vector") };
        assert_close(lp[0], 1.0, 1e-12, "dqrls intercept");
        assert_close(lp[1], 2.0, 1e-12, "dqrls slope");
        assert_eq!(lp[2], 2.0, "dqrls rank");
        assert_close(lp[3], 2.0, 1e-12, "dpofa chol[0,0]");
        assert_close(lp[4], 2.0, 1e-12, "dsvdc s[0]");
        assert_close(lp[5], 1.0, 1e-12, "dsvdc s[1]");
        assert_eq!(lp[6], 2.0, "findInterval");
        assert_eq!(lp[7], f64::EPSILON, "d1mach(4)");

        // 4. appl: optim (nmmin, vmmin, cgmin, lbfgsb, samin), optif9, fdhess, Rdqags, Rdqagi
        let Val::Real(ap) = s.val("set.seed(42); .Call('probe_appl')") else { panic!("expected real vector") };
        assert_close(ap[0], 1.0, 1e-3, "nmmin x");
        assert_close(ap[1], 1.0, 1e-3, "nmmin y");
        assert_close(ap[2], 1.0, 1e-5, "vmmin x");
        assert_close(ap[3], 1.0, 1e-5, "vmmin y");
        assert_close(ap[4], 1.0, 1e-4, "cgmin x");
        assert_close(ap[5], 1.0, 1e-4, "cgmin y");
        assert_close(ap[6], 1.0, 1e-5, "lbfgsb x");
        assert_close(ap[7], 1.0, 1e-5, "lbfgsb y");
        assert_close(ap[8], 1.0, 1e-4, "optif9 x");
        assert_close(ap[9], 1.0, 1e-4, "optif9 y");
        assert_close(ap[10], 2.0, 1e-4, "fdhess[0,0]");
        assert_close(ap[11], 3.0, 1e-4, "fdhess[1,0]");
        assert_close(ap[12], 10.0, 1e-4, "fdhess[1,1]");
        assert_close(ap[13], 2.0, 1e-7, "Rdqags sin 0..pi");
        assert_close(ap[14], 1.0, 1e-7, "Rdqagi exp(-x) 0..Inf");
        assert!(ap[15].is_finite() && ap[15] >= 0.0, "samin fmin: {}", ap[15]);

        // 5. sort exports + R_num_math_threads
        let Val::Real(sr) = s.val(".Call('probe_sort')") else { panic!("expected real vector") };
        assert_eq!(sr, vec![1.0, 5.0, 1.5, 2.0, 4.0, 2.0, 30.0, 1.0]);

        // 6. stats/methods runtime helpers + R_getS4DataSlot(ty > 255) guard
        let Val::List(rt) = s.val(
            "e <- new.env(parent = baseenv()); e$x <- 42L; \
             .Call('probe_runtime_helpers', e, quote(x + 1L), c(1, 2, 1, 3), sum)",
        ) else {
            panic!("expected list from probe_runtime_helpers");
        };
        assert_eq!(rt[0], Val::Null, "R_getS4DataSlot(ty > 255) must return R_NilValue");
        assert_eq!(rt[1], str1("1 + 2"), "Rf_allocLang + Rf_deparse1line");
        assert_eq!(rt[2], Val::Lgl(vec![1]), "Rf_mkFalse + IS_LONG_VEC");
        assert_eq!(rt[3], int(177), "Rf_NewEnvironment + R_ParentEnv + Rf_findVarInFrame + R_findVarLocInFrame");
        assert_eq!(rt[4], str1("42 + 1"), "Rf_substitute + Rf_deparse1");
        assert_eq!(rt[5], Val::Lgl(vec![0, 0, 1, 0]), "Rf_duplicated");
        assert_eq!(rt[6], str1("sum"), "getPRIMNAME");
        assert_eq!(rt[7], str1("double"), "R_typeToChar");
        assert_eq!(rt[8], Val::Lgl(vec![1]), "Rf_allocS4Object + IS_S4_OBJECT");
        assert_eq!(rt[9], Val::Lgl(vec![1]), "R_MakeExternalPtrFn");

        // 7. Review fixes: Rf_copyMostAttribNoTs stripping "ts", Rf_pnorm_both NaN, R_num_math_threads live sync
        let Val::List(rf) = s.val(
            "a <- structure(c(1, 2), class = 'ts', tsp = c(1, 2, 1)); \
             b <- structure(c(1, 2), class = c('foo', 'ts'), tsp = c(1, 2, 1)); \
             .Internal(setNumMathThreads(0L)); \
             .Call('probe_review_fixes', a, b)",
        ) else {
            panic!("expected list from probe_review_fixes");
        };
        assert_eq!(rf[0], Val::Lgl(vec![1]), "Rf_copyMostAttribNoTs sole ts");
        assert_eq!(rf[1], Val::Lgl(vec![1]), "Rf_copyMostAttribNoTs multi-class ts");
        assert_eq!(rf[2], Val::Lgl(vec![1]), "Rf_pnorm_both NaN writes both outputs");
        assert_eq!(rf[3], int(0), "R_num_math_threads syncs with setNumMathThreads");
    });
}
