//! robigo-rt with the JIT's compiles by cmp.R (`ROBIGO_RT_COMPILER=always`)
//! under `R_JIT_STRATEGY=4`, against GNU R 4.6.2's recording: a case that
//! needs a start-up variable a conformance case cannot set
//! (tests/fixtures/jit-strategy4, its README says how it was recorded).
//! Run as the conformance runner runs a case: base packages only,
//! `LANGUAGE=en`, `C.UTF-8`, UTC, in the script's directory, and with a
//! controlled start-up environment ([`controlled`]).

use std::path::Path;
use std::process::Command;

#[path = "common/db_tree.rs"]
mod db_tree;

/// The start-up variables the fixture's process must not inherit: GNU R's
/// JIT and byte-code settings (eval.c's R_init_jit_enabled and
/// R_CheckJIT read them), and robigo's switches that change what runs or
/// write reports to stderr (`ROBIGO_GC_STATS`, whose `check`, rt-ci's
/// gctorture step's, writes the collector's report at exit: no setting
/// checks without it). The torture and collector modes rt-ci's steps set
/// for the crate tests stay: they change no output.
const CLEARED: &[&str] = &[
    "R_ENABLE_JIT",
    "R_JIT_STRATEGY",
    "R_MIN_JIT_SCORE",
    "R_DISABLE_BYTECODE",
    "R_CHECK_CONSTANTS",
    "_R_COMPILE_PKGS_",
    "ROBIGO_RT_COMPILER",
    "ROBIGO_RT_PROFILE",
    "ROBIGO_JIT_STATS",
    "ROBIGO_BC_CROSSCHECK",
    "ROBIGO_BC_CROSSCHECK_REPORT",
    "ROBIGO_TRANSLATION_CACHE_STATS",
    "ROBIGO_BOOT_VERBOSE",
    "ROBIGO_GC_STATS",
];

/// `cmd` with [`CLEARED`] removed, then the fixture's settings: the JIT's
/// compiles by cmp.R, strategy 4, and the conformance runner's locale,
/// time zone and packages.
fn controlled(cmd: &mut Command) -> &mut Command {
    for v in CLEARED {
        cmd.env_remove(v);
    }
    cmd.env("ROBIGO_RT_COMPILER", "always")
        .env("R_JIT_STRATEGY", "4")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("TZDIR")
}

/// Runs the fixture with `cmd` and compares it with GNU R's recording.
fn check(cmd: &mut Command) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jit-strategy4");
    let read = |ext: &str| std::fs::read(dir.join(format!("version-recheck.{ext}"))).unwrap();
    let out = controlled(cmd).arg("--vanilla").arg("version-recheck.R").current_dir(&dir).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    assert_eq!(text(&out.stdout), text(&read("Rout")), "stdout; stderr: {}", text(&out.stderr));
    assert_eq!(text(&out.stderr), text(&read("Rerr")), "stderr");
    let status: i32 = text(&read("Rstatus")).trim().parse().unwrap();
    assert_eq!(out.status.code(), Some(status), "exit status");
}

/// R_CheckJIT never compiles a closure whose BODY is byte code, even of a
/// version bcEval runs as its source (eval.c:1589): under strategy 4 the
/// replaced tryCmpfun is called once and every call runs the fallback.
#[test]
fn a_byte_code_body_is_never_compiled_again_under_strategy_4() {
    check(&mut db_tree::rt_command());
}

/// The same with each cleared variable set to what would change the
/// result (byte code off, another strategy or compiler, a report on
/// stderr), as a caller's environment would hand them down: the fixture's
/// process sees none of them.
#[test]
fn the_fixture_ignores_the_callers_start_up_settings() {
    let mut cmd = db_tree::rt_command();
    for (k, v) in [
        ("R_ENABLE_JIT", "0"),
        ("R_JIT_STRATEGY", "2"),
        ("R_MIN_JIT_SCORE", "1000"),
        ("R_DISABLE_BYTECODE", "1"),
        ("R_CHECK_CONSTANTS", "5"),
        ("_R_COMPILE_PKGS_", "1"),
        ("ROBIGO_RT_COMPILER", "v2"),
        ("ROBIGO_RT_PROFILE", "eval"),
        ("ROBIGO_JIT_STATS", "1"),
        ("ROBIGO_BC_CROSSCHECK", "1"),
        ("ROBIGO_BC_CROSSCHECK_REPORT", "/nonexistent/report"),
        ("ROBIGO_TRANSLATION_CACHE_STATS", "1"),
        ("ROBIGO_BOOT_VERBOSE", "1"),
        ("ROBIGO_GC_STATS", "check"),
    ] {
        cmd.env(k, v);
    }
    check(&mut cmd);
}
