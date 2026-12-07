//! Pure-Rust port of GNU R 4.6.2's `stats` native library — Part 1 (28 C files,
//! zero Fortran/LAPACK dependencies; Wave 8D-2a, M8 L4).
//!
//! Exports `PART1_C_ENTRIES`, `PART1_CALL_ENTRIES`, and `PART1_EXT_ENTRIES`
//! matching `stats/src/init.c`'s exact routine names and arities so Wave 8D-2b
//! can combine Part 1 + Part 2 directly into `builtin_dll("stats", ...)`.
//! All entry points delegate to `#[cold]` implementations so startup
//! (`--vanilla -e 1`) faults zero extra `.text` pages.

mod common;
mod complete_cases;
mod cov;
mod deriv;
mod distn;
mod family;
mod fft;
mod interp;
mod loglin;
mod model;
mod nls;
mod optim;
mod random;
mod runmed_bw;
mod smooth;

use robigo_rtcore::{Cx, RResult, Sexp};
use std::ffi::{c_int, c_void};

/// `.C` entry table for `stats` Part 1.
pub(crate) const PART1_C_ENTRIES: &[(&[u8], *const c_void, i32)] =
    &[(b"rcont2", robigo_rtapi_stats_rcont2 as *const c_void, 8)];

/// `.Call` entry table for `stats` Part 1.
pub(crate) const PART1_CALL_ENTRIES: &[(&[u8], *const c_void, i32)] = &[
    // Direct CallEntries (32)
    (b"isoreg", robigo_rtapi_stats_isoreg as *const c_void, 1),
    (b"monoFC_m", robigo_rtapi_stats_monoFC_m as *const c_void, 2),
    (b"numeric_deriv", robigo_rtapi_stats_numeric_deriv as *const c_void, 6),
    (b"nls_iter", robigo_rtapi_stats_nls_iter as *const c_void, 3),
    (b"logit_link", robigo_rtapi_stats_logit_link as *const c_void, 1),
    (b"logit_linkinv", robigo_rtapi_stats_logit_linkinv as *const c_void, 1),
    (b"logit_mu_eta", robigo_rtapi_stats_logit_mu_eta as *const c_void, 1),
    (b"binomial_dev_resids", robigo_rtapi_stats_binomial_dev_resids as *const c_void, 3),
    (b"cor", robigo_rtapi_stats_cor as *const c_void, 4),
    (b"cov", robigo_rtapi_stats_cov as *const c_void, 4),
    (b"updateform", robigo_rtapi_stats_updateform as *const c_void, 2),
    (b"fft", robigo_rtapi_stats_fft as *const c_void, 2),
    (b"mvfft", robigo_rtapi_stats_mvfft as *const c_void, 2),
    (b"nextn", robigo_rtapi_stats_nextn as *const c_void, 2),
    (b"r2dtable", robigo_rtapi_stats_r2dtable as *const c_void, 3),
    (b"lowess", robigo_rtapi_stats_lowess as *const c_void, 5),
    (b"BinDist", robigo_rtapi_stats_BinDist as *const c_void, 5),
    (b"Rsm", robigo_rtapi_stats_Rsm as *const c_void, 3),
    (b"tukeyline", robigo_rtapi_stats_tukeyline as *const c_void, 4),
    (b"runmed", robigo_rtapi_stats_runmed as *const c_void, 6),
    (b"ksmooth", robigo_rtapi_stats_ksmooth as *const c_void, 5),
    (b"SplineCoef", robigo_rtapi_stats_SplineCoef as *const c_void, 3),
    (b"SplineEval", robigo_rtapi_stats_SplineEval as *const c_void, 2),
    (b"Approx", robigo_rtapi_stats_Approx as *const c_void, 8),
    (b"ApproxTest", robigo_rtapi_stats_ApproxTest as *const c_void, 5),
    (b"LogLin", robigo_rtapi_stats_LogLin as *const c_void, 7),
    (b"bw_den", robigo_rtapi_stats_bw_den as *const c_void, 2),
    (b"bw_den_binned", robigo_rtapi_stats_bw_den_binned as *const c_void, 1),
    (b"bw_ucv", robigo_rtapi_stats_bw_ucv as *const c_void, 4),
    (b"bw_bcv", robigo_rtapi_stats_bw_bcv as *const c_void, 4),
    (b"bw_phi4", robigo_rtapi_stats_bw_phi4 as *const c_void, 4),
    (b"bw_phi6", robigo_rtapi_stats_bw_phi6 as *const c_void, 4),
    // MATH2_1 (6)
    (b"dchisq", robigo_rtapi_stats_dchisq as *const c_void, 3),
    (b"dexp", robigo_rtapi_stats_dexp as *const c_void, 3),
    (b"dgeom", robigo_rtapi_stats_dgeom as *const c_void, 3),
    (b"dpois", robigo_rtapi_stats_dpois as *const c_void, 3),
    (b"dt", robigo_rtapi_stats_dt as *const c_void, 3),
    (b"dsignrank", robigo_rtapi_stats_dsignrank as *const c_void, 3),
    // MATH2_2 (12)
    (b"pchisq", robigo_rtapi_stats_pchisq as *const c_void, 4),
    (b"qchisq", robigo_rtapi_stats_qchisq as *const c_void, 4),
    (b"pexp", robigo_rtapi_stats_pexp as *const c_void, 4),
    (b"qexp", robigo_rtapi_stats_qexp as *const c_void, 4),
    (b"pgeom", robigo_rtapi_stats_pgeom as *const c_void, 4),
    (b"qgeom", robigo_rtapi_stats_qgeom as *const c_void, 4),
    (b"ppois", robigo_rtapi_stats_ppois as *const c_void, 4),
    (b"qpois", robigo_rtapi_stats_qpois as *const c_void, 4),
    (b"pt", robigo_rtapi_stats_pt as *const c_void, 4),
    (b"qt", robigo_rtapi_stats_qt as *const c_void, 4),
    (b"psignrank", robigo_rtapi_stats_psignrank as *const c_void, 4),
    (b"qsignrank", robigo_rtapi_stats_qsignrank as *const c_void, 4),
    // MATH3_1 (15)
    (b"dbeta", robigo_rtapi_stats_dbeta as *const c_void, 4),
    (b"dbinom", robigo_rtapi_stats_dbinom as *const c_void, 4),
    (b"dcauchy", robigo_rtapi_stats_dcauchy as *const c_void, 4),
    (b"df", robigo_rtapi_stats_df as *const c_void, 4),
    (b"dgamma", robigo_rtapi_stats_dgamma as *const c_void, 4),
    (b"dlnorm", robigo_rtapi_stats_dlnorm as *const c_void, 4),
    (b"dlogis", robigo_rtapi_stats_dlogis as *const c_void, 4),
    (b"dnbinom", robigo_rtapi_stats_dnbinom as *const c_void, 4),
    (b"dnbinom_mu", robigo_rtapi_stats_dnbinom_mu as *const c_void, 4),
    (b"dnorm", robigo_rtapi_stats_dnorm as *const c_void, 4),
    (b"dweibull", robigo_rtapi_stats_dweibull as *const c_void, 4),
    (b"dunif", robigo_rtapi_stats_dunif as *const c_void, 4),
    (b"dnt", robigo_rtapi_stats_dnt as *const c_void, 4),
    (b"dnchisq", robigo_rtapi_stats_dnchisq as *const c_void, 4),
    (b"dwilcox", robigo_rtapi_stats_dwilcox as *const c_void, 4),
    // MATH3_2 (30)
    (b"pbeta", robigo_rtapi_stats_pbeta as *const c_void, 5),
    (b"qbeta", robigo_rtapi_stats_qbeta as *const c_void, 5),
    (b"pbinom", robigo_rtapi_stats_pbinom as *const c_void, 5),
    (b"qbinom", robigo_rtapi_stats_qbinom as *const c_void, 5),
    (b"pcauchy", robigo_rtapi_stats_pcauchy as *const c_void, 5),
    (b"qcauchy", robigo_rtapi_stats_qcauchy as *const c_void, 5),
    (b"pf", robigo_rtapi_stats_pf as *const c_void, 5),
    (b"qf", robigo_rtapi_stats_qf as *const c_void, 5),
    (b"pgamma", robigo_rtapi_stats_pgamma as *const c_void, 5),
    (b"qgamma", robigo_rtapi_stats_qgamma as *const c_void, 5),
    (b"plnorm", robigo_rtapi_stats_plnorm as *const c_void, 5),
    (b"qlnorm", robigo_rtapi_stats_qlnorm as *const c_void, 5),
    (b"plogis", robigo_rtapi_stats_plogis as *const c_void, 5),
    (b"qlogis", robigo_rtapi_stats_qlogis as *const c_void, 5),
    (b"pnbinom", robigo_rtapi_stats_pnbinom as *const c_void, 5),
    (b"qnbinom", robigo_rtapi_stats_qnbinom as *const c_void, 5),
    (b"pnbinom_mu", robigo_rtapi_stats_pnbinom_mu as *const c_void, 5),
    (b"qnbinom_mu", robigo_rtapi_stats_qnbinom_mu as *const c_void, 5),
    (b"pnorm", robigo_rtapi_stats_pnorm as *const c_void, 5),
    (b"qnorm", robigo_rtapi_stats_qnorm as *const c_void, 5),
    (b"pweibull", robigo_rtapi_stats_pweibull as *const c_void, 5),
    (b"qweibull", robigo_rtapi_stats_qweibull as *const c_void, 5),
    (b"punif", robigo_rtapi_stats_punif as *const c_void, 5),
    (b"qunif", robigo_rtapi_stats_qunif as *const c_void, 5),
    (b"pnt", robigo_rtapi_stats_pnt as *const c_void, 5),
    (b"qnt", robigo_rtapi_stats_qnt as *const c_void, 5),
    (b"pnchisq", robigo_rtapi_stats_pnchisq as *const c_void, 5),
    (b"qnchisq", robigo_rtapi_stats_qnchisq as *const c_void, 5),
    (b"pwilcox", robigo_rtapi_stats_pwilcox as *const c_void, 5),
    (b"qwilcox", robigo_rtapi_stats_qwilcox as *const c_void, 5),
    // MATH4_1 (3)
    (b"dhyper", robigo_rtapi_stats_dhyper as *const c_void, 5),
    (b"dnbeta", robigo_rtapi_stats_dnbeta as *const c_void, 5),
    (b"dnf", robigo_rtapi_stats_dnf as *const c_void, 5),
    // MATH4_2 (8)
    (b"phyper", robigo_rtapi_stats_phyper as *const c_void, 6),
    (b"qhyper", robigo_rtapi_stats_qhyper as *const c_void, 6),
    (b"pnbeta", robigo_rtapi_stats_pnbeta as *const c_void, 6),
    (b"qnbeta", robigo_rtapi_stats_qnbeta as *const c_void, 6),
    (b"pnf", robigo_rtapi_stats_pnf as *const c_void, 6),
    (b"qnf", robigo_rtapi_stats_qnf as *const c_void, 6),
    (b"ptukey", robigo_rtapi_stats_ptukey as *const c_void, 6),
    (b"qtukey", robigo_rtapi_stats_qtukey as *const c_void, 6),
    // RAND1 (6)
    (b"rchisq", robigo_rtapi_stats_rchisq as *const c_void, 2),
    (b"rexp", robigo_rtapi_stats_rexp as *const c_void, 2),
    (b"rgeom", robigo_rtapi_stats_rgeom as *const c_void, 2),
    (b"rpois", robigo_rtapi_stats_rpois as *const c_void, 2),
    (b"rt", robigo_rtapi_stats_rt as *const c_void, 2),
    (b"rsignrank", robigo_rtapi_stats_rsignrank as *const c_void, 2),
    // RAND2 (14)
    (b"rbeta", robigo_rtapi_stats_rbeta as *const c_void, 3),
    (b"rbinom", robigo_rtapi_stats_rbinom as *const c_void, 3),
    (b"rcauchy", robigo_rtapi_stats_rcauchy as *const c_void, 3),
    (b"rf", robigo_rtapi_stats_rf as *const c_void, 3),
    (b"rgamma", robigo_rtapi_stats_rgamma as *const c_void, 3),
    (b"rlnorm", robigo_rtapi_stats_rlnorm as *const c_void, 3),
    (b"rlogis", robigo_rtapi_stats_rlogis as *const c_void, 3),
    (b"rnbinom", robigo_rtapi_stats_rnbinom as *const c_void, 3),
    (b"rnorm", robigo_rtapi_stats_rnorm as *const c_void, 3),
    (b"runif", robigo_rtapi_stats_runif as *const c_void, 3),
    (b"rweibull", robigo_rtapi_stats_rweibull as *const c_void, 3),
    (b"rwilcox", robigo_rtapi_stats_rwilcox as *const c_void, 3),
    (b"rnchisq", robigo_rtapi_stats_rnchisq as *const c_void, 3),
    (b"rnbinom_mu", robigo_rtapi_stats_rnbinom_mu as *const c_void, 3),
    // RAND3 (1) + rmultinom (1)
    (b"rhyper", robigo_rtapi_stats_rhyper as *const c_void, 4),
    (b"rmultinom", robigo_rtapi_stats_rmultinom as *const c_void, 3),
];

/// `.External` / `.External2` entry table for `stats` Part 1 (all 15 entries of `stats/src/init.c`).
pub(crate) const PART1_EXT_ENTRIES: &[(&[u8], *const c_void, i32)] = &[
    (b"compcases", robigo_rtapi_stats_compcases as *const c_void, -1),
    (b"doD", robigo_rtapi_stats_doD as *const c_void, 2),
    (b"deriv", robigo_rtapi_stats_deriv as *const c_void, 5),
    (b"modelframe", robigo_rtapi_stats_modelframe as *const c_void, 8),
    (b"modelmatrix", robigo_rtapi_stats_modelmatrix as *const c_void, 2),
    (b"termsform", robigo_rtapi_stats_termsform as *const c_void, 5),
    (b"do_fmin", robigo_rtapi_stats_do_fmin as *const c_void, 4),
    (b"nlm", optim::nlm_ext as *const c_void, 11),
    (b"zeroin2", robigo_rtapi_stats_zeroin2 as *const c_void, 7),
    (b"optim", optim::optim_ext as *const c_void, 7),
    (b"optimhess", optim::optimhess_ext as *const c_void, 4),
    (b"call_dqags", optim::call_dqags_ext as *const c_void, 7),
    (b"call_dqagi", optim::call_dqagi_ext as *const c_void, 7),
    (b"signrank_free", robigo_rtapi_stats_signrank_free as *const c_void, 0),
    (b"wilcox_free", robigo_rtapi_stats_wilcox_free as *const c_void, 0),
];

/// `R_init_stats(DllInfo *dll)`: registers all `.C`, `.Call`, `.Fortran`, and
/// `.External` routines from Part 1 (`pkgs/stats/`) and Part 2 (`pkgs/stats_part2/`),
/// plus the 6 `R_RegisterCCallable` callables from `stats/src/init.c`.
// R: stats/src/init.c:CallEntries — exact registration order for getDLLRegisteredRoutines("stats")
const CALL_ORDER: &[&[u8]] = &[
    b"cutree",
    b"isoreg",
    b"monoFC_m",
    b"numeric_deriv",
    b"nls_iter",
    b"setup_starma",
    b"free_starma",
    b"set_trans",
    b"arma0fa",
    b"get_s2",
    b"get_resid",
    b"Dotrans",
    b"arma0_kfore",
    b"Starma_method",
    b"Invtrans",
    b"Gradtrans",
    b"ARMAtoMA",
    b"KalmanLike",
    b"KalmanFore",
    b"KalmanSmooth",
    b"ARIMA_undoPars",
    b"ARIMA_transPars",
    b"ARIMA_Invtrans",
    b"ARIMA_Gradtrans",
    b"ARIMA_Like",
    b"ARIMA_CSS",
    b"TSconv",
    b"getQ0",
    b"getQ0bis",
    b"port_ivset",
    b"port_nlminb",
    b"port_nlsb",
    b"logit_link",
    b"logit_linkinv",
    b"logit_mu_eta",
    b"binomial_dev_resids",
    b"rWishart",
    b"Cdqrls",
    b"Cdist",
    b"cor",
    b"cov",
    b"updateform",
    b"fft",
    b"mvfft",
    b"nextn",
    b"r2dtable",
    b"cfilter",
    b"rfilter",
    b"lowess",
    b"DoubleCentre",
    b"BinDist",
    b"Rsm",
    b"tukeyline",
    b"runmed",
    b"influence",
    b"pkolmogorov_two_exact",
    b"pkolmogorov_two_limit",
    b"psmirnov_exact",
    b"ksmooth",
    b"SplineCoef",
    b"SplineEval",
    b"Approx",
    b"ApproxTest",
    b"LogLin",
    b"pAnsari",
    b"qAnsari",
    b"pKendall",
    b"pRho",
    b"SWilk",
    b"bw_den",
    b"bw_den_binned",
    b"bw_ucv",
    b"bw_bcv",
    b"bw_phi4",
    b"bw_phi6",
    b"acf",
    b"pacf1",
    b"ar2ma",
    b"Burg",
    b"intgrt_vec",
    b"pp_sum",
    b"Fexact",
    b"Fisher_sim",
    b"chisq_sim",
    b"d2x2xk",
    b"Smirnov_sim",
    b"dpermdist1",
    b"dpermdist2",
    b"dchisq",
    b"dexp",
    b"dgeom",
    b"dpois",
    b"dt",
    b"dsignrank",
    b"pchisq",
    b"qchisq",
    b"pexp",
    b"qexp",
    b"pgeom",
    b"qgeom",
    b"ppois",
    b"qpois",
    b"pt",
    b"qt",
    b"psignrank",
    b"qsignrank",
    b"dbeta",
    b"dbinom",
    b"dcauchy",
    b"df",
    b"dgamma",
    b"dlnorm",
    b"dlogis",
    b"dnbinom",
    b"dnbinom_mu",
    b"dnorm",
    b"dweibull",
    b"dunif",
    b"dnt",
    b"dnchisq",
    b"dwilcox",
    b"pbeta",
    b"qbeta",
    b"pbinom",
    b"qbinom",
    b"pcauchy",
    b"qcauchy",
    b"pf",
    b"qf",
    b"pgamma",
    b"qgamma",
    b"plnorm",
    b"qlnorm",
    b"plogis",
    b"qlogis",
    b"pnbinom",
    b"qnbinom",
    b"pnbinom_mu",
    b"qnbinom_mu",
    b"pnorm",
    b"qnorm",
    b"pweibull",
    b"qweibull",
    b"punif",
    b"qunif",
    b"pnt",
    b"qnt",
    b"pnchisq",
    b"qnchisq",
    b"pwilcox",
    b"qwilcox",
    b"dhyper",
    b"dnbeta",
    b"dnf",
    b"phyper",
    b"qhyper",
    b"pnbeta",
    b"qnbeta",
    b"pnf",
    b"qnf",
    b"ptukey",
    b"qtukey",
    b"rchisq",
    b"rexp",
    b"rgeom",
    b"rpois",
    b"rt",
    b"rsignrank",
    b"rbeta",
    b"rbinom",
    b"rcauchy",
    b"rf",
    b"rgamma",
    b"rlnorm",
    b"rlogis",
    b"rnbinom",
    b"rnorm",
    b"runif",
    b"rweibull",
    b"rwilcox",
    b"rnchisq",
    b"rnbinom_mu",
    b"rhyper",
    b"rmultinom",
];

// R: stats/src/init.c:R_init_stats
#[cold]
#[inline(never)]
pub(crate) fn init(cx: &mut Cx, dll: &crate::rdynload::DllInfo) -> RResult<()> {
    use crate::pkgs::stats_part2::{
        PART2_C_ENTRIES, PART2_CALL_ENTRIES, PART2_EXT_ENTRIES, PART2_FORTRAN_ENTRIES, register_ccallables,
    };
    use crate::rdynload::{Routine, Routines};
    use robigo_rtcore::types::{INTSXP, REALSXP};

    let mk = |a: &[(&[u8], *const c_void, i32)], b: &[(&[u8], *const c_void, i32)]| -> Routines {
        a.iter()
            .chain(b.iter())
            .map(|&(name, fun, num_args)| Routine { name: name.to_vec(), fun, num_args, types: None, rust_fn: None })
            .collect()
    };

    // R: stats/src/init.c:261-265 (`lowesw_types`, `lowesp_types`)
    let fortran: Routines = PART2_FORTRAN_ENTRIES
        .iter()
        .map(|&(name, fun, num_args)| {
            let types = match name {
                b"lowesw" => {
                    Some(Box::new([REALSXP as u32, INTSXP as u32, REALSXP as u32, INTSXP as u32]) as Box<[u32]>)
                }
                b"lowesp" => Some(Box::new([
                    INTSXP as u32,
                    REALSXP as u32,
                    REALSXP as u32,
                    REALSXP as u32,
                    REALSXP as u32,
                    INTSXP as u32,
                    REALSXP as u32,
                ]) as Box<[u32]>),
                _ => None,
            };
            Routine { name: name.to_vec(), fun, num_args, types, rust_fn: None }
        })
        .collect();

    let mut call_all: Vec<Routine> = PART1_CALL_ENTRIES
        .iter()
        .chain(PART2_CALL_ENTRIES.iter())
        .map(|&(name, fun, num_args)| Routine { name: name.to_vec(), fun, num_args, types: None, rust_fn: None })
        .collect();
    let mut call_ordered = Vec::with_capacity(call_all.len());
    for &expected in CALL_ORDER {
        if let Some(pos) = call_all.iter().position(|r| r.name.as_slice() == expected) {
            call_ordered.push(call_all.swap_remove(pos));
        }
    }
    debug_assert!(call_all.is_empty(), "unlisted stats .Call entries: {}", call_all.len());
    call_ordered.extend(call_all);

    dll.set_builtin_tables(
        mk(PART2_C_ENTRIES, PART1_C_ENTRIES),
        call_ordered.into_boxed_slice(),
        fortran,
        mk(PART1_EXT_ENTRIES, PART2_EXT_ENTRIES),
    );

    crate::rdynload::register_ccallable(cx, "stats", "rcont2", robigo_rtapi_stats_rcont2 as *const c_void);
    register_ccallables(cx);
    Ok(())
}

/// Exercise the 8-argument `robigo_rtapi_stats_rcont2` native stub through a C-mode trampoline
/// with uninitialized `MaybeUninit<i32>` output buffers (`jwork` and `matrix`).
#[doc(hidden)]
#[cold]
pub fn call_rcont2_stub_for_test(cx: &mut Cx, nrowt: &[i32], ncolt: &[i32]) -> RResult<Vec<i32>> {
    struct Args {
        nrow: c_int,
        ncol: c_int,
        nrowt: *const c_int,
        ncolt: *const c_int,
        ntotal: c_int,
        fact: *const f64,
        jwork: *mut c_int,
        matrix: *mut c_int,
    }
    unsafe extern "C" fn trampoline(p: *mut Args) {
        // SAFETY: `p` points to valid stack-allocated `Args` with live slices and writable buffers.
        unsafe {
            let a = &*p;
            robigo_rtapi_stats_rcont2(a.nrow, a.ncol, a.nrowt, a.ncolt, a.ntotal, a.fact, a.jwork, a.matrix);
        }
    }
    let nrow = nrowt.len();
    let ncol = ncolt.len();
    let ntotal: i32 = nrowt.iter().copied().sum();
    let mut fact = vec![0.0f64; (ntotal.max(0) as usize) + 1];
    for i in 1..fact.len() {
        fact[i] = fact[i - 1] + (i as f64).ln();
    }
    let mut jwork: Vec<std::mem::MaybeUninit<i32>> = vec![std::mem::MaybeUninit::uninit(); ncol.saturating_sub(1)];
    let mut matrix: Vec<std::mem::MaybeUninit<i32>> = vec![std::mem::MaybeUninit::uninit(); nrow * ncol];
    let mut args = Args {
        nrow: nrow as c_int,
        ncol: ncol as c_int,
        nrowt: nrowt.as_ptr(),
        ncolt: ncolt.as_ptr(),
        ntotal,
        fact: fact.as_ptr(),
        jwork: jwork.as_mut_ptr().cast::<c_int>(),
        matrix: matrix.as_mut_ptr().cast::<c_int>(),
    };
    robigo_rtbuiltins::rng::get_rng_state(cx)?;
    // SAFETY: `trampoline` is a C-ABI function taking `*mut Args`; no SEXP arguments (`0` mask).
    unsafe {
        cx.call_native6(
            trampoline as *const c_void,
            [(&mut args as *mut Args) as usize, 0, 0, 0, 0, 0],
            0,
            robigo_rtcore::Ret6::Word,
        )?;
    }
    robigo_rtbuiltins::rng::put_rng_state(cx)?;
    // SAFETY: `rcont2` writes all `nrow * ncol` entries of `matrix`.
    Ok(matrix.into_iter().map(|m| unsafe { m.assume_init() }).collect())
}

/// Machine entry stub for 6-`Sexp` `.Call` routines (x86-64 SysV ABI).
/// Pushes callee-saved registers (`lo = rsp`), spills all 6 args to a stack array,
/// and invokes `body(args_ptr, lo)` with 16-byte stack alignment.
macro_rules! entry6 {
    (fn $name:ident($a0:ident, $a1:ident, $a2:ident, $a3:ident, $a4:ident, $a5:ident) => |$cx:ident, $s:ident| $body:block) => {
        #[unsafe(naked)]
        #[allow(non_snake_case)]
        pub(crate) unsafe extern "C" fn $name(
            $a0: Sexp,
            $a1: Sexp,
            $a2: Sexp,
            $a3: Sexp,
            $a4: Sexp,
            $a5: Sexp,
        ) -> Sexp {
            ::core::arch::naked_asm!(
                "push rbp",
                "push rbx",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                "mov r10, rsp",
                "sub rsp, 8",
                "push r9",
                "push r8",
                "push rcx",
                "push rdx",
                "push rsi",
                "push rdi",
                "mov rdi, rsp",
                "mov rsi, r10",
                "call {body}",
                "add rsp, 56",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rbx",
                "pop rbp",
                "ret",
                body = sym $name::body,
            );
        }
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub(super) unsafe extern "C" fn body(args: *const Sexp, lo: usize) -> Sexp {
                let mut seg = crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut Cx| {
                    $cx.scope(|$cx, $s| -> RResult<Sexp> {
                        // SAFETY: stub pushed 6 Sexp args at `args[0..6]`.
                        let ($a0, $a1, $a2, $a3, $a4, $a5) = unsafe {
                            (
                                crate::entry::CArg::enter(*args.add(0), $cx, $s),
                                crate::entry::CArg::enter(*args.add(1), $cx, $s),
                                crate::entry::CArg::enter(*args.add(2), $cx, $s),
                                crate::entry::CArg::enter(*args.add(3), $cx, $s),
                                crate::entry::CArg::enter(*args.add(4), $cx, $s),
                                crate::entry::CArg::enter(*args.add(5), $cx, $s),
                            )
                        };
                        $body
                    })
                };
                // SAFETY: stub pushed callee-saved regs at `lo` and `seg` is in this frame.
                unsafe { crate::entry::run(lo, seg.get(), f) }
            }
        }
    };
}

/// Machine entry stub for 7-`Sexp` `.Call` routines (x86-64 SysV ABI).
macro_rules! entry7 {
    (fn $name:ident($a0:ident, $a1:ident, $a2:ident, $a3:ident, $a4:ident, $a5:ident, $a6:ident) => |$cx:ident, $s:ident| $body:block) => {
        #[unsafe(naked)]
        #[allow(non_snake_case)]
        pub(crate) unsafe extern "C" fn $name(
            $a0: Sexp,
            $a1: Sexp,
            $a2: Sexp,
            $a3: Sexp,
            $a4: Sexp,
            $a5: Sexp,
            $a6: Sexp,
        ) -> Sexp {
            ::core::arch::naked_asm!(
                "push rbp",
                "push rbx",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                "mov r10, rsp",
                "push qword ptr [r10 + 56]",
                "push r9",
                "push r8",
                "push rcx",
                "push rdx",
                "push rsi",
                "push rdi",
                "mov rdi, rsp",
                "mov rsi, r10",
                "call {body}",
                "add rsp, 56",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rbx",
                "pop rbp",
                "ret",
                body = sym $name::body,
            );
        }
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub(super) unsafe extern "C" fn body(args: *const Sexp, lo: usize) -> Sexp {
                let mut seg = crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut Cx| {
                    $cx.scope(|$cx, $s| -> RResult<Sexp> {
                        // SAFETY: stub pushed 7 Sexp args at `args[0..7]`.
                        let ($a0, $a1, $a2, $a3, $a4, $a5, $a6) = unsafe {
                            (
                                crate::entry::CArg::enter(*args.add(0), $cx, $s),
                                crate::entry::CArg::enter(*args.add(1), $cx, $s),
                                crate::entry::CArg::enter(*args.add(2), $cx, $s),
                                crate::entry::CArg::enter(*args.add(3), $cx, $s),
                                crate::entry::CArg::enter(*args.add(4), $cx, $s),
                                crate::entry::CArg::enter(*args.add(5), $cx, $s),
                                crate::entry::CArg::enter(*args.add(6), $cx, $s),
                            )
                        };
                        $body
                    })
                };
                // SAFETY: stub pushed callee-saved regs at `lo` and `seg` is in this frame.
                unsafe { crate::entry::run(lo, seg.get(), f) }
            }
        }
    };
}

/// Machine entry stub for 8-`Sexp` `.Call` routines (x86-64 SysV ABI).
macro_rules! entry8 {
    (fn $name:ident($a0:ident, $a1:ident, $a2:ident, $a3:ident, $a4:ident, $a5:ident, $a6:ident, $a7:ident) => |$cx:ident, $s:ident| $body:block) => {
        #[unsafe(naked)]
        #[allow(non_snake_case)]
        pub(crate) unsafe extern "C" fn $name(
            $a0: Sexp,
            $a1: Sexp,
            $a2: Sexp,
            $a3: Sexp,
            $a4: Sexp,
            $a5: Sexp,
            $a6: Sexp,
            $a7: Sexp,
        ) -> Sexp {
            ::core::arch::naked_asm!(
                "push rbp",
                "push rbx",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                "mov r10, rsp",
                "sub rsp, 8",
                "push qword ptr [r10 + 64]",
                "push qword ptr [r10 + 56]",
                "push r9",
                "push r8",
                "push rcx",
                "push rdx",
                "push rsi",
                "push rdi",
                "mov rdi, rsp",
                "mov rsi, r10",
                "call {body}",
                "add rsp, 72",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rbx",
                "pop rbp",
                "ret",
                body = sym $name::body,
            );
        }
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub(super) unsafe extern "C" fn body(args: *const Sexp, lo: usize) -> Sexp {
                let mut seg = crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut Cx| {
                    $cx.scope(|$cx, $s| -> RResult<Sexp> {
                        // SAFETY: stub pushed 8 Sexp args at `args[0..8]`.
                        let ($a0, $a1, $a2, $a3, $a4, $a5, $a6, $a7) = unsafe {
                            (
                                crate::entry::CArg::enter(*args.add(0), $cx, $s),
                                crate::entry::CArg::enter(*args.add(1), $cx, $s),
                                crate::entry::CArg::enter(*args.add(2), $cx, $s),
                                crate::entry::CArg::enter(*args.add(3), $cx, $s),
                                crate::entry::CArg::enter(*args.add(4), $cx, $s),
                                crate::entry::CArg::enter(*args.add(5), $cx, $s),
                                crate::entry::CArg::enter(*args.add(6), $cx, $s),
                                crate::entry::CArg::enter(*args.add(7), $cx, $s),
                            )
                        };
                        $body
                    })
                };
                // SAFETY: stub pushed callee-saved regs at `lo` and `seg` is in this frame.
                unsafe { crate::entry::run(lo, seg.get(), f) }
            }
        }
    };
}

/// `rcont2` 8-arg C callable (`stats/src/rcont.c:rcont2`).
#[unsafe(naked)]
#[allow(non_snake_case, dead_code)]
pub(crate) unsafe extern "C" fn robigo_rtapi_stats_rcont2(
    nrow: c_int,
    ncol: c_int,
    nrowt: *const c_int,
    ncolt: *const c_int,
    ntotal: c_int,
    fact: *const f64,
    jwork: *mut c_int,
    matrix: *mut c_int,
) {
    ::core::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov r10, rsp",
        "sub rsp, 8",
        "push qword ptr [r10 + 64]",
        "push qword ptr [r10 + 56]",
        "push r9",
        "push r8",
        "push rcx",
        "push rdx",
        "push rsi",
        "push rdi",
        "mov rdi, rsp",
        "mov rsi, r10",
        "call {body}",
        "add rsp, 72",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
        body = sym rcont2_body,
    );
}

#[cold]
unsafe extern "C" fn rcont2_body(args: *const usize, lo: usize) {
    let mut seg = crate::entry::ScanSegmentNode::new();
    let f = |cx: &mut Cx| -> RResult<()> {
        // SAFETY: stub pushed all 8 C arguments in order; caller guarantees valid input slices and writable (possibly uninitialized) output buffers per stats_package.h.
        let (nrow, ncol, nrowt, ncolt, ntotal, fact, jwork_ptr, matrix_ptr) = unsafe {
            let nrow = (*args.add(0) as c_int) as usize;
            let ncol = (*args.add(1) as c_int) as usize;
            let nrowt = std::slice::from_raw_parts(*args.add(2) as *const i32, nrow);
            let ncolt = std::slice::from_raw_parts(*args.add(3) as *const i32, ncol);
            let ntotal = *args.add(4) as c_int;
            let fact = std::slice::from_raw_parts(*args.add(5) as *const f64, (ntotal.max(0) as usize) + 1);
            let jwork_ptr = *args.add(6) as *mut i32;
            let matrix_ptr = *args.add(7) as *mut i32;
            (nrow, ncol, nrowt, ncolt, ntotal, fact, jwork_ptr, matrix_ptr)
        };
        let nc_1 = ncol.saturating_sub(1);
        let mut jwork_buf = vec![0i32; nc_1];
        let mut matrix_buf = vec![0i32; nrow.saturating_mul(ncol)];
        random::rcont2_impl(cx, nrow, ncol, nrowt, ncolt, ntotal, fact, &mut jwork_buf, &mut matrix_buf)?;
        // SAFETY: `jwork_ptr` and `matrix_ptr` point to caller-owned writable buffers of `ncol - 1` and `nrow * ncol` `i32`s (may be uninitialized on entry, matching GNU R `rcont.c:37`).
        unsafe {
            if !jwork_ptr.is_null() && nc_1 > 0 {
                std::ptr::copy_nonoverlapping(jwork_buf.as_ptr(), jwork_ptr, nc_1);
            }
            if !matrix_ptr.is_null() && !matrix_buf.is_empty() {
                std::ptr::copy_nonoverlapping(matrix_buf.as_ptr(), matrix_ptr, matrix_buf.len());
            }
        }
        Ok(())
    };
    // SAFETY: stub pushed callee-saved regs at `lo` and `seg` is in this frame.
    unsafe { crate::entry::run(lo, seg.get(), f) }
}

#[allow(dead_code, non_snake_case)]
mod entries {
    use super::*;

    crate::entry! {
        // Direct CallEntries (<= 5 args)
        [1] fn robigo_rtapi_stats_isoreg(y: Sexp) -> Sexp => |cx, s| { interp::isoreg(cx, s, y) }
        [2] fn robigo_rtapi_stats_monoFC_m(m: Sexp, sx: Sexp) -> Sexp => |cx, s| { interp::mono_fc_m(cx, s, m, sx) }
        [3] fn robigo_rtapi_stats_nls_iter(m: Sexp, control: Sexp, do_trace: Sexp) -> Sexp => |cx, s| { nls::nls_iter(cx, s, m, control, do_trace) }
        [1] fn robigo_rtapi_stats_logit_link(mu: Sexp) -> Sexp => |cx, s| { family::logit_link(cx, s, mu) }
        [1] fn robigo_rtapi_stats_logit_linkinv(eta: Sexp) -> Sexp => |cx, s| { family::logit_linkinv(cx, s, eta) }
        [1] fn robigo_rtapi_stats_logit_mu_eta(eta: Sexp) -> Sexp => |cx, s| { family::logit_mu_eta(cx, s, eta) }
        [3] fn robigo_rtapi_stats_binomial_dev_resids(y: Sexp, mu: Sexp, wt: Sexp) -> Sexp => |cx, s| { family::binomial_dev_resids(cx, s, y, mu, wt) }
        [4] fn robigo_rtapi_stats_cor(x: Sexp, y: Sexp, na_method: Sexp, kendall: Sexp) -> Sexp => |cx, s| { cov::cor(cx, s, x, y, na_method, kendall) }
        [4] fn robigo_rtapi_stats_cov(x: Sexp, y: Sexp, na_method: Sexp, kendall: Sexp) -> Sexp => |cx, s| { cov::cov(cx, s, x, y, na_method, kendall) }
        [2] fn robigo_rtapi_stats_updateform(old: Sexp, new: Sexp) -> Sexp => |cx, s| { model::updateform(cx, s, old, new) }
        [2] fn robigo_rtapi_stats_fft(z: Sexp, inverse: Sexp) -> Sexp => |cx, s| { fft::fft(cx, s, z, inverse) }
        [2] fn robigo_rtapi_stats_mvfft(z: Sexp, inverse: Sexp) -> Sexp => |cx, s| { fft::mvfft(cx, s, z, inverse) }
        [2] fn robigo_rtapi_stats_nextn(n: Sexp, f: Sexp) -> Sexp => |cx, s| { fft::nextn(cx, s, n, f) }
        [3] fn robigo_rtapi_stats_r2dtable(n: Sexp, r: Sexp, c: Sexp) -> Sexp => |cx, s| { random::r2dtable(cx, s, n, r, c) }
        [5] fn robigo_rtapi_stats_lowess(x: Sexp, y: Sexp, f: Sexp, iter: Sexp, delta: Sexp) -> Sexp => |cx, s| { smooth::lowess(cx, s, x, y, f, iter, delta) }
        [5] fn robigo_rtapi_stats_BinDist(sx: Sexp, sw: Sexp, slo: Sexp, shi: Sexp, sn: Sexp) -> Sexp => |cx, s| { runmed_bw::bin_dist(cx, s, sx, sw, slo, shi, sn) }
        [3] fn robigo_rtapi_stats_Rsm(x: Sexp, stype: Sexp, send: Sexp) -> Sexp => |cx, s| { smooth::rsm(cx, s, x, stype, send) }
        [4] fn robigo_rtapi_stats_tukeyline(x: Sexp, y: Sexp, iter: Sexp, call: Sexp) -> Sexp => |cx, s| { smooth::tukeyline(cx, s, x, y, iter, call) }
        [5] fn robigo_rtapi_stats_ksmooth(x: Sexp, y: Sexp, xp: Sexp, krn: Sexp, bw: Sexp) -> Sexp => |cx, s| { smooth::ksmooth(cx, s, x, y, xp, krn, bw) }
        [3] fn robigo_rtapi_stats_SplineCoef(method: Sexp, x: Sexp, y: Sexp) -> Sexp => |cx, s| { interp::spline_coef(cx, s, method, x, y) }
        [2] fn robigo_rtapi_stats_SplineEval(xout: Sexp, z: Sexp) -> Sexp => |cx, s| { interp::spline_eval(cx, s, xout, z) }
        [5] fn robigo_rtapi_stats_ApproxTest(x: Sexp, y: Sexp, method: Sexp, f: Sexp, na_rm: Sexp) -> Sexp => |cx, s| { interp::approx_test(cx, s, x, y, method, f, na_rm) }
        [2] fn robigo_rtapi_stats_bw_den(nbin: Sexp, sx: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_den(cx, s, nbin, sx) }
        [1] fn robigo_rtapi_stats_bw_den_binned(sx: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_den_binned(cx, s, sx) }
        [4] fn robigo_rtapi_stats_bw_ucv(sn: Sexp, sd: Sexp, cnt: Sexp, sh: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_ucv(cx, s, sn, sd, cnt, sh) }
        [4] fn robigo_rtapi_stats_bw_bcv(sn: Sexp, sd: Sexp, cnt: Sexp, sh: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_bcv(cx, s, sn, sd, cnt, sh) }
        [4] fn robigo_rtapi_stats_bw_phi4(sn: Sexp, sd: Sexp, cnt: Sexp, sh: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_phi4(cx, s, sn, sd, cnt, sh) }
        [4] fn robigo_rtapi_stats_bw_phi6(sn: Sexp, sd: Sexp, cnt: Sexp, sh: Sexp) -> Sexp => |cx, s| { runmed_bw::bw_phi6(cx, s, sn, sd, cnt, sh) }

        // MATH2_1
        [3] fn robigo_rtapi_stats_dchisq(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dchisq(cx, s, a, b, i) }
        [3] fn robigo_rtapi_stats_dexp(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dexp(cx, s, a, b, i) }
        [3] fn robigo_rtapi_stats_dgeom(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dgeom(cx, s, a, b, i) }
        [3] fn robigo_rtapi_stats_dpois(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dpois(cx, s, a, b, i) }
        [3] fn robigo_rtapi_stats_dt(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dt(cx, s, a, b, i) }
        [3] fn robigo_rtapi_stats_dsignrank(a: Sexp, b: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dsignrank(cx, s, a, b, i) }

        // MATH2_2
        [4] fn robigo_rtapi_stats_pchisq(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pchisq(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qchisq(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qchisq(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_pexp(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pexp(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qexp(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qexp(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_pgeom(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pgeom(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qgeom(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qgeom(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_ppois(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_ppois(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qpois(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qpois(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_pt(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pt(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qt(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qt(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_psignrank(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_psignrank(cx, s, a, b, i, j) }
        [4] fn robigo_rtapi_stats_qsignrank(a: Sexp, b: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qsignrank(cx, s, a, b, i, j) }

        // MATH3_1
        [4] fn robigo_rtapi_stats_dbeta(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dbeta(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dbinom(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dcauchy(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dcauchy(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_df(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_df(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dgamma(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dgamma(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dlnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dlnorm(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dlogis(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dlogis(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dnbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnbinom(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dnbinom_mu(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnbinom_mu(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnorm(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dweibull(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dweibull(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dunif(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dunif(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dnt(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnt(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dnchisq(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnchisq(cx, s, a, b, c, i) }
        [4] fn robigo_rtapi_stats_dwilcox(a: Sexp, b: Sexp, c: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dwilcox(cx, s, a, b, c, i) }

        // MATH3_2
        [5] fn robigo_rtapi_stats_pbeta(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pbeta(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qbeta(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qbeta(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pbinom(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qbinom(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pcauchy(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pcauchy(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qcauchy(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qcauchy(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pf(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pf(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qf(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qf(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pgamma(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pgamma(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qgamma(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qgamma(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_plnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_plnorm(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qlnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qlnorm(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_plogis(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_plogis(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qlogis(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qlogis(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pnbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pnbinom(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qnbinom(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qnbinom(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pnbinom_mu(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pnbinom_mu(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qnbinom_mu(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qnbinom_mu(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pnorm(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qnorm(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qnorm(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pweibull(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pweibull(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qweibull(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qweibull(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_punif(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_punif(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qunif(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qunif(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pnt(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pnt(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qnt(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qnt(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pnchisq(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pnchisq(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qnchisq(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qnchisq(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_pwilcox(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_pwilcox(cx, s, a, b, c, i, j) }
        [5] fn robigo_rtapi_stats_qwilcox(a: Sexp, b: Sexp, c: Sexp, i: Sexp, j: Sexp) -> Sexp => |cx, s| { distn::do_qwilcox(cx, s, a, b, c, i, j) }

        // MATH4_1
        [5] fn robigo_rtapi_stats_dhyper(a: Sexp, b: Sexp, c: Sexp, d: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dhyper(cx, s, a, b, c, d, i) }
        [5] fn robigo_rtapi_stats_dnbeta(a: Sexp, b: Sexp, c: Sexp, d: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnbeta(cx, s, a, b, c, d, i) }
        [5] fn robigo_rtapi_stats_dnf(a: Sexp, b: Sexp, c: Sexp, d: Sexp, i: Sexp) -> Sexp => |cx, s| { distn::do_dnf(cx, s, a, b, c, d, i) }

        // RAND1
        [2] fn robigo_rtapi_stats_rchisq(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rchisq(cx, s, n, a) }
        [2] fn robigo_rtapi_stats_rexp(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rexp(cx, s, n, a) }
        [2] fn robigo_rtapi_stats_rgeom(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rgeom(cx, s, n, a) }
        [2] fn robigo_rtapi_stats_rpois(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rpois(cx, s, n, a) }
        [2] fn robigo_rtapi_stats_rt(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rt(cx, s, n, a) }
        [2] fn robigo_rtapi_stats_rsignrank(n: Sexp, a: Sexp) -> Sexp => |cx, s| { random::do_rsignrank(cx, s, n, a) }

        // RAND2
        [3] fn robigo_rtapi_stats_rbeta(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rbeta(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rbinom(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rbinom(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rcauchy(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rcauchy(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rf(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rf(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rgamma(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rgamma(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rlnorm(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rlnorm(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rlogis(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rlogis(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rnbinom(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rnbinom(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rnorm(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rnorm(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_runif(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_runif(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rweibull(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rweibull(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rwilcox(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rwilcox(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rnchisq(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rnchisq(cx, s, n, a, b) }
        [3] fn robigo_rtapi_stats_rnbinom_mu(n: Sexp, a: Sexp, b: Sexp) -> Sexp => |cx, s| { random::do_rnbinom_mu(cx, s, n, a, b) }

        // RAND3 + rmultinom
        [4] fn robigo_rtapi_stats_rhyper(n: Sexp, a: Sexp, b: Sexp, c: Sexp) -> Sexp => |cx, s| { random::do_rhyper(cx, s, n, a, b, c) }
        [3] fn robigo_rtapi_stats_rmultinom(n: Sexp, size: Sexp, prob: Sexp) -> Sexp => |cx, s| { random::do_rmultinom(cx, s, n, size, prob) }

        // ExtEntries (pure Rust)
        [1] fn robigo_rtapi_stats_compcases(args: Sexp) -> Sexp => |cx, s| { complete_cases::compcases(cx, s, args) }
        [1] fn robigo_rtapi_stats_doD(args: Sexp) -> Sexp => |cx, s| { deriv::do_d(cx, s, args) }
        [1] fn robigo_rtapi_stats_deriv(args: Sexp) -> Sexp => |cx, s| { deriv::deriv(cx, s, args) }
        [4] fn robigo_rtapi_stats_modelframe(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, s| { model::modelframe(cx, s, call, op, args, rho) }
        [4] fn robigo_rtapi_stats_modelmatrix(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, s| { model::modelmatrix(cx, s, call, op, args, rho) }
        [1] fn robigo_rtapi_stats_termsform(args: Sexp) -> Sexp => |cx, s| { model::termsform(cx, s, args) }
        [4] fn robigo_rtapi_stats_do_fmin(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, s| { optim::do_fmin(cx, s, call, op, args, rho) }
        [4] fn robigo_rtapi_stats_zeroin2(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, s| { optim::zeroin2(cx, s, call, op, args, rho) }
        [1] fn robigo_rtapi_stats_signrank_free(args: Sexp) -> Sexp => |cx, s| { distn::stats_signrank_free(cx, s, args) }
        [1] fn robigo_rtapi_stats_wilcox_free(args: Sexp) -> Sexp => |cx, s| { distn::stats_wilcox_free(cx, s, args) }
    }

    // 6-arg CallEntries
    entry6!(fn robigo_rtapi_stats_numeric_deriv(expr, theta, rho, dir, eps, centr) => |cx, s| { nls::numeric_deriv(cx, s, expr, theta, rho, dir, eps, centr) });
    entry6!(fn robigo_rtapi_stats_runmed(sx, stype, sk, end, na_act, print_lev) => |cx, s| { runmed_bw::runmed(cx, s, sx, stype, sk, end, na_act, print_lev) });
    entry6!(fn robigo_rtapi_stats_phyper(a, b, c, d, i, j) => |cx, s| { distn::do_phyper(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_qhyper(a, b, c, d, i, j) => |cx, s| { distn::do_qhyper(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_pnbeta(a, b, c, d, i, j) => |cx, s| { distn::do_pnbeta(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_qnbeta(a, b, c, d, i, j) => |cx, s| { distn::do_qnbeta(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_pnf(a, b, c, d, i, j) => |cx, s| { distn::do_pnf(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_qnf(a, b, c, d, i, j) => |cx, s| { distn::do_qnf(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_ptukey(a, b, c, d, i, j) => |cx, s| { distn::do_ptukey(cx, s, a, b, c, d, i, j) });
    entry6!(fn robigo_rtapi_stats_qtukey(a, b, c, d, i, j) => |cx, s| { distn::do_qtukey(cx, s, a, b, c, d, i, j) });

    // 7-arg CallEntries
    entry7!(fn robigo_rtapi_stats_LogLin(dtab, conf, table, start, snmar, eps, iter) => |cx, s| { loglin::log_lin(cx, s, dtab, conf, table, start, snmar, eps, iter) });

    // 8-arg CallEntries
    entry8!(fn robigo_rtapi_stats_Approx(x, y, v, method, yleft, yright, f, na_rm) => |cx, s| { interp::approx(cx, s, x, y, v, method, yleft, yright, f, na_rm) });
}

use entries::*;
