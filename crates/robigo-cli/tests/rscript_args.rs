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
    let platform = if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            "x86_64-pc-linux-gnu".to_string()
        } else {
            format!("{}-unknown-linux-gnu", std::env::consts::ARCH)
        }
    } else if cfg!(target_os = "macos") {
        format!("{}-apple-darwin", std::env::consts::ARCH)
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

    // Rscript forwards unknown options before `-e` to R (WARNING + exit 0),
    // while options after `-e` go to `commandArgs(TRUE)` with no warning.
    let warn_out = common::command(&robigo)
        .args(["--rscript-front", "--vanilla", "--foo", "-e", "cat('ok\\n')"])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .output()
        .expect("spawn robigo");
    assert!(warn_out.status.success(), "{}", warn_out.status);
    assert_eq!(String::from_utf8_lossy(&warn_out.stdout), "WARNING: unknown option '--foo'\n\nok\n");

    let arg_out = common::command(&robigo)
        .args(["--rscript-front", "--vanilla", "-e", "cat(commandArgs(TRUE), '\\n')", "--foo"])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .output()
        .expect("spawn robigo");
    assert!(arg_out.status.success(), "{}", arg_out.status);
    assert_eq!(String::from_utf8_lossy(&arg_out.stdout), "--foo \n");
}

/// R: unix/Rscript.c:main (e_mode, PR#18102) -- after `-e EXPR`, only further
/// `-e` options are parsed; the first non-`-e` argument (even an R startup
/// option like `--save`, `--quiet`, `--no-environ`, `--help`, `-f`, or
/// `--verbose`) and everything after it go to `commandArgs(TRUE)`. Under
/// `--r-front` (`R`), options after `-e` still belong to R.
#[test]
fn options_after_e_go_to_script_e_mode() {
    let robigo = common::robigo_bin();
    let run = |args: &[&str]| {
        common::command(&robigo)
            .args(args)
            .env("R_DEFAULT_PACKAGES", "NULL")
            .env("LANGUAGE", "en")
            .env("LC_ALL", "C.UTF-8")
            .output()
            .expect("spawn robigo")
    };

    let cases: [(&[&str], &str); 5] = [
        (&["--vanilla", "-e", "cat(paste(commandArgs(TRUE), collapse=','), '\\n')", "--save"], "--save \n"),
        (
            &[
                "--vanilla",
                "-e",
                "cat(paste(commandArgs(TRUE), collapse=','), '\\n')",
                "--quiet",
                "--no-environ",
                "-f",
                "foo.R",
                "--help",
            ],
            "--quiet,--no-environ,-f,foo.R,--help \n",
        ),
        (
            &[
                "--vanilla",
                "-e",
                "cat(paste(commandArgs(TRUE), collapse=','), '\\n')",
                "--verbose",
                "-e",
                "stop('must not run')",
            ],
            "--verbose,-e,stop('must not run') \n",
        ),
        (
            &["--vanilla", "-e", "a <- 1", "-e", "cat(a, paste(commandArgs(TRUE), collapse=','), '\\n')", "--save"],
            "1 --save \n",
        ),
        (
            &[
                "--rscript-front",
                "--vanilla",
                "-e",
                "cat(paste(commandArgs(TRUE), collapse=','), '\\n')",
                "--save",
                "-f",
                "foo.R",
            ],
            "--save,-f,foo.R \n",
        ),
    ];
    for (args, expected) in cases {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}: {}", out.status, String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }

    // Under `--r-front` (`R`), `--verbose` after `-e` is still R's R_Verbose.
    let r_verbose = run(&["--r-front", "--vanilla", "-e", "1", "--verbose"]);
    assert_eq!(r_verbose.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&r_verbose.stderr).contains("--verbose (R_Verbose) is not implemented yet"),
        "{}",
        String::from_utf8_lossy(&r_verbose.stderr)
    );
}
