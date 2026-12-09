//! Numerical conformance tests for `robigo_rtapi::stats_kernels` against GNU R 4.6.2.
//!
//! Reference values were recorded from GNU R 4.6.2 via `scripts/oracle-run.sh 4.6.2`.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_rtapi::stats_kernels::{
    eureka::eureka,
    hclust::{hcass2, hclust},
    kmns::{NoopKmnsCallbacks, kmns},
    lminfl::lminfl,
    loess::{NoopLoessCallbacks, lowesa, lowesb, lowesc, lowesd, lowese, lowesf, lowesl, lowesp, lowesr, lowesw},
    port::{
        NoopPortCallbacks, dd7tpr, divset, dr7mdc, dv2axy, dv2nrm, dv7cpy, dv7dfl, dv7ipr, dv7prm, dv7scl, dv7scp,
        dv7swp, i7copy, i7pnvr, nlminb_iterate, nlsb_iterate,
    },
    ppr::{NoopPprCallbacks, PprParams, SupsmuParams, pppred, setppr, setsmu, smart, supsmu},
    splines::{NoopSplinesCallbacks, bvalus, rbart},
};

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(diff <= tol, "{label}: actual={actual:.17e}, expected={expected:.17e}, diff={diff:.3e} > tol={tol:.3e}");
}

fn assert_slice_close(actual: &[f64], expected: &[f64], tol: f64, label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_close(a, e, tol, &format!("{label}[{i}]"));
    }
}

#[test]
fn test_eureka_matches_r462() {
    let ac = [1.0, 0.7, 0.4, 0.2, 0.1];
    let mut f = [0.0; 16];
    let mut var = [0.0; 4];
    let mut a = [0.0; 4];
    eureka(4, &ac, &ac, &mut f, &mut var, &mut a);

    let expected_f = [
        0.7,
        0.823529411764706,
        0.821428571428571,
        0.821686746987952,
        0.0,
        -0.176470588235294,
        -0.166666666666666,
        -0.163052208835341,
        0.0,
        0.0,
        -0.011904761904762,
        -0.0297188755020082,
        0.0,
        0.0,
        0.0,
        0.0216867469879518,
    ];
    let expected_var = [0.51, 0.494117647058824, 0.494047619047619, 0.493815261044177];
    assert_slice_close(&f, &expected_f, 1e-13, "eureka.f");
    assert_slice_close(&var, &expected_var, 1e-13, "eureka.var");
}

#[test]
fn test_hclust_all_8_methods_and_hcass2_match_r462() {
    let x: [f64; 6] = [0.0, 1.0, 1.2, 5.0, 5.5, 9.0];
    let n = x.len();
    let len = n * (n - 1) / 2;
    let mut base_diss = Vec::with_capacity(len);
    for i in 0..n - 1 {
        for j in (i + 1)..n {
            base_diss.push((x[i] - x[j]).abs());
        }
    }

    let cases: &[(i32, &str, [f64; 5])] = &[
        (1, "ward.D", [0.2, 0.5, 1.4, 4.83333333333333, 13.8333333333333]),
        (2, "single", [0.2, 0.5, 1.0, 3.5, 3.8]),
        (3, "complete", [0.2, 0.5, 1.2, 4.0, 9.0]),
        (4, "average", [0.2, 0.5, 1.1, 3.75, 5.76666666666667]),
        (5, "mcquitty", [0.2, 0.5, 1.1, 3.75, 6.575]),
        (6, "median", [0.2, 0.5, 1.05, 3.625, 5.31875]),
        (7, "centroid", [0.2, 0.5, 1.05, 3.625, 4.61111111111111]),
        (8, "ward.D2", [0.2, 0.5, 1.27017059221718, 4.33012701892219, 9.98815965698052]),
    ];

    let expected_merge_a = [-2, -4, -1, -6, 3];
    let expected_merge_b = [-3, -5, 1, 2, 4];
    let expected_order = [1, 2, 3, 6, 4, 5];

    for &(iopt, name, expected_h) in cases {
        let mut diss = base_diss.clone();
        let mut ia = vec![0i32; n];
        let mut ib = vec![0i32; n];
        let mut crit = vec![0.0; n];
        let mut membr = vec![1.0; n];
        let mut nn = vec![0i32; n];
        let mut disnn = vec![0.0; n];
        hclust(n, len, iopt, &mut ia, &mut ib, &mut crit, &mut membr, &mut nn, &mut disnn, &mut diss);
        let mut iorder = vec![0i32; n];
        let mut iia = vec![0i32; n];
        let mut iib = vec![0i32; n];
        hcass2(n, &ia, &ib, &mut iorder, &mut iia, &mut iib);
        let heights: Vec<f64> = crit[..n - 1].to_vec();
        assert_eq!(&iia[..n - 1], &expected_merge_a, "{name} merge col 1");
        assert_eq!(&iib[..n - 1], &expected_merge_b, "{name} merge col 2");
        assert_eq!(&iorder[..n], &expected_order, "{name} order");
        assert_slice_close(&heights, &expected_h, 1e-12, &format!("{name} height"));
    }
}

#[test]
fn test_kmns_matches_r462() {
    // 6x2 matrix column-major
    let a = [0.0, 0.1, 0.2, 10.0, 10.1, 10.2, 0.0, 0.2, 0.1, 10.0, 9.9, 10.1];
    let m = 6;
    let n = 2;
    let k = 2;
    let mut c = [0.05, 10.05, 0.05, 10.05];
    let mut ic1 = vec![0i32; m];
    let mut ic2 = vec![0i32; m];
    let mut nc = vec![0i32; k];
    let mut an1 = vec![0.0; k];
    let mut an2 = vec![0.0; k];
    let mut ncp = vec![0i32; k];
    let mut d = vec![0.0; m];
    let mut itran = vec![1000i32; k];
    let mut live = vec![0i32; k];
    let mut iter = 10i32;
    let mut wss = vec![0.0; k];
    let mut ifault = 0i32;
    let mut cb = NoopKmnsCallbacks;

    kmns(
        &a,
        m,
        n,
        &mut c,
        k,
        &mut ic1,
        &mut ic2,
        &mut nc,
        &mut an1,
        &mut an2,
        &mut ncp,
        &mut d,
        &mut itran,
        &mut live,
        &mut iter,
        &mut wss,
        &mut ifault,
        &mut cb,
    )
    .expect("kmns");

    assert_eq!(ifault, 0);
    assert_eq!(iter, 1);
    assert_eq!(ic1, vec![1, 1, 1, 2, 2, 2]);
    assert_slice_close(&c, &[0.1, 10.1, 0.1, 10.0], 1e-13, "kmns.centers");
    assert_slice_close(&wss, &[0.04, 0.04], 1e-13, "kmns.withinss");
}

#[test]
fn test_lminfl_multivariate_matches_r462() {
    use robigo_numerics::linpack::{Qrsl, dqrdc2, dqrsl};

    let n = 8usize;
    let k = 3usize;
    let q = 2usize;
    let mut x = vec![0.0; n * k];
    for i in 0..n {
        let v = (i + 1) as f64;
        x[i] = 1.0;
        x[n + i] = v;
        x[2 * n + i] = v * v;
    }
    let e1 = [0.1, -0.2, 0.3, -0.1, 0.2, -0.3, 0.1, -0.1];
    let e2 = [-0.1, 0.1, -0.2, 0.2, 0.0, 0.1, -0.1, 0.0];
    let mut y = vec![0.0; n * q];
    for i in 0..n {
        let v = (i + 1) as f64;
        y[i] = 2.0 + 0.5 * v + e1[i];
        y[n + i] = 1.0 - 0.3 * v + e2[i];
    }

    let mut qraux = vec![0.0; k];
    let mut jpvt: Vec<i32> = (1..=k as i32).collect();
    let mut work = vec![0.0; 2 * k];
    let rank = dqrdc2(&mut x, n, n, k, 1e-7, &mut qraux, &mut jpvt, &mut work);
    assert_eq!(rank, k);

    let mut resid = vec![0.0; n * q];
    for col in 0..q {
        let mut qty = vec![0.0; n];
        let mut rsd = vec![0.0; n];
        let mut out = Qrsl { qy: None, qty: Some(&mut qty), b: None, rsd: Some(&mut rsd), xb: None };
        let _ = dqrsl(&mut x, n, n, k, &qraux, &y[col * n..(col + 1) * n], &mut out, 10);
        resid[col * n..(col + 1) * n].copy_from_slice(&rsd);
    }

    let mut hat = vec![0.0; n];
    let mut sigma = vec![0.0; n * q];
    lminfl(&mut x, n, n, k, q, &qraux, &resid, &mut hat, &mut sigma, 1e-10);

    let expected_hat = [
        0.708333333333334,
        0.279761904761904,
        0.232142857142857,
        0.279761904761905,
        0.279761904761905,
        0.232142857142857,
        0.279761904761905,
        0.708333333333333,
    ];
    let expected_sigma = [
        0.260265432276542,
        0.227750579896197,
        0.220922509627796,
        0.256944094330219,
        0.242804760885567,
        0.212060241341743,
        0.253427896143815,
        0.267038431334375,
        0.162202107907153,
        0.147739759712015,
        0.106736030879592,
        0.13371526368896,
        0.161776953744011,
        0.159204486934327,
        0.152058549381428,
        0.159239262925771,
    ];
    assert_slice_close(&hat, &expected_hat, 1e-12, "lminfl.hat");
    assert_slice_close(&sigma, &expected_sigma, 1e-12, "lminfl.sigma");
}

#[test]
fn test_splines_rbart_and_bvalus_match_r462() {
    let n = 15usize;
    let x: Vec<f64> = (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
    let noise = [0.1, -0.05, 0.08, -0.1, 0.03, 0.07, -0.06, 0.02, -0.08, 0.09, -0.04, 0.05, -0.03, 0.06, -0.02];
    let y: Vec<f64> =
        x.iter().zip(noise.iter()).map(|(&xi, &ni)| (2.0 * std::f64::consts::PI * xi).sin() + ni).collect();
    let mut knot = vec![0.0; n + 6];
    for i in 0..3 {
        knot[i] = x[0];
    }
    knot[3..(n + 3)].copy_from_slice(&x[..n]);
    for i in 0..3 {
        knot[3 + n + i] = x[n - 1];
    }
    let nk = n + 2;

    // 1) GCV smooth.spline(x, y)
    let mut ws = vec![1.0; n];
    let mut coef = vec![0.0; nk];
    let mut sz = vec![0.0; n];
    let mut lev = vec![0.0; n];
    let mut crit = 0.0;
    let mut iparms = [1, 0, 500, 0];
    let mut spar = 0.0;
    let mut parms = [-1.5, 1.5, 1e-4, 2e-8, 0.0];
    let mut scrtch = vec![0.0; 17 * nk + 1];
    let mut ier = 0i32;
    let mut cb = NoopSplinesCallbacks;

    rbart(
        1.0,
        0.0,
        &x,
        &y,
        &mut ws,
        0.0,
        n,
        &knot,
        nk,
        &mut coef,
        &mut sz,
        &mut lev,
        &mut crit,
        &mut iparms,
        &mut spar,
        &mut parms,
        &mut scrtch,
        4,
        1,
        &mut ier,
        &mut cb,
    );
    assert_eq!(ier, 0);
    assert_close(spar, 0.4075104836269155, 1e-10, "rbart.spar");
    assert_close(crit, 0.012119881623497612, 1e-12, "rbart.crit");
    assert_close(parms[0], 0.0002175517059078614, 1e-12, "rbart.lambda");
    let df: f64 = lev.iter().sum();
    assert_close(df, 6.8926641370426207, 1e-9, "rbart.df");

    let expected_y = [
        0.111587016747956,
        0.456894951245924,
        0.762449691950773,
        0.93457073093972,
        0.953713495578384,
        0.775620381278952,
        0.417902116547567,
        -0.0146302824629598,
        -0.435489463819855,
        -0.753583244099521,
        -0.938600336552986,
        -0.934308316995502,
        -0.749980743863374,
        -0.422905625763108,
        -0.043240370731971,
    ];
    assert_slice_close(&sz, &expected_y, 1e-9, "rbart.sz");

    // bvalus predictions for deriv 0, 1, 2
    let eval_x = [0.15, 0.5, 0.85];
    let mut pr0 = [0.0; 3];
    let mut pr1 = [0.0; 3];
    let mut pr2 = [0.0; 3];
    bvalus(3, &knot, &coef, nk, &eval_x, &mut pr0, 0, &mut cb);
    bvalus(3, &knot, &coef, nk, &eval_x, &mut pr1, 1, &mut cb);
    bvalus(3, &knot, &coef, nk, &eval_x, &mut pr2, 2, &mut cb);
    assert_slice_close(&pr0, &[0.786505998209725, -0.0146302824629598, -0.775901817995495], 1e-9, "bvalus.deriv0");
    assert_slice_close(&pr1, &[3.25616887150486, -6.19213589462588, 3.51609984080811], 1e-8, "bvalus.deriv1");
    assert_slice_close(&pr2, &[-31.1166304721067, 0.381986167823676, 31.7112204828373], 1e-7, "bvalus.deriv2");

    // 2) df = 6 matching
    let mut ws2 = vec![1.0; n];
    let mut coef2 = vec![0.0; nk];
    let mut sz2 = vec![0.0; n];
    let mut lev2 = vec![0.0; n];
    let mut crit2 = 0.0;
    let mut iparms2 = [3, 0, 500, 0];
    let mut spar2 = 0.0;
    let mut parms2 = [-1.5, 1.5, 1e-4, 2e-8, 0.0];
    let mut scrtch2 = vec![0.0; 17 * nk + 1];
    let mut ier2 = 0i32;
    rbart(
        1.0,
        6.0,
        &x,
        &y,
        &mut ws2,
        0.0,
        n,
        &knot,
        nk,
        &mut coef2,
        &mut sz2,
        &mut lev2,
        &mut crit2,
        &mut iparms2,
        &mut spar2,
        &mut parms2,
        &mut scrtch2,
        4,
        1,
        &mut ier2,
        &mut cb,
    );
    assert_eq!(ier2, 0);
    assert_close(spar2, 0.4483132533993498, 1e-10, "rbart_df.spar");
    assert_close(lev2.iter().sum(), 6.0007173798446658, 1e-9, "rbart_df.df");
    assert_slice_close(
        &[sz2[0], sz2[4], sz2[9], sz2[14]],
        &[0.138343016422427, 0.926298640220452, -0.73734612302873, -0.0736257065934234],
        1e-9,
        "rbart_df.sz",
    );
}

#[test]
fn test_supsmu_and_ppr_match_r462() {
    let n = 15usize;
    let x: Vec<f64> = (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
    let noise = [0.1, -0.05, 0.08, -0.1, 0.03, 0.07, -0.06, 0.02, -0.08, 0.09, -0.04, 0.05, -0.03, 0.06, -0.02];
    let y: Vec<f64> =
        x.iter().zip(noise.iter()).map(|(&xi, &ni)| (2.0 * std::f64::consts::PI * xi).sin() + ni).collect();
    let w = vec![1.0; n];
    let mut sm_params = SupsmuParams::default();
    setsmu(&mut sm_params, 0);
    let mut cb = NoopPprCallbacks;

    // supsmu CV
    let mut smo = vec![0.0; n];
    let mut sc = vec![0.0; 7 * n];
    let mut edf = 0.0;
    supsmu(n, &x, &y, &w, 1, 0.0, 0.0, &mut smo, &mut sc, &mut edf, &sm_params, &mut cb);
    let expected_cv = [
        0.24729695030266,
        0.407051839122137,
        0.566806727941615,
        0.654842727838731,
        0.641308261735314,
        0.513885419897345,
        0.28171894297466,
        -0.00199999999999991,
        -0.28531894297466,
        -0.507485419897345,
        -0.634908261735314,
        -0.636842727838731,
        -0.536006727941615,
        -0.363051839122138,
        -0.19009695030266,
    ];
    assert_slice_close(&smo, &expected_cv, 1e-12, "supsmu.cv");

    // supsmu fixed span=0.4
    supsmu(n, &x, &y, &w, 1, 0.4, 0.0, &mut smo, &mut sc, &mut edf, &sm_params, &mut cb);
    let expected_fix = [
        0.432257702458466,
        0.500137814378731,
        0.568017926298996,
        0.63589803821926,
        0.624469466790689,
        0.496216969899958,
        0.274265117766236,
        0.00428571428571451,
        -0.271407974909092,
        -0.509074112757101,
        -0.61589803821926,
        -0.621612323933546,
        -0.538732212013282,
        -0.455852100093018,
        -0.372971988172753,
    ];
    assert_slice_close(&smo, &expected_fix, 1e-12, "supsmu.fixed");

    // PPR with supsmu smoother
    let np = 20usize;
    let p = 2usize;
    let q = 1usize;
    let ml = 1usize;
    let mu = 1usize;
    let mut x_mat = vec![0.0; p * np];
    let mut yp = vec![0.0; np];
    for i in 0..np {
        let x1 = -1.0 + 2.0 * (i as f64) / ((np - 1) as f64);
        let x2 = (4.0 * (i as f64) / ((np - 1) as f64)).sin();
        // smart expects p x n (column-major: each observation is a column of length p)
        x_mat[i * p] = x1;
        x_mat[i * p + 1] = x2;
        yp[i] = (x1 + 0.5 * x2).powi(2) + 0.1 * (3.0 * x1).cos();
    }
    let wp = vec![1.0; np];
    let ww = [1.0];
    let nsmod = ml * (p + q + 2 * np) + q + 7 + ml + 1;
    let mut smod = vec![0.0; nsmod];
    let nsp = np * (q + 15) + q + 3 * p;
    let mut sp = vec![0.0; nsp];
    let ndp = p * (p + 1) / 2 + 6 * p;
    let mut dp = vec![0.0; ndp];
    let mut edf_v = vec![0.0; ml];
    let mut ppr_params = PprParams::default();
    setppr(&mut ppr_params, 0.0, 0.0, 2, 0, 5.0, 1.0);

    smart(ml, mu, p, q, np, &wp, &x_mat, &yp, &ww, &mut smod, &mut sp, &mut dp, &mut edf_v, &mut ppr_params, &mut cb)
        .expect("smart supsmu");

    let ja0 = q + 6;
    let jb0 = ja0 + p * ml;
    let alpha = &smod[ja0..ja0 + p];
    let ys = smod[q + 5];
    let beta = smod[jb0] * ys;
    let gof = smod[q + 6 + ml * (p + q + 2 * np)] * (ys * ys) * (np as f64);
    assert_slice_close(alpha, &[-0.547795158470721, -0.836612493545272], 1e-9, "ppr_supsmu.alpha");
    assert_close(beta, 0.158671988985189, 1e-9, "ppr_supsmu.beta");
    assert_close(gof, 0.22218454077017422, 1e-9, "ppr_supsmu.gof");

    // pppred on 2 new points: (0.2, 0.5) and (-0.3, 0.1), column-major (np x p)
    let xnew = [0.2, -0.3, 0.5, 0.1];
    let mut ypred = [0.0; 2];
    let mut sc_pred = vec![0.0; 2 * np];
    pppred(2, &xnew, &mut smod, &mut ypred, &mut sc_pred);
    assert_slice_close(&ypred, &[0.195395117380368, 0.320591021059314], 1e-9, "ppr_supsmu.pred");

    // PPR with gcvspline smoother (ism = 2)
    let mut smod2 = vec![0.0; nsmod];
    let mut sp2 = vec![0.0; nsp];
    let mut dp2 = vec![0.0; ndp];
    let mut edf2 = vec![0.0; ml];
    setppr(&mut ppr_params, 0.0, 0.0, 2, 2, 5.0, 1.0);
    smart(ml, mu, p, q, np, &wp, &x_mat, &yp, &ww, &mut smod2, &mut sp2, &mut dp2, &mut edf2, &mut ppr_params, &mut cb)
        .expect("smart gcvspline");
    let alpha2 = &smod2[ja0..ja0 + p];
    let ys2 = smod2[q + 5];
    let beta2 = smod2[jb0] * ys2;
    let gof2 = smod2[q + 6 + ml * (p + q + 2 * np)] * (ys2 * ys2) * (np as f64);
    assert_slice_close(alpha2, &[-0.549732611085897, -0.835340682780793], 1e-8, "ppr_gcv.alpha");
    assert_close(beta2, 0.156827647051079, 1e-8, "ppr_gcv.beta");
    assert_close(gof2, 0.23382232494893312, 1e-8, "ppr_gcv.gof");
}

#[test]
fn test_loess_interpolate_se_and_direct_robust_match_r462() {
    let n = 15usize;
    let d = 1usize;
    let x: Vec<f64> = (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
    let noise = [0.1, -0.05, 0.08, -0.1, 0.03, 0.07, -0.06, 0.02, -0.08, 0.09, -0.04, 0.05, -0.03, 0.06, -0.02];
    let y: Vec<f64> =
        x.iter().zip(noise.iter()).map(|(&xi, &ni)| (2.0 * std::f64::consts::PI * xi).sin() + ni).collect();
    let weights = vec![1.0; n];
    let span = 0.75;
    let degree = 2i32;
    let cell = 0.2;
    let nf = ((n as f64 * span).floor() as usize).min(n);
    let nvmax = 200usize.max(n);
    let ncmax = nvmax;
    let vc = 1usize << d;
    let liv = 50 + (vc + 4) * ncmax + 2 * n + nf * nvmax;
    let lv = 50 + (3 * d + 3) * nvmax + n + (d + 2 + 1) * nf * nvmax;

    let mut iv = vec![0i32; liv];
    let mut v = vec![0.0; lv];
    let mut cb = NoopLoessCallbacks;

    // 1) Interpolate surface + SE
    lowesd(&mut iv, liv, lv, &mut v, d, n, span, degree, nf, nvmax, true, &mut cb);
    v[1] = span * cell;
    let mut diagl = vec![0.0; n];
    lowesb(&x, &y, &weights, &mut diagl, true, &mut iv, &mut v, &mut cb);
    let mut fitted = vec![0.0; n];
    lowese(&iv, &v, n, &x, &mut fitted, &mut cb);

    let expected_lo1 = [
        0.0539991796385742,
        0.493475728108987,
        0.783634968771861,
        0.927826180152237,
        0.917674145833698,
        0.763143597216478,
        0.408820577588298,
        -0.00883536827678723,
        -0.417682501189837,
        -0.758789987237049,
        -0.907152229749743,
        -0.910346222349427,
        -0.755728645836999,
        -0.453225747152381,
        0.00258239866498521,
    ];
    assert_slice_close(&fitted, &expected_lo1, 1e-11, "loess.lo1.fitted");

    // Compute approximate trace/delta1/delta2 via lowesa (default loess() statistics="approximate")
    let trl_approx: f64 = diagl.iter().sum();
    let nsing = iv[29];
    let tau = ((d + 2) * (d + 1)) / 2;
    let mut delta1 = 0.0;
    let mut delta2 = 0.0;
    lowesa(trl_approx, n, d, tau, nsing, &mut delta1, &mut delta2, &mut cb);
    let rss: f64 = y.iter().zip(fitted.iter()).map(|(&yi, &fi)| (yi - fi).powi(2)).sum();
    let s = (rss / delta1).sqrt();
    let enp = delta1 + 2.0 * trl_approx - n as f64;
    assert_close(enp, 4.5672386773330196, 1e-10, "loess.lo1.enp");
    assert_close(s, 0.089447264724075798, 1e-10, "loess.lo1.s");

    // Also exercise lowesl + lowesc on exact hat matrix
    let mut l_mat = vec![0.0; n * n];
    lowesl(&mut iv, &mut v, n, &x, &mut l_mat, &mut cb);
    let mut ll = vec![0.0; n * n];
    let mut trl_ex = 0.0;
    let mut d1_ex = 0.0;
    let mut d2_ex = 0.0;
    lowesc(n, &mut l_mat, &mut ll, &mut trl_ex, &mut d1_ex, &mut d2_ex);
    assert_close(trl_ex, 5.0285268552169047, 1e-10, "loess.lo1.trl_ex");
    assert_close(d1_ex, 9.5470305989952653, 1e-10, "loess.lo1.delta1_ex");
    assert_close(d2_ex, 9.1570788890949864, 1e-10, "loess.lo1.delta2_ex");

    // Predict + SE at [0.15, 0.5, 0.85]
    let z = [0.15, 0.5, 0.85];
    let mut pred = [0.0; 3];
    lowese(&iv, &v, 3, &z, &mut pred, &mut cb);
    assert_slice_close(&pred, &[0.804525688214372, -0.00883536827678723, -0.777702482879684], 1e-11, "loess.lo1.pred");
    let mut l_pred = vec![0.0; 3 * n];
    lowesl(&mut iv, &mut v, 3, &z, &mut l_pred, &mut cb);
    let mut se = [0.0; 3];
    for i in 0..3 {
        let mut sum2 = 0.0;
        for j in 0..n {
            let lij = l_pred[j * 3 + i];
            sum2 += lij * lij;
        }
        se[i] = s * sum2.sqrt();
    }
    assert_slice_close(&se, &[0.040181307318264, 0.0476716865936152, 0.040181307318264], 1e-10, "loess.lo1.se");

    // Exercise lowesr + lowesp as well
    lowesr(&y, &iv, &mut v, &mut cb);
    let mut rwgts = vec![1.0; n];
    let mut pi = vec![0i32; n];
    let mut ytilde = vec![0.0; n];
    lowesp(n, &y, &fitted, &weights, &rwgts, &mut pi, &mut ytilde);

    // 2) Direct surface + symmetric (3 robustness iterations)
    let mut iv2 = vec![0i32; liv];
    let mut v2 = vec![0.0; lv];
    lowesd(&mut iv2, liv, lv, &mut v2, d, n, span, degree, nf, nvmax, false, &mut cb);
    let mut fit2 = vec![0.0; n];
    let mut l_dummy = vec![0.0; n];
    let mut w_cur = vec![1.0; n];
    for iter in 0..=3 {
        lowesf(&x, &y, &w_cur, &mut iv2, &mut v2, n, &x, &mut l_dummy, 0, &mut fit2, &mut cb);
        if iter < 3 {
            let res: Vec<f64> = y.iter().zip(fit2.iter()).map(|(&yi, &fi)| yi - fi).collect();
            lowesw(&res, n, &mut rwgts, &mut pi);
            for i in 0..n {
                w_cur[i] = weights[i] * rwgts[i];
            }
        }
    }
    let expected_lo2 = [
        0.0606448307496459,
        0.497172826639077,
        0.785607131894753,
        0.926815697683374,
        0.922093465211949,
        0.757904769578563,
        0.417196974185328,
        -0.0081329001887146,
        -0.430006748795401,
        -0.755518802653791,
        -0.914466583882407,
        -0.909455157718895,
        -0.756683716220049,
        -0.454206953052243,
        0.000116401933544674,
    ];
    assert_slice_close(&fit2, &expected_lo2, 1e-11, "loess.lo2.fitted");
}

#[test]
fn test_port_nlminb_all_6_modes_match_r462() {
    fn rosen(x: &[f64]) -> f64 {
        100.0 * (x[1] - x[0] * x[0]).powi(2) + (1.0 - x[0]).powi(2)
    }
    fn rosen_g(x: &[f64], g: &mut [f64]) {
        g[0] = -400.0 * x[0] * (x[1] - x[0] * x[0]) - 2.0 * (1.0 - x[0]);
        g[1] = 200.0 * (x[1] - x[0] * x[0]);
    }
    fn rosen_h(x: &[f64], h: &mut [f64]) {
        // lower triangle by rows: h[0] = H(1,1), h[1] = H(2,1), h[2] = H(2,2)
        h[0] = 1200.0 * x[0] * x[0] - 400.0 * x[1] + 2.0;
        h[1] = -400.0 * x[0];
        h[2] = 200.0;
    }

    let run_nlminb = |use_g: bool, use_h: bool, bounds: Option<[f64; 4]>| -> (Vec<f64>, f64, i32, i32) {
        let n = 2usize;
        let liv = 78 + 3 * n;
        let lv = 130 + (n * (n + 27)) / 2;
        let mut iv = vec![0i32; liv];
        let mut v = vec![0.0; lv];
        divset(2, &mut iv, liv, lv, &mut v).expect("divset");
        iv[16] = 200; // mxfcal
        iv[17] = 150; // mxiter
        iv[20] = 0; // outlev (no printing)
        let mut x = vec![-1.2, 1.0];
        let mut d = vec![1.0, 1.0];
        let mut fx = f64::INFINITY;
        let mut g_buf = vec![0.0; n];
        let mut h_buf = vec![0.0; n * (n + 1) / 2];
        let mut cb = NoopPortCallbacks;

        loop {
            nlminb_iterate(
                bounds.as_ref().map(|b| b.as_slice()),
                &mut d,
                &mut fx,
                if use_g { Some(&g_buf) } else { None },
                if use_h { Some(&mut h_buf) } else { None },
                &mut iv,
                liv,
                lv,
                n,
                &mut v,
                &mut x,
                &mut cb,
            );
            if iv[0] == 2 && use_g {
                rosen_g(&x, &mut g_buf);
                if use_h {
                    rosen_h(&x, &mut h_buf);
                }
            } else if iv[0] < 3 {
                fx = rosen(&x);
            }
            if iv[0] >= 3 {
                break;
            }
        }
        (x, v[9], iv[0], iv[30])
    };

    // Unconstrained: drmnf, drmng, drmnh
    let (par_f, obj_f, code_f, iter_f) = run_nlminb(false, false, None);
    assert_eq!(code_f, 3, "drmnf code");
    assert_eq!(iter_f, 35);
    assert_slice_close(&par_f, &[1.0, 1.0], 1e-8, "drmnf.par");
    assert_close(obj_f, 0.0, 1e-16, "drmnf.obj");

    let (par_g, obj_g, code_g, iter_g) = run_nlminb(true, false, None);
    assert_eq!(code_g, 3, "drmng code");
    assert_eq!(iter_g, 35);
    assert_slice_close(&par_g, &[1.0, 1.0], 1e-9, "drmng.par");
    assert_close(obj_g, 0.0, 1e-18, "drmng.obj");

    let (par_h, obj_h, code_h, iter_h) = run_nlminb(true, true, None);
    assert_eq!(code_h, 3, "drmnh code");
    assert_eq!(iter_h, 25);
    assert_slice_close(&par_h, &[1.0, 1.0], 1e-12, "drmnh.par");
    assert_close(obj_h, 0.0, 1e-24, "drmnh.obj");

    // Box-constrained [-2, 0.5] x [-2, 0.5]: drmnfb, drmngb, drmnhb
    let b = Some([-2.0, 0.5, -2.0, 0.5]);
    let (par_fb, obj_fb, code_fb, iter_fb) = run_nlminb(false, false, b);
    assert_eq!(code_fb, 4, "drmnfb code");
    assert_eq!(iter_fb, 14);
    assert_slice_close(&par_fb, &[0.5, 0.25], 1e-9, "drmnfb.par");
    assert_close(obj_fb, 0.25, 1e-12, "drmnfb.obj");

    let (par_gb, obj_gb, code_gb, iter_gb) = run_nlminb(true, false, b);
    assert_eq!(code_gb, 5, "drmngb code");
    assert_eq!(iter_gb, 14);
    assert_slice_close(&par_gb, &[0.5, 0.25], 1e-12, "drmngb.par");
    assert_close(obj_gb, 0.25, 1e-12, "drmngb.obj");

    let (par_hb, obj_hb, code_hb, iter_hb) = run_nlminb(true, true, b);
    assert_eq!(code_hb, 5, "drmnhb code");
    assert_eq!(iter_hb, 16);
    assert_slice_close(&par_hb, &[0.5, 0.25], 1e-12, "drmnhb.par");
    assert_close(obj_hb, 0.25, 1e-12, "drmnhb.obj");
}

#[test]
fn test_port_nls_unconstrained_and_bounded_match_r462() {
    let n = 12usize;
    let p = 2usize;
    let t_x: Vec<f64> = (0..n).map(|i| 3.0 * i as f64 / (n - 1) as f64).collect();
    let noise = [0.02, -0.01, 0.03, -0.02, 0.01, 0.0, -0.01, 0.02, -0.01, 0.01, 0.0, -0.02];
    let t_y: Vec<f64> = t_x.iter().zip(noise.iter()).map(|(&xi, &ni)| 2.5 * (-0.8 * xi).exp() + ni).collect();

    let eval_rj = |x: &[f64], r: &mut [f64], dr: &mut [f64]| {
        let a = x[0];
        let b = x[1];
        for i in 0..n {
            let e = (-b * t_x[i]).exp();
            r[i] = a * e - t_y[i];
            dr[i] = e;
            dr[n + i] = -a * t_x[i] * e;
        }
    };

    let run_nls = |bounds: Option<[f64; 4]>| -> (Vec<f64>, f64, i32) {
        let liv = 4 * p + 82;
        let lv = 105 + p * (2 * p + 20);
        let mut iv = vec![0i32; liv];
        let mut v = vec![0.0; lv];
        divset(1, &mut iv, liv, lv, &mut v).expect("divset(1)");
        iv[20] = 0; // outlev
        iv[56] = 0; // rdreq
        let mut d = vec![1.0; p];
        let mut x = vec![1.0, 0.2];
        let mut r = vec![0.0; n];
        let mut rd = vec![0.0; n];
        let mut dr = vec![0.0; n * p];
        let mut cb = NoopPortCallbacks;

        loop {
            nlsb_iterate(
                bounds.as_ref().map(|b| b.as_slice()),
                &mut d,
                &mut dr,
                &mut iv,
                liv,
                lv,
                n,
                n,
                p,
                &mut r,
                &mut rd,
                &mut v,
                &mut x,
                &mut cb,
            );
            if iv[0] >= 3 {
                break;
            }
            eval_rj(&x, &mut r, &mut dr);
        }
        eval_rj(&x, &mut r, &mut dr);
        let rss: f64 = r.iter().map(|&ri| ri * ri).sum();
        (x, rss, iv[0])
    };

    // Unconstrained (drn2g)
    let (coef_u, rss_u, code_u) = run_nls(None);
    assert_eq!(code_u, 5, "drn2g code");
    assert_slice_close(&coef_u, &[2.51364516151529, 0.804055449899591], 1e-9, "drn2g.coef");
    assert_close(rss_u, 0.0026896248478422585, 1e-12, "drn2g.rss");

    // Bounded [0.1, 2.0] x [0.1, 0.5] (drn2gb)
    let (coef_b, rss_b, code_b) = run_nls(Some([0.1, 2.0, 0.1, 0.5]));
    assert_eq!(code_b, 5, "drn2gb code");
    assert_slice_close(&coef_b, &[2.0, 0.5], 1e-10, "drn2gb.coef");
    assert_close(rss_b, 0.70449962053074555, 1e-12, "drn2gb.rss");
}

#[test]
fn test_port_numeric_helpers() {
    assert!(dr7mdc(3) > 0.0 && dr7mdc(3) < 1e-15);
    assert_close(dd7tpr(3, &[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]), 32.0, 1e-15, "dd7tpr");
    assert_close(dv2nrm(2, &[3.0, 4.0]), 5.0, 1e-15, "dv2nrm");

    let mut w = [0.0; 3];
    dv2axy(3, &mut w, 2.0, &[1.0, 2.0, 3.0], &[10.0, 20.0, 30.0]);
    assert_slice_close(&w, &[12.0, 24.0, 36.0], 1e-15, "dv2axy");

    let mut dst = [0.0; 3];
    dv7cpy(3, &mut dst, &w);
    assert_slice_close(&dst, &w, 1e-15, "dv7cpy");

    dv7scl(3, &mut dst, 0.5, &w);
    assert_slice_close(&dst, &[6.0, 12.0, 18.0], 1e-15, "dv7scl");

    dv7scp(3, &mut dst, 7.0);
    assert_slice_close(&dst, &[7.0, 7.0, 7.0], 1e-15, "dv7scp");

    let mut a = [1.0, 2.0, 3.0];
    let mut b = [4.0, 5.0, 6.0];
    dv7swp(3, &mut a, &mut b);
    assert_slice_close(&a, &[4.0, 5.0, 6.0], 1e-15, "dv7swp.a");
    assert_slice_close(&b, &[1.0, 2.0, 3.0], 1e-15, "dv7swp.b");

    let ip = [3, 1, 2];
    let mut inv = [0; 3];
    i7pnvr(3, &mut inv, &ip);
    assert_eq!(inv, [2, 3, 1]);
    let mut cp = [0; 3];
    i7copy(3, &mut cp, &ip);
    assert_eq!(cp, ip);

    let mut x = [10.0, 20.0, 30.0];
    dv7ipr(3, &ip, &mut x);
    assert_slice_close(&x, &[30.0, 10.0, 20.0], 1e-15, "dv7ipr");
    dv7prm(3, &ip, &mut x);
    assert_slice_close(&x, &[10.0, 20.0, 30.0], 1e-15, "dv7prm");

    let mut v = vec![0.0; 60];
    dv7dfl(2, 60, &mut v);
    assert!(v[34] > 0.0);
}

#[test]
fn test_loess_narrow_span_nf_lt_kk_matches_r() {
    use robigo_rtapi::stats_kernels::loess::LoessCallbacks;

    struct RecLoessCb {
        codes: Vec<i32>,
        reals: Vec<String>,
    }
    impl LoessCallbacks for RecLoessCb {
        fn warn_code(&mut self, code: i32) {
            self.codes.push(code);
        }
        fn warn_reals(&mut self, msg: &str, _vals: &[f64]) {
            self.reals.push(msg.to_string());
        }
    }

    let x = [1.0, 2.0, 3.0, 4.0, 5.0];
    let y = [1.0, 4.0, 9.0, 16.0, 25.0];
    let w = [1.0; 5];
    let n = 5usize;
    let d = 1usize;
    let span = 0.4;
    let degree = 2i32;
    let nf = ((n as f64 * span).floor() as usize).min(n); // 2 < kk = 3
    let nvmax = 200usize;
    let ncmax = nvmax;
    let vc = 1usize << d;
    let liv = 50 + (vc + 4) * ncmax + 2 * n + nf * nvmax;
    let lv = 50 + (3 * d + 3) * nvmax + n + (d + 2 + 1) * nf * nvmax;

    // Interpolate surface + exact hat matrix
    let mut iv = vec![0i32; liv];
    let mut v = vec![0.0; lv];
    let mut cb = RecLoessCb { codes: Vec::new(), reals: Vec::new() };
    lowesd(&mut iv, liv, lv, &mut v, d, n, span, degree, nf, nvmax, true, &mut cb);
    v[1] = span * 0.2;
    let mut diagl = vec![0.0; n];
    lowesb(&x, &y, &w, &mut diagl, true, &mut iv, &mut v, &mut cb);
    let mut fitted = vec![0.0; n];
    lowese(&iv, &v, n, &x, &mut fitted, &mut cb);
    assert_slice_close(&fitted, &y, 1e-10, "loess.narrow.fitted");
    assert!(cb.reals.iter().any(|m| m.contains("pseudoinverse used at")));

    let mut l_mat = vec![0.0; n * n];
    lowesl(&mut iv, &mut v, n, &x, &mut l_mat, &mut cb);
    let mut ll = vec![0.0; n * n];
    let mut trl = 0.0;
    let mut d1 = 0.0;
    let mut d2 = 0.0;
    lowesc(n, &mut l_mat, &mut ll, &mut trl, &mut d1, &mut d2);
    assert_close(trl, 5.0, 1e-10, "loess.narrow.trl");

    // Direct surface with ihat = 1 and ihat = 2
    let mut iv2 = vec![0i32; liv];
    let mut v2 = vec![0.0; lv];
    lowesd(&mut iv2, liv, lv, &mut v2, d, n, span, degree, nf, nvmax, false, &mut cb);
    let mut fit_dir = vec![0.0; n];
    let mut l_diag = vec![0.0; n];
    lowesf(&x, &y, &w, &mut iv2, &mut v2, n, &x, &mut l_diag, 1, &mut fit_dir, &mut cb);
    assert_slice_close(&fit_dir, &y, 1e-10, "loess.narrow.direct.ihat1");

    let mut l_full = vec![0.0; n * n];
    lowesf(&x, &y, &w, &mut iv2, &mut v2, n, &x, &mut l_full, 2, &mut fit_dir, &mut cb);
    assert_slice_close(&fit_dir, &y, 1e-10, "loess.narrow.direct.ihat2");

    // Repeated predictors with nf = 1 (x = c(1,1,1,2,3), y = 1:5, span = 0.2, direct, ihat = 1)
    let xr = [1.0, 1.0, 1.0, 2.0, 3.0];
    let yr = [1.0, 2.0, 3.0, 4.0, 5.0];
    let nf_r = 1usize;
    let liv_r = 50 + (vc + 4) * ncmax + 2 * n + nf_r * nvmax;
    let lv_r = 50 + (3 * d + 3) * nvmax + n + (d + 2 + 1) * nf_r * nvmax;
    let mut iv_r = vec![0i32; liv_r];
    let mut v_r = vec![0.0; lv_r];
    let mut cb_r = RecLoessCb { codes: Vec::new(), reals: Vec::new() };
    lowesd(&mut iv_r, liv_r, lv_r, &mut v_r, d, n, 0.2, degree, nf_r, nvmax, false, &mut cb_r);
    let mut fit_r = vec![-1.0; n];
    let mut l_diag_r = vec![0.0; n];
    lowesf(&xr, &yr, &w, &mut iv_r, &mut v_r, n, &xr, &mut l_diag_r, 1, &mut fit_r, &mut cb_r);
    assert_slice_close(&fit_r, &[0.0; 5], 1e-15, "loess.repeated_x.fitted");
    assert!(cb_r.codes.contains(&123), "expected warning 123, got {:?}", cb_r.codes);

    // 2D narrow-span direct exact statistics (nf = 3 < kk = 6) matching GNU R workspace behavior
    let n2 = 6usize;
    let d2 = 2usize;
    let x2 = [0.0, 0.1, 0.4, 0.7, 0.8, 1.0, 0.2, 0.2, 0.1, 0.7, 0.5, 0.9]; // column-major 6x2
    let y2 = [2.0, 1.0, 4.0, 5.0, 1.5, 0.5];
    let w2 = [1.0; 6];
    let nf2 = 3usize;
    let vc2 = 1usize << d2;
    let liv2 = 50 + (vc2 + 4) * ncmax + 2 * n2 + nf2 * nvmax;
    let lv2 = 50 + (3 * d2 + 3) * nvmax + n2 + (d2 + 2 + 1) * nf2 * nvmax;
    let mut iv_2d = vec![0i32; liv2];
    let mut v_2d = vec![0.0; lv2];
    let mut cb_2d = RecLoessCb { codes: Vec::new(), reals: Vec::new() };
    lowesd(&mut iv_2d, liv2, lv2, &mut v_2d, d2, n2, 0.5, 2, nf2, nvmax, false, &mut cb_2d);
    let mut fit_2d = vec![0.0; n2];
    let mut l_2d = vec![0.0; n2 * n2];
    lowesf(&x2, &y2, &w2, &mut iv_2d, &mut v_2d, n2, &x2, &mut l_2d, 2, &mut fit_2d, &mut cb_2d);
    let mut ll_2d = vec![0.0; n2 * n2];
    let mut trl_2d = 0.0;
    let mut d1_2d = 0.0;
    let mut d2_2d = 0.0;
    lowesc(n2, &mut l_2d, &mut ll_2d, &mut trl_2d, &mut d1_2d, &mut d2_2d);
    assert_slice_close(&fit_2d, &y2, 1e-10, "loess.2d_narrow.fitted");
    assert_close(trl_2d, 3.5542913820465154, 1e-10, "loess.2d_narrow.trl");
    assert_close(d1_2d, 2.2822962301198881, 1e-10, "loess.2d_narrow.delta1");
    assert_close(d2_2d, 1.2677907816153431, 1e-10, "loess.2d_narrow.delta2");
}

#[test]
fn test_supsmu_small_samples_no_panic() {
    let mut sm_params = SupsmuParams::default();
    setsmu(&mut sm_params, 0);
    let mut cb = NoopPprCallbacks;

    // n = 3 distinct points
    let x3 = [1.0, 2.0, 3.0];
    let y3 = [1.0, 2.0, 1.0];
    let w3 = [1.0; 3];
    let mut smo3 = [0.0; 3];
    let mut sc3 = [0.0; 21];
    let mut edf = 0.0;
    supsmu(3, &x3, &y3, &w3, 1, 0.0, 0.0, &mut smo3, &mut sc3, &mut edf, &sm_params, &mut cb);
    let third = 4.0 / 3.0;
    assert_slice_close(&smo3, &[third, third, third], 1e-12, "supsmu.n3");

    // n = 4 periodic smooth (both ends wrap simultaneously when j = 3;
    // upstream ppr.f:1182 reads x(5)/y(5) out of bounds, so safe Rust
    // intentionally wraps both endpoints independently instead of replicating UB)
    let x4 = [0.1, 0.4, 0.6, 0.8];
    let y4 = [1.0, 2.0, 3.0, 4.0];
    let w4 = [1.0; 4];
    let mut smo4 = [0.0; 4];
    let mut sc4 = [0.0; 28];
    supsmu(4, &x4, &y4, &w4, 2, 0.5, 0.0, &mut smo4, &mut sc4, &mut edf, &sm_params, &mut cb);
    assert!(smo4.iter().all(|v| v.is_finite()), "supsmu.n4.periodic non-finite: {smo4:?}");

    // n = 4 periodic smooth on an evenly spaced grid: shifting y by one quarter-period
    // must rotate the fitted values identically (gap-free periodic window)
    let xg = [0.125, 0.375, 0.625, 0.875];
    let yg = [1.0, 2.0, 4.0, 3.0];
    let yg_rot = [2.0, 4.0, 3.0, 1.0];
    let mut smo_g = [0.0; 4];
    let mut smo_g_rot = [0.0; 4];
    supsmu(4, &xg, &yg, &w4, 2, 0.5, 0.0, &mut smo_g, &mut sc4, &mut edf, &sm_params, &mut cb);
    supsmu(4, &xg, &yg_rot, &w4, 2, 0.5, 0.0, &mut smo_g_rot, &mut sc4, &mut edf, &sm_params, &mut cb);
    assert_slice_close(&smo_g_rot, &[smo_g[1], smo_g[2], smo_g[3], smo_g[0]], 1e-12, "supsmu.n4.periodic.rotation");

    // n = 10 periodic smooth (in-bounds in GNU R; matches oracle to machine precision)
    let n10 = 10usize;
    let x10: Vec<f64> = (0..n10).map(|i| i as f64 / 10.0 + 0.05).collect();
    let y10: Vec<f64> = x10.iter().map(|&xi| (2.0 * std::f64::consts::PI * xi).sin()).collect();
    let w10 = vec![1.0; n10];
    let mut smo10 = vec![0.0; n10];
    let mut sc10 = vec![0.0; 7 * n10];
    supsmu(n10, &x10, &y10, &w10, 2, 0.5, 0.0, &mut smo10, &mut sc10, &mut edf, &sm_params, &mut cb);
    let expected_p10 = [
        0.115573856339278,
        0.302576284107128,
        0.374004855535699,
        0.302576284107128,
        0.115573856339278,
        -0.115573856339278,
        -0.302576284107127,
        -0.374004855535699,
        -0.302576284107128,
        -0.115573856339279,
    ];
    assert_slice_close(&smo10, &expected_p10, 1e-12, "supsmu.n10.periodic");
}

#[test]
fn test_interrupt_propagation_in_smart_and_kmns() {
    use robigo_rtapi::stats_kernels::{kmns::KmnsCallbacks, ppr::PprCallbacks, splines::SplinesCallbacks};

    struct IntrPprCb;
    impl SplinesCallbacks for IntrPprCb {}
    impl PprCallbacks for IntrPprCb {
        fn check_interrupt(&mut self) -> bool {
            true
        }
    }

    let np = 10usize;
    let p = 2usize;
    let q = 1usize;
    let x_mat: Vec<f64> = (0..(p * np)).map(|i| (i as f64) * 0.1).collect();
    let yp: Vec<f64> = (0..np).map(|i| (i as f64).sin()).collect();
    let wp = vec![1.0; np];
    let ww = [1.0];
    let mut smod = vec![0.0; (p + q + 2 * np) + q + 9];
    let mut sp = vec![0.0; np * (q + 15) + q + 3 * p];
    let mut dp = vec![0.0; p * (p + 1) / 2 + 6 * p];
    let mut edf_v = vec![0.0; 1];
    let mut ppr_params = PprParams::default();
    setppr(&mut ppr_params, 0.0, 0.0, 2, 0, 5.0, 1.0);
    let mut cb = IntrPprCb;
    let res =
        smart(1, 1, p, q, np, &wp, &x_mat, &yp, &ww, &mut smod, &mut sp, &mut dp, &mut edf_v, &mut ppr_params, &mut cb);
    assert_eq!(res, Err("interrupted"));

    struct IntrKmnsCb;
    impl KmnsCallbacks for IntrKmnsCb {
        fn check_interrupt(&mut self) -> bool {
            true
        }
    }

    // 9 points in 1D with 3 clusters so optra leaves indx < m and qtran makes a transfer
    let a = [0.0, 0.4, 0.9, 1.1, 1.5, 2.0, 2.4, 2.9, 3.3];
    let mut c = [0.1, 0.2, 3.0];
    let mut ic1 = vec![0i32; 9];
    let mut ic2 = vec![0i32; 9];
    let mut nc = vec![0i32; 3];
    let mut an1 = vec![0.0; 3];
    let mut an2 = vec![0.0; 3];
    let mut ncp = vec![0i32; 3];
    let mut d = vec![0.0; 9];
    let mut itran = vec![1000i32; 3];
    let mut live = vec![0i32; 3];
    let mut iter = 10i32;
    let mut wss = vec![0.0; 3];
    let mut ifault = 0i32;
    let mut kcb = IntrKmnsCb;
    let kres = kmns(
        &a,
        9,
        1,
        &mut c,
        3,
        &mut ic1,
        &mut ic2,
        &mut nc,
        &mut an1,
        &mut an2,
        &mut ncp,
        &mut d,
        &mut itran,
        &mut live,
        &mut iter,
        &mut wss,
        &mut ifault,
        &mut kcb,
    );
    assert_eq!(kres, Err("interrupted"));

    // Directly exercise qtran's check_interrupt() path by forcing a transfer inside qtran
    use robigo_rtapi::stats_kernels::kmns::qtran;
    let qa = [0.0, 0.1, 10.0, 10.1];
    let mut qc = [10.0, 0.0];
    let mut qic1 = [1, 1, 2, 2]; // swapped assignments so qtran transfers points
    let mut qic2 = [2, 2, 1, 1];
    let mut qnc = [2, 2];
    let mut qan1 = [2.0, 2.0];
    let mut qan2 = [2.0 / 3.0, 2.0 / 3.0];
    let mut qncp = [10, 10];
    let mut qd = [200.0; 4];
    let mut qitran = [1, 1];
    let mut qindx = 0i32;
    let mut qimax = 1000i32;
    let mut qcb = IntrKmnsCb;
    let qres = qtran(
        &qa,
        4,
        1,
        &mut qc,
        2,
        &mut qic1,
        &mut qic2,
        &mut qnc,
        &mut qan1,
        &mut qan2,
        &mut qncp,
        &mut qd,
        &mut qitran,
        &mut qindx,
        0,
        &mut qimax,
        &mut qcb,
    );
    assert_eq!(qres, Err("interrupted"));
}

#[test]
fn test_splines_sbart_trace_format_matches_r() {
    use robigo_rtapi::stats_kernels::splines::SplinesCallbacks;

    struct BufSplinesCb(String);
    impl SplinesCallbacks for BufSplinesCb {
        fn printf(&mut self, s: &str) {
            self.0.push_str(s);
        }
    }

    let n = 15usize;
    let x: Vec<f64> = (0..n).map(|i| i as f64 / (n - 1) as f64).collect();
    let noise = [0.1, -0.05, 0.08, -0.1, 0.03, 0.07, -0.06, 0.02, -0.08, 0.09, -0.04, 0.05, -0.03, 0.06, -0.02];
    let y: Vec<f64> =
        x.iter().zip(noise.iter()).map(|(&xi, &ni)| (2.0 * std::f64::consts::PI * xi).sin() + ni).collect();
    let mut knot = vec![0.0; n + 6];
    for i in 0..3 {
        knot[i] = x[0];
    }
    knot[3..(n + 3)].copy_from_slice(&x[..n]);
    for i in 0..3 {
        knot[3 + n + i] = x[n - 1];
    }
    let nk = n + 2;
    let mut ws = vec![1.0; n];
    let mut coef = vec![0.0; nk];
    let mut sz = vec![0.0; n];
    let mut lev = vec![0.0; n];
    let mut crit = 0.0;
    let mut iparms = [1, -1, 500, 0]; // ispar = -1 enables tracing
    let mut spar = 0.0;
    let mut parms = [-1.5, 1.5, 1e-4, 2e-8, 0.0];
    let mut scrtch = vec![0.0; 17 * nk + 1];
    let mut ier = 0i32;
    let mut cb = BufSplinesCb(String::new());

    rbart(
        1.0,
        0.0,
        &x,
        &y,
        &mut ws,
        0.0,
        n,
        &knot,
        nk,
        &mut coef,
        &mut sz,
        &mut lev,
        &mut crit,
        &mut iparms,
        &mut spar,
        &mut parms,
        &mut scrtch,
        4,
        1,
        &mut ier,
        &mut cb,
    );
    assert_eq!(ier, 0);
    let expected = [
        "sbart (ratio =   6.3371537e-05) iterations; initial tol1 = 3.334042e-05 :",
        "       spar            GCV      b - a           e  Kind   NEW lspar         crit",
        " -------------------------------------------------------------------------------",
        "-0.35410197   0.0306321333 3.0000e+00           0 GS -- 8.95245e-05    0.0135638",
        " 0.35410197   0.0135637508 1.8541e+00      1.8541 FP GS    0.130065     0.305159",
        " 0.35410197   0.0135637508 1.1459e+00      1.1459 FP PI 3.45282e-07    0.0301904",
        " 0.35410197   0.0135637508 7.7179e-01     0.43769 FP GS  0.00144478    0.0343981",
        " 0.35410197   0.0135637508 5.0128e-01     0.43769 FP GS 1.07143e-05     0.022698",
        " 0.35410197   0.0135637508 2.9480e-01     -0.3341 FP GS 0.000259002    0.0121984",
        " 0.41796068   0.0121983884 1.6718e-01     0.16718 FP PI  0.00030008    0.0124049",
        " 0.41796068   0.0121983884 7.2708e-02    0.063859 FP PI 0.000203336    0.0121309",
        " 0.40341481   0.0121308647 6.3859e-02   0.0088493 FP PI  0.00021866    0.0121199",
        " 0.40778249   0.0121199307 1.4546e-02   -0.014546 FP PI 0.000217206    0.0121199",
        " 0.40738158   0.0121198931 4.3677e-03   0.0043677 FP PI 0.000217672    0.0121199",
        " 0.40751048   0.0121198816 4.0090e-04  -0.0004009 FP PI 0.000217793    0.0121199",
        " 0.40751048   0.0121198816 1.6224e-04   0.0001289 FP PI 0.000217552    0.0121199",
        " 0.40751048   0.0121198816 6.6683e-05  1.8189e-06  >>>  0.000217552    0.0121199",
    ];
    let lines: Vec<&str> = cb.0.lines().collect();
    assert_eq!(lines, expected);
}
