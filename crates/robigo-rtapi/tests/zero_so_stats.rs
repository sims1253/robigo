//! Wave 8D-2c (M8 L4) end-to-end verification:
//! 1. ZERO `.so` files exist anywhere under `library/` in `rt-home` or `rt-home-db`.
//! 2. `library(stats)` works end-to-end (`lm`, `glm`, `nls`, `arima`, `loess`,
//!    `hclust`, `kmeans`, `optim`, `nlminb`, `fft`, `smooth.spline`, `fisher.test`,
//!    `ks.test`, `shapiro.test`, `HoltWinters`, `stl`, `supsmu`, `ppr`, `runmed`,
//!    `lowess`, `cor`, `density`, `spline`, `approx`) with zero `.so` files on disk.
//! 3. Sub-arch paths (`<R_HOME>/library/stats/libs/x86_64/stats.so`) are intercepted
//!    while traversal paths (`<R_HOME>/library/stats/libs/../stats.so`) are rejected.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

#[path = "common/db_tree.rs"]
mod db_tree;

use std::path::{Path, PathBuf};

fn find_so_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            find_so_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "so") {
            out.push(p);
        }
    }
}

#[test]
fn rt_home_has_zero_base_so_files_and_stats_works_end_to_end() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_robigo-rt"));
    let checkout = db_tree::ensure_db_tree(&bin);

    // 1. Assert ZERO base-package `.so` files exist under `library/` in BOTH `rt-home` and `rt-home-db`
    //    (only the optional external `grDevices/libs/cairo.so` module may exist when Cairo is installed).
    for tree in [".robigo/rt-home", ".robigo/rt-home-db"] {
        let lib_dir = checkout.join(tree).join("library");
        assert!(lib_dir.is_dir(), "missing {tree}/library at {}", lib_dir.display());
        let mut found = Vec::new();
        find_so_files(&lib_dir, &mut found);
        found.retain(|p| p.strip_prefix(&lib_dir).ok() != Some(Path::new("grDevices/libs/cairo.so")));
        assert!(found.is_empty(), "expected ZERO base-package .so files under {tree}/library, found: {found:?}");
    }

    // 2. Run end-to-end `library(stats)` + path-interception checks in a clean subprocess.
    let script = r#"
        h <- normalizePath(R.home(), "/", TRUE)

        # Sub-arch path is accepted; traversal & foreign paths are rejected.
        stopifnot(isTRUE(file.exists(file.path(h, "library/stats/libs/stats.so"))))
        stopifnot(isTRUE(file.exists(file.path(h, "library/stats/libs/x86_64/stats.so"))))
        stopifnot(identical(file.exists(file.path(h, "library/stats/libs/../stats.so")), FALSE))
        stopifnot(identical(file.exists(file.path(h, "library/stats/libs/a/b/stats.so")), FALSE))
        stopifnot(identical(file.exists("/nonexistent/library/stats/libs/stats.so"), FALSE))

        library(stats)
        dll <- getLoadedDLLs()[["stats"]]
        stopifnot(!is.null(dll), identical(dll[["name"]], "stats"))
        stopifnot(identical(dll[["dynamicLookup"]], FALSE), identical(dll[["forceSymbols"]], TRUE))

        regs <- getDLLRegisteredRoutines(dll)
        stopifnot(
            length(regs[[".C"]]) == 11L,
            length(regs[[".Call"]]) == 184L,
            length(regs[[".Fortran"]]) == 14L,
            length(regs[[".External"]]) == 15L
        )

        # lm + influence
        x <- 1:20
        y <- 2 + 3 * x + c(-0.1, 0.2, -0.15, 0.05)
        fit_lm <- lm(y ~ x)
        stopifnot(abs(coef(fit_lm)[1] - 2) < 0.2, abs(coef(fit_lm)[2] - 3) < 0.05)
        inf <- influence(fit_lm)
        stopifnot(length(inf$hat) == 20L, all(is.finite(inf$hat)))

        # glm (binomial logit)
        xg <- seq(-2, 2, length.out = 20)
        yg <- as.integer(xg > 0)
        fit_glm <- suppressWarnings(glm(yg ~ xg, family = binomial()))
        stopifnot(is.finite(fit_glm$deviance))

        # nls (with tiny non-zero residual as GNU R nls() requires for relative-offset convergence)
        xn <- 1:10
        yn <- 2.5 * exp(-0.3 * xn) + c(0.01, -0.01, 0.005, -0.005, 0.002)
        fit_nls <- nls(yn ~ a * exp(-b * xn), start = list(a = 2, b = 0.2))
        stopifnot(abs(coef(fit_nls)[["a"]] - 2.5) < 0.05, abs(coef(fit_nls)[["b"]] - 0.3) < 0.01)

        # arima
        set.seed(42)
        ts_x <- as.numeric(arima.sim(list(ar = 0.6), n = 60))
        fit_ar <- arima(ts_x, order = c(1, 0, 0))
        stopifnot(is.finite(fit_ar$loglik), abs(coef(fit_ar)[["ar1"]]) < 1)

        # loess
        fit_lo <- loess(y ~ x)
        stopifnot(length(predict(fit_lo, newdata = data.frame(x = c(5, 10, 15)))) == 3L)

        # hclust + cutree + kmeans
        m <- matrix(c(0, 0.1, 10, 10.1, 0, 0.2, 10, 10.2), ncol = 2)
        hc <- hclust(dist(m))
        stopifnot(identical(as.integer(cutree(hc, 2)), c(1L, 1L, 2L, 2L)))
        set.seed(1)
        km <- kmeans(m, centers = 2)
        stopifnot(km$tot.withinss < 1)

        # optim + nlminb + integrate + uniroot
        opt <- optim(c(0, 0), function(p) (p[1] - 3)^2 + (p[2] + 1)^2)
        stopifnot(abs(opt$par[1] - 3) < 1e-3, abs(opt$par[2] + 1) < 1e-3)
        nb <- nlminb(c(0, 0), function(p) (p[1] - 2)^2 + (p[2] - 5)^2)
        stopifnot(abs(nb$par[1] - 2) < 1e-5, abs(nb$par[2] - 5) < 1e-5)
        ig <- integrate(sin, 0, pi)
        stopifnot(abs(ig$value - 2) < 1e-6)
        ur <- uniroot(function(z) z^2 - 2, c(0, 2))
        stopifnot(abs(ur$root - sqrt(2)) < 1e-4)

        # fft + smooth.spline + lowess + runmed + supsmu + approx + spline + density
        fv <- fft(c(1, 0, 0, 0))
        stopifnot(all(Mod(fv - 1) < 1e-12))
        ss <- smooth.spline(x, y)
        stopifnot(length(predict(ss, x)$y) == 20L)
        stopifnot(length(lowess(x, y)$y) == 20L)
        stopifnot(length(runmed(y, 3)) == 20L)
        stopifnot(length(supsmu(x, y)$y) == 20L)
        stopifnot(abs(approx(c(0, 10), c(0, 20), xout = 2.5)$y - 5) < 1e-12)
        stopifnot(length(spline(x, y)$y) > 20L)
        stopifnot(length(density(y)$y) == 512L)

        # fisher.test + ks.test + shapiro.test + cor
        ft <- fisher.test(matrix(c(8, 2, 1, 9), 2, 2))
        stopifnot(ft$p.value < 0.05)
        kt <- ks.test(1:10, 2:11)
        stopifnot(is.finite(kt$p.value))
        st <- shapiro.test(qnorm(ppoints(20)))
        stopifnot(st$p.value > 0.5)
        stopifnot(abs(cor(1:10, 2 * (1:10)) - 1) < 1e-12)

        # HoltWinters + stl + ppr
        hw <- HoltWinters(ts(sin(1:48) + (1:48) * 0.1, frequency = 12))
        stopifnot(is.finite(hw$SSE))
        sl <- stl(ts(sin(2 * pi * (1:48) / 12) + 0.05 * (1:48), frequency = 12), s.window = "periodic")
        stopifnot(nrow(sl$time.series) == 48L)
        pp <- ppr(x = cbind(x, x^2), y = y, nterms = 1)
        stopifnot(is.finite(pp$gof))

        cat("ZERO_SO_STATS_OK\n")
    "#;

    let mut cmd = db_tree::command_in(&bin, &checkout);
    db_tree::without_modes(&mut cmd);
    let out = cmd
        .env("R_DEFAULT_PACKAGES", "NULL")
        .args(["--vanilla", "--no-echo", "-e", script])
        .output()
        .expect("spawn robigo-rt");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("ZERO_SO_STATS_OK"),
        "zero-so stats test failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
}
