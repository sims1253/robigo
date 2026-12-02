//! robigo-rt with the JIT's compiles by cmp.R (`ROBIGO_RT_COMPILER=always`)
//! under `R_JIT_STRATEGY=4`, against GNU R 4.6.2's recording: a case that
//! needs a start-up variable a conformance case cannot set
//! (tests/fixtures/jit-strategy4, its README says how it was recorded).
//! Run as the conformance runner runs a case: base packages only,
//! `LANGUAGE=en`, `C.UTF-8`, UTC, in the script's directory.

use std::path::Path;

#[path = "common/db_tree.rs"]
mod db_tree;

/// R_CheckJIT never compiles a closure whose BODY is byte code, even of a
/// version bcEval runs as its source (eval.c:1589): under strategy 4 the
/// replaced tryCmpfun is called once and every call runs the fallback.
#[test]
fn a_byte_code_body_is_never_compiled_again_under_strategy_4() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jit-strategy4");
    let read = |ext: &str| std::fs::read(dir.join(format!("version-recheck.{ext}"))).unwrap();
    let out = db_tree::rt_command()
        .arg("--vanilla")
        .arg("version-recheck.R")
        .current_dir(&dir)
        .env("ROBIGO_RT_COMPILER", "always")
        .env("R_JIT_STRATEGY", "4")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("TZDIR")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    assert_eq!(text(&out.stdout), text(&read("Rout")), "stdout; stderr: {}", text(&out.stderr));
    assert_eq!(text(&out.stderr), text(&read("Rerr")), "stderr");
    let status: i32 = text(&read("Rstatus")).trim().parse().unwrap();
    assert_eq!(out.status.code(), Some(status), "exit status");
}
