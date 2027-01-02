#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

fn run_rt_env(expr: &str, extra_env: &[(&str, &str)]) -> (String, String, Option<i32>) {
    db_tree::run_rt_env("robigo-grid-test", expr, extra_env)
}

fn run_rt(expr: &str) -> (String, String, Option<i32>) {
    run_rt_env(expr, &[])
}

#[test]
fn grid_dll_registration_and_no_so_on_disk() {
    let expr = r##"
        # grid.so is NOT compiled on disk; pure-Rust built-in handles it
        so_path <- file.path(R.home(), "library", "grid", "libs", "grid.so")
        stopifnot(identical(file.exists(so_path), TRUE))
        # Bogus paths ending in /grid.so must NOT be claimed
        for (bogus in c(
            "/does-not-exist/library/grid/libs/grid.so",
            file.path(R.home(), "library/grid/libs/../grid.so")
        )) {
            stopifnot(identical(file.exists(bogus), FALSE))
            err_bogus <- tryCatch(dyn.load(bogus), error = conditionMessage)
            stopifnot(grepl("unable to load shared object", err_bogus))
        }

        library(grid)
        dlls <- getLoadedDLLs()
        stopifnot("grid" %in% names(dlls))
        gdll <- dlls[["grid"]]
        stopifnot(identical(gdll[["name"]], "grid"))
        stopifnot(identical(gdll[["dynamicLookup"]], FALSE))
        stopifnot(identical(gdll[["forceSymbols"]], TRUE))

        regs <- getDLLRegisteredRoutines(gdll)
        stopifnot(length(regs$.C) == 0L)
        stopifnot(length(regs$.Call) == 77L)
        stopifnot(length(regs$.Fortran) == 0L)
        stopifnot(length(regs$.External) == 0L)

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");

    // Rust-side filesystem assertion: no physical grid.so exists in the rt-home-db tree
    let (rhome_out, rhome_err, rhome_st) = run_rt("cat(R.home())");
    assert_eq!(rhome_st, Some(0), "stderr:\n{rhome_err}");
    let so_path = std::path::Path::new(rhome_out.trim()).join("library/grid/libs/grid.so");
    assert!(!so_path.exists(), "physical grid.so must not exist at {}", so_path.display());
}

#[test]
fn grid_units_and_conversions() {
    let expr = r##"
        library(grid)
        pdf(file = tempfile(fileext = ".pdf"), width = 10, height = 5)
        on.exit(dev.off())

        # Unit construction & arithmetic
        u1 <- unit(1:3, "cm")
        u2 <- unit(c(1, 2, 3), "inches")
        u_sum <- u1 + u2
        u_diff <- u2 - u1
        u_scaled <- 2 * u1
        u_min <- min(u1, u2)
        u_max <- max(u1, u2)
        stopifnot(length(u_sum) == 3L, length(u_diff) == 3L, length(u_scaled) == 3L)

        # Conversions in root viewport (10 x 5 inches)
        stopifnot(abs(as.numeric(convertX(unit(0.5, "npc"), "inches")) - 5.0) < 1e-6)
        stopifnot(abs(as.numeric(convertY(unit(0.5, "npc"), "inches")) - 2.5) < 1e-6)
        stopifnot(abs(as.numeric(convertWidth(unit(2.54, "cm"), "inches")) - 1.0) < 1e-6)
        stopifnot(abs(as.numeric(convertHeight(unit(72, "bigpts"), "inches")) - 1.0) < 1e-6)
        stopifnot(abs(as.numeric(convertUnit(u_sum[1], "cm")) - (1.0 + 2.54)) < 1e-6)
        stopifnot(abs(as.numeric(convertUnit(u_min[1], "cm")) - 1.0) < 1e-6)
        stopifnot(abs(as.numeric(convertUnit(u_max[1], "cm")) - 3 * 2.54) < 1e-6)

        # absolute.size replaces relative units with null
        a <- absolute.size(unit(c(1, 2), c("npc", "cm")))
        stopifnot(length(a) == 2L)

        # stringWidth / stringHeight / stringAscent / stringDescent
        sw <- convertWidth(stringWidth("hello"), "inches", valueOnly = TRUE)
        sh <- convertHeight(stringHeight("hello"), "inches", valueOnly = TRUE)
        stopifnot(is.finite(sw), sw > 0, is.finite(sh), sh > 0)

        # postDrawDetails error must propagate through grobWidth measurement
        g_err <- grob(cl = "boomGrob")
        widthDetails.boomGrob <- function(x) unit(2, "inches")
        postDrawDetails.boomGrob <- function(x) stop("boom_postDraw")
        msg <- tryCatch(convertWidth(grobWidth(g_err), "inches"), error = conditionMessage)
        stopifnot(grepl("boom_postDraw", msg))

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn grid_viewports_layouts_gpar_and_drawing() {
    let expr = r##"
        # Open PDF device BEFORE loading grid (exercises GE_INIT_STATE on already-open device)
        tf <- tempfile(fileext = ".pdf")
        pdf(file = tf, width = 8, height = 6)
        library(grid)

        grid.newpage()
        lay <- grid.layout(2, 2, widths = unit(c(2, 1), c("inches", "null")),
                           heights = unit(c(1, 2), c("null", "null")), respect = TRUE)
        pushViewport(viewport(name = "outer", layout = lay, gp = gpar(col = "navy", fontsize = 12)))
        pushViewport(viewport(layout.pos.row = 1, layout.pos.col = 1, name = "tl",
                              xscale = c(0, 100), yscale = c(0, 50), clip = "on"))
        stopifnot(identical(current.viewport()$name, "tl"))
        stopifnot(abs(convertX(unit(50, "native"), "npc", valueOnly = TRUE) - 0.5) < 1e-6)
        stopifnot(abs(convertY(unit(25, "native"), "npc", valueOnly = TRUE) - 0.5) < 1e-6)

        # Drawing primitives
        grid.rect(gp = gpar(fill = "lightblue", lwd = 2))
        grid.circle(x = 0.5, y = 0.5, r = 0.3, gp = gpar(fill = "gold"))
        grid.lines(x = c(0.1, 0.5, 0.9), y = c(0.1, 0.8, 0.2), arrow = arrow())
        grid.segments(0.1, 0.9, 0.9, 0.1, arrow = arrow(ends = "both", type = "closed"))
        grid.polygon(x = c(0.2, 0.8, 0.5), y = c(0.2, 0.2, 0.7), gp = gpar(fill = "pink"))
        xs <- xsplineGrob(x = c(0.1, 0.4, 0.6, 0.9), y = c(0.2, 0.8, 0.3, 0.7), shape = c(0, 1, -1, 0))
        grid.draw(xs)
        grid.points(x = unit(c(20, 50, 80), "native"), y = unit(c(10, 25, 40), "native"), pch = c(1, 16, 21))
        grid.text("Hello grid", x = 0.5, y = 0.5, rot = 15, check.overlap = TRUE)
        grid.move.to(0.1, 0.1)
        grid.line.to(0.9, 0.9)
        grid.clip(x = 0.5, y = 0.5, width = 0.8, height = 0.8)

        # Navigation: upViewport / downViewport / seekViewport / popViewport
        upViewport(1)
        stopifnot(identical(current.viewport()$name, "outer"))
        d <- downViewport("tl")
        stopifnot(d == 1L, identical(current.viewport()$name, "tl"))
        popViewport(2)
        stopifnot(identical(current.viewport()$name, "ROOT"))

        # Adaptive X-spline points & validation on 8x6 ROOT viewport (matches GNU R 4.6.2)
        pts <- xsplinePoints(xs)
        stopifnot(length(pts$x) == 93L, length(pts$y) == 93L)
        px_in <- as.numeric(pts$x)
        py_in <- as.numeric(pts$y)
        stopifnot(abs(px_in[1] - 0.8) < 1e-6, abs(px_in[2] - 0.8006029) < 1e-5, abs(px_in[93] - 7.2) < 1e-6)
        stopifnot(abs(py_in[1] - 1.2) < 1e-6, abs(py_in[93] - 4.2) < 1e-6)
        bad_xs <- tryCatch(xsplinePoints(xsplineGrob(x = c(0.1, 0.9), y = c(0.2, 0.8), open = FALSE)), error = conditionMessage)
        stopifnot(grepl("at least three control points", bad_xs))

        # Grobs, gTree, grobWidth/Height/X/Y, grid.pretty
        r <- rectGrob(x = 0.5, y = 0.5, width = unit(2, "inches"), height = unit(1, "inches"), name = "box")
        gt <- gTree(children = gList(r, circleGrob(r = unit(0.5, "inches"))))
        grid.draw(gt)
        gw <- convertWidth(grobWidth(r), "inches", valueOnly = TRUE)
        gh <- convertHeight(grobHeight(r), "inches", valueOnly = TRUE)
        stopifnot(abs(gw - 2.0) < 1e-6, abs(gh - 1.0) < 1e-6)
        gx <- convertX(grobX(r, 0), "inches", valueOnly = TRUE)
        stopifnot(is.finite(gx))
        pr <- grid.pretty(c(0, 100))
        stopifnot(length(pr) >= 3L, pr[1] >= 0, pr[length(pr)] <= 100)

        # Path, raster, clip path, mask, stroke/fill
        grid.path(c(0.1, 0.9, 0.9, 0.1, 0.3, 0.7, 0.7, 0.3),
                  c(0.1, 0.1, 0.9, 0.9, 0.3, 0.3, 0.7, 0.7),
                  id = rep(1:2, each = 4), rule = "evenodd")
        grid.raster(matrix(c("red", "green", "blue", "yellow"), 2, 2))
        grid.stroke(circleGrob(r = 0.2))
        grid.fill(circleGrob(r = 0.2))
        grid.fillStroke(circleGrob(r = 0.2))
        pushViewport(viewport(clip = circleGrob(r = 0.4)))
        grid.rect(gp = gpar(fill = "grey90"))
        popViewport()
        pushViewport(viewport(mask = as.mask(circleGrob(r = 0.4))))
        grid.rect(gp = gpar(fill = "grey80"))
        popViewport()

        dev.off()
        stopifnot(file.exists(tf), file.size(tf) > 0)
        unlink(tf)

        # Verify recordPlot + replayPlot triggers a new page via GE_RESTORE_STATE
        tf2 <- tempfile(fileext = ".pdf")
        pdf(file = tf2, width = 6, height = 6)
        dev.control("enable")
        grid.newpage()
        grid.rect(gp = gpar(fill = "blue"))
        rp <- recordPlot()
        grid.newpage()
        grid.circle(gp = gpar(fill = "yellow"))
        replayPlot(rp)
        dev.off()
        pdf_lines <- readLines(tf2, warn = FALSE)
        stopifnot(any(grepl("/Count 3", pdf_lines, fixed = TRUE, useBytes = TRUE)))
        unlink(tf2)
        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn grid_survives_moving_gc_and_gctorture() {
    let expr = r##"
        library(grid)
        pdf(file = tempfile(fileext = ".pdf"), width = 6, height = 4)
        on.exit(dev.off())
        gctorture2(16L)
        grid.newpage()
        pushViewport(viewport(name = "vp1", width = 0.8, height = 0.8,
                              layout = grid.layout(2, 2, respect = TRUE)))
        pushViewport(viewport(layout.pos.row = 1, layout.pos.col = 2, name = "vp2"))
        grid.rect(gp = gpar(col = "red", fill = "yellow"))
        grid.circle(x = unit(0.5, "npc") + unit(2, "mm"), y = 0.5, r = unit(1, "cm"))
        grid.text("gc stress", x = 0.5, y = 0.5)
        w <- convertWidth(unit(1, "npc") + unit(1, "inches"), "cm", valueOnly = TRUE)
        stopifnot(is.finite(w), w > 0)
        popViewport(2)
        gctorture2(0L)
        cat("OK\n")
    "##;
    let (out, err, status) = run_rt_env(expr, &[("ROBIGO_GC_MOVE", "young:16")]);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn grid_gesetclip_clamping_and_multiline_strheight_ps_parity() {
    let expr = r##"
        library(grid)
        tf <- tempfile(fileext = ".pdf")
        pdf(file = tf, width = 10, height = 8, pointsize = 12, compress = FALSE)
        d <- dev.cur()
        on.exit({
            if (dev.cur() == d) dev.off()
            unlink(tf)
        })

        # 1. Multi-line stringHeight scales line spacing by gc->ps / dev->startps
        h1_12 <- convertHeight(stringHeight("a"), "inches", valueOnly = TRUE)
        h3_12 <- convertHeight(stringHeight("a\nb\nc"), "inches", valueOnly = TRUE)
        pushViewport(viewport(gp = gpar(fontsize = 8.8)))
        h1_88 <- convertHeight(stringHeight("a"), "inches", valueOnly = TRUE)
        h3_88 <- convertHeight(stringHeight("a\nb\nc"), "inches", valueOnly = TRUE)
        popViewport()
        ratio <- (h3_88 - h1_88) / (h3_12 - h1_12)
        stopifnot(is.finite(ratio), abs(ratio - (8.8 / 12.0)) < 1e-12)

        # 2. GESetClip clamps clip="off" expanded (-0.5..1.5 NDC) rect to device bounds (0..720 x 0..576)
        grid.newpage()
        pushViewport(viewport(clip = "off"))
        grid.rect()
        grid.text("hello\nworld", x = 0.5, y = 0.5, gp = gpar(fontsize = 8.8))
        popViewport()
        dev.off()

        pdf_txt <- paste(readLines(tf, warn = FALSE), collapse = "\n")
        stopifnot(grepl("q 0.00 0.00 720.00 576.00 re W n", pdf_txt, fixed = TRUE, useBytes = TRUE))
        stopifnot(!grepl("-360.00", pdf_txt, fixed = TRUE, useBytes = TRUE))
        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}
