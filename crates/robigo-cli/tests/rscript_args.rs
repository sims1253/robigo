//! `Rscript`'s command line, which the conformance runner has no way to
//! vary.

mod common;

use std::process::Command;

/// R: unix/Rscript.c -- what follows the last `-e` goes to the script: how
/// a PSOCK worker gets its `MASTER=` and `PORT=`. Compared with GNU R 4.6.2.
#[test]
fn what_follows_e_goes_to_the_script() {
    let robigo = common::robigo_bin();
    let out = common::command(&robigo)
        .args(["--vanilla", "-e", "print(commandArgs(TRUE))", "--x", "MASTER=localhost", "-y", "PORT=1"])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .output()
        .expect("spawn robigo");
    assert!(out.status.success(), "{}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[1] \"--x\"              \"MASTER=localhost\" \"-y\"               \"PORT=1\"          \n"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

/// `Rscript --version` and `R --version` print GNU R 4.6.2's lines (R:
/// unix/Rscript.c:main, version.c:PrintVersion): parallelly checks the
/// version in `Rscript --version` before it starts a multisession worker.
/// robigo's home's `Rscript` passes `--rscript-front`; its `bin/R` runs the
/// binary as `R`. Run as itself, robigo prints its build.
#[cfg(unix)]
#[test]
fn front_ends_print_gnu_r_versions() {
    let robigo = common::robigo_bin();
    let run = |exe: &std::path::Path, args: &[&str]| {
        let out = Command::new(exe).args(args).output().expect("spawn robigo");
        assert!(out.status.success(), "{}", out.status);
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(run(&robigo, &["--rscript-front", "--version"]), "Rscript (R) version 4.6.2 (2026-10-29)\n");
    let platform = if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-pc-linux-gnu".to_string()
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-unknown-linux-gnu".to_string()
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin".to_string()
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin".to_string()
    } else {
        format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
    };
    let banner = format!(
        "R version 4.6.2 (2026-10-29) -- \"Diversified Portfolio\"\n\
         Copyright (C) 2026 The R Foundation for Statistical Computing\n\
         Platform: {platform}\n\
         \n\
         R is free software and comes with ABSOLUTELY NO WARRANTY.\n\
         You are welcome to redistribute it under the terms of the\n\
         GNU General Public License versions 2 or 3.\n\
         For more information about these matters see\n\
         https://www.gnu.org/licenses/.\n\
         \n"
    );
    // (Rscript hands `--version` with more arguments on to R)
    assert_eq!(run(&robigo, &["--rscript-front", "--version", "-e", "1"]), banner);
    let dir = std::env::temp_dir().join(format!("robigo-front-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let r = dir.join("R");
    let _ = std::fs::remove_file(&r);
    std::os::unix::fs::symlink(&robigo, &r).unwrap();
    let as_r = run(&r, &["--version"]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(as_r, banner);
    assert!(run(&robigo, &["--version"]).starts_with("robigo "));
}
