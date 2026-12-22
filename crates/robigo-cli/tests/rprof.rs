//! End-to-end `Rprof()` and `Rprofmem()` conformance tests (`#138`),
//! validated directly against base R's `utils::summaryRprof()`.

mod common;

use std::process::Stdio;

fn run_r(script: &str) -> std::process::Output {
    let robigo = common::robigo_bin();
    common::command(&robigo)
        .args(["--vanilla", "-e", script])
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run robigo")
}

#[test]
fn capabilities_report_rprof_and_profmem_true() {
    let out = run_r("stopifnot(isTRUE(capabilities('Rprof')), isTRUE(capabilities('profmem'))); cat('CAPS_OK\\n')");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("CAPS_OK"), "stdout:\n{stdout}");
}

#[test]
fn rprof_and_summary_rprof_with_memory_gc_and_elapsed() {
    let script = r#"
run_test <- function() {
    tf <- tempfile("rprof_mem_", fileext = ".out")
    on.exit(unlink(tf), add = TRUE)
    busy_work <- function(n) {
        s <- 0
        for (i in seq_len(n)) {
            v <- rnorm(64)
            s <- s + sum(v)
        }
        s
    }
    Rprof(tf, interval = 0.01, memory.profiling = TRUE, gc.profiling = TRUE, event = "elapsed")
    if (file.exists("/proc/self/status")) {
        st <- readLines("/proc/self/status")
        tl <- st[startsWith(st, "Threads:")]
        stopifnot(length(tl) == 1L, trimws(sub("Threads:", "", tl, fixed = TRUE)) == "1")
    }
    t0 <- proc.time()[["elapsed"]]
    while (proc.time()[["elapsed"]] - t0 < 0.15) {
        invisible(busy_work(1500))
    }
    gc(verbose = FALSE)
    Rprof(NULL)

    lines <- readLines(tf)
    stopifnot(length(lines) >= 2L)
    stopifnot(grepl("memory profiling: GC profiling: sample.interval=10000", lines[1], fixed = TRUE))

    op <- options(warn = 2)
    on.exit(options(op), add = TRUE)
    s_none <- summaryRprof(tf, memory = "none")
    stopifnot(s_none$sampling.time > 0, nrow(s_none$by.total) >= 1L)
    s_both <- summaryRprof(tf, memory = "both")
    stopifnot(nrow(s_both$by.total) >= 1L)
    for (cs in 1:5) {
        s_ts <- summaryRprof(tf, memory = "tseries", chunksize = cs)
        stopifnot(is.data.frame(s_ts))
    }
    s_st <- summaryRprof(tf, memory = "stats")
    stopifnot(is.list(s_st))
    cat("SUMMARY_RPROF_OK\n")
}
run_test()
"#;
    let out = run_r(script);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("SUMMARY_RPROF_OK"), "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn rprof_line_profiling_and_rprofmem() {
    let script = r#"
run_test <- function() {
    src <- tempfile("rprof_src_", fileext = ".R")
    tf <- tempfile("rprof_line_", fileext = ".out")
    mf <- tempfile("rprofmem_", fileext = ".out")
    on.exit(unlink(c(src, tf, mf)), add = TRUE)

    writeLines(c(
        "line_work <- function(n) {",
        "  acc <- 0",
        "  for (i in seq_len(n)) acc <- acc + sum(seq_len(64))",
        "  acc",
        "}"
    ), src)
    source(src, keep.source = TRUE)

    Rprof(tf, interval = 0.01, line.profiling = TRUE, event = "elapsed")
    t0 <- proc.time()[["elapsed"]]
    while (proc.time()[["elapsed"]] - t0 < 0.25) {
        invisible(line_work(1500))
    }
    Rprof(NULL)
    s_lines <- summaryRprof(tf, lines = "both")
    stopifnot(s_lines$sampling.time > 0)
    stopifnot(any(grepl("rprof_src_", rownames(s_lines$by.total), fixed = TRUE)))

    alloc_fn <- function() numeric(1000)
    Rprofmem(mf, threshold = 2000)
    invisible(alloc_fn())
    Rprofmem(NULL)
    mlines <- readLines(mf)
    stopifnot(length(mlines) >= 1L)
    stopifnot(any(grepl("\"alloc_fn\"", mlines, fixed = TRUE)))
    cat("LINE_AND_MEM_OK\n")
}
run_test()
"#;
    let out = run_r(script);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("LINE_AND_MEM_OK"), "stdout:\n{stdout}\nstderr:\n{stderr}");
}

// `event = "cpu"` is rejected on Windows ("event type 'cpu' not supported on
// this platform"), matching GNU R, so run the CPU-timer test on Unix only.
#[cfg(unix)]
#[test]
fn rprof_captures_native_jit_leaf_closure_frames() {
    let script = r#"
run_test <- function() {
    tf <- tempfile("rprof_jit_", fileext = ".out")
    on.exit(unlink(tf), add = TRUE)
    fib_jit <- function(n) {
        if (n <= 1L) n else fib_jit(n - 1L) + fib_jit(n - 2L)
    }
    # Warm up so Tier 1 native JIT compiles fib_jit.
    stopifnot(identical(fib_jit(12L), 144L))

    Rprof(tf, interval = 0.01, event = "cpu")
    t0 <- proc.time()[["elapsed"]]
    ans <- 0L
    while (proc.time()[["elapsed"]] - t0 < 0.25) {
        ans <- fib_jit(28L)
    }
    Rprof(NULL)
    stopifnot(identical(ans, 317811L))
    s <- summaryRprof(tf)
    stopifnot('"fib_jit"' %in% rownames(s$by.total))
    cat("JIT_PROF_OK\n")
}
run_test()
"#;
    let out = run_r(script);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("JIT_PROF_OK"), "stdout:\n{stdout}\nstderr:\n{stderr}");
}
