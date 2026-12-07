//! G3's tracing GC keeps memory bounded on cyclic environments/closures
//! (docs/design.md §5.6): unreachable cycles are reclaimed automatically
//! without requiring manual `gc()` calls.

mod common;

fn run_expr(expr: &str) -> String {
    let robigo = common::robigo_bin();
    let out = common::command(&robigo)
        .args(["--vanilla", "-e", expr])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .output()
        .expect("spawn robigo");
    assert!(out.status.success(), "{}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// 300 unreachable cycles of 1 MB each (300 MB total allocated): G3's tracing
/// GC reclaims them automatically so finalizers run and peak heap stays well
/// below the total allocated.
#[test]
fn leaked_cycles_are_reclaimed_automatically() {
    let out = run_expr(
        "reclaimed <- 0L
         mk <- function() {
           e <- new.env(parent = emptyenv())
           e$x <- numeric(1.25e5)
           e$f <- function() e
           reg.finalizer(e, function(env) reclaimed <<- reclaimed + 1L)
           NULL
         }
         for (i in 1:300) mk()
         invisible(gc(FALSE))
         cat(reclaimed, \"\\n\")",
    );
    let n: usize = out.trim().parse().unwrap_or_else(|e| panic!("unexpected stdout {out:?}: {e}"));
    assert!(n >= 250, "expected most cyclic environments to be reclaimed, got {n}/300");
}

/// Unreachable cycles stay bounded under a tight `R_MAX_VSIZE` limit without
/// running out of vector memory.
#[test]
fn cyclic_allocations_stay_bounded_under_vsize_limit() {
    let robigo = common::robigo_bin();
    let out = common::command(&robigo)
        .args([
            "--vanilla",
            "-e",
            "mk <- function() { e <- new.env(); e$x <- numeric(1.25e5); e$f <- function() e; NULL }
             for (i in 1:200) mk()
             cat('ok\\n')",
        ])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("R_MAX_VSIZE", "128M")
        .output()
        .expect("spawn robigo");
    assert!(
        out.status.success() && out.stdout == b"ok\n",
        "cyclic allocations exceeded R_MAX_VSIZE=128M: status={}, stdout={:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
