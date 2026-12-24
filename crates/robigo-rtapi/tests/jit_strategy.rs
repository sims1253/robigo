#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use std::path::Path;
use std::process::Command;

#[path = "common/db_tree.rs"]
mod db_tree;

const CLEARED: &[(&str, &str)] = &[
    ("R_ENABLE_JIT", "0"),
    ("R_JIT_STRATEGY", "2"),
    ("R_MIN_JIT_SCORE", "1000"),
    ("R_DISABLE_BYTECODE", "1"),
    ("R_CHECK_CONSTANTS", "5"),
    ("_R_COMPILE_PKGS_", "1"),
    ("R_USEMETHOD_FORWARD_LOCALS", "error"),
    ("ROBIGO_RT_COMPILER", "v2"),
    ("ROBIGO_RT_PROFILE", "eval"),
    ("ROBIGO_RT_BOOT", "stage0"),
    ("ROBIGO_JIT_STATS", "1"),
    ("ROBIGO_BC_CROSSCHECK", "1"),
    ("ROBIGO_BC_CROSSCHECK_REPORT", "/nonexistent/report"),
    ("ROBIGO_TRANSLATION_CACHE", "verify"),
    ("ROBIGO_TRANSLATION_CACHE_STATS", "1"),
    ("ROBIGO_POISON_PLANT", "1"),
    ("ROBIGO_BOOT_VERBOSE", "1"),
    ("ROBIGO_GC_STATS", "check"),
];

fn controlled(cmd: &mut Command) -> &mut Command {
    for (v, _) in CLEARED {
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

fn check(cmd: &mut Command) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jit-strategy4");
    let read = |ext: &str| {
        let p = dir.join(format!("version-recheck.{ext}"));
        std::fs::read(&p).unwrap_or_else(|e| panic!("reading {}: {e}", p.display()))
    };
    let out = controlled(cmd).arg("--vanilla").arg("version-recheck.R").current_dir(&dir).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    assert_eq!(text(&out.stdout), text(&read("Rout")), "stdout; stderr: {}", text(&out.stderr));
    assert_eq!(text(&out.stderr), text(&read("Rerr")), "stderr");
    let status: i32 = text(&read("Rstatus")).trim().parse().unwrap();
    assert_eq!(out.status.code(), Some(status), "exit status");
}

#[test]
fn a_byte_code_body_is_never_compiled_again_under_strategy_4() {
    check(&mut db_tree::rt_command());
}

#[test]
fn the_fixture_ignores_the_callers_start_up_settings() {
    let mut cmd = db_tree::rt_command();
    for &(k, v) in CLEARED {
        cmd.env(k, v);
    }
    check(&mut cmd);
}
