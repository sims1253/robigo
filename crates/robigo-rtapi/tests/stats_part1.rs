#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
use common::*;
use robigo_rt::Profile;

fn stats_session() -> Session {
    let mut s = Session::new(Profile::Eval);
    s.val(
        r#"
        dll <- dyn.load(file.path(R.home(), "library/stats/libs/stats.so"))
        regs <- getDLLRegisteredRoutines(dll)
        for (iface in c(".C", ".Call", ".External")) {
            for (r in regs[[iface]]) {
                assign(paste0("P1_", r$name), r$address, envir = .GlobalEnv)
            }
        }
        "#,
    );
    s
}

#[test]
fn stats_part1_distn_and_random() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # MATH2_1 & MATH2_2
            stopifnot(abs(.Call(P1_dchisq, 2.0, 3.0, 0L) - 0.20755374871029736) < 1e-12)
            stopifnot(abs(.Call(P1_pchisq, 2.0, 3.0, 1L, 0L) - 0.4275932955291202) < 1e-12)
            stopifnot(abs(.Call(P1_qchisq, 0.5, 3.0, 1L, 0L) - 2.3659738843753377) < 1e-10)
            stopifnot(abs(.Call(P1_dexp, 1.0, 0.5, 0L) - 2.0 * exp(-2.0)) < 1e-12)
            stopifnot(abs(.Call(P1_pexp, 1.0, 0.5, 1L, 0L) - (1.0 - exp(-2.0))) < 1e-12)
            stopifnot(abs(.Call(P1_qexp, 0.5, 2.0, 1L, 0L) - 2.0 * log(2.0)) < 1e-12)
            stopifnot(abs(.Call(P1_dpois, 3.0, 2.0, 0L) - exp(-2.0) * 8.0 / 6.0) < 1e-12)
            stopifnot(abs(.Call(P1_ppois, 3.0, 2.0, 1L, 0L) - 0.857123460498547) < 1e-12)
            stopifnot(.Call(P1_qpois, 0.5, 2.0, 1L, 0L) == 2.0)
            stopifnot(abs(.Call(P1_dt, 0.0, 5.0, 0L) - 0.3796066898224944) < 1e-12)
            stopifnot(abs(.Call(P1_pt, 0.0, 5.0, 1L, 0L) - 0.5) < 1e-12)
            stopifnot(abs(.Call(P1_qt, 0.5, 5.0, 1L, 0L)) < 1e-12)
            stopifnot(abs(.Call(P1_dgeom, 2.0, 0.5, 0L) - 0.125) < 1e-12)
            stopifnot(abs(.Call(P1_pgeom, 2.0, 0.5, 1L, 0L) - 0.875) < 1e-12)
            stopifnot(.Call(P1_qgeom, 0.875, 0.5, 1L, 0L) == 2.0)
            stopifnot(abs(.Call(P1_dsignrank, 3.0, 4.0, 0L) - 0.125) < 1e-12)
            stopifnot(abs(.Call(P1_psignrank, 3.0, 4.0, 1L, 0L) - 0.3125) < 1e-12)
            stopifnot(.Call(P1_qsignrank, 0.5, 4.0, 1L, 0L) == 5.0)

            # MATH3_1 & MATH3_2
            stopifnot(abs(.Call(P1_dnorm, 0.0, 0.0, 1.0, 0L) - 1.0 / sqrt(2 * pi)) < 1e-14)
            stopifnot(abs(.Call(P1_pnorm, 1.96, 0.0, 1.0, 1L, 0L) - 0.9750021048517795) < 1e-12)
            stopifnot(abs(.Call(P1_qnorm, 0.975, 0.0, 1.0, 1L, 0L) - 1.959963984540054) < 1e-12)
            stopifnot(abs(.Call(P1_dbinom, 3.0, 10.0, 0.5, 0L) - 120.0 / 1024.0) < 1e-14)
            stopifnot(abs(.Call(P1_pbinom, 3.0, 10.0, 0.5, 1L, 0L) - 176.0 / 1024.0) < 1e-14)
            stopifnot(.Call(P1_qbinom, 0.5, 10.0, 0.5, 1L, 0L) == 5.0)
            stopifnot(abs(.Call(P1_dbeta, 0.5, 2.0, 3.0, 0L) - 1.5) < 1e-12)
            stopifnot(abs(.Call(P1_pbeta, 0.5, 2.0, 3.0, 1L, 0L) - 0.6875) < 1e-12)
            stopifnot(abs(.Call(P1_qbeta, 0.6875, 2.0, 3.0, 1L, 0L) - 0.5) < 1e-10)
            stopifnot(abs(.Call(P1_dgamma, 1.0, 2.0, 1.0, 0L) - exp(-1.0)) < 1e-12)
            stopifnot(abs(.Call(P1_dunif, 0.5, 0.0, 2.0, 0L) - 0.5) < 1e-14)
            stopifnot(abs(.Call(P1_dcauchy, 0.0, 0.0, 1.0, 0L) - 1.0 / pi) < 1e-14)
            stopifnot(abs(.Call(P1_dlnorm, 1.0, 0.0, 1.0, 0L) - 1.0 / sqrt(2 * pi)) < 1e-14)
            stopifnot(abs(.Call(P1_dlogis, 0.0, 0.0, 1.0, 0L) - 0.25) < 1e-14)
            stopifnot(abs(.Call(P1_dweibull, 1.0, 1.0, 1.0, 0L) - exp(-1.0)) < 1e-14)
            stopifnot(abs(.Call(P1_dnbinom, 2.0, 3.0, 0.5, 0L) - 6.0 / 32.0) < 1e-14)
            stopifnot(abs(.Call(P1_dnbinom_mu, 2.0, 3.0, 3.0, 0L) - 6.0 / 32.0) < 1e-14)
            stopifnot(abs(.Call(P1_dwilcox, 2.0, 3.0, 3.0, 0L) - 0.1) < 1e-12)
            stopifnot(abs(.Call(P1_df, 1.0, 2.0, 2.0, 0L) - 0.25) < 1e-14)
            stopifnot(is.finite(.Call(P1_dnt, 1.0, 5.0, 1.0, 0L)))
            stopifnot(is.finite(.Call(P1_dnchisq, 2.0, 3.0, 1.0, 0L)))

            # MATH4_1 & MATH4_2 (6-arg entry6! stubs)
            stopifnot(abs(.Call(P1_dhyper, 2.0, 5.0, 5.0, 4.0, 0L) - 100.0 / 210.0) < 1e-12)
            stopifnot(abs(.Call(P1_phyper, 2.0, 5.0, 5.0, 4.0, 1L, 0L) - 155.0 / 210.0) < 1e-12)
            stopifnot(.Call(P1_qhyper, 0.5, 5.0, 5.0, 4.0, 1L, 0L) == 2.0)
            stopifnot(is.finite(.Call(P1_ptukey, 3.5, 1.0, 3.0, 10.0, 1L, 0L)))
            stopifnot(is.finite(.Call(P1_qtukey, 0.95, 1.0, 3.0, 10.0, 1L, 0L)))
            stopifnot(is.finite(.Call(P1_pnbeta, 0.5, 2.0, 3.0, 1.0, 1L, 0L)))
            stopifnot(is.finite(.Call(P1_pnf, 2.0, 3.0, 5.0, 1.0, 1L, 0L)))

            # NA & attribute preservation & error messages
            x <- c(a = 0.0, b = NA_real_, c = NaN)
            res <- .Call(P1_dnorm, x, 0.0, 1.0, 0L)
            stopifnot(identical(names(res), c("a", "b", "c")))
            stopifnot(is.na(res[2L]) && !is.nan(res[2L]) && is.nan(res[3L]))
            err <- tryCatch(.Call(P1_dnorm, "bad", 0.0, 1.0, 0L), error = conditionMessage)
            stopifnot(identical(err, "Non-numeric argument to mathematical function"))

            # signrank_free / wilcox_free
            stopifnot(is.null(.External(P1_signrank_free)))
            stopifnot(is.null(.External(P1_wilcox_free)))

            # Random generators (deterministic with set.seed)
            set.seed(42L)
            rn <- .Call(P1_rnorm, 5L, 0.0, 1.0)
            stopifnot(length(rn) == 5L && all(is.finite(rn)))
            rp <- .Call(P1_rpois, 5L, 3.0)
            stopifnot(is.integer(rp) && length(rp) == 5L && all(rp >= 0L))
            rb <- .Call(P1_rbinom, 5L, 10.0, 0.5)
            stopifnot(is.integer(rb) && length(rb) == 5L)
            rh <- .Call(P1_rhyper, 4L, 5.0, 5.0, 4.0)
            stopifnot(is.integer(rh) && length(rh) == 4L)
            rm <- .Call(P1_rmultinom, 3L, 10L, c(a = 1, b = 2, c = 1))
            stopifnot(identical(dim(rm), c(3L, 3L)))
            stopifnot(identical(rownames(rm), c("a", "b", "c")))
            stopifnot(all(colSums(rm) == 10L))

            # r2dtable (calls rcont2)
            set.seed(123L)
            tabs <- .Call(P1_r2dtable, 3L, c(4L, 6L), c(3L, 3L, 4L))
            stopifnot(length(tabs) == 3L)
            for (tb in tabs) {
                stopifnot(identical(dim(tb), c(2L, 3L)))
                stopifnot(identical(as.integer(rowSums(tb)), c(4L, 6L)))
                stopifnot(identical(as.integer(colSums(tb)), c(3L, 3L, 4L)))
            }
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn cov_centering_and_missing_rows() {
    booted(|| {
        let mut s = stats_session();
        let code = r#"
            # GNU R 4.6.2 cov.c rounds the corrected mean to double, but
            # pairwise uses the uncorrected long double mean even without NAs.
            x <- 1e9 + c(1,2,7,9,10,5,0)/10
            y <- 1e9 + c(2,7,8,2,6,1,1)/10
            bits <- function(use) sprintf("%a", c(.Call(P1_cov, x, NULL, use, FALSE),
                .Call(P1_cov, x, y, use, FALSE), .Call(P1_cor, x, y, use, FALSE)))
            stopifnot(identical(bits(4L), c("0x1.43c76ea8b75abp-3", "0x1.45bac342cdcp-5", "0x1.52a98b8ad4f55p-2")))
            stopifnot(identical(bits(3L), c("0x1.43c76ea8b759ep-3", "0x1.45bac342cdc31p-5", "0x1.52a98b8ad4f9ap-2")))

            # Shared complete rows versus a different mask for each pair.
            x <- cbind(c(NA,1:5), 6:1)
            y <- cbind(c(1,NaN,3,7,2,4), 2:7)
            stopifnot(identical(as.vector(.Call(P1_cov, x, y, 2L, FALSE)), c(-1/3,1/3,5/3,-5/3)))
            stopifnot(identical(as.vector(.Call(P1_cov, x, y, 3L, FALSE)), c(-1/3,-1.85,2.5,-3.5)))
            m <- cbind(c(NA,1,2), c(0,0,0))
            w <- tryCatch(.Call(P1_cor, m, NULL, 4L, FALSE), warning = conditionMessage)
            stopifnot(identical(w, "the standard deviation is zero"))
            TRUE
        "#;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn stats_part1_family_nls_complete_cov() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # family.c
            mu <- c(0.25, 0.5, 0.75)
            eta <- .Call(P1_logit_link, mu)
            stopifnot(max(abs(eta - log(mu / (1 - mu)))) < 1e-14)
            stopifnot(max(abs(.Call(P1_logit_linkinv, eta) - mu)) < 1e-14)
            stopifnot(max(abs(.Call(P1_logit_mu_eta, eta) - mu * (1 - mu))) < 1e-14)
            dr <- .Call(P1_binomial_dev_resids, c(0, 1, 0.5), c(0.2, 0.8, 0.5), c(1, 1, 1))
            stopifnot(abs(dr[3L]) < 1e-14 && dr[1L] > 0 && dr[2L] > 0)

            # complete_cases.c
            cc <- .External(P1_compcases, c(1, NA, 3, 4), c("a", "b", NA, "d"))
            stopifnot(identical(cc, c(TRUE, FALSE, FALSE, TRUE)))
            df <- data.frame(x = c(1, 2, NA), y = c(NA, 5, 6))
            stopifnot(identical(.External(P1_compcases, df), c(FALSE, TRUE, FALSE)))

            # cov.c (Pearson & Kendall, all use modes)
            x <- c(1, 2, 3, 4, 5)
            y <- c(2, 4, 5, 4, 5)
            stopifnot(abs(.Call(P1_cov, x, y, 4L, FALSE) - 1.5) < 1e-14)
            stopifnot(abs(.Call(P1_cor, x, y, 4L, FALSE) - 0.7745966692414834) < 1e-12)
            stopifnot(abs(.Call(P1_cor, x, y, 4L, TRUE) - 0.6708203932499369) < 1e-12)
            m <- cbind(a = c(1, 2, NA, 4, 5), b = c(2, 4, 6, 8, 10))
            cm <- .Call(P1_cor, m, NULL, 2L, FALSE)
            stopifnot(identical(dim(cm), c(2L, 2L)) && identical(colnames(cm), c("a", "b")))
            stopifnot(abs(cm[1L, 2L] - 1.0) < 1e-12)
            err_f <- tryCatch(.Call(P1_cor, factor(c("a", "b")), NULL, 4L, FALSE), error = conditionMessage)
            stopifnot(grepl("Calling var\\(x\\) on a factor x is defunct", err_f))

            # numeric_deriv (6-arg entry6!)
            e <- new.env()
            e$a <- 2.0
            e$b <- 3.0
            e$x <- c(1.0, 2.0, 3.0)
            nd <- .Call(P1_numeric_deriv, quote(a * x^2 + b * x), c("a", "b"), e, c(1.0, 1.0), 1e-7, TRUE)
            g <- attr(nd, "gradient")
            stopifnot(identical(dim(g), c(3L, 2L)))
            stopifnot(max(abs(g[, 1L] - c(1, 4, 9))) < 1e-7)
            stopifnot(max(abs(g[, 2L] - c(1, 2, 3))) < 1e-7)

            # nls_iter (minimizing (p - 3)^2 via mock nlsModel)
            p_cur <- 0.0
            p_saved <- 0.0
            m_mock <- list(
                deviance = function() (p_cur - 3.0)^2,
                conv = function() abs(p_cur - 3.0),
                incr = function() 3.0 - p_cur,
                setVarying = function(v) NULL,
                setPars = function(np) { p_saved <<- p_cur; p_cur <<- np; FALSE },
                getPars = function() p_cur,
                getAllPars = function() p_cur,
                trace = function() NULL
            )
            ctrl_nls <- list(maxiter = 10L, tol = 1e-6, minFactor = 1/1024, printEval = FALSE, warnOnly = FALSE)
            res_nls <- .Call(P1_nls_iter, m_mock, ctrl_nls, FALSE)
            stopifnot(abs(p_cur - 3.0) < 1e-12)
            stopifnot(is.list(res_nls))
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn stats_part1_fft_and_optim_integrate_zeroin() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # fft, mvfft, nextn
            z <- c(1, 2, 3, 4)
            fz <- .Call(P1_fft, z, FALSE)
            stopifnot(max(Mod(fz - c(10+0i, -2+2i, -2+0i, -2-2i))) < 1e-12)
            iz <- .Call(P1_fft, fz, TRUE) / length(z)
            stopifnot(max(Mod(iz - z)) < 1e-12)
            # Prime & composite lengths (7, 12, 15)
            for (n in c(7L, 12L, 15L)) {
                v <- as.numeric(seq_len(n))
                back <- .Call(P1_fft, .Call(P1_fft, v, FALSE), TRUE) / n
                stopifnot(max(Mod(back - v)) < 1e-11)
            }
            mat <- matrix(as.numeric(1:8), nrow = 4L, ncol = 2L)
            mf <- .Call(P1_mvfft, mat, FALSE)
            stopifnot(identical(dim(mf), c(4L, 2L)))
            stopifnot(max(Mod(mf[, 1L] - fz)) < 1e-12)
            stopifnot(identical(.Call(P1_nextn, c(1L, 7L, 13L), c(2L, 3L, 5L)), c(1L, 8L, 15L)))

            # do_fmin (Brent_fmin)
            f1 <- function(x) (x - 1/3)^2
            xmin <- .External2(P1_do_fmin, f1, 0.0, 1.0, 1e-8)
            stopifnot(abs(xmin - 1/3) < 1e-7)

            # zeroin2 (R_zeroin2)
            f2 <- function(x) x^2 - 2.0
            zr <- .External2(P1_zeroin2, f2, 0.0, 2.0, f2(0.0), f2(2.0), 1e-10, 100L)
            stopifnot(abs(zr[1L] - sqrt(2.0)) < 1e-9 && zr[2L] > 0)

            # call_dqags & call_dqagi (integrate.c + appl::Rdqags/Rdqagi)
            ig1 <- .External(P1_call_dqags, function(x) sin(x), environment(), 0.0, pi, 1e-8, 1e-8, 100L)
            stopifnot(abs(ig1$value - 2.0) < 1e-8 && ig1$ierr == 0L)
            ig2 <- .External(P1_call_dqagi, function(x) exp(-x), environment(), 0.0, 1L, 1e-8, 1e-8, 100L)
            stopifnot(abs(ig2$value - 1.0) < 1e-8 && ig2$ierr == 0L)

            # optim (Nelder-Mead, BFGS, L-BFGS-B) + optimhess
            rosen <- function(x) 100 * (x[2L] - x[1L]^2)^2 + (1 - x[1L])^2
            ctrl <- list(trace = 0L, fnscale = 1.0, parscale = c(1.0, 1.0),
                         ndeps = c(1e-3, 1e-3), maxit = 500L, abstol = -Inf, reltol = 1e-8,
                         alpha = 1.0, beta = 0.5, gamma = 2.0, REPORT = 10L,
                         type = 1L, lmm = 5L, factr = 1e7, pgtol = 0.0, tmax = 10L, temp = 10.0)
            o_nm <- .External2(P1_optim, c(-1.2, 1.0), rosen, NULL, "Nelder-Mead", ctrl, c(-Inf, -Inf), c(Inf, Inf))
            stopifnot(o_nm$convergence == 0L && max(abs(o_nm$par - c(1.0, 1.0))) < 1e-3)
            o_bfgs <- .External2(P1_optim, c(-1.2, 1.0), rosen, NULL, "BFGS", ctrl, c(-Inf, -Inf), c(Inf, Inf))
            stopifnot(o_bfgs$convergence == 0L && max(abs(o_bfgs$par - c(1.0, 1.0))) < 1e-3)
            o_lb <- .External2(P1_optim, c(0.0, 0.0), function(x) sum((x - c(2, 3))^2), NULL, "L-BFGS-B", ctrl, c(-1.0, -1.0), c(1.5, 5.0))
            stopifnot(o_lb$convergence == 0L && abs(o_lb$par[1L] - 1.5) < 1e-5 && abs(o_lb$par[2L] - 3.0) < 1e-5)
            h <- .External2(P1_optimhess, c(1.0, 2.0), function(x) 2*x[1L]^2 + 3*x[2L]^2, NULL, ctrl)
            stopifnot(abs(h[1L, 1L] - 4.0) < 1e-4 && abs(h[2L, 2L] - 6.0) < 1e-4 && abs(h[1L, 2L]) < 1e-4)

            # nlm
            nres <- .External2(P1_nlm, function(x) sum((x - c(3, -2))^2), c(0, 0), TRUE, c(1, 1), 1.0, 9L, 12L, 1e-6, 1000.0, 1e-6, 100L)
            stopifnot(nres$code <= 2L && max(abs(nres$estimate - c(3, -2))) < 1e-5)
            stopifnot(abs(nres$hessian[1L, 1L] - 2.0) < 1e-3 && abs(nres$hessian[2L, 2L] - 2.0) < 1e-3)
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn stats_part1_interp_smooth_runmed_bw_loglin() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # Approx & ApproxTest (8-arg entry8!)
            x <- c(1.0, 2.0, 4.0)
            y <- c(10.0, 20.0, 40.0)
            stopifnot(is.null(.Call(P1_ApproxTest, x, y, 1L, 0.0, TRUE)))
            ap <- .Call(P1_Approx, x, y, c(0.0, 1.5, 3.0, 5.0), 1L, NA_real_, 99.0, 0.0, TRUE)
            stopifnot(is.na(ap[1L]) && abs(ap[2L] - 15.0) < 1e-12 && abs(ap[3L] - 30.0) < 1e-12 && ap[4L] == 99.0)

            # SplineCoef & SplineEval (natural & fmm)
            sx <- c(0.0, 1.0, 2.0, 3.0, 4.0)
            sy <- sx^2
            sp <- .Call(P1_SplineCoef, 3L, sx, sy)
            ev <- .Call(P1_SplineEval, c(0.5, 1.5, 2.5, 3.5), sp)
            stopifnot(max(abs(ev - c(0.25, 2.25, 6.25, 12.25))) < 1e-10)

            # monoFC_m
            mf <- .Call(P1_monoFC_m, c(1.0, 10.0, 1.0), c(1.0, 1.0))
            stopifnot(length(mf) == 3L && all(is.finite(mf)))

            # isoreg
            ir <- .Call(P1_isoreg, c(3.0, 1.0, 2.0, 5.0, 4.0))
            stopifnot(all(diff(ir$yf) >= -1e-12))

            # lowess
            lx <- as.numeric(1:10)
            ly <- c(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
            lw <- .Call(P1_lowess, lx, ly, 0.6, 3L, 0.0)
            stopifnot(max(abs(lw - ly)) < 1e-10)

            # ksmooth
            ks <- .Call(P1_ksmooth, lx, ly, c(2.0, 5.0, 8.0), 2L, 2.0)
            stopifnot(length(ks$y) == 3L && all(is.finite(ks$y)))

            # tukeyline
            tl <- .Call(P1_tukeyline, lx, 2.0 * lx + 1.0, 1L, quote(line(lx, ly)))
            stopifnot(max(abs(tl$coefficients - c(1.0, 2.0))) < 1e-12)

            # Rsm (Tukey 3RS3R)
            sm <- .Call(P1_Rsm, c(1.0, 10.0, 2.0, 3.0, 4.0, 5.0, 6.0), 1L, 2L)
            stopifnot(length(sm$y) == 7L && abs(sm$y[2L] - 2.0) < 1e-12)

            # runmed (both Turlach = 1 and Stuetzle = 2, 6-arg entry6!)
            rx <- c(1.0, 100.0, 2.0, 3.0, 4.0, 5.0, 6.0)
            rm1 <- .Call(P1_runmed, rx, 1L, 3L, 1L, 1L, 0L)
            rm2 <- .Call(P1_runmed, rx, 2L, 3L, 1L, 1L, 0L)
            stopifnot(max(abs(rm1 - rm2)) < 1e-14)
            stopifnot(abs(rm1[2L] - 2.0) < 1e-14)

            # bandwidths & BinDist
            bd <- .Call(P1_bw_den, 128L, c(1.0, 2.0, 3.0, 4.0, 5.0))
            stopifnot(length(bd) == 2L && length(bd[[2L]]) == 128L)
            stopifnot(is.finite(.Call(P1_bw_ucv, 5L, bd[[1L]], bd[[2L]], 1.0)))
            stopifnot(is.finite(.Call(P1_bw_bcv, 5L, bd[[1L]], bd[[2L]], 1.0)))
            stopifnot(is.finite(.Call(P1_bw_phi4, 5L, bd[[1L]], bd[[2L]], 1.0)))
            stopifnot(is.finite(.Call(P1_bw_phi6, 5L, bd[[1L]], bd[[2L]], 1.0)))
            bdb <- .Call(P1_bw_den_binned, c(2L, 3L, 1L))
            stopifnot(length(bdb) == 3L && bdb[1L] == 4.0)
            md <- .Call(P1_BinDist, c(0.0, 0.5, 1.0), c(1/3, 1/3, 1/3), 0.0, 1.0, 8L)
            stopifnot(length(md) == 16L && abs(sum(md) - 1.0) < 1e-12)

            # LogLin (7-arg entry7!)
            tab <- c(10.0, 20.0, 30.0, 40.0)
            conf <- matrix(c(1L, 0L, 2L, 0L), nrow = 2L)
            ll <- .Call(P1_LogLin, c(2L, 2L), conf, tab, rep(1.0, 4L), 4L, 1e-6, 20L)
            # Independence fit for 2x2 table [10,30; 20,40]: row sums (40,60), col sums (30,70), total 100 -> [12,28; 18,42]
            stopifnot(max(abs(ll$fit - c(12.0, 18.0, 28.0, 42.0))) < 1e-6)
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn stats_part1_deriv_and_model() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # doD & deriv
            d1 <- .External(P1_doD, quote(x^3 + sin(x)), "x")
            x <- 2.0
            stopifnot(abs(eval(d1) - (3 * x^2 + cos(x))) < 1e-12)

            f_der <- .External(P1_deriv, quote(a * x^2 + b * x), c("a", "b"), TRUE, ".expr", TRUE)
            val <- f_der(a = 2.0, b = 3.0)
            stopifnot(abs(as.numeric(val) - 14.0) < 1e-12)
            stopifnot(max(abs(attr(val, "gradient") - c(4.0, 2.0))) < 1e-12)

            # updateform
            uf <- .Call(P1_updateform, y ~ a + b, ~ . + c - a)
            stopifnot(identical(deparse(uf), "y ~ a + b + c - a"))

            # termsform
            tf <- .External(P1_termsform, y ~ a * b, NULL, NULL, FALSE, FALSE)
            stopifnot(identical(attr(tf, "term.labels"), c("a", "b", "a:b")))
            stopifnot(identical(attr(tf, "order"), c(1L, 1L, 2L)))
            stopifnot(identical(attr(tf, "intercept"), 1L))
            stopifnot(identical(attr(tf, "response"), 1L))
            stopifnot(identical(class(tf), "terms"))

            # modelframe & modelmatrix
            df <- data.frame(y = c(1.0, 2.0, 3.0, 4.0), a = c(1.0, 2.0, 3.0, 4.0), b = c(2.0, 1.0, 4.0, 3.0))
            mf <- .External2(P1_modelframe, tf, row.names(df), list(df$y, df$a, df$b), c("y", "a", "b"), list(), character(0), NULL, NULL)
            stopifnot(identical(class(mf), "data.frame") && nrow(mf) == 4L && ncol(mf) == 3L)
            mm <- .External2(P1_modelmatrix, tf, mf)
            stopifnot(identical(dim(mm), c(4L, 4L)))
            stopifnot(identical(colnames(mm), c("(Intercept)", "a", "b", "a:b")))
            stopifnot(max(abs(mm[, 4L] - df$a * df$b)) < 1e-12)
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}

#[test]
fn stats_part1_edge_cases_and_parity() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # distn 6/7-arg & free routines
            stopifnot(abs(.Call(P1_ptukey, 3.5, 2.0, 3.0, 10.0, TRUE, FALSE) - 0.8599801292852495) < 1e-10)
            stopifnot(abs(.Call(P1_qtukey, 0.95, 2.0, 3.0, 10.0, TRUE, FALSE) - 4.419053049728512) < 1e-6)
            stopifnot(abs(.Call(P1_dnbinom_mu, 2.0, 5.0, 3.0, FALSE) - 0.2011656761169434) < 1e-12)
            stopifnot(abs(.Call(P1_dwilcox, 2.0, 3.0, 4.0, FALSE) - 2 / 35) < 1e-12)
            stopifnot(abs(.Call(P1_psignrank, 3.0, 4.0, TRUE, FALSE) - 0.3125) < 1e-12)
            stopifnot(is.null(.External(P1_signrank_free)))
            stopifnot(is.null(.External(P1_wilcox_free)))

            # optim CG, SANN, and analytical gradient
            quad <- function(x) (x[1L] - 2)^2 + 3 * (x[2L] + 1)^2
            quad_gr <- function(x) c(2 * (x[1L] - 2), 6 * (x[2L] + 1))
            ctrl <- list(trace = 0L, fnscale = 1.0, parscale = c(1.0, 1.0),
                         ndeps = c(1e-3, 1e-3), maxit = 200L, abstol = -Inf, reltol = 1e-8,
                         alpha = 1.0, beta = 0.5, gamma = 2.0, REPORT = 10L,
                         type = 1L, lmm = 5L, factr = 1e7, pgtol = 0.0, tmax = 10L, temp = 10.0)
            o_cg <- .External2(P1_optim, c(0.0, 0.0), quad, quad_gr, "CG", ctrl, c(-Inf, -Inf), c(Inf, Inf))
            stopifnot(o_cg$convergence == 0L && max(abs(o_cg$par - c(2.0, -1.0))) < 1e-6)
            set.seed(1L)
            o_sann <- .External2(P1_optim, c(0.0, 0.0), quad, NULL, "SANN", ctrl, c(-Inf, -Inf), c(Inf, Inf))
            stopifnot(o_sann$convergence == 0L && is.finite(o_sann$value))

            # deriv with hessian = TRUE
            f_h <- .External(P1_deriv, quote(a * x^2 + b * x), c("a", "b"), TRUE, ".expr", TRUE)
            x <- 3.0
            vh <- f_h(a = 2.0, b = 1.0)
            stopifnot(abs(as.numeric(vh) - 21.0) < 1e-12)
            stopifnot(max(abs(attr(vh, "gradient") - c(9.0, 3.0))) < 1e-12)

            # termsform: no intercept, offset, specials, keep.order, dot expansion
            tf0 <- .External(P1_termsform, y ~ 0 + a + offset(b), NULL, NULL, FALSE, FALSE)
            stopifnot(identical(attr(tf0, "intercept"), 0L))
            stopifnot(identical(attr(tf0, "offset"), 3L))
            tf_dot <- .External(P1_termsform, y ~ ., NULL, data.frame(y = 1, u = 2, v = 3), FALSE, FALSE)
            stopifnot(identical(attr(tf_dot, "term.labels"), c("u", "v")))
            tf_sp <- .External(P1_termsform, y ~ s(x) + z, "s", NULL, FALSE, FALSE)
            stopifnot(identical(attr(tf_sp, "specials")$s, 2L))

            # modelmatrix with factor & no intercept (exercises R callback to contrasts())
            contrasts <- function(x, contrasts = TRUE, sparse = FALSE) {
                levs <- levels(x)
                m <- diag(length(levs))
                dimnames(m) <- list(levs, levs)
                if (contrasts) m[, -1L, drop = FALSE] else m
            }
            dff <- data.frame(y = c(1.0, 2.0, 3.0), g = factor(c("A", "B", "A")))
            tff <- .External(P1_termsform, y ~ 0 + g, NULL, NULL, FALSE, FALSE)
            mff <- .External2(P1_modelframe, tff, row.names(dff), list(dff$y, dff$g), c("y", "g"), list(), character(0), NULL, NULL)
            mmf <- .External2(P1_modelmatrix, tff, mff)
            stopifnot(identical(dim(mmf), c(3L, 2L)))
            stopifnot(identical(colnames(mmf), c("gA", "gB")))
            stopifnot(identical(as.numeric(mmf[, 1L]), c(1, 0, 1)))
            stopifnot(identical(as.numeric(mmf[, 2L]), c(0, 1, 0)))

            # cor/cov all 5 use modes (1=all.obs, 2=complete.obs, 3=pairwise, 4=everything, 5=na.or.complete)
            mx <- cbind(a = c(1, 2, NA, 4, 5), b = c(2, 4, 6, NA, 10))
            err_ao <- tryCatch(.Call(P1_cor, mx, NULL, 1L, FALSE), error = conditionMessage)
            stopifnot(identical(err_ao, "missing observations in cov/cor"))
            stopifnot(is.na(.Call(P1_cor, mx, NULL, 4L, FALSE)[1L, 2L]))
            stopifnot(abs(.Call(P1_cor, mx, NULL, 2L, FALSE)[1L, 2L] - 1.0) < 1e-12)
            stopifnot(abs(.Call(P1_cor, mx, NULL, 3L, FALSE)[1L, 2L] - 1.0) < 1e-12)
            stopifnot(abs(.Call(P1_cor, mx, NULL, 5L, FALSE)[1L, 2L] - 1.0) < 1e-12)
            stopifnot(abs(.Call(P1_cor, mx, NULL, 3L, TRUE)[1L, 2L] - 1.0) < 1e-12)

            # runmed with NAs
            rna <- c(1.0, NA, 3.0, 4.0, 5.0)
            rm_p <- .Call(P1_runmed, rna, 1L, 3L, 1L, 2L, 0L)
            stopifnot(length(rm_p) == 5L && is.finite(rm_p[2L]))

            # Rsm (all 6 kinds, registered 3-arg signature)
            sx <- c(1.0, 5.0, 2.0, 6.0, 3.0, 7.0, 4.0)
            for (k in 1:6) {
                sr <- .Call(P1_Rsm, sx, as.integer(k), 1L)
                stopifnot(length(sr$y) == length(sx) && all(is.finite(sr$y)))
            }

            # SplineCoef all 4 methods & SplineEval (registered 2-arg signature) vs GNU R 4.6.2 oracle
            xs <- c(0.0, 1.0, 2.0, 3.0, 4.0)
            ys <- c(0.0, 1.0, 0.0, -1.0, 0.0)
            oracle_sp <- list(
                c(0.6875, 0.6875, -0.6875),
                c(0.6875, 0.6875, -0.6875),
                c(0.875, 0.625, -0.625),
                c(0.0, 1.0, 0.0)
            )
            for (m in 1:4) {
                sc <- .Call(P1_SplineCoef, as.integer(m), xs, ys)
                se <- .Call(P1_SplineEval, c(0.5, 1.5, 2.5), sc)
                stopifnot(max(abs(se - oracle_sp[[m]])) < 1e-12)
            }

            # Package ALTREP input to distribution, random, and complete.cases routines
            zr <- .Call("rt_altrep_real", c(1.0, 2.0, 3.0))
            dc_alt <- .Call(P1_dchisq, zr, 2.0, .Call("rt_altrep_real", 0.0))
            dc_std <- .Call(P1_dchisq, c(1.0, 2.0, 3.0), 2.0, FALSE)
            stopifnot(max(abs(dc_alt - dc_std)) < 1e-15)
            stopifnot(length(.Call(P1_rnorm, .Call("rt_altrep_real", 2.0), 0.0, 1.0)) == 2L)
            warn_msg <- NULL
            withCallingHandlers(.Call(P1_rnorm, 1+1i, 0.0, 1.0), warning = function(w) {
                warn_msg <<- conditionMessage(w)
                invokeRestart("muffleWarning")
            })
            stopifnot(identical(warn_msg, "imaginary parts discarded in coercion"))
            zs <- .Call("rt_altrep_str", c("a", NA_character_, "c"))
            stopifnot(identical(.External(P1_compcases, zs), c(TRUE, FALSE, TRUE)))
            zl <- .Call("rt_altrep_list", list(c(1.0, NA, 3.0), c(4.0, 5.0, NA)))
            stopifnot(identical(.External(P1_compcases, zl), c(TRUE, FALSE, FALSE)))

            # Empty expression() in D and deriv -> catchable VECTOR_ELT bounds error
            err_d <- tryCatch(.External(P1_doD, expression(), "x"), error = conditionMessage)
            stopifnot(identical(err_d, "attempt access index 0/0 in VECTOR_ELT"))
            err_dr <- tryCatch(.External(P1_deriv, expression(), "x", FALSE, ".expr", FALSE), error = conditionMessage)
            stopifnot(identical(err_dr, "attempt access index 0/0 in VECTOR_ELT"))

            # rmultinom overflow normalization & rnorm huge length
            err_rm <- tryCatch(.Call(P1_rmultinom, 1L, 1L, c(1e308, 1e308)), error = conditionMessage)
            stopifnot(identical(err_rm, "rbinom: probability sum should be 1, but is 0"))
            err_rn <- tryCatch(.Call(P1_rnorm, 1e16, 0.0, 1.0), error = conditionMessage)
            stopifnot(identical(err_rn, "invalid arguments"))

            # optim finite-difference callback returning numeric(0) -> R error
            n_calls <- 0L
            bad_fn <- function(x) { n_calls <<- n_calls + 1L; if (n_calls > 1L) numeric(0) else sum(x^2) }
            err_opt <- tryCatch(.External2(P1_optim, c(1.0, 1.0), bad_fn, NULL, "BFGS", ctrl, c(-Inf, -Inf), c(Inf, Inf)), error = conditionMessage)
            stopifnot(identical(err_opt, "objective function in optim evaluates to length 0 not 1"))

            # nlm analytic gradient/Hessian length mismatch on later evaluation -> R error
            nlm_calls <- 0L
            bad_nlm_g <- function(x) {
                nlm_calls <<- nlm_calls + 1L
                v <- sum((x - c(1.0, 2.0))^2)
                attr(v, "gradient") <- if (nlm_calls == 1L) 2 * (x - c(1.0, 2.0)) else 1.0
                v
            }
            err_ng <- tryCatch(.External2(P1_nlm, bad_nlm_g, c(0.0, 0.0), FALSE, c(1.0, 1.0), 1.0, 9L, 12L, 1e-6, 1000.0, 1e-6, 20L), error = conditionMessage)
            stopifnot(identical(err_ng, "probable coding error in analytic gradient"))

            # modelmatrix with package ALTREP column names on a matrix predictor
            xm <- matrix(c(1.0, 2.0, 3.0, 4.0, 5.0, 6.0), nrow = 3L, ncol = 2L)
            dimnames(xm) <- list(NULL, .Call("rt_altrep_str", c("c1", "c2")))
            tfm <- .External(P1_termsform, y ~ 0 + xm, NULL, NULL, FALSE, FALSE)
            mfm <- .External2(P1_modelframe, tfm, c("1", "2", "3"), list(c(1.0, 2.0, 3.0), xm), c("y", "xm"), list(), character(0), NULL, NULL)
            mmm <- .External2(P1_modelmatrix, tfm, mfm)
            stopifnot(identical(colnames(mmm), c("xmc1", "xmc2")))

            # runmed all-NA with na.omit -> bandwidth > n error, and print_level = 1L output check
            err_rm_na <- tryCatch(.Call(P1_runmed, c(NA_real_, NA_real_, NA_real_), 2L, 3L, 1L, 3L, 0L), error = conditionMessage)
            stopifnot(identical(err_rm_na, "bandwidth/span of running medians is larger than n"))
            rm_pr <- .Call(P1_runmed, c(1.0, 5.0, 2.0, 6.0, 3.0), 1L, 3L, 1L, 1L, 1L)
            stopifnot(length(rm_pr) == 5L)
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));

        // Direct native-caller test of the 8-arg `robigo_rtapi_stats_rcont2` stub with uninitialized output buffers
        let nrowt = [4i32, 6];
        let ncolt = [3i32, 3, 4];
        let mat = robigo_rtapi::call_stats_rcont2_stub_for_test(s.cx(), &nrowt, &ncolt).expect("rcont2 stub failed");
        assert_eq!(mat.len(), 6);
        assert_eq!(mat[0] + mat[2] + mat[4], 4);
        assert_eq!(mat[1] + mat[3] + mat[5], 6);
        assert_eq!(mat[0] + mat[1], 3);
        assert_eq!(mat[2] + mat[3], 3);
        assert_eq!(mat[4] + mat[5], 4);
    });
}

#[test]
fn stats_part1_interp() {
    booted(|| {
        let mut s = stats_session();
        let code = r##"
            # ApproxTest: valid linear & constant, error messages, REAL() type check, na.rm=NA matches approx.c:114
            stopifnot(is.null(.Call(P1_ApproxTest, c(1.0, 2.0, 3.0), c(2.0, 4.0, 6.0), 1L, 0.0, TRUE)))
            stopifnot(is.null(.Call(P1_ApproxTest, c(1.0, 2.0, 3.0), c(2.0, NA_real_, 6.0), 2L, 0.5, FALSE)))
            stopifnot(identical(
                tryCatch(.Call(P1_ApproxTest, c(1.0, 2.0), c(2.0, 4.0), 3L, 0.0, TRUE), error = conditionMessage),
                "approx(): invalid interpolation method"
            ))
            stopifnot(identical(
                tryCatch(.Call(P1_ApproxTest, c(1.0, 2.0), c(2.0, 4.0), 2L, 1.5, TRUE), error = conditionMessage),
                "approx(): invalid f value"
            ))
            stopifnot(identical(
                tryCatch(.Call(P1_ApproxTest, c(1.0, NA_real_), c(2.0, 4.0), 1L, 0.0, FALSE), error = conditionMessage),
                "approx(x,y, .., na.rm=FALSE): NA values in x are not allowed"
            ))
            stopifnot(identical(
                tryCatch(.Call(P1_ApproxTest, c(1.0, 2.0), c(2.0, NA_real_), 1L, 0.0, NA), error = conditionMessage),
                "approx(): attempted to interpolate NA values"
            ))
            stopifnot(identical(
                tryCatch(.Call(P1_ApproxTest, 1:3, c(2.0, 4.0, 6.0), 1L, 0.0, TRUE), error = conditionMessage),
                "REAL() can only be applied to a 'numeric', not a 'integer'"
            ))

            # Approx: linear, constant, out-of-domain yleft/yright, integer v coercion, REAL() check on x/y
            al <- .Call(P1_Approx, c(1.0, 2.0, 4.0), c(10.0, 20.0, 40.0), c(0.0, 1.5, 3.0, 5.0, NA_real_), 1L, -1.0, -2.0, 0.0, TRUE)
            stopifnot(all(abs(al[1:4] - c(-1.0, 15.0, 30.0, -2.0)) < 1e-12) && is.na(al[5L]))
            ac <- .Call(P1_Approx, c(1.0, 2.0, 4.0), c(10.0, 20.0, 40.0), c(1.5, 3.0), 2L, NA_real_, NA_real_, 0.25, TRUE)
            stopifnot(all(abs(ac - c(12.5, 25.0)) < 1e-12))
            ai <- .Call(P1_Approx, c(1.0, 3.0), c(10.0, 30.0), 2L, 1L, NA_real_, NA_real_, 0.0, TRUE)
            stopifnot(abs(ai - 20.0) < 1e-12)
            stopifnot(identical(
                tryCatch(.Call(P1_Approx, 1:3, c(2.0, 4.0, 6.0), 1.5, 1L, NA_real_, NA_real_, 0.0, TRUE), error = conditionMessage),
                "REAL() can only be applied to a 'numeric', not a 'integer'"
            ))

            # SplineCoef & SplineEval: GNU R codes 1=periodic, 2=natural, 3=fmm
            # 1 = periodic (wraps modulo x[n]-x[1])
            zp <- .Call(P1_SplineCoef, 1L, c(0.0, 1.0, 2.0, 3.0), c(0.0, 1.0, 0.0, 0.0))
            stopifnot(identical(zp$method, 1L) && identical(zp$n, 4L))
            vp1 <- .Call(P1_SplineEval, c(0.5, 3.5), zp)
            stopifnot(abs(vp1[1L] - vp1[2L]) < 1e-12)

            # 2 = natural (linear left extrapolation: d=0 for x < x[1])
            zn <- .Call(P1_SplineCoef, 2L, 1:4, c(1.0, 4.0, 9.0, 16.0))
            stopifnot(identical(zn$method, 2L) && abs(zn$c[1L]) < 1e-12 && abs(zn$c[4L]) < 1e-12)
            vn <- .Call(P1_SplineEval, c(0.0, 1.0, 2.5, 4.0), zn)
            stopifnot(abs(vn[2L] - 1.0) < 1e-12 && abs(vn[4L] - 16.0) < 1e-12)
            stopifnot(abs(vn[1L] - (zn$y[1L] + (0.0 - zn$x[1L]) * zn$b[1L])) < 1e-12)

            # 3 = fmm (reproduces cubic polynomial y = x^3 exactly)
            zf <- .Call(P1_SplineCoef, 3L, c(0.0, 1.0, 2.0, 3.0, 4.0), c(0.0, 1.0, 8.0, 27.0, 64.0))
            vf <- .Call(P1_SplineEval, c(0.5, 1.5, 2.5, 3.5), zf)
            stopifnot(all(abs(vf - c(0.125, 3.375, 15.625, 42.875)) < 1e-11))

            # n < 2 returns zero coefficients silently per splines.c:67,147,236
            z1 <- .Call(P1_SplineCoef, 3L, c(1.0), c(2.0))
            stopifnot(identical(z1$b, 0.0) && identical(z1$c, 0.0) && identical(z1$d, 0.0))

            # monoFC_m
            mm <- .Call(P1_monoFC_m, c(5.0, 5.0, 5.0), c(1.0, 1.0))
            stopifnot(length(mm) == 3L && all(mm <= 3.0 + 1e-12))
            mm0 <- .Call(P1_monoFC_m, c(2L, 3L), c(0.0))
            stopifnot(identical(mm0, c(0.0, 0.0)))

            # isoreg: numeric input, empty input, non-finite sum error, and REAL() check (no panic on integer!)
            ir <- .Call(P1_isoreg, c(3.0, 1.0, 2.0, 5.0, 4.0))
            stopifnot(all(abs(ir$yf - c(2.0, 2.0, 2.0, 4.5, 4.5)) < 1e-12))
            stopifnot(identical(ir$iKnots, c(2L, 3L, 5L)))
            ir0 <- .Call(P1_isoreg, numeric(0))
            stopifnot(identical(ir0$yc, 0.0) && length(ir0$yf) == 0L)
            stopifnot(identical(
                tryCatch(.Call(P1_isoreg, 1:5), error = conditionMessage),
                "REAL() can only be applied to a 'numeric', not a 'integer'"
            ))
            stopifnot(identical(
                tryCatch(.Call(P1_isoreg, c(1.0, Inf)), error = conditionMessage),
                "non-finite sum(y) == inf is not allowed"
            ))
            TRUE
        "##;
        assert_eq!(s.val(code), Val::Lgl(vec![1]));
    });
}
