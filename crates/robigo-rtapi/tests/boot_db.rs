#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use std::process::Command;

#[path = "common/db_tree.rs"]
mod db_tree;

const PROFILE_STOPS: &str = "";

fn test_tree() -> std::path::PathBuf {
    db_tree::ensure_db_tree(std::path::Path::new(env!("CARGO_BIN_EXE_robigo-rt")))
}

fn boot(args: &[&std::ffi::OsStr], env: &[(&str, &std::ffi::OsStr)]) -> (String, String, Option<i32>) {
    boot_bin_reading(std::path::Path::new(env!("CARGO_BIN_EXE_robigo-rt")), args, env, &[], None)
}

fn boot_without(
    args: &[&std::ffi::OsStr],
    env: &[(&str, &std::ffi::OsStr)],
    remove: &[&str],
) -> (String, String, Option<i32>) {
    boot_bin_reading(std::path::Path::new(env!("CARGO_BIN_EXE_robigo-rt")), args, env, remove, None)
}

fn boot_reading(
    args: &[&std::ffi::OsStr],
    env: &[(&str, &std::ffi::OsStr)],
    stdin: Option<&[u8]>,
) -> (String, String, Option<i32>) {
    boot_bin_reading(std::path::Path::new(env!("CARGO_BIN_EXE_robigo-rt")), args, env, &[], stdin)
}

fn boot_bin(
    bin: &std::path::Path,
    args: &[&std::ffi::OsStr],
    env: &[(&str, &std::ffi::OsStr)],
) -> (String, String, Option<i32>) {
    boot_bin_reading(bin, args, env, &[], None)
}

fn boot_bin_reading(
    bin: &std::path::Path,
    args: &[&std::ffi::OsStr],
    env: &[(&str, &std::ffi::OsStr)],
    remove: &[&str],
    stdin: Option<&[u8]>,
) -> (String, String, Option<i32>) {
    let home = db_tree::unique_dir(&std::env::temp_dir(), "robigo-boot-db-home");
    let mut cmd = if bin == std::path::Path::new(env!("CARGO_BIN_EXE_robigo-rt")) {
        db_tree::rt_command()
    } else {
        Command::new(bin)
    };
    db_tree::without_modes(&mut cmd);
    cmd.args(args)
        .current_dir(&home)
        // a private cwd and HOME: no caller's .Renviron or .Rprofile
        .env("HOME", &home)
        .env("ROBIGO_RT_BOOT", "rdb")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LC_ALL", "C.UTF-8")
        .env_remove("R_HOME")
        // the profile's own controls (Common.R's .Last.sys under R_BATCH,
        // Rprofile.unix's R_TESTS file): not the boot under test
        .env_remove("R_BATCH")
        .env_remove("R_TESTS")
        .env_remove("R_ENVIRON")
        .env_remove("R_PROFILE")
        .env_remove("R_ENVIRON_USER")
        .env_remove("R_PROFILE_USER")
        .env_remove("R_BROWSER")
        .env_remove("R_PAPERSIZE")
        .env_remove("ROBIGO_T_UNSET")
        // R_init_jit_enabled's and R_CheckJIT's
        .env_remove("R_ENABLE_JIT")
        .env_remove("R_JIT_STRATEGY")
        .env_remove("R_MIN_JIT_SCORE")
        .env_remove("R_DISABLE_BYTECODE")
        .env_remove("_R_COMPILE_PKGS_")
        .env_remove("ROBIGO_BOOT_VERBOSE")
        // the translation cache's controls (C1): the tree's cache, on
        .env_remove("ROBIGO_TRANSLATION_CACHE")
        .env_remove("ROBIGO_TRANSLATION_CACHE_STATS")
        .env_remove("ROBIGO_TRANSLATION_CACHE_WRITE")
        // the test's own, last (over the removals above)
        .envs(env.iter().copied());
    for v in remove {
        cmd.env_remove(v);
    }
    let mut o = cmd
        .stdin(if stdin.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("running robigo-rt: {e}"));
    if let Some(bytes) = stdin {
        // (all of it, then the end: the console reads it as it goes; a run
        // that halts first, as a script at a start-up error does, may close
        // the pipe before the write lands: cli.rs's `run` allows that too)
        let mut w = o.stdin.take().unwrap();
        match std::io::Write::write_all(&mut w, bytes) {
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => panic!("writing robigo-rt's stdin: {e}"),
            _ => {}
        }
    }
    let o = o.wait_with_output().unwrap_or_else(|e| panic!("running robigo-rt: {e}"));
    let _ = std::fs::remove_dir_all(&home);
    (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned(), o.status.code())
}

#[test]
fn base_boots_from_its_database() {
    let expr = "f <- get('paste', baseenv()); \
                cat(typeof(.Internal(bodyCode(f))), exists('.C_R_addTaskCallback'), exists('.F_dqrdc2'), \
                    length(ls(.BaseNamespaceEnv[['.__S3MethodsTable__.']], all.names = TRUE)) == nrow(.S3_methods_table), \
                    environmentIsLocked(.ArgsEnv), .Device, length(ls(baseenv(), all.names = TRUE)), \
                    exists('.Library.site', envir = globalenv(), inherits = FALSE), getOption('browser'), '\\n')";
    let (out, err, status) = boot(&["--vanilla".as_ref(), "-e".as_ref(), expr.as_ref()], &[]);
    assert_eq!(
        (out.as_str(), err.as_str(), status),
        ("bytecode TRUE TRUE TRUE TRUE null device 1407 FALSE xdg-open \n", PROFILE_STOPS, Some(0))
    );
}

#[test]
fn the_start_up_files_are_read_as_gnu_r_reads_them() {
    let dir = std::env::temp_dir().join(format!("robigo-boot-db-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let renviron = dir.join("renviron");
    std::fs::write(
        &renviron,
        "# comment\nROBIGO_T_A=plain\nROBIGO_T_B=\"quoted value\"\nROBIGO_T_C=${ROBIGO_T_UNSET-'default'}/x\n\
         ROBIGO_T_D=${ROBIGO_T_A:-no}\nnot a line\n",
    )
    .unwrap();
    let profile = dir.join("profile");
    std::fs::write(&profile, "cat(\"user profile\\n\")\n.First <- function() cat(\".First ran\\n\")\n").unwrap();
    let script = dir.join("script.R");
    std::fs::write(
        &script,
        "cat(Sys.getenv(c(\"ROBIGO_T_A\", \"ROBIGO_T_B\", \"ROBIGO_T_C\", \"ROBIGO_T_D\")), sep = \"|\"); cat(\"\\n\")\n\
         cat(exists(\".Library.site\", envir = globalenv(), inherits = FALSE), getOption(\"browser\"), Sys.getenv(\"R_PAPERSIZE\"), \"\\n\")\n",
    )
    .unwrap();
    let (out, err, status) = boot(
        &[script.as_os_str()],
        &[("R_ENVIRON_USER", renviron.as_os_str()), ("R_PROFILE_USER", profile.as_os_str())],
    );
    let gnur = format!(
        "\n   File {} contains invalid line(s)\n      not a line\n   They were ignored\n\n\
         user profile\n.First ran\nplain|quoted value|default/x|plain\nFALSE xdg-open letter \n",
        renviron.display()
    );
    // .First's error halts R (check_session_exit), .Last not run
    let profile2 = dir.join("profile2");
    std::fs::write(&profile2, ".First <- function() stop(\"boom\")\n").unwrap();
    // (an empty R_ENVIRON_USER reads no user Renviron: not the caller's)
    let (out2, err2, status2) =
        boot(&[script.as_os_str()], &[("R_PROFILE_USER", profile2.as_os_str()), ("R_ENVIRON_USER", "".as_ref())]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((out.as_str(), err.as_str(), status), (gnur.as_str(), PROFILE_STOPS, Some(0)));
    let halted = format!("{PROFILE_STOPS}Error in .First() : boom\nExecution halted\n");
    assert_eq!((out2.as_str(), err2.as_str(), status2), ("", halted.as_str(), Some(1)));
}

#[test]
fn a_crlf_user_profile_reads_as_r_fgetc_gives_it() {
    let dir = std::env::temp_dir().join(format!("robigo-boot-db-crlf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("s.R");
    std::fs::write(&script, "cat(\"script ran\\n\")\n").unwrap();
    let run = |name: &str, text: &str| {
        let f = dir.join(name);
        std::fs::write(&f, text).unwrap();
        boot(&[script.as_os_str()], &[("R_PROFILE_USER", f.as_os_str()), ("R_ENVIRON_USER", "".as_ref())])
    };
    let crlf = run("crlf", "cat(\"a\\n\")\r\ncat(\"b\\n\")\r\n");
    let lone = run("lone", "cat(\"a\\n\")\r\nx <- 1\r 2\r\ncat(\"b\\n\")\r\n");
    // a NUL is the end of token()'s C string: bison's end of file, and the
    // end of the context, which shows nothing
    let nul = run("nul", "cat(\"a\\n\")\nx <- 1 \0 2\ncat(\"b\\n\")\n");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(crlf, ("a\nb\nscript ran\n".to_string(), String::new(), Some(0)));
    assert_eq!(
        lone,
        (
            "a\n".to_string(),
            "Error: 2:7: unexpected invalid token\n2: x <- 1\r\n          ^\nExecution halted\n".to_string(),
            Some(1)
        )
    );
    assert_eq!(nul, ("a\n".to_string(), "Error: 2:8: unexpected end of file\nExecution halted\n".to_string(), Some(1)));
}

#[test]
fn a_user_profile_s_errors_end_it_as_in_gnu_r() {
    let dir = std::env::temp_dir().join(format!("robigo-boot-db-profile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("s.R");
    std::fs::write(&script, "cat(\"script ran\\n\")\n").unwrap();
    let run = |name: &str, text: &str| {
        let f = dir.join(name);
        std::fs::write(&f, text).unwrap();
        boot(&[script.as_os_str()], &[("R_PROFILE_USER", f.as_os_str()), ("R_ENVIRON_USER", "".as_ref())])
    };
    let parse = run("parse", "cat(\"before\\n\")\n)\ncat(\"after\\n\")\n");
    let error = run("error", "cat(\"one\\n\")\nstop(\"boom\")\ncat(\"continued\\n\")\n");
    let caught =
        run("caught", "options(catch.script.errors = TRUE)\ncat(\"one\\n\")\nstop(\"boom\")\ncat(\"continued\\n\")\n");
    let lex = run("lex", "cat(\"a\\n\")\nx <- \"\\q\"\ncat(\"b\\n\")\n");
    let warn2 = run("warn2", "options(warn = 2)\nx <- 1.1L\ncat(\"continued\\n\")\n");
    let warn = run("warn", "x <- 1.1L\ncat(\"continued\\n\")\n");
    let formal2 = run("formal2", "options(warn = 2)\nf <- function(x, x = 1.1L) {}\n");
    let formal = run("formal", "f <- function(x, x = 1.1L) {}\n");
    let reject = run("reject", "options(warn = 2)\n) 1.1L\n");
    let zero = run("zero", "options(warn = 2)\n\"\"() 1.1L\n");
    let tag = run("tag", "options(warn = 2)\nf(\"\" = 1 1.1L)\n");
    let _ = std::fs::remove_dir_all(&dir);
    let lex_err = format!(
        "{PROFILE_STOPS}Error: '\\q' is an unrecognized escape in character string (<input>:2:8)\nExecution halted\n"
    );
    assert_eq!((lex.0.as_str(), lex.1.as_str(), lex.2), ("a\n", lex_err.as_str(), Some(1)));
    let warn2_err = format!(
        "{PROFILE_STOPS}Error: (converted from warning) integer literal 1.1L contains decimal; using numeric value\n\
         Execution halted\n"
    );
    assert_eq!((warn2.0.as_str(), warn2.1.as_str(), warn2.2), ("", warn2_err.as_str(), Some(1)));
    let warn_err =
        format!("{PROFILE_STOPS}Warning message:\ninteger literal 1.1L contains decimal; using numeric value \n");
    assert_eq!((warn.0.as_str(), warn.1.as_str(), warn.2), ("continued\nscript ran\n", warn_err.as_str(), Some(0)));
    assert_eq!((formal2.0.as_str(), formal2.1.as_str(), formal2.2), ("", warn2_err.as_str(), Some(1)));
    let formal_err = format!(
        "{PROFILE_STOPS}Error: repeated formal argument 'x' (<input>:1:18)\nIn addition: Warning message:\n\
         integer literal 1.1L contains decimal; using numeric value \nExecution halted\n"
    );
    assert_eq!((formal.0.as_str(), formal.1.as_str(), formal.2), ("", formal_err.as_str(), Some(1)));
    let reject_err = format!("{PROFILE_STOPS}Error: 2:1: unexpected ')'\n2: )\n    ^\nExecution halted\n");
    assert_eq!((reject.0.as_str(), reject.1.as_str(), reject.2), ("", reject_err.as_str(), Some(1)));
    let zero_err = format!("{PROFILE_STOPS}Error: attempt to use zero-length variable name\nExecution halted\n");
    assert_eq!((zero.0.as_str(), zero.1.as_str(), zero.2), ("", zero_err.as_str(), Some(1)));
    assert_eq!((tag.0.as_str(), tag.1.as_str(), tag.2), ("", warn2_err.as_str(), Some(1)));
    let parse_err = format!("{PROFILE_STOPS}Error: 2:1: unexpected ')'\n2: )\n    ^\nExecution halted\n");
    assert_eq!((parse.0.as_str(), parse.1.as_str(), parse.2), ("before\n", parse_err.as_str(), Some(1)));
    let error_err = format!("{PROFILE_STOPS}Error: boom\nExecution halted\n");
    assert_eq!((error.0.as_str(), error.1.as_str(), error.2), ("one\n", error_err.as_str(), Some(1)));
    let caught_err = format!("{PROFILE_STOPS}Error: boom\n");
    assert_eq!((caught.0.as_str(), caught.1.as_str(), caught.2), ("one\nscript ran\n", caught_err.as_str(), Some(0)));
}

#[test]
fn the_default_start_attaches_the_packages_the_tree_has() {
    let expr = "cat(length(getOption('defaultPackages')), search(), '\\n')";
    let (out, err, status) =
        boot_without(&["--vanilla".as_ref(), "-e".as_ref(), expr.as_ref()], &[], &["R_DEFAULT_PACKAGES"]);
    assert_eq!(
        (out.as_str(), err.as_str(), status),
        (
            "6 .GlobalEnv package:stats package:graphics package:grDevices package:utils package:datasets package:methods Autoloads package:base \n",
            "",
            Some(0)
        )
    );
}

#[test]
fn a_user_s_default_packages_warn_as_in_gnu_r() {
    let (out, err, status) = boot(
        &["--vanilla".as_ref(), "-e".as_ref(), "cat('ran\\n')".as_ref()],
        &[("R_DEFAULT_PACKAGES", "nosuchpkg".as_ref())],
    );
    assert_eq!(
        (out.as_str(), err.as_str(), status),
        (
            "ran\n",
            "During startup - Warning message:\npackage \u{2018}nosuchpkg\u{2019} in options(\"defaultPackages\") was not found \n",
            Some(0)
        )
    );
}

#[test]
fn an_unknown_boot_is_an_error() {
    for boot in ["rbd", "m1"] {
        let o = db_tree::rt_command()
            .args(["--vanilla", "-e", "1"])
            .env("ROBIGO_RT_BOOT", boot)
            .env_remove("R_HOME")
            .output()
            .unwrap();
        assert_eq!(
            (
                String::from_utf8_lossy(&o.stdout).into_owned(),
                String::from_utf8_lossy(&o.stderr).into_owned(),
                o.status.code()
            ),
            (
                String::new(),
                format!(
                    "robigo-rt: ROBIGO_RT_BOOT is '{boot}': it is 'rdb' (the default, also when unset) or 'stage0'\n"
                ),
                Some(2)
            )
        );
    }
}

#[test]
fn the_jit_starts_as_setup_rmainloop_ends() {
    let state = "cat(loadedNamespaces(), typeof(.Internal(bodyCode(compiler::cmpfun))), \
                 compiler::enableJIT(-1), compiler::compilePKGS(FALSE), '\\n')";
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[], "compiler base bytecode 3 FALSE \n"),
        (&[("R_ENABLE_JIT", "0")], "base bytecode 0 FALSE \n"),
        (&[("R_ENABLE_JIT", "1")], "compiler base bytecode 1 FALSE \n"),
        (&[("_R_COMPILE_PKGS_", "1")], "compiler base bytecode 3 TRUE \n"),
    ];
    for (env, want) in cases {
        let env: Vec<(&str, &std::ffi::OsStr)> = env.iter().map(|(k, v)| (*k, v.as_ref())).collect();
        let (out, err, status) =
            boot(&["--vanilla".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), state.as_ref()], &env);
        assert_eq!((out.as_str(), err.as_str(), status), (*want, "", Some(0)), "{env:?}");
    }
    // the JIT is off while the profiles run
    let dir = std::env::temp_dir().join(format!("robigo-boot-db-jit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let prof = dir.join("profile.R");
    std::fs::write(&prof, "cat('prof', compiler::enableJIT(-1), '\\n')\n").unwrap();
    let (out, _, status) = boot(
        &[
            "--no-save".as_ref(),
            "--no-restore".as_ref(),
            "--no-echo".as_ref(),
            "-e".as_ref(),
            "cat(compiler::enableJIT(-1), '\\n')".as_ref(),
        ],
        &[("R_PROFILE_USER", prof.as_os_str())],
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((out.as_str(), status), ("prof 0 \n3 \n", Some(0)));
}

#[test]
fn a_named_profile_that_does_not_open_is_no_profile() {
    // R_OpenSiteFile and R_OpenInitFile return R_fopen's NULL, which
    // R_LoadProfile skips (startup.c:115, sys-unix.c:77, main.c:723); GNU R
    // 4.6.2 runs on, as here
    let missing = std::ffi::OsStr::new("/nonexistent/robigo-profile.R");
    let (out, err, status) = boot(
        &["--no-save".as_ref(), "--no-restore".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), "cat('ran\\n')".as_ref()],
        &[("R_PROFILE", missing), ("R_PROFILE_USER", missing)],
    );
    assert_eq!((out.as_str(), err.as_str(), status), ("ran\n", PROFILE_STOPS, Some(0)));
}

fn cached_tree(what: &str) -> Scratch {
    let tmp = std::env::temp_dir().join(format!("robigo-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    // (removed when it drops: an assert's unwind below or in the test too)
    let tmp = Scratch(tmp);
    std::fs::create_dir_all(tmp.join(".robigo")).unwrap();
    let st = Command::new("cp")
        .arg("-a")
        .arg(test_tree().join(".robigo/rt-home-db"))
        .arg(tmp.join(".robigo/rt-home-db"))
        .status();
    assert!(st.unwrap().success(), "copying the tree");
    std::fs::create_dir_all(tmp.join(".robigo/rt-home-db-cache")).unwrap();
    write_cache(&tmp);
    tmp
}

struct Scratch(std::path::PathBuf);

impl std::ops::Deref for Scratch {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_cache(tmp: &std::path::Path) {
    let mine = tmp.join(".robigo/rt-home-db-cache");
    let force = "for (p in c('base', 'compiler')) { ns <- asNamespace(p); for (n in ls(ns, all.names = TRUE)) \
                 tryCatch(get(n, envir = ns), error = function(e) NULL) }";
    let (_, err, st) = boot(
        &[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new(force)],
        &[("ROBIGO_RT_CHECKOUT", tmp.as_os_str()), ("ROBIGO_TRANSLATION_CACHE_WRITE", std::ffi::OsStr::new("1"))],
    );
    assert_eq!(st, Some(0), "the writer: {err}");
    assert!(mine.join("base.rtc").is_file() && mine.join("compiler.rtc").is_file(), "the writer wrote no files: {err}");
}

#[test]
fn the_writer_replaces_a_cache_file_by_rename() {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let tmp = cached_tree("tcache-rename");
    let path = tmp.join(".robigo/rt-home-db-cache/base.rtc");
    let mut old = std::fs::File::open(&path).unwrap();
    let ino = old.metadata().unwrap().ino();
    let before = std::fs::read(&path).unwrap();
    write_cache(&tmp);
    let after = std::fs::metadata(&path).unwrap();
    let mut kept = Vec::new();
    old.read_to_end(&mut kept).unwrap();
    let leftovers: Vec<_> = std::fs::read_dir(tmp.join(".robigo/rt-home-db-cache"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".rtc"))
        .collect();
    assert_ne!(after.ino(), ino, "base.rtc was written in place, not replaced");
    assert_eq!(kept, before, "the old file's bytes changed under an open handle");
    assert!(leftovers.is_empty(), "the writer left {leftovers:?}");
}

#[test]
fn writing_and_verifying_the_cache_in_one_run_is_refused() {
    let tmp = cached_tree("tcache-write-verify");
    let (_, err, st) = boot(
        &[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new("1")],
        &[
            ("ROBIGO_RT_CHECKOUT", tmp.as_os_str()),
            ("ROBIGO_TRANSLATION_CACHE_WRITE", std::ffi::OsStr::new("1")),
            ("ROBIGO_TRANSLATION_CACHE", std::ffi::OsStr::new("verify")),
        ],
    );
    assert_ne!(st, Some(0), "{err}");
    assert!(err.contains("together verify nothing"), "{err}");
}

#[test]
fn a_verification_stopped_for_a_retry_compares_nothing() {
    let (_, err, st) = boot(
        &[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new("1")],
        &[("ROBIGO_RETRY_TORTURE", std::ffi::OsStr::new("1"))],
    );
    let refused = st != Some(0) && err.contains("needs robigo-rtcore built with its retry-torture feature");
    assert!(refused || st == Some(0), "the probe failed: {st:?} {err}");
    if refused {
        assert!(
            std::env::var_os("ROBIGO_REQUIRE_RETRY_TORTURE").is_none(),
            "ROBIGO_REQUIRE_RETRY_TORTURE is set, but this build has no retry-torture: {err}"
        );
        return;
    }
    let tmp = cached_tree("tcache-verify-retry");
    let report = tmp.join("crosscheck.txt");
    let (out, err, st) = boot(
        &[
            std::ffi::OsStr::new("--vanilla"),
            std::ffi::OsStr::new("-e"),
            std::ffi::OsStr::new("cat(sum(1:10), \"\\n\")"),
        ],
        &[
            ("ROBIGO_RT_CHECKOUT", tmp.as_os_str()),
            // every hit of the start verified (the crosscheck compares,
            // never trusts), without ROBIGO_TRANSLATION_CACHE=verify's pass
            // over the whole cache, which under the knob takes half an hour:
            // the JIT off, a start's hits are about 140
            ("ROBIGO_BC_CROSSCHECK", std::ffi::OsStr::new("1")),
            ("ROBIGO_BC_CROSSCHECK_REPORT", report.as_os_str()),
            ("R_ENABLE_JIT", std::ffi::OsStr::new("0")),
            ("ROBIGO_TRANSLATION_CACHE_STATS", std::ffi::OsStr::new("1")),
            ("ROBIGO_RETRY_TORTURE", std::ffi::OsStr::new("1")),
        ],
    );
    assert_eq!((out.as_str(), st), ("55 \n", Some(0)), "{err}");
    let line = err.lines().find(|l| l.starts_with("translation cache: hit ")).unwrap_or_else(|| panic!("{err}"));
    // ("name N" fields, comma-separated: "verified" is not "unverified")
    let count = |what: &str| -> usize {
        let field = line["translation cache: ".len()..]
            .split(", ")
            .find_map(|f| f.strip_prefix(what).and_then(|n| n.strip_prefix(' ')))
            .unwrap_or_else(|| panic!("no '{what}' in {line}"));
        field.trim().parse().unwrap()
    };
    assert!(count("verify retried") > 0, "no verification stopped for a retry: {line}");
    assert!(count("verified") > 0, "nothing verified: {line}");
    assert_eq!(count("differing"), 0, "{line}");
}

#[test]
fn a_start_falls_back_silently_without_a_valid_translation_cache() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = cached_tree("tcache");
    let mine = tmp.join(".robigo/rt-home-db-cache");
    let cp = |from: &std::path::Path, to: &std::path::Path| {
        let st = Command::new("cp").arg("-a").arg(from).arg(to).status().unwrap();
        assert!(st.success(), "cp -a {} {}", from.display(), to.display());
    };
    let cache = tmp.join("cache-written");
    cp(&mine, &cache);
    let run = || {
        boot(
            &[
                std::ffi::OsStr::new("--vanilla"),
                std::ffi::OsStr::new("-e"),
                std::ffi::OsStr::new("cat(sum(1:10), \"\\n\")"),
            ],
            &[("ROBIGO_RT_CHECKOUT", tmp.as_os_str()), ("ROBIGO_TRANSLATION_CACHE_STATS", std::ffi::OsStr::new("1"))],
        )
    };
    let hits = |err: &str| -> usize {
        let line = err.lines().last().unwrap_or("");
        assert!(line.starts_with("translation cache: hit "), "{err}");
        assert_eq!(err.lines().count(), 1, "a start said more than its counts: {err}");
        line["translation cache: hit ".len()..].split(',').next().unwrap().parse().unwrap()
    };
    // present
    let (out, err, st) = run();
    assert_eq!((out.as_str(), st), ("55 \n", Some(0)), "{err}");
    assert!(hits(&err) > 0, "the cache was not used: {err}");
    // stale: another build's (its build ID's first byte changed)
    for f in ["base.rtc", "compiler.rtc"] {
        let p = mine.join(f);
        let mut b = std::fs::read(&p).unwrap();
        b[robigo_rt::TRANSLATION_CACHE_BUILD_ID_AT] ^= 0xff;
        std::fs::write(&p, b).unwrap();
    }
    let (out, err, st) = run();
    assert_eq!((out.as_str(), st, hits(&err)), ("55 \n", Some(0), 0), "stale: {err}");
    // unreadable, everywhere: a directory where each file is (its read
    // fails with EISDIR, to root as to anyone; CI's containers run as root)
    std::fs::remove_dir_all(&mine).unwrap();
    std::fs::create_dir_all(&mine).unwrap();
    for f in ["base.rtc", "compiler.rtc"] {
        std::fs::create_dir(mine.join(f)).unwrap();
    }
    let (out, err, st) = run();
    assert_eq!((out.as_str(), st, hits(&err)), ("55 \n", Some(0), 0), "unreadable (a directory): {err}");
    // and a file of mode 000, where that is unreadable (not to root)
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::remove_dir_all(&mine).unwrap();
        cp(&cache, &mine);
        for f in ["base.rtc", "compiler.rtc"] {
            std::fs::set_permissions(mine.join(f), std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let (out, err, st) = run();
        assert_eq!((out.as_str(), st, hits(&err)), ("55 \n", Some(0), 0), "unreadable (mode 000): {err}");
        for f in ["base.rtc", "compiler.rtc"] {
            std::fs::set_permissions(mine.join(f), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    // absent
    std::fs::remove_dir_all(&mine).unwrap();
    let (out, err, st) = run();
    assert_eq!((out.as_str(), st, hits(&err)), ("55 \n", Some(0), 0), "absent: {err}");
}

#[test]
fn an_installed_package_s_database_gets_its_translation_cache() {
    test_tree();
    let lib = Scratch(db_tree::unique_dir(&std::env::temp_dir(), "robigo-tcache-pkg"));
    let dir = lib.join("tcpkg").join("R");
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("tcpkg");
    let cache = dir.join(".tcpkg.rtc");
    let write = "e <- new.env(); \
                 e$f <- compiler::cmpfun(function(x, y = x * 2) { s <- 0; for (i in seq_len(x)) s <- s + i * y; s }); \
                 e$g <- compiler::cmpfun(function(v) vapply(v, function(z) z + 1, 0)); \
                 invisible(tools:::makeLazyLoadDB(e, Sys.getenv('RT_DB')))";
    let (_, err, st) = boot(
        &[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new(write)],
        &[("RT_DB", db.as_os_str())],
    );
    assert_eq!(st, Some(0), "writing the database: {err}");
    assert!(cache.is_file(), "no {} after the database was written: {err}", cache.display());
    let load = "e <- new.env(); invisible(lazyLoad(Sys.getenv('RT_DB'), envir = e)); \
                cat(e$f(3), e$f(2, 1), e$g(1:3), '\\n'); cat(list.files(dirname(Sys.getenv('RT_DB'))), '\\n')";
    let run = |mode: &str| {
        boot(
            &[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new(load)],
            &[
                ("RT_DB", db.as_os_str()),
                ("ROBIGO_TRANSLATION_CACHE", std::ffi::OsStr::new(mode)),
                ("ROBIGO_TRANSLATION_CACHE_STATS", std::ffi::OsStr::new("1")),
            ],
        )
    };
    let field = |err: &str, name: &str| -> usize {
        let line = err.lines().rfind(|l| l.starts_with("translation cache: hit ")).unwrap_or_else(|| panic!("{err}"));
        let line = line.trim_start_matches("translation cache: ");
        line.split(", ")
            .find_map(|f| f.strip_prefix(name).and_then(|n| n.strip_prefix(' ')))
            .unwrap_or_else(|| panic!("no {name} in {line}"))
            .parse()
            .unwrap()
    };
    let want = "36 3 2 3 4 \ntcpkg.rdb tcpkg.rdx \n";
    let (out, err, st) = run("1");
    assert_eq!((out.as_str(), st), (want, Some(0)), "{err}");
    let with = field(&err, "hit");
    let (out, err, st) = run("verify");
    assert_eq!((out.as_str(), st), (want, Some(0)), "verified: {err}");
    assert!(field(&err, "verified") > 0, "no hit was verified: {err}");
    assert_eq!((field(&err, "differing"), field(&err, "refused by the verifier")), (0, 0), "verified: {err}");
    std::fs::remove_file(&cache).unwrap();
    let (out, err, st) = run("1");
    assert_eq!((out.as_str(), st), (want, Some(0)), "without the file: {err}");
    let without = field(&err, "hit");
    assert!(with >= without + 4, "the package's cache gave {with} hits against {without} without it");
}

#[test]
fn start_up_errors_go_on_to_the_interactive_prompt() {
    let dir = std::env::temp_dir().join(format!("robigo-boot-db-interactive-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let site = dir.join("site.R");
    std::fs::write(&site, "cat(\"site one\\n\")\nstop(\"site boom\")\ncat(\"site rest\\n\")\n").unwrap();
    let user = dir.join("user.R");
    std::fs::write(
        &user,
        "cat(\"user one\\n\")\n.First <- function() { cat(\"first\\n\"); stop(\"first boom\") }\n\
         stop(\"user boom\")\ncat(\"user rest\\n\")\n",
    )
    .unwrap();
    let env = [("R_PROFILE", site.as_os_str()), ("R_PROFILE_USER", user.as_os_str()), ("R_ENVIRON_USER", "".as_ref())];
    let input = b"cat(\"console\\n\")\n1 + 1\n";
    let interactive = boot_reading(
        &["--no-readline".as_ref(), "--interactive".as_ref(), "--no-save".as_ref(), "--quiet".as_ref()],
        &env,
        Some(input),
    );
    let script = boot_reading(&["--no-save".as_ref(), "--quiet".as_ref()], &env, Some(input));
    let _ = std::fs::remove_dir_all(&dir);
    let want_err = "Error: site boom\nError: user boom\nError in .First() : first boom\n";
    assert_eq!(
        (interactive.0.as_str(), interactive.1.as_str(), interactive.2),
        ("site one\nuser one\nfirst\n> console\n> [1] 2\n> \n", want_err, Some(0))
    );
    let halted = format!("{PROFILE_STOPS}Error: site boom\nExecution halted\n");
    assert_eq!((script.0.as_str(), script.1.as_str(), script.2), ("site one\n", halted.as_str(), Some(1)));
}

#[test]
fn an_interactive_console_keeps_source_references() {
    let input = b"f <- function(x)  x # c\nf\ng <- function(y) {\n  y  # two\n}\ng\nattr(attr(g, \"srcref\"), \"srcfile\")$lines\n";
    let (out, err, status) = boot_reading(
        &[
            "--no-readline".as_ref(),
            "--interactive".as_ref(),
            "--vanilla".as_ref(),
            "--quiet".as_ref(),
            "--no-save".as_ref(),
        ],
        &[],
        Some(input),
    );
    assert_eq!(
        (out.as_str(), err.as_str(), status),
        (
            "> > function(x)  x\n> + + > function(y) {\n  y  # two\n}\n> [1] \"g <- function(y) {\" \"  y  # two\"         \"}\"                 \n[4] \"\"                  \n> \n",
            "",
            Some(0)
        )
    );
}

#[test]
fn a_broken_compiler_database_ends_the_start_as_in_gnu_r() {
    let tree = test_tree().join(".robigo/rt-home-db");
    let copy = |what: &str| {
        let dir = db_tree::unique_dir(&std::env::temp_dir(), &format!("robigo-boot-db-{what}"));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_robigo-rt"), dir.join("bin/robigo-rt")).unwrap();
        let ok = Command::new("cp").arg("-a").arg(&tree).arg(dir.join("lib/robigo")).status().unwrap().success();
        assert!(ok, "copying {}", tree.display());
        dir
    };
    let ran: &[&std::ffi::OsStr] =
        &["--vanilla".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), "cat('ran\\n')".as_ref()];
    // (removed when the test ends, an assertion's panic included)
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = copy("removed");
    let _gone = Gone(dir.clone());
    let bin = dir.join("bin/robigo-rt");
    let home = std::fs::canonicalize(dir.join("lib/robigo")).unwrap();
    std::fs::remove_file(home.join("library/compiler/R/compiler.rdb")).unwrap();
    std::fs::remove_file(home.join("library/compiler/R/compiler.rdx")).unwrap();
    let errors = format!(
        "Error in gzfile(file, \"rb\") : cannot open the connection\nIn addition: Warning message:\n\
         In gzfile(file, \"rb\") :\n  cannot open compressed file '{}/library/compiler/R/compiler.rdx', probable reason 'No such file or directory'\n\
         Error: unable to load R code in package ‘compiler’\n",
        home.display()
    );
    // check_session_exit halts R
    let (out, err, status) = boot_bin(&bin, ran, &[]);
    assert_eq!((out.as_str(), err, status), ("", format!("{errors}Execution halted\n"), Some(1)));
    // with options(error) it lets R go on, to R_Suicide
    let prof = dir.join("prof.R");
    std::fs::write(&prof, "options(error = function() NULL)\n").unwrap();
    let (out, err, status) = boot_bin(
        &bin,
        &["--no-save".as_ref(), "--no-restore".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), "cat('ran\\n')".as_ref()],
        &[("R_PROFILE_USER", prof.as_os_str())],
    );
    assert_eq!(
        (out.as_str(), err, status),
        ("", format!("{errors}Fatal error: unable to initialize the JIT\n\n"), Some(2))
    );
    // the JIT off: no compiler at the start
    let (out, err, status) = boot_bin(&bin, ran, &[("R_ENABLE_JIT", "0".as_ref())]);
    assert_eq!((out.as_str(), err.as_str(), status), ("ran\n", PROFILE_STOPS, Some(0)));
}

#[test]
fn stage0_errors_end_the_start_as_in_gnu_r() {
    use std::os::unix::fs::PermissionsExt;
    let tree = test_tree().join(".robigo/rt-home-db");
    let dir = Scratch(db_tree::unique_dir(&std::env::temp_dir(), "robigo-boot-db-stage0"));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_robigo-rt"), dir.join("bin/robigo-rt")).unwrap();
    let ok = Command::new("cp").arg("-a").arg(&tree).arg(dir.join("lib/robigo")).status().unwrap().success();
    assert!(ok, "copying {}", tree.display());
    let bin = dir.join("bin/robigo-rt");
    let base_path = dir.join("lib/robigo/library/base/R/base");
    let prof_path = dir.join("lib/robigo/library/base/R/Rprofile");
    let orig_base = std::fs::read(&base_path).unwrap();
    let orig_prof = std::fs::read(&prof_path).unwrap();
    let base_lines = orig_base.iter().filter(|&&b| b == b'\n').count();
    let prof_lines = orig_prof.iter().filter(|&&b| b == b'\n').count();
    let script_args: &[&std::ffi::OsStr] =
        &["--vanilla".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), "cat(\"script\\n\")".as_ref()];
    let inter_args: &[&std::ffi::OsStr] = &[
        "--no-readline".as_ref(),
        "--interactive".as_ref(),
        "--vanilla".as_ref(),
        "--quiet".as_ref(),
        "--no-save".as_ref(),
    ];
    let write_with = |p: &std::path::Path, orig: &[u8], extra: &[u8]| {
        let mut buf = Vec::with_capacity(orig.len() + extra.len() + 1);
        buf.extend_from_slice(orig);
        if !buf.ends_with(b"\n") {
            buf.push(b'\n');
        }
        buf.extend_from_slice(extra);
        std::fs::write(p, buf).unwrap();
    };

    write_with(&base_path, &orig_base, b"cat(\"base before\\n\")\nstop(\"base boom\")\ncat(\"base after\\n\")\n");
    write_with(&prof_path, &orig_prof, b"cat(\"sysprof ran\\n\")\n");
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("base before\n", "Error: base boom\nExecution halted\n", Some(1)));
    let r = boot_bin_reading(&bin, inter_args, &[], &[], Some(b"cat(\"console\\n\")\n1 + 1\n"));
    assert_eq!(
        (r.0.as_str(), r.1.as_str(), r.2),
        ("base before\nsysprof ran\n> console\n> [1] 2\n> \n", "Error: base boom\n", Some(0))
    );
    write_with(
        &base_path,
        &orig_base,
        b"options(catch.script.errors = TRUE)\ncat(\"base before\\n\")\nstop(\"base boom\")\ncat(\"base after\\n\")\n",
    );
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!(
        (r.0.as_str(), r.1.as_str(), r.2),
        ("base before\nsysprof ran\nscript\n", "Error: base boom\n", Some(0))
    );

    write_with(&base_path, &orig_base, b"cat(\"base before\\n\")\n)\ncat(\"base after\\n\")\n");
    let line = base_lines + 2;
    let parse_msg = format!("Error: {line}:1: unexpected ')'\n{line}: )\n      ^\n");
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!(
        (r.0.as_str(), r.1.as_str(), r.2),
        ("base before\n", format!("{parse_msg}Execution halted\n").as_str(), Some(1))
    );
    let r = boot_bin_reading(&bin, inter_args, &[], &[], Some(b"cat(\"console\\n\")\n"));
    assert_eq!(
        (r.0.as_str(), r.1.as_str(), r.2),
        ("base before\nsysprof ran\n> console\n> \n", parse_msg.as_str(), Some(0))
    );

    // 3. System profile runtime and parse errors (base restored).
    std::fs::write(&base_path, &orig_base).unwrap();
    write_with(&prof_path, &orig_prof, b"cat(\"sys before\\n\")\nstop(\"sys boom\")\ncat(\"sys after\\n\")\n");
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("sys before\n", "Error: sys boom\nExecution halted\n", Some(1)));
    let r = boot_bin_reading(&bin, inter_args, &[], &[], Some(b"cat(\"console\\n\")\n"));
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("sys before\n> console\n> \n", "Error: sys boom\n", Some(0)));
    write_with(
        &prof_path,
        &orig_prof,
        b"options(catch.script.errors = TRUE)\ncat(\"sys before\\n\")\nstop(\"sys boom\")\ncat(\"sys after\\n\")\n",
    );
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("sys before\nscript\n", "Error: sys boom\n", Some(0)));
    write_with(&prof_path, &orig_prof, b"cat(\"sys before\\n\")\n)\ncat(\"sys after\\n\")\n");
    let pline = prof_lines + 2;
    let pmsg = format!("Error: {pline}:1: unexpected ')'\n{pline}: )\n      ^\nExecution halted\n");
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("sys before\n", pmsg.as_str(), Some(1)));

    std::fs::remove_file(&prof_path).unwrap();
    let r = boot_bin(&bin, script_args, &[("R_ENABLE_JIT", "0".as_ref())]);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), ("script\n", "", Some(0)));
    let opts = "cat(sprintf(\"%s=%s\", names(.Options), vapply(.Options, \
                function(v) paste(deparse(v), collapse = \"\"), \"\")), sep = \"\\n\")";
    let init_options = |keep: &str, bounds: &str| {
        format!(
            "prompt=\"> \"\ncontinue=\"+ \"\nexpressions=5000L\nwidth=80L\ndeparse.cutoff=60L\ndigits=7L\n\
             echo=FALSE\nquiet=TRUE\nverbose=FALSE\ncheck.bounds=FALSE\nkeep.source={keep}\n\
             keep.source.pkgs={keep}\nkeep.parse.data=TRUE\nkeep.parse.data.pkgs={keep}\n\
             warning.length=1000L\nnwarnings=50L\nOutDec=\".\"\nCBoundsCheck={bounds}\nmatprod=\"default\"\n\
             PCRE_study=FALSE\nPCRE_use_JIT=TRUE\nPCRE_limit_recursion=NA\nmax.contour.segments=25000L\n\
             warnPartialMatchDollar=FALSE\nwarnPartialMatchArgs=FALSE\nwarnPartialMatchAttr=FALSE\n\
             showWarnCalls=FALSE\nshowErrorCalls=FALSE\nshowNCalls=50L\nbrowserNLdisabled=FALSE\n\
             rl_word_breaks=\" \\t\\n\\\"\\\\'`><=;,|&{{()}}\"\n"
        )
    };
    let opts_args: &[&std::ffi::OsStr] = &["--vanilla".as_ref(), "--no-echo".as_ref(), "-e".as_ref(), opts.as_ref()];
    let off = ["R_KEEP_PKG_SOURCE", "R_KEEP_PKG_PARSE_DATA", "R_C_BOUNDS_CHECK"];
    let r = boot_bin_reading(&bin, opts_args, &[("R_ENABLE_JIT", "0".as_ref())], &off, None);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), (init_options("FALSE", "FALSE").as_str(), "", Some(0)));
    let yes: &std::ffi::OsStr = "yes".as_ref();
    let on = [
        ("R_ENABLE_JIT", "0".as_ref()),
        ("R_KEEP_PKG_SOURCE", yes),
        ("R_KEEP_PKG_PARSE_DATA", yes),
        ("R_C_BOUNDS_CHECK", yes),
    ];
    let r = boot_bin(&bin, opts_args, &on);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2), (init_options("TRUE", "TRUE").as_str(), "", Some(0)));
    let mode = "cat(sprintf(\"quiet=%s echo=%s\\n\", getOption(\"quiet\"), getOption(\"echo\")))";
    let mode_file = dir.join("mode.R");
    std::fs::write(&mode_file, format!("{mode}\n")).unwrap();
    let r = boot_bin(
        &bin,
        &["--vanilla".as_ref(), "-f".as_ref(), mode_file.as_os_str()],
        &[("R_ENABLE_JIT", "0".as_ref())],
    );
    assert!(r.0.starts_with("\nR version "), "{:?}", r.0);
    assert!(r.0.ends_with(&format!("> {mode}\nquiet=FALSE echo=TRUE\n> \n")), "{:?}", r.0);
    assert_eq!((r.1.as_str(), r.2), ("", Some(0)));
    let r = boot_bin(&bin, script_args, &[]);
    assert_eq!(
        (r.0.as_str(), r.1.as_str(), r.2),
        ("", "Error: package 'compiler' does not have a namespace\nExecution halted\n", Some(1))
    );

    // 5. ROBIGO_BOOT_VERBOSE=1 on a clean boot (Rprofile restored).
    std::fs::write(&prof_path, &orig_prof).unwrap();
    let r = boot_bin(&bin, script_args, &[("ROBIGO_BOOT_VERBOSE", "1".as_ref())]);
    assert_eq!((r.0.as_str(), r.2), ("script\n", Some(0)));
    assert!(
        r.1.starts_with("robigo-rt: stage 0: ")
            && r.1.ends_with(" names.c entries not implemented\n")
            && !r.1.contains("failed"),
        "unexpected ROBIGO_BOOT_VERBOSE output: {:?}",
        r.1
    );

    // 6. Unopenable library/base/R/base: R_Suicide, status 2 (mode 000 is
    //    still readable by root, so unit test stage0_suicides_when_base_file_does_not_open
    //    covers CI's root containers too).
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::set_permissions(&base_path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = boot_bin(&bin, script_args, &[]);
        std::fs::set_permissions(&base_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            (r.0.as_str(), r.1.as_str(), r.2),
            ("", "Fatal error: unable to open the base package\n\n", Some(2))
        );
    }
}

#[test]
fn no_frozen_reachability_pass_in_steady_state() {
    const SHAPES: &[(&str, &str, &str, u32, bool)] = &[
        (
            "dispatch",
            "for (k in 1:400) { assign(paste0(\"gen\", k), eval(bquote(function(x) UseMethod(.(paste0(\"gen\", k)))))); assign(paste0(\"gen\", k, \".default\"), function(x) 1L) }\ngens <- mget(paste0(\"gen\", 1:400))\nobj <- structure(list(), class = \"thing\")",
            "s <- 0L; for (f in gens) s <- s + f(obj)",
            3,
            false,
        ),
        (
            "conditions",
            "safe <- function(x) tryCatch(if (x > 0) x else stop(\"neg\"), error = function(e) 0)\nw <- function(x) withCallingHandlers(if (x > 0) warning(\"w\") else x, warning = function(w) invokeRestart(\"muffleWarning\"))",
            "s <- safe(i %% 2L - 0.5); t <- w(i %% 2L)",
            2000,
            false,
        ),
        (
            "apply",
            "x <- 1:50; f <- function(v) v * 2",
            "a <- lapply(x, f); b <- vapply(x, f, numeric(1)); c <- mapply(function(p, q) p + q, x, x); d <- Map(f, x)",
            200,
            false,
        ),
        (
            "environments",
            "mk <- function(i) { e <- new.env(); assign('v', i, envir = e); local({ z <- v + 1 }, envir = e); e }",
            "e <- mk(i); g <- get('v', envir = e); h <- function() g; k <- h()",
            3000,
            false,
        ),
        (
            "jit",
            "",
            "f <- eval(parse(text = sprintf('function(x) { y <- x + %d; for (j in 1:3) y <- y + j; y }', i))); s <- f(1) + f(2) + f(3)",
            300,
            false,
        ),
        ("deep frames under gctorture", "f <- function(n) if (n == 0) 0 else n + f(n - 1)", "s <- f(40)", 4, true),
    ];
    struct Dir(std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = Dir(std::env::temp_dir().join(format!("robigo-freeze-steady-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let dir = &dir.0;
    let passes = |file: &std::path::Path, jit: &str| -> u64 {
        let (out, err, status) = boot(
            &[
                std::ffi::OsStr::new("--vanilla"),
                std::ffi::OsStr::new("--quiet"),
                std::ffi::OsStr::new("--no-echo"),
                std::ffi::OsStr::new("-f"),
                file.as_os_str(),
            ],
            &[
                ("ROBIGO_GC_FREEZE", "1".as_ref()),
                ("ROBIGO_GC_FREEZE_CHECK", "1".as_ref()),
                ("ROBIGO_GC_STATS", "1".as_ref()),
                ("R_ENABLE_JIT", jit.as_ref()),
                ("ROBIGO_GCTORTURE", "0".as_ref()),
            ],
        );
        assert!(status == Some(0) && out.contains("ok"), "{}: {out}\n{err}", file.display());
        let line = err
            .lines()
            .find(|l| l.contains("frozen-reachability passes"))
            .unwrap_or_else(|| panic!("no freeze report: {err}"));
        let n = line.split(", ").find(|p| p.ends_with("frozen-reachability passes")).and_then(|p| p.split(' ').next());
        n.and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("unreadable: {line}"))
    };
    // The steady rounds: 5, and 1 with debug assertions on (the
    // debug-assertions shard's 5-minute budget: the five rounds took boot_db
    // from 0.7 s to 25-38 s there). One round still fails on any write that
    // notes each time the body runs, per iteration or per round: S3's memo,
    // cycling 400 generics through 256 entries, refills every round. Only
    // the release run's five rounds see a source with a longer period (none
    // is known). Measured on the debug-assertions binary, seconds per shape
    // (both JIT levels, 0 and ROUNDS rounds), on a 24-CPU workstation:
    // dispatch 0.5, conditions 1.6, apply 0.9, environments 0.6, jit 0.3,
    // deep frames under gctorture 10.7; 14.7 s in all, against 40.4 s with
    // five rounds and the boot under gctorture.
    const ROUNDS: u32 = if cfg!(debug_assertions) { 1 } else { 5 };
    for &(shape, setup, body, n, torture) in SHAPES {
        let file = |rounds: u32| {
            let f = dir.join(format!("{shape}-{rounds}.R"));
            std::fs::write(
                &f,
                format!("{setup}\ng <- function() {{ for (i in 1:{n}) {{ {body} }}; NULL }}\n{}invisible(gc())\ng()\ninvisible(gc())\nfor (.r in seq_len({rounds})) {{ g(); invisible(gc()) }}\ncat('ok\\n')\n", if torture { "gctorture(TRUE)\n" } else { "" }),
            )
            .unwrap();
            f
        };
        for jit in ["3", "0"] {
            let (warm, steady) = (passes(&file(0), jit), passes(&file(ROUNDS), jit));
            assert_eq!(
                steady,
                warm,
                "{shape} (R_ENABLE_JIT={jit}): {} frozen-reachability passes in {ROUNDS} steady round(s)",
                steady - warm
            );
        }
    }
}

/// `serialize`'s address-keyed `refs`, `jit`, and `reps` tables
/// (`robigo-rt/src/serialize/write.rs`) live across `&mut Cx`, because every
/// collection restarts the walk and clears or rebuilds them. Serializing a
/// shared structure (shared environment, JIT-compiled closure, and bytecode
/// with shared language cells) whose `refhook` triggers a moving collection
/// mid-walk under `ROBIGO_GC_MOVE=young:16` with `gctorture` must produce
/// the exact bytes of an untortured run.
#[test]
fn serialize_mid_walk_moving_gc_matches_untortured_bytes() {
    let script = r#"
local({
  e1 <- new.env()
  e1$a <- 1:5
  e1$b <- c("x", "y")
  e2 <- new.env()
  e2$a <- 6:10
  f <- function(x) { s <- 0L; for (i in seq_len(x)) s <- s + i; s }
  for (k in 1:4) f(3L)
  q <- quote(x + 1)
  bc <- .Internal(mkCode(c(12L, 16L, 0L, 1L), list(q, e2, q)))
  hits <- 0L
  hook <- function(x) {
    if (identical(x, e2)) {
      hits <<- hits + 1L
      trash <- lapply(1:8, function(i) rep(i, 32L))
      invisible(gc())
      "e2-hook"
    } else {
      NULL
    }
  }
  obj <- list(e1, f, e2, e1, f, bc)
  raw <- serialize(obj, NULL, refhook = hook)
  back <- unserialize(raw, refhook = function(s) e2)
  stopifnot(
    hits >= 1L,
    identical(back[[1]], back[[4]]),
    typeof(.Internal(bodyCode(back[[2]]))) == "bytecode",
    typeof(.Internal(bodyCode(back[[5]]))) == "bytecode",
    back[[2]](4L) == 10L,
    back[[5]](4L) == 10L,
    identical(back[[3]], e2)
  )
  cat(gctorture(), "\n", sep = "")
  cat(paste(as.character(raw), collapse = ""), "\n", sep = "")
})
"#;
    let run = |extra: &[(&str, &str)]| {
        let env: Vec<(&str, &std::ffi::OsStr)> = extra.iter().map(|&(k, v)| (k, std::ffi::OsStr::new(v))).collect();
        let (out, err, code) =
            boot(&[std::ffi::OsStr::new("--vanilla"), std::ffi::OsStr::new("-e"), std::ffi::OsStr::new(script)], &env);
        assert_eq!(code, Some(0), "failed (extra={extra:?}):\nstdout: {out}\nstderr: {err}");
        let mut lines = out.lines();
        let tortured = lines.next().expect("gctorture line").to_owned();
        let hex = lines.next().expect("hex line").to_owned();
        assert!(!hex.is_empty(), "empty serialized bytes");
        (tortured, hex)
    };
    let (base_tortured, base_hex) = run(&[("ROBIGO_GC_FREEZE", "0")]);
    assert_eq!(base_tortured, "FALSE");
    let (move_tortured, move_hex) = run(&[
        ("ROBIGO_GC_FREEZE", "0"),
        ("ROBIGO_TORTURE_AFTER_START", "1"),
        ("ROBIGO_GC_MOVE", "young:16"),
        ("R_GCTORTURE", "1"),
    ]);
    assert_eq!(move_tortured, "TRUE");
    assert_eq!(move_hex, base_hex, "serialized bytes differed under young:16 + gctorture");
}
