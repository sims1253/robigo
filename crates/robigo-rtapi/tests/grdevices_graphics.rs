//! M5 Wave 2b conformance & end-to-end tests for GNU R 4.6.2's `grDevices`
//! and `graphics` default packages on `robigo-rt`.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

fn run_rt(expr: &str) -> (String, String, Option<i32>) {
    let home = db_tree::home_in(&std::env::temp_dir(), "robigo-gfx-test");
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    let out = cmd
        .args(["--vanilla", "--no-echo", "-e", expr])
        .current_dir(&home)
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("ROBIGO_RT_BOOT", "rdb")
        .env("LC_ALL", "C.UTF-8")
        .env_remove("R_DEFAULT_PACKAGES")
        .env_remove("R_HOME")
        .output()
        .expect("spawn robigo-rt");
    let _ = std::fs::remove_dir_all(&home);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

#[test]
fn grdevices_colors_and_geometry_match_gnu_r() {
    let expr = r##"
        stopifnot("package:grDevices" %in% search())
        stopifnot("package:graphics" %in% search())

        # col2rgb, rgb, hsv, hcl, gray, colors, palette
        c_red <- col2rgb("red")
        stopifnot(identical(as.integer(c_red), c(255L, 0L, 0L)))
        stopifnot(identical(rgb(1, 0, 0), "#FF0000"))
        stopifnot(identical(hsv(0, 1, 1), "#FF0000"))
        stopifnot(identical(hcl(0, 35, 85), "#FFC5D0"))
        stopifnot(identical(gray(c(0, 0.5, 1)), c("#000000", "#808080", "#FFFFFF")))
        stopifnot(length(colors()) == 657L)
        stopifnot(identical(colors()[1:3], c("white", "aliceblue", "antiquewhite")))
        stopifnot(identical(palette()[1:2], c("black", "#DF536B")))

        # chull, contourLines, axisTicks, extendrange, n2mfrow, xy.coords, xyz.coords
        stopifnot(identical(chull(c(0, 1, 1, 0, 0.5), c(0, 0, 1, 1, 0.5)), c(2L, 1L, 4L, 3L)))
        cl <- contourLines(1:3, 1:3, outer(1:3, 1:3), levels = 4)
        stopifnot(length(cl) >= 1L, cl[[1]]$level == 4, length(cl[[1]]$x) >= 2L)
        stopifnot(identical(axisTicks(c(0, 10), log = FALSE), c(0, 2, 4, 6, 8, 10)))
        stopifnot(identical(extendrange(c(0, 10)), c(-0.5, 10.5)))
        stopifnot(identical(n2mfrow(6), c(3L, 2L)))
        xy <- xy.coords(1:3, 4:6)
        stopifnot(identical(xy$x, c(1, 2, 3)), identical(xy$y, c(4, 5, 6)))
        xyz <- xyz.coords(1:2, 3:4, 5:6)
        stopifnot(identical(xyz$x, c(1, 2)), identical(xyz$y, c(3, 4)), identical(xyz$z, c(5, 6)))

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn grdevices_device_lifecycle_pdf_and_postscript() {
    let expr = r#"
        f1 <- tempfile(fileext = ".pdf")
        f2 <- tempfile(fileext = ".pdf")
        ps <- tempfile(fileext = ".ps")

        stopifnot(identical(as.integer(dev.cur()), 1L))
        stopifnot(is.null(dev.list()))

        pdf(f1, encoding = "ISOLatin1")
        d1 <- as.integer(dev.cur())
        stopifnot(d1 == 2L, identical(as.integer(dev.list()), 2L))

        pdf(f2, encoding = "ISOLatin1")
        d2 <- as.integer(dev.cur())
        stopifnot(d2 == 3L, identical(as.integer(dev.list()), c(2L, 3L)))
        stopifnot(as.integer(dev.prev()) == 2L)
        stopifnot(as.integer(dev.next()) == 2L)

        dev.set(d1)
        stopifnot(as.integer(dev.cur()) == 2L)
        plot(1:5)
        dev.off()

        stopifnot(as.integer(dev.cur()) == 3L)
        plot(5:1)
        dev.off()
        stopifnot(as.integer(dev.cur()) == 1L)

        stopifnot(file.info(f1)$size > 1000)
        stopifnot(startsWith(readLines(f1, n = 1L), "%PDF-"))
        stopifnot(file.info(f2)$size > 1000)
        stopifnot(startsWith(readLines(f2, n = 1L), "%PDF-"))

        postscript(ps, encoding = "ISOLatin1")
        plot(1:5)
        dev.off()
        stopifnot(file.info(ps)$size > 1000)
        stopifnot(startsWith(readLines(ps, n = 1L), "%!PS-Adobe-"))

        cat("OK\n")
    "#;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn graphics_plotting_suite_plotmath_and_record_replay() {
    let expr = r#"
        f <- tempfile(fileext = ".pdf")
        pdf(f, encoding = "ISOLatin1")

        plot(1:10, main = expression(alpha + beta^2))
        lines(1:10, (1:10) / 2)
        points(1:5, 5:1, pch = 19, col = "blue")
        abline(a = 0, b = 1, lty = 2)
        rect(2, 2, 4, 4, col = "yellow")
        polygon(c(6, 8, 7), c(2, 2, 4), col = "green")
        text(5, 8, "hello")
        mtext("margin", side = 3)
        title(sub = "subtitle")
        legend("topleft", legend = c("a", "b"), col = c("red", "blue"), lty = 1)

        # recordPlot and replayPlot
        snap <- recordPlot()
        stopifnot(inherits(snap, "recordedplot"))
        replayPlot(snap)

        # High-level plots
        hist(1:20)
        barplot(1:5)
        persp(1:3, 1:3, outer(1:3, 1:3))
        contour(1:3, 1:3, outer(1:3, 1:3))
        image(1:3, 1:3, outer(1:3, 1:3))

        # Layout, par, split.screen
        layout(matrix(1:2, 1, 2))
        plot(1:5)
        plot(5:1)
        par(mfrow = c(1, 1))
        sc <- split.screen(c(1, 2))
        screen(sc[1]); plot(1:3)
        screen(sc[2]); plot(3:1)
        close.screen(all.screens = TRUE)

        dev.off()
        stopifnot(file.info(f)$size > 5000)
        stopifnot(startsWith(readLines(f, n = 1L), "%PDF-"))

        # stem() console output
        stem(c(1, 2, 3, 11, 12, 21))

        cat("OK\n")
    "#;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.contains("0 | 123"), "stdout:\n{out}");
    assert!(out.contains("2 | 1"), "stdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stdout:\n{out}");
}

#[test]
fn sol_regression_tests_cover_all_fixes() {
    // S3, S4, S6, S7, S8, S9, S11
    let expr = r#"
        # S11: mean overflow + LDouble residual
        stopifnot(identical(mean(c(1e308, 1e308)), 1e308))
        m_mix <- mean(c(1.7e308, 1.7e308, -1.7e308))
        stopifnot(is.finite(m_mix), abs(m_mix - (1.7e308 / 3)) / (1.7e308 / 3) < 1e-12)

        # S8: log axisTicks (increasing, reversed, and wide span)
        lt <- axisTicks(c(0, 3), log = TRUE, nint = 5L)
        stopifnot(all(is.finite(lt)), length(lt) >= 3L, length(lt) <= 20L, lt[1] == 1, lt[length(lt)] == 1000)
        lt_rev <- axisTicks(c(3, 0), log = TRUE, nint = 5L)
        stopifnot(identical(lt_rev, rev(lt)))
        lt_wide <- axisTicks(c(-300, 300), log = TRUE, nint = 1L)
        stopifnot(identical(lt_wide, c(1e-300, 1e300)))

        # S3, S4, S7, S9 on a recording PDF device
        f <- tempfile(fileext = ".pdf")
        pdf(f, encoding = "ISOLatin1")
        dev.control(displaylist = "enable")
        plot(1:5)

        # S3: recordGraphics expression counter increments on replay
        env <- new.env(parent = globalenv())
        env$count <- 0L
        recordGraphics(
            {
                count <<- count + 1L
                points(3, 3)
            },
            list(),
            env
        )
        stopifnot(env$count == 1L)
        snap <- recordPlot()
        stopifnot(length(snap[[1L]]) >= 2L)
        replayPlot(snap)
        stopifnot(env$count == 2L)

        # S4: dev.off() inside recordGraphics force-kills locked device cleanly without UAF
        w <- NULL
        withCallingHandlers(
            recordGraphics(dev.off(), list(), globalenv()),
            warning = function(cnd) {
                w <<- conditionMessage(cnd)
                invokeRestart("muffleWarning")
            }
        )
        stopifnot(!is.null(w), grepl("locked", w), as.integer(dev.cur()) == 1L)

        # Reopen recording PDF for S7, S9, S6
        f <- tempfile(fileext = ".pdf")
        pdf(f, encoding = "ISOLatin1")
        dev.control(displaylist = "enable")
        plot(1:5)
        snap <- recordPlot()

        # S7: xspline(draw = FALSE) returns list(x = ..., y = ...), exact control points for shape = 0
        xs <- xspline(c(1, 2, 3, 4), c(1, 3, 2, 4), shape = 0.5, draw = FALSE)
        stopifnot(is.list(xs), identical(names(xs), c("x", "y")), length(xs$x) > 4L, length(xs$x) == length(xs$y))
        xs0 <- xspline(c(1, 2, 3, 4), c(1, 3, 2, 4), shape = 0, draw = FALSE)
        stopifnot(length(xs0$x) == 4L, length(xs0$y) == 4L)

        # S9: plotmath height distinguishes frac(1, 2) > x^2 > x
        hs <- strheight(expression(frac(1, 2), x^2, x), units = "inches")
        stopifnot(hs[1] > hs[2], hs[2] > hs[3])

        # S6: dev.copy preserves display list tail and appends
        d1 <- dev.cur()
        f2 <- tempfile(fileext = ".pdf")
        pdf(f2, encoding = "ISOLatin1")
        d2 <- dev.cur()
        dev.control(displaylist = "enable")
        dev.set(d1)
        dev.copy(which = d2)
        points(2, 2)
        snap2 <- recordPlot()
        stopifnot(length(snap2[[1L]]) > length(snap[[1L]]))
        dev.off(d2)
        dev.off(d1)
        stopifnot(file.info(f)$size > 1000, file.info(f2)$size > 1000)
        cat("OK\n")
    "#;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");

    // S2: session exit without dev.off() flushes and closes open PDF
    let exit_dir = db_tree::home_in(&std::env::temp_dir(), "robigo-gfx-exit");
    let pdf_path = exit_dir.join("unclosed.pdf");
    let path_r = pdf_path.display().to_string().replace('\\', "\\\\").replace('\'', "\\'");
    let exit_expr = format!("pdf('{path_r}', encoding = 'ISOLatin1'); plot(1:5)");
    let (_out, err, status) = run_rt(&exit_expr);
    assert_eq!(status, Some(0), "stderr:\n{err}");
    let bytes = std::fs::read(&pdf_path).expect("unclosed PDF should be flushed on exit");
    let _ = std::fs::remove_dir_all(&exit_dir);
    assert!(bytes.len() > 1000, "PDF too small ({} bytes), likely not closed at exit", bytes.len());
    let tail = &bytes[bytes.len().saturating_sub(32)..];
    assert!(tail.windows(5).any(|w| w == b"%%EOF"), "PDF missing %%EOF trailer at end of file");
}

#[test]
fn pure_rust_graphics_parity_and_gctorture() {
    let expr = r#"
        # 1. Registered routines & DLL metadata (pure-Rust graphics built-in, no dlopen)
        rr <- getDLLRegisteredRoutines("graphics")
        stopifnot(length(rr$.Call) == 4L, length(rr$.External) == 33L)
        dll <- getLoadedDLLs()[["graphics"]]
        stopifnot(!is.null(dll), identical(dll[["dynamicLookup"]], FALSE))

        f <- tempfile(fileext = ".pdf")
        pdf(f, encoding = "ISOLatin1")

        # 2. par() defaults, mutations, and restoration
        stopifnot(identical(par("mar"), c(5.1, 4.1, 4.1, 2.1)))
        stopifnot(identical(par("oma"), c(0, 0, 0, 0)))
        stopifnot(identical(par("mfrow"), c(1L, 1L)))
        stopifnot(identical(par("pty"), "m"), identical(par("bty"), "o"))
        stopifnot(identical(par("page"), TRUE))
        op <- par(mar = c(4, 3, 2, 1), mfrow = c(2, 2), lty = "dashed", lend = "butt", ljoin = "bevel")
        stopifnot(identical(par("mar"), c(4, 3, 2, 1)), identical(par("mfrow"), c(2L, 2L)))
        stopifnot(identical(par("lty"), "dashed"), identical(par("lend"), "butt"), identical(par("ljoin"), "bevel"))
        par(op)
        stopifnot(identical(par("mar"), c(5.1, 4.1, 4.1, 2.1)))

        # 3. plot, grconvertX/Y, strwidth/strheight match GNU R 4.6.2
        plot(1:10, (1:10)^2, main = "Title", sub = "Sub", xlab = "X", ylab = "Y")
        stopifnot(max(abs(par("usr") - c(0.64, 10.36, -2.96, 103.96))) < 1e-12)
        cx <- grconvertX(c(1, 5, 10), "user", "ndc")
        stopifnot(max(abs(cx - c(0.147619047619, 0.486243386243, 0.909523809524))) < 1e-9)
        cy <- grconvertY(c(1, 50, 100), "user", "inches")
        stopifnot(max(abs(cy - c(1.211111111111, 3.575869809203, 5.988888888889))) < 1e-9)
        stopifnot(abs(strwidth("hello", "inches") - 0.352) < 1e-6)
        stopifnot(abs(strheight("hello", "inches") - 0.119666666667) < 1e-6)

        # 4. hist / C_BinCount
        h <- hist(c(1, 1.5, 2, 2.5, 3, 5, 7, 8, 9, 10), plot = FALSE)
        stopifnot(identical(h$counts, c(3L, 2L, 1L, 2L, 2L)))
        stopifnot(identical(h$breaks, c(0, 2, 4, 6, 8, 10)))

        # 5. persp 4x4 VT matrix matches GNU R 4.6.2
        x <- seq(-1, 1, length.out = 5)
        y <- seq(-1, 1, length.out = 5)
        z <- outer(x, y, function(a, b) a^2 + b^2)
        vt <- persp(x, y, z, theta = 30, phi = 25, expand = 0.6, col = "lightblue", shade = 0.5)
        expected_vt <- c(
            0.866025403784, 0.500000000000, 0.000000000000, 0.000000000000,
            -0.211309130870, 0.365998150771, 0.543784672222, -0.543784672222,
            0.453153893518, -0.784885567221, 0.253570957044, -2.985621764613,
            -0.453153893518, 0.784885567221, -0.253570957044, 3.985621764613
        )
        stopifnot(identical(dim(vt), c(4L, 4L)))
        stopifnot(max(abs(as.numeric(vt) - expected_vt)) < 1e-9)

        # 6. filled.contour, image, contour, symbols, arrows, segments, polypath, rasterImage, clip, dendrogram
        filled.contour(x, y, z)
        image(x, y, z)
        contour(x, y, z)
        plot(1:5, 1:5)
        symbols(1:3, 1:3, circles = c(0.2, 0.3, 0.4), inches = 0.3, add = TRUE)
        symbols(1:2, 1:2, squares = c(0.2, 0.3), inches = 0.2, add = TRUE)
        symbols(1:2, 1:2, rectangles = matrix(c(0.2, 0.3, 0.4, 0.5), 2, 2), inches = 0.2, add = TRUE)
        arrows(1, 1, 4, 4)
        segments(1, 5, 5, 1)
        polypath(c(1, 2, 2, 1), c(1, 1, 2, 2), col = "pink")
        rasterImage(as.raster(matrix(c("red", "blue", "green", "yellow"), 2, 2)), 2, 2, 3, 3)
        clip(1.5, 4.5, 1.5, 4.5)
        plot(stats::hclust(stats::dist(1:5)))

        # 7. xspline exact point count and coordinates matching GNU R 4.6.2 (48 points on [0,4]x[0,4])
        plot(c(0, 4), c(0, 4), type = "n")
        xs <- xspline(c(1, 2, 3), c(1, 3, 2), shape = 1, draw = FALSE)
        stopifnot(identical(length(xs$x), 48L), identical(length(xs$y), 48L))
        stopifnot(abs(xs$x[2] - 1.000467) < 1e-5, abs(xs$x[47] - 2.999282) < 1e-5)

        # 8. locator() on non-interactive PDF returns NULL; identify() validates args
        stopifnot(is.null(locator(1)))
        err_id <- tryCatch(identify(1:4, 1:4, n = NA_integer_), error = conditionMessage)
        stopifnot(grepl("invalid number of points in identify", err_id, fixed = TRUE))

        # 9. filled.contour rejects non-increasing levels
        err_fc <- tryCatch(
            .External(graphics:::C_filledcontour, x, y, z, c(1, 3, 2), c("red", "blue")),
            error = conditionMessage
        )
        stopifnot(grepl("strictly increasing", err_fc, fixed = TRUE))

        # 10. C_BinCount rejects empty breaks
        err_bc <- tryCatch(
            .Call(graphics:::C_BinCount, 1:3, numeric(0), TRUE, TRUE),
            error = conditionMessage
        )
        stopifnot(grepl("negative length vectors are not allowed", err_bc, fixed = TRUE))

        # 11. options(warn = 2) propagates warning errors from par()
        old_w <- options(warn = 2)
        err_w <- tryCatch(par(foobar = 1), error = conditionMessage)
        options(old_w)
        stopifnot(grepl("foobar", err_w, fixed = TRUE))

        # 12. Corrupted GPar snapshots (invalid GUnit or zeroed numrows/numcols) are rejected cleanly
        bad_snap <- recordPlot()
        for (k in seq_along(bad_snap)) {
            if (is.raw(bad_snap[[k]]) && identical(attr(bad_snap[[k]], "pkgName"), "graphics")) {
                bad_snap[[k]][] <- as.raw(0xff)
            }
        }
        err_snap <- tryCatch(replayPlot(bad_snap), error = conditionMessage)
        stopifnot(grepl("Incompatible graphics state", err_snap, fixed = TRUE))

        zero_snap <- recordPlot()
        for (k in seq_along(zero_snap)) {
            if (is.raw(zero_snap[[k]]) && identical(attr(zero_snap[[k]], "pkgName"), "graphics")) {
                zero_snap[[k]][] <- as.raw(0x00)
            }
        }
        err_zsnap <- tryCatch(replayPlot(zero_snap), error = conditionMessage)
        stopifnot(grepl("Incompatible graphics state", err_zsnap, fixed = TRUE))

        # 12b. replayPlot() after recorded locator() and identify() with display list enabled
        dev.control(displaylist = "enable")
        plot(1:4, 1:4)
        invisible(locator(1))
        invisible(identify(1:4, 1:4, plot = TRUE))
        loc_snap <- recordPlot()
        replayPlot(loc_snap)

        # 12c. replayPlot() succeeds for mfrow > 200 (layout == 0)
        op_mf <- par(mar = c(0, 0, 0, 0), mfrow = c(201, 1))
        plot.new()
        mf_snap <- recordPlot()
        replayPlot(mf_snap)
        par(op_mf)

        # 13. gctorture(TRUE) safety across par, plot, recordPlot, replayPlot, persp, xspline
        gctorture(TRUE)
        op2 <- par(col = "red", lwd = 2)
        plot(1:4, 4:1)
        snap <- recordPlot()
        replayPlot(snap)
        invisible(persp(x, y, z))
        invisible(xspline(c(1, 2, 3), c(1, 3, 2), shape = 1, draw = FALSE))
        par(op2)
        gctorture(FALSE)

        dev.off()
        stopifnot(file.info(f)$size > 5000)

        # 14. plot.new() on too-small PDF raises "figure margins too large"
        f_small <- tempfile(fileext = ".pdf")
        pdf(f_small, width = 1, height = 1)
        err_mar <- tryCatch(plot.new(), error = conditionMessage)
        dev.off()
        stopifnot(grepl("figure margins too large", err_mar, fixed = TRUE))

        # 15. stem() negative & decimal parity
        stem(c(-12.3, -1.5, -0.2, 0.1, 1.2, 1.8, 2.5, 15.4))

        # 16. Repeated unload/reload of built-in graphics.so cleans up system registration
        f_rel <- tempfile(fileext = ".pdf")
        pdf(f_rel)
        gpath <- getLoadedDLLs()[["graphics"]][["path"]]
        for (iter in seq_len(30L)) {
            dyn.unload(gpath)
            dyn.load(gpath)
        }
        dev.off()
        cat("OK\n")
    "#;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.contains("-1 | 2"), "stdout:\n{out}");
    assert!(out.contains("-0 | 20"), "stdout:\n{out}");
    assert!(out.contains(" 0 | 0123"), "stdout:\n{out}");
    assert!(out.contains(" 1 | 5"), "stdout:\n{out}");
}

#[test]
fn grdevices_pure_rust_no_so_comprehensive_and_gctorture() {
    let expr = r##"
        # 1. Pure-Rust DLL registration metadata (no grDevices.so on disk in active R_HOME fixture)
        libs_dir <- file.path(R.home("library"), "grDevices", "libs")
        stopifnot(dir.exists(libs_dir), !("grDevices.so" %in% list.files(libs_dir)))
        dll <- getLoadedDLLs()[["grDevices"]]
        stopifnot(!is.null(dll), identical(dll[["name"]], "grDevices"))
        stopifnot(isFALSE(dll[["dynamicLookup"]]), isTRUE(dll[["forceSymbols"]]))
        rtns <- getDLLRegisteredRoutines(dll)
        stopifnot(length(rtns$.Call) == 20L, length(rtns$.External) == 32L)

        # 2. Color math, alpha, fixup, recycling, names, rgb2hsv, palette
        stopifnot(identical(rgb(255, 128, 0, 128, maxColorValue = 255, names = "o"), c(o = "#FF800080")))
        stopifnot(identical(rgb(50, 25, 0, maxColorValue = 100), "#804000"))
        stopifnot(identical(hsv(c(0, 1/3, 2/3), 1, 1, alpha = 0.5), c("#FF000080", "#00FF0080", "#0000FF80")))
        stopifnot(is.na(hcl(0, 200, 90, fixup = FALSE)))
        stopifnot(!is.na(hcl(0, 200, 90, fixup = TRUE)))
        stopifnot(identical(gray(c(0, 1), alpha = c(0.5, 1)), c("#00000080", "#FFFFFFFF")))
        c4 <- col2rgb(c(a = "#11223344", b = "transparent"), alpha = TRUE)
        stopifnot(identical(dim(c4), c(4L, 2L)), identical(colnames(c4), c("a", "b")))
        stopifnot(identical(as.integer(c4[, 1]), c(0x11L, 0x22L, 0x33L, 0x44L)))
        stopifnot(identical(as.integer(c4[, 2]), c(255L, 255L, 255L, 0L)))
        h <- rgb2hsv(matrix(c(255, 0, 0, 0, 255, 0), nrow = 3, dimnames = list(NULL, c("r", "g"))))
        stopifnot(identical(rownames(h), c("h", "s", "v")), identical(colnames(h), c("r", "g")))
        stopifnot(abs(h["h", "r"] - 0) < 1e-12, abs(h["h", "g"] - 1/3) < 1e-12)
        old_pal <- palette(c("red", "green", "blue"))
        stopifnot(identical(palette(), c("red", "green", "blue")))
        stopifnot(identical(as.integer(col2rgb(2L)), c(0L, 255L, 0L)))
        palette("default")
        stopifnot(identical(palette(), old_pal))

        # 3. chull edge cases: 1 point, 2 points, vertical line, duplicates
        stopifnot(identical(chull(1, 2), 1L))
        stopifnot(identical(chull(c(1, 2), c(1, 2)), c(1L, 2L)))
        stopifnot(identical(chull(c(0, 0, 0), c(1, 3, 2)), c(1L, 2L)))
        stopifnot(identical(chull(c(5, 5), c(5, 5)), 2L))

        # 4. PicTeX device (lines, polygons, circles, text escaping, debug)
        tex <- tempfile(fileext = ".tex")
        pictex(tex, width = 4, height = 3, debug = TRUE)
        plot(1:4, main = "a$b%c{d}e^f")
        dev.off()
        tex_lines <- readLines(tex)
        stopifnot(any(grepl("\\\\beginpicture", tex_lines)), any(grepl("\\\\endpicture", tex_lines)))
        stopifnot(any(grepl("\\\\\\$", tex_lines)), any(grepl("\\\\%", tex_lines)))

        # 5. PDF modes: pdf(NULL), compress=FALSE, colormodel="cmyk", capabilities, devAskNewPage
        pdf(NULL)
        stopifnot(length(dev.size()) == 2L, all(dev.size() > 0))
        caps <- dev.capabilities()
        stopifnot(
            is.list(caps),
            "semiTransparency" %in% names(caps),
            length(caps$patterns) == 3L,
            isTRUE(caps$clippingPaths),
            length(caps$masks) == 2L,
            length(caps$compositing) == 11L,
            isTRUE(caps$transformations),
            isTRUE(caps$paths),
            isTRUE(caps$glyphs)
        )
        old_ask <- devAskNewPage(TRUE)
        stopifnot(isFALSE(old_ask), isTRUE(devAskNewPage(FALSE)))
        stopifnot(identical(dev.hold(1L), 0L), identical(dev.flush(1L), 0L))
        dev.off()

        # S2: onefile=FALSE must fail immediately on nonexistent parent directory
        e_pdf <- tryCatch({ pdf("/nonexistent_robigo_dir/out%03d.pdf", onefile = FALSE); NULL }, error = conditionMessage)
        stopifnot(is.character(e_pdf), grepl("cannot open file", e_pdf, fixed = TRUE))
        e_ps <- tryCatch({ postscript("/nonexistent_robigo_dir/out%03d.ps", onefile = FALSE); NULL }, error = conditionMessage)
        stopifnot(is.character(e_ps), grepl("cannot open file", e_ps, fixed = TRUE))

        # S3: pipe destination (|cat > file) and print.it=TRUE with named file + command
        pipe_pdf <- tempfile(fileext = ".pdf")
        w_pipe <- NULL
        withCallingHandlers({
            pdf(paste0("|cat > '", pipe_pdf, "'"), onefile = FALSE, compress = FALSE, encoding = "ISOLatin1")
            plot(1:4)
            plot(4:1)
            dev.off()
        }, warning = function(w) { w_pipe <<- conditionMessage(w); invokeRestart("muffleWarning") })
        stopifnot(grepl("implies 'onefile = TRUE'", w_pipe, fixed = TRUE))
        pipe_pdf_txt <- paste(readLines(pipe_pdf, warn = FALSE), collapse = "\n")
        stopifnot(grepl("/Count 2", pipe_pdf_txt, fixed = TRUE, useBytes = TRUE))

        pipe_ps <- tempfile(fileext = ".ps")
        postscript(paste0("|cat > '", pipe_ps, "'"), encoding = "ISOLatin1")
        plot(1:4)
        dev.off()
        stopifnot(file.info(pipe_ps)$size > 500)

        e_ps_empty <- tryCatch({ postscript(tempfile(), print.it = TRUE, command = ""); NULL }, error = conditionMessage)
        stopifnot(grepl("empty 'print' command", e_ps_empty, fixed = TRUE))

        ps_print_file <- tempfile(fileext = ".ps")
        ps_print_log <- tempfile(fileext = ".log")
        postscript(ps_print_file, print.it = TRUE, command = paste0("printf '%s' > '", ps_print_log, "'"), encoding = "ISOLatin1")
        plot(1:3)
        dev.off()
        stopifnot(file.exists(ps_print_file), file.info(ps_print_file)$size > 500)
        stopifnot(identical(readLines(ps_print_log, warn = FALSE), ps_print_file))

        # S1: PDF gradient extend="none" emits /Extend [false false], pad emits [true true], and repeat warns + emits [false false]
        f_grad <- tempfile(fileext = ".pdf")
        pdf(f_grad, compress = FALSE, encoding = "ISOLatin1")
        plot.new()
        pat_none <- list(1L, 0, 0, 100, 100, c(0, 1), c("red", "blue"), 4L)
        ref_none <- .External(grDevices:::C_setPattern, pat_none)
        stopifnot(identical(ref_none, 0L))
        pat_pad <- list(1L, 0, 0, 100, 100, c(0, 1), c("red", "blue"), 1L)
        .External(grDevices:::C_setPattern, pat_pad)
        w_rep <- NULL
        withCallingHandlers({
            pat_rep <- list(1L, 0, 0, 100, 100, c(0, 1), c("red", "blue"), 2L)
            .External(grDevices:::C_setPattern, pat_rep)
        }, warning = function(w) { w_rep <<- conditionMessage(w); invokeRestart("muffleWarning") })
        stopifnot(grepl("Repeat or reflect pattern not supported on PDF device", w_rep, fixed = TRUE))
        dev.off()
        grad_txt <- paste(readLines(f_grad, warn = FALSE), collapse = "\n")
        stopifnot(grepl("/Extend [false false]", grad_txt, fixed = TRUE, useBytes = TRUE))
        stopifnot(grepl("/Extend [true true]", grad_txt, fixed = TRUE, useBytes = TRUE))

        # S4: missing encoding warns and raises device-specific error for both pdf() and postscript()
        w_enc <- NULL
        e_enc <- withCallingHandlers(
            tryCatch({ pdf(NULL, encoding = "missing-encoding"); NULL }, error = conditionMessage),
            warning = function(w) { w_enc <<- conditionMessage(w); invokeRestart("muffleWarning") }
        )
        stopifnot(grepl("failed to load encoding file", w_enc, fixed = TRUE))
        stopifnot(grepl("failed to load default encoding", e_enc, fixed = TRUE))
        w_ps_enc <- NULL
        e_ps_enc <- withCallingHandlers(
            tryCatch({ postscript(tempfile(), encoding = "missing-encoding"); NULL }, error = conditionMessage),
            warning = function(w) { w_ps_enc <<- conditionMessage(w); invokeRestart("muffleWarning") }
        )
        stopifnot(grepl("failed to load encoding file", w_ps_enc, fixed = TRUE))
        stopifnot(grepl("failed to load encoding file in postscript()", e_ps_enc, fixed = TRUE))

        # S5: paper="default" honors options(papersize = "") -> A4 even if R_PAPERSIZE=letter
        old_ps_opt <- options(papersize = "")
        Sys.setenv(R_PAPERSIZE = "letter")
        f_a4 <- tempfile(fileext = ".pdf")
        pdf(f_a4, paper = "default", compress = FALSE, encoding = "ISOLatin1")
        plot(1:3)
        dev.off()
        options(old_ps_opt)
        a4_txt <- paste(readLines(f_a4, warn = FALSE), collapse = "\n")
        stopifnot(grepl("/MediaBox [0 0 595 841]", a4_txt, fixed = TRUE, useBytes = TRUE))

        f_raw <- tempfile(fileext = ".pdf")
        pdf(f_raw, compress = FALSE, colormodel = "cmyk", encoding = "ISOLatin1")
        plot(1:5, col = rgb(1, 0, 0, 0.5))
        dev.off()
        raw_txt <- paste(readLines(f_raw, warn = FALSE), collapse = "\n")
        stopifnot(grepl("%PDF-", raw_txt, fixed = TRUE, useBytes = TRUE), grepl("%%EOF", raw_txt, fixed = TRUE, useBytes = TRUE))

        # 6. PostScript colormodel="gray" & horizontal=FALSE
        ps_g <- tempfile(fileext = ".ps")
        postscript(ps_g, horizontal = FALSE, colormodel = "gray", encoding = "ISOLatin1")
        plot(1:5)
        dev.off()
        ps_txt <- paste(readLines(ps_g, warn = FALSE), collapse = "\n")
        stopifnot(grepl("%!PS-Adobe-3.0", ps_txt, fixed = TRUE), grepl("%%EOF", ps_txt, fixed = TRUE))

        # 7. Soft version & Cairo/Quartz headless stubs
        sv <- grSoftVersion()
        stopifnot(is.character(sv), "cairo" %in% names(sv))

        # 8. gctorture(TRUE) stress test
        gctorture(TRUE)
        stopifnot(identical(rgb(1, 0, 0), "#FF0000"))
        stopifnot(identical(hsv(0, 1, 1), "#FF0000"))
        stopifnot(identical(hcl(0, 35, 85), "#FFC5D0"))
        stopifnot(identical(as.integer(col2rgb("blue")), c(0L, 0L, 255L)))
        stopifnot(identical(chull(c(0, 1, 1, 0), c(0, 0, 1, 1)), c(2L, 1L, 4L, 3L)))
        palette(c("black", "white"))
        palette("default")
        gctorture(FALSE)

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}
