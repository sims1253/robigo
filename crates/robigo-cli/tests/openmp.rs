//! End-to-end OpenMP package test (#1306): builds and installs a real R
//! source package via `robigo CMD INSTALL` using `$(SHLIB_OPENMP_CFLAGS)` from
//! `etc/Makeconf`, verifying that:
//! - OpenMP `#pragma omp parallel for` worker threads safely read C API
//!   constants (`NA_STRING`, `R_BlankString`, `R_NilValue`) and read-only
//!   accessors (`STRING_PTR_RO`, `CHAR`, `LENGTH`, `XLENGTH`, `DATAPTR_RO`,
//!   `INTEGER`, `REAL`, `LOGICAL`, `IS_ASCII`, `IS_UTF8`, `getCharCE`,
//!   `charIsASCII`);
//! - When `SHLIB_OPENMP_CFLAGS` is absent/empty (non-OpenMP platforms or
//!   compilers), the same package still builds cleanly and returns identical
//!   results.

#![cfg(all(unix, not(miri)))]

mod common;

use std::path::Path;
use std::process::Command;

const DESCRIPTION: &str = "\
Package: robigoOmpTest
Title: OpenMP C API Test Package
Version: 0.1.0
Description: Verifies OpenMP parallel reads of C API constants and accessors.
License: MIT
";

const NAMESPACE: &str = "\
useDynLib(robigoOmpTest, .registration = TRUE)
export(omp_scan)
";

const R_SOURCE: &str = "\
omp_scan <- function(strs, ints, reals, lgls) {
  .Call(C_omp_scan, strs, ints, reals, lgls)
}
";

const MAKEVARS: &str = "\
PKG_CFLAGS = $(SHLIB_OPENMP_CFLAGS)
PKG_LIBS = $(SHLIB_OPENMP_CFLAGS)
";

const C_SOURCE: &str = r#"
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Rdynload.h>
#include <string.h>
#ifdef _OPENMP
#include <omp.h>
#endif

int IS_ASCII(SEXP x);
int IS_UTF8(SEXP x);

static SEXP C_omp_scan(SEXP strs, SEXP ints, SEXP reals, SEXP lgls)
{
    R_xlen_t ns = XLENGTH(strs);
    R_xlen_t ni = XLENGTH(ints);
    R_xlen_t nr = XLENGTH(reals);
    R_xlen_t nl = XLENGTH(lgls);

    int na_count = 0;
    int blank_count = 0;
    int ascii_count = 0;
    int utf8_count = 0;
    int ce_utf8 = 0;
    int bytes_total = 0;
    long long int_sum = 0;
    double real_sum = 0.0;
    int lgl_true = 0;
    int ok = 1;
    int omp_on = 0;
    int saw_worker = 0;

#ifdef _OPENMP
    omp_on = 1;
    #pragma omp parallel num_threads(4) reduction(+:na_count,blank_count,ascii_count,utf8_count,ce_utf8,bytes_total,int_sum,real_sum,lgl_true) reduction(&:ok) reduction(|:saw_worker)
    {
        if (omp_get_thread_num() > 0)
            saw_worker = 1;
        if (R_NilValue == NULL || NA_STRING == NULL || R_BlankString == NULL)
            ok = 0;
        const SEXP *sp = STRING_PTR_RO(strs);
        const int *ip = INTEGER(ints);
        const double *rp = REAL(reals);
        const int *lp = LOGICAL(lgls);
        if (DATAPTR_RO(ints) != (const void *) ip)
            ok = 0;

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < ns; i++) {
            SEXP s = sp[i];
            if (s == NA_STRING) {
                na_count += 1;
            } else {
                if (s == R_BlankString) blank_count += 1;
                if (IS_ASCII(s)) ascii_count += 1;
                if (IS_UTF8(s)) utf8_count += 1;
                if (getCharCE(s) == CE_UTF8) ce_utf8 += 1;
                if (IS_ASCII(s) != charIsASCII(s)) ok = 0;
                const char *c = CHAR(s);
                int len = LENGTH(s);
                if ((int) strlen(c) != len) ok = 0;
                bytes_total += len;
            }
        }

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < ni; i++)
            int_sum += ip[i];

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < nr; i++)
            real_sum += rp[i];

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < nl; i++)
            lgl_true += (lp[i] == 1);
    }
#else
    const SEXP *sp = STRING_PTR_RO(strs);
    const int *ip = INTEGER(ints);
    const double *rp = REAL(reals);
    const int *lp = LOGICAL(lgls);
    for (R_xlen_t i = 0; i < ns; i++) {
        SEXP s = sp[i];
        if (s == NA_STRING) {
            na_count += 1;
        } else {
            if (s == R_BlankString) blank_count += 1;
            if (IS_ASCII(s)) ascii_count += 1;
            if (IS_UTF8(s)) utf8_count += 1;
            if (getCharCE(s) == CE_UTF8) ce_utf8 += 1;
            bytes_total += LENGTH(s);
        }
    }
    for (R_xlen_t i = 0; i < ni; i++) int_sum += ip[i];
    for (R_xlen_t i = 0; i < nr; i++) real_sum += rp[i];
    for (R_xlen_t i = 0; i < nl; i++) lgl_true += (lp[i] == 1);
#endif

    SEXP ans = PROTECT(Rf_allocVector(INTSXP, 12));
    int *out = INTEGER(ans);
    out[0] = omp_on;
    out[1] = saw_worker;
    out[2] = ok;
    out[3] = na_count;
    out[4] = blank_count;
    out[5] = ascii_count;
    out[6] = utf8_count;
    out[7] = ce_utf8;
    out[8] = bytes_total;
    out[9] = (int) int_sum;
    out[10] = (int) real_sum;
    out[11] = lgl_true;
    UNPROTECT(1);
    return ans;
}

static const R_CallMethodDef CallEntries[] = {
    {"C_omp_scan", (DL_FUNC) &C_omp_scan, 4},
    {NULL, NULL, 0}
};

void R_init_robigoOmpTest(DllInfo *dll)
{
    R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
    R_useDynamicSymbols(dll, FALSE);
}
"#;

fn write_pkg(dir: &Path) {
    for sub in ["R", "src"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::write(dir.join("DESCRIPTION"), DESCRIPTION).unwrap();
    std::fs::write(dir.join("NAMESPACE"), NAMESPACE).unwrap();
    std::fs::write(dir.join("R/openmp.R"), R_SOURCE).unwrap();
    std::fs::write(dir.join("src/Makevars"), MAKEVARS).unwrap();
    std::fs::write(dir.join("src/openmp_capi.c"), C_SOURCE).unwrap();
}

fn run_ok(cmd: &mut Command, what: &str) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{what} failed ({}):\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

#[test]
fn cmd_install_openmp_package_and_serial_fallback() {
    let bin = common::robigo_bin();
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("openmp-pkg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();

    // Check what R_HOME's robigo-probe reports for SHLIB_OPENMP_CFLAGS (what
    // etc/Makeconf expands for `$(SHLIB_OPENMP_CFLAGS)`).
    let home = common::ensure_db_tree(&bin).join(".robigo/rt-home-db");
    let probe = home.join("bin/robigo-probe");
    let probed =
        run_ok(Command::new("/bin/sh").arg(&probe).arg("SHLIB_OPENMP_CFLAGS"), "robigo-probe SHLIB_OPENMP_CFLAGS");
    let has_openmp = !probed.trim().is_empty();

    let eval_script = r#"
        library(robigoOmpTest)
        u <- "caf\u00e9"; Encoding(u) <- "UTF-8"
        strs <- rep(c("hello", "", NA_character_, u), 64L)
        ints <- 1:64 + 0L
        reals <- as.double(1:32)
        lgls <- rep(c(TRUE, FALSE, NA), 16L)
        res <- omp_scan(strs, ints, reals, lgls)
        cat(paste(res, collapse = ","), "\n", sep = "")
    "#;

    // 1. Default build (uses probed SHLIB_OPENMP_CFLAGS from etc/Makeconf).
    let pkg_omp = work.join("pkg-omp");
    let lib_omp = work.join("lib-omp");
    std::fs::create_dir_all(&lib_omp).unwrap();
    write_pkg(&pkg_omp);
    run_ok(
        common::command(&bin).args(["CMD", "INSTALL", "-l"]).arg(&lib_omp).arg(&pkg_omp),
        "robigo CMD INSTALL robigoOmpTest (default OpenMP)",
    );
    let out_omp = run_ok(
        common::command(&bin).env("R_LIBS", &lib_omp).args(["--vanilla", "--quiet", "-e", eval_script]),
        "run robigoOmpTest (default OpenMP)",
    );
    let vals_omp: Vec<i32> = out_omp
        .lines()
        .last()
        .expect("missing output line")
        .split(',')
        .map(|s| s.trim().parse().expect("integer output"))
        .collect();
    assert_eq!(vals_omp.len(), 12, "unexpected output: {out_omp}");
    if has_openmp {
        assert_eq!(vals_omp[0], 1, "expected _OPENMP enabled when SHLIB_OPENMP_CFLAGS={probed:?}");
        let thread_limit = std::env::var("OMP_THREAD_LIMIT").ok().and_then(|v| v.parse::<i32>().ok());
        if thread_limit.is_none_or(|n| n > 1) {
            assert_eq!(vals_omp[1], 1, "expected OpenMP worker thread (tid > 0) to execute");
        }
    } else {
        assert_eq!(vals_omp[0], 0, "expected serial build when SHLIB_OPENMP_CFLAGS is empty");
    }
    // ok=1, na=64, blank=64, ascii=128, utf8=64, ce_utf8=64, bytes=(5+0+5)*64=640,
    // int_sum=2080, real_sum=528, lgl_true=16
    assert_eq!(&vals_omp[2..], &[1, 64, 64, 128, 64, 64, 640, 2080, 528, 16]);

    // 2. Non-OpenMP build (override SHLIB_OPENMP_CFLAGS empty via R_MAKEVARS_USER).
    let pkg_serial = work.join("pkg-serial");
    let lib_serial = work.join("lib-serial");
    std::fs::create_dir_all(&lib_serial).unwrap();
    write_pkg(&pkg_serial);
    let makevars_user = work.join("Makevars.noomp");
    std::fs::write(&makevars_user, "SHLIB_OPENMP_CFLAGS =\n").unwrap();
    run_ok(
        common::command(&bin)
            .env("R_MAKEVARS_USER", &makevars_user)
            .args(["CMD", "INSTALL", "-l"])
            .arg(&lib_serial)
            .arg(&pkg_serial),
        "robigo CMD INSTALL robigoOmpTest (serial fallback)",
    );
    let out_serial = run_ok(
        common::command(&bin).env("R_LIBS", &lib_serial).args(["--vanilla", "--quiet", "-e", eval_script]),
        "run robigoOmpTest (serial fallback)",
    );
    let vals_serial: Vec<i32> = out_serial
        .lines()
        .last()
        .expect("missing output line")
        .split(',')
        .map(|s| s.trim().parse().expect("integer output"))
        .collect();
    assert_eq!(vals_serial.len(), 12, "unexpected output: {out_serial}");
    assert_eq!(vals_serial[0], 0, "expected _OPENMP disabled in serial build");
    assert_eq!(vals_serial[1], 0);
    assert_eq!(&vals_serial[2..], &[1, 64, 64, 128, 64, 64, 640, 2080, 528, 16]);

    let _ = std::fs::remove_dir_all(&work);
}
