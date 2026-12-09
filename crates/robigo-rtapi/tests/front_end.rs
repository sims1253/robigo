//! The `robigo-rt` front end's environment (m2m3-plan F7b): `R_HOME` and the
//! directories under it, as GNU R's `R` script exports them.

use std::path::Path;
use std::process::Command;

#[path = "common/db_tree.rs"]
mod db_tree;

/// cargo's robigo-rt by its resolved path: the binary names itself by
/// `current_exe()`, which on some systems keeps the spelling it was started
/// by, on others resolves it (Linux), so the cases that read its own path
/// back start it by the one spelling both give.
fn rt_bin() -> std::path::PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_robigo-rt")).expect("resolving robigo-rt's path")
}

/// `robigo-rt` with the environment `env` adds to one without `R_HOME`, the
/// three directories, or the runtime's own controls that change what it
/// writes or how it starts: rt-ci runs the tests under those, and they are
/// not the front end's to test. (cli.rs's `run` drops fewer: it keeps
/// `ROBIGO_GC_STATS` and `ROBIGO_RT_BOOT`, filtering the `robigo gc: `
/// report lines, so that its cases hold under the inherited modes.)
fn front_end<V: AsRef<std::ffi::OsStr>>(env: &[(&str, V)]) -> Command {
    let mut cmd = db_tree::command_for(&rt_bin());
    for v in [
        "R_HOME",
        "R_SHARE_DIR",
        "R_INCLUDE_DIR",
        "R_DOC_DIR",
        "ROBIGO_FAIL_ALLOC_AT",
        "ROBIGO_GC_STATS",
        "ROBIGO_BOOT_VERBOSE",
        "ROBIGO_RT_BOOT",
        "ROBIGO_RT_BIN",
        "ROBIGO_NUMERIC",
        "ROBIGO_NUMERIC_OPTION",
        "R_ENVIRON",
        "R_ENVIRON_USER",
    ] {
        cmd.env_remove(v);
    }
    // the pin report to stderr (`1`); to a file it stays, as rt-ci's check
    // (cli.rs's `run`)
    if std::env::var_os("ROBIGO_GC_PIN_REPORT").is_some_and(|v| v == "1") {
        cmd.env_remove("ROBIGO_GC_PIN_REPORT");
    }
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    cmd
}

/// `R.home()` and the three directories, one per line, from `robigo-rt -e`
/// under [`front_end`]'s environment.
fn homes(env: &[(&str, &str)]) -> Vec<String> {
    let mut cmd = front_end(env);
    cmd.args(["-e", r#"cat(R.home(), Sys.getenv(c("R_SHARE_DIR", "R_INCLUDE_DIR", "R_DOC_DIR")), sep = "\n")"#]);
    let out = cmd.output().expect("running robigo-rt");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect()
}

/// `p` with its `.` and `..` components resolved by name (no file system
/// access). A `..` with nothing before it to remove panics: the helper
/// compares absolute paths, and dropping it would make two different
/// paths equal.
fn normalized(p: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // (`pop` is false at the root and on an empty path)
                assert!(out.pop(), "{p:?}: '..' with nothing to remove");
            }
            c => out.push(c),
        }
    }
    out
}

/// With no checkout named (empty is unset), where every other spawn names
/// its test tree's (db_tree.rs), `R_HOME` is the build checkout's tree.
/// Under `ROBIGO_RT_BOOT=stage0` that is its source tree, which a test tree
/// links to, so [`front_end`]'s tree has made it (scripts/rt-test-tree.sh
/// runs scripts/rt-home.sh): the case holds in a fresh checkout, and reads
/// none of the database trees the checkout's scripts write for the release
/// binary. (The boot decides only which of the checkout's trees is the
/// default: `main.rs`'s `default_r_home`.)
#[test]
fn r_home_defaults_to_the_checkout_s_tree() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.robigo/rt-home");
    let mut cmd = front_end(&[("ROBIGO_RT_CHECKOUT", ""), ("ROBIGO_RT_BOOT", "stage0")]);
    // (base's whole source, evaluated: rt-ci's modes are not this case's
    // subject, and torture would make that slow)
    db_tree::without_modes(&mut cmd);
    cmd.args(["-e", r#"cat(R.home(), Sys.getenv(c("R_SHARE_DIR", "R_INCLUDE_DIR", "R_DOC_DIR")), sep = "\n")"#]);
    let out = cmd.output().expect("running robigo-rt");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let got: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
    assert!(Path::new(&got[0]).is_absolute(), "{got:?}");
    // compared lexically: `R_HOME` is spelled as the front end resolved it,
    // not canonicalized (no symlinks resolved)
    assert_eq!(normalized(Path::new(&got[0])), normalized(&std::path::absolute(tree).unwrap()), "{got:?}");
    for (i, d) in ["share", "include", "doc"].iter().enumerate() {
        assert_eq!(got[i + 1], format!("{}/{d}", got[0]));
    }
}

/// An `R_HOME` the environment has that is not robigo-rt's own (GNU R's,
/// say) is ignored, with GNU R's warning on stdout (R.sh.in's `echo`); one
/// that is its own, or an empty one, says nothing.
#[test]
fn an_inherited_r_home_is_ignored_with_gnu_rs_warning() {
    let own = homes(&[]);
    let got = homes(&[("R_HOME", "/opt/x")]);
    assert_eq!(got[0], "WARNING: ignoring environment value of R_HOME");
    assert_eq!(&got[1..], &own[..]);
    assert_eq!(homes(&[("R_HOME", own[0].as_str())]), own);
    assert_eq!(homes(&[("R_HOME", "")]), own);
}

/// The three directories are always the tree's (the script assigns them),
/// set or empty in the environment.
#[test]
fn the_directories_are_the_tree_s() {
    let own = homes(&[]);
    assert_eq!(homes(&[("R_DOC_DIR", "/d"), ("R_SHARE_DIR", ""), ("R_INCLUDE_DIR", "/i")]), own);
}

/// Stage 0 reads base's source under robigo-rt's own tree: with none in
/// the default place (no install's, and a checkout, `ROBIGO_RT_CHECKOUT`,
/// whose tree is not made), it fails at start-up with GNU R's script's
/// message and the way to make the tree, not with a file error deeper in.
#[test]
fn stage0_says_a_missing_tree_is_missing() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-no-home-{}", std::process::id()));
    // (a stale directory of a reused pid might hold a tree)
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str()), ("ROBIGO_RT_BOOT", std::ffi::OsStr::new("stage0"))])
        .args(["-e", "1"])
        .output()
        .expect("running robigo-rt");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "robigo-rt: R_HOME ('{}') not found: no installed tree (<prefix>/lib/robigo) has library/base/R/base, \
             and the checkout's is not made (scripts/rt-home.sh)\n",
            dir.join(".robigo/rt-home").display()
        )
    );
}

/// `--help` answers without a tree, under every boot, as R's script
/// answers it in its argument loop before it checks R_HOME: the usage on
/// stdout, nothing on stderr, status 0.
#[test]
fn help_needs_no_tree() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-no-tree-help-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for boot in ["", "stage0"] {
        let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str()), ("ROBIGO_RT_BOOT", boot.as_ref())])
            .arg("--help")
            .output()
            .expect("running robigo-rt");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with("Usage: robigo-rt "), "{boot:?}: {stdout:?}");
        assert_eq!((String::from_utf8_lossy(&out.stderr).as_ref(), out.status.code()), ("", Some(0)), "{boot:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The start-up options robigo-rt has nothing for are refused before the
/// tree is looked for: `--save`, and `--verbose` before the script, which
/// is R's R_Verbose (`options("verbose")` TRUE, the start's reports) under
/// `-f` and Rscript's report of the R command it runs under `-e`. After an
/// `-e`, `--verbose` is Rscript's argument for the expressions, so the start
/// goes on to the missing tree.
#[test]
fn unimplemented_start_up_options_are_refused() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-no-tree-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cases: [(&[&str], &str); 3] = [
        (&["--verbose", "-f", "x.R"], "--verbose (R_Verbose)"),
        (&["--verbose", "-e", "1"], "--verbose (Rscript's report of the R command it runs)"),
        (&["--save", "-e", "1"], "--save (the workspace saved at the end)"),
    ];
    for (args, what) in cases {
        let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())]).args(args).output().expect("running robigo-rt");
        assert_eq!(
            (
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
                out.status.code()
            ),
            (String::new(), format!("robigo-rt: {what} is not implemented yet\n"), Some(2)),
            "{args:?}"
        );
    }
    let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())])
        .args(["-e", "1", "--verbose"])
        .output()
        .expect("running robigo-rt");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("robigo-rt: R_HOME ("), "{err:?}");
    assert_eq!(out.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The numeric policy: `ROBIGO_NUMERIC` or `--numeric=` (which wins and
/// is exported, so child processes inherit it; it is not in
/// `commandArgs()`), `exact` unless one says `fast`; an unknown value is a
/// start-up error naming the accepted ones. `sum(c(1e16, 1, -1e16))` is 1
/// in long double (exact, GNU R's), 0 in double.
#[test]
fn the_numeric_policy_is_chosen_at_start_up() {
    let run = |env: &[(&str, &str)], args: &[&str]| {
        let out = front_end(env).args(args).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    let probe = r#"cat(sum(c(1e16, 1, -1e16)), Sys.getenv("ROBIGO_NUMERIC"), any(startsWith(commandArgs(), "--numeric")), "\n")"#;
    let ok = |s: &str| (s.to_owned(), String::new(), Some(0));
    assert_eq!(run(&[], &["-e", probe]), ok("1  FALSE \n"));
    assert_eq!(run(&[("ROBIGO_NUMERIC", "")], &["-e", probe]), ok("1  FALSE \n"));
    assert_eq!(run(&[("ROBIGO_NUMERIC", "exact")], &["-e", probe]), ok("1 exact FALSE \n"));
    assert_eq!(run(&[("ROBIGO_NUMERIC", "fast")], &["-e", probe]), ok("0 fast FALSE \n"));
    assert_eq!(run(&[], &["--numeric=fast", "-e", probe]), ok("0 fast FALSE \n"));
    assert_eq!(run(&[("ROBIGO_NUMERIC", "fast")], &["--numeric=exact", "-e", probe]), ok("1 exact FALSE \n"));
    // the option wins over an unknown inherited value
    assert_eq!(run(&[("ROBIGO_NUMERIC", "bogus")], &["--numeric=fast", "-e", probe]), ok("0 fast FALSE \n"));
    // a child process inherits it
    let child = r#"cat(system2(Sys.getenv("ROBIGO_RT_BIN"), c("-e", shQuote("cat(sum(c(1e16, 1, -1e16)))")), stdout = TRUE), "\n")"#;
    assert_eq!(run(&[], &["--numeric=fast", "-e", child]), ok("0 \n"));
    let bad = |m: &str| (String::new(), format!("robigo-rt: {m} is neither \"exact\" nor \"fast\"\n"), Some(2));
    assert_eq!(run(&[], &["--numeric=Fast", "-e", "1"]), bad(r#"--numeric="Fast""#));
    assert_eq!(run(&[], &["--numeric=", "-e", "1"]), ok("[1] 1\n"));
    assert_eq!(run(&[("ROBIGO_NUMERIC", "x87")], &["-e", "1"]), bad(r#"ROBIGO_NUMERIC="x87""#));
    // `--list-builtins` installs the runtime too: refused the same way, not
    // a panic
    assert_eq!(run(&[("ROBIGO_NUMERIC", "x87")], &["--list-builtins"]), bad(r#"ROBIGO_NUMERIC="x87""#));
    // a user Renviron's value counts, and the option wins over it
    let dir = db_tree::home_in(&std::env::temp_dir(), "robigo-rt-numeric-renviron");
    let renv = |v: &str| {
        let f = dir.join(format!("Renviron-{v}"));
        std::fs::write(&f, format!("ROBIGO_NUMERIC={v}\n")).unwrap();
        f
    };
    let (fast, exact, bogus) = (renv("fast"), renv("exact"), renv("bogus"));
    let run_user = |f: &Path, args: &[&str]| {
        let out = front_end(&[("R_ENVIRON_USER", f.as_os_str())]).args(args).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    let outs = [
        run_user(&fast, &["-e", probe]),
        run_user(&exact, &["--numeric=fast", "-e", probe]),
        run_user(&bogus, &["-e", "1"]),
    ];
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(outs, [ok("0 fast FALSE \n"), ok("0 fast FALSE \n"), bad(r#"ROBIGO_NUMERIC="bogus""#)]);
}

/// `R CMD`'s `--numeric=` outranks the Renviron files of the session the
/// exec'd `bin/R` runs, as the option does in a session's own command line
/// (`ROBIGO_NUMERIC_OPTION` carries it there and that session removes it;
/// its child processes inherit `ROBIGO_NUMERIC`). Each case runs in a copy
/// of the checkout's database tree (symbolic links, with its own
/// `etc/Renviron` and `bin/R`) that `ROBIGO_RT_CHECKOUT` names.
#[test]
fn r_cmd_forwards_the_numeric_option_past_the_renviron_files() {
    let tree = db_tree::ensure_db_tree(&rt_bin()).join(".robigo/rt-home-db");
    let dir = db_tree::home_in(&std::env::temp_dir(), "robigo-rt-numeric-cmd");
    // a checkout whose tree's system Renviron ends with `renviron` and whose
    // bin/R is the tree's, or a stand-in running a session on CMD's
    // arguments (one that reads the user Renviron, as the tree's CMD
    // arms' --vanilla sessions do not)
    let checkout = |name: &str, renviron: &str, stand_in: bool| {
        let home = dir.join(name).join(".robigo/rt-home-db");
        for sub in ["etc", "bin"] {
            std::fs::create_dir_all(home.join(sub)).unwrap();
        }
        for e in std::fs::read_dir(&tree).unwrap() {
            let e = e.unwrap().path();
            let n = e.file_name().unwrap().to_owned();
            if n != "etc" && n != "bin" {
                std::os::unix::fs::symlink(&e, home.join(&n)).unwrap();
            }
        }
        for sub in ["etc", "bin"] {
            for e in std::fs::read_dir(tree.join(sub)).unwrap() {
                let e = e.unwrap().path();
                let n = e.file_name().unwrap().to_owned();
                if n != "Renviron" && !(stand_in && n == "R") {
                    std::os::unix::fs::symlink(&e, home.join(sub).join(&n)).unwrap();
                }
            }
        }
        let sys = std::fs::read_to_string(tree.join("etc/Renviron")).unwrap();
        std::fs::write(home.join("etc/Renviron"), format!("{sys}{renviron}\n")).unwrap();
        if stand_in {
            use std::os::unix::fs::PermissionsExt;
            let r = home.join("bin/R");
            std::fs::write(&r, "#!/bin/sh\nshift\nexec \"$ROBIGO_RT_BIN\" \"$@\"\n").unwrap();
            std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir.join(name)
    };
    let user_exact = dir.join("Renviron-exact");
    let (real_bogus, stand_in, stand_in_bogus) = (
        checkout("real-bogus", "ROBIGO_NUMERIC=bogus", false),
        checkout("stand-in", "", true),
        checkout("stand-in-bogus", "ROBIGO_NUMERIC=bogus", true),
    );
    std::fs::write(&user_exact, "ROBIGO_NUMERIC=exact\n").unwrap();
    let run = |checkout: &Path, user: bool, args: &[&str]| {
        // (INSTALL sets LC_COLLATE to C, which robigo does not do yet from
        // another locale)
        let mut cmd =
            front_end(&[("ROBIGO_RT_CHECKOUT", checkout.as_os_str()), ("LC_ALL", std::ffi::OsStr::new("C.UTF-8"))]);
        if user {
            cmd.env("R_ENVIRON_USER", &user_exact);
        }
        let out = cmd.args(args).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    let probe = r#"cat(sum(c(1e16, 1, -1e16)), Sys.getenv("ROBIGO_NUMERIC"), Sys.getenv("ROBIGO_NUMERIC_OPTION", "unset"), "\n")"#;
    let child = r#"cat(system2(Sys.getenv("ROBIGO_RT_BIN"), c("--no-environ", "-e", shQuote("cat(sum(c(1e16, 1, -1e16)))")), stdout = TRUE), "\n")"#;
    let outs = [
        // the tree's bin/R: its system Renviron's unknown value does not
        // stop a valid option
        run(&real_bogus, false, &["--numeric=fast", "CMD", "INSTALL", "--help"]),
        run(&real_bogus, false, &["CMD", "INSTALL", "--help"]),
        // a session that reads the user Renviron: the option outranks it,
        // and without the option the Renviron's value counts
        run(&stand_in, true, &["--numeric=fast", "CMD", "-e", probe]),
        run(&stand_in, true, &["CMD", "-e", probe]),
        run(&stand_in_bogus, false, &["--numeric=fast", "CMD", "-e", probe]),
        // the session's child process inherits the policy
        run(&stand_in, true, &["--numeric=fast", "CMD", "-e", child]),
    ];
    let _ = std::fs::remove_dir_all(&dir);
    let ok = |s: &str| (s.to_owned(), String::new(), Some(0));
    let bad =
        (String::new(), "robigo-rt: ROBIGO_NUMERIC=\"bogus\" is neither \"exact\" nor \"fast\"\n".to_owned(), Some(2));
    let [install, install_bogus, rest @ ..] = outs;
    assert!(install.0.starts_with("Usage: R CMD INSTALL") && install.2 == Some(0), "{install:?}");
    assert_eq!(install_bogus, bad);
    assert_eq!(rest, [ok("0 fast unset \n"), ok("1 exact unset \n"), ok("0 fast unset \n"), ok("0 \n")]);
}

/// The default boot (ROBIGO_RT_BOOT unset or empty: base from its
/// database) without a tree says so at start-up as stage 0 does, naming
/// the database tree's script.
#[test]
fn the_default_boot_says_a_missing_tree_is_missing() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-no-db-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())]);
    cmd.env_remove("ROBIGO_RT_BOOT");
    let out = cmd.args(["-e", "1"]).output().expect("running robigo-rt");
    let _ = std::fs::remove_dir_all(&dir);
    // (that error alone: nothing reads the tree's Renviron first, and the
    // command that makes the tree names this binary)
    assert_eq!(
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code()
        ),
        (
            String::new(),
            format!(
                "robigo-rt: R_HOME ('{}') not found: no installed tree (<prefix>/lib/robigo) has library/base/R/base, \
                 and the checkout's is not made (scripts/rt-home-db.sh --robigo-rt {})\n",
                dir.join(".robigo/rt-home-db").display(),
                // (the path it was started by, rt_bin's; BIN for one that is
                // not text, as the binary prints it)
                rt_bin().to_str().map_or_else(|| "BIN".into(), db_tree::shell_word)
            ),
            Some(2)
        )
    );
}

#[test]
fn a_panic_after_quit_s_context_reset_aborts_without_returning() {
    use std::os::unix::process::ExitStatusExt;
    // quit()'s R_CleanUp after R_dot_Last's context reset runs under a
    // guard: a panic there (ROBIGO_PANIC_AFTER_RESET=1 makes one) ends the
    // process with abort, never unwinding into the frames the reset
    // abandoned: f()'s on.exit does not run
    let mut cmd = front_end(&[("ROBIGO_PANIC_AFTER_RESET", "1")]);
    cmd.args(["-e", "f <- function() { on.exit(cat('on.exit\\n')); quit('no', 3) }; f()"]);
    let out = cmd.output().expect("running robigo-rt");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.signal(), Some(libc::SIGABRT), "{:?} {err}", out.status);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(err.contains("robigo: a panic after quit()'s context reset: aborting"), "{err}");
}

// (/dev/full is Linux's: the workspace's macOS runs, platforms.yml, would
// not have it; robigo-heap's tests gate their Linux-only checks the same way)
#[cfg(target_os = "linux")]
#[test]
fn a_panic_after_quit_s_context_reset_aborts_with_stderr_unwritable() {
    use std::os::unix::process::ExitStatusExt;
    // the same with stderr on /dev/full: the guard's own report cannot be
    // written, and still nothing unwinds (f()'s on.exit writes to stdout)
    let mut cmd = front_end(&[("ROBIGO_PANIC_AFTER_RESET", "1")]);
    cmd.args(["-e", "f <- function() { on.exit(cat('on.exit\\n')); quit('no', 3) }; f()"]);
    cmd.stderr(std::fs::File::options().write(true).open("/dev/full").expect("opening /dev/full"));
    let out = cmd.output().expect("running robigo-rt");
    assert_eq!(out.status.signal(), Some(libc::SIGABRT), "{:?}", out.status);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}

/// `ROBIGO_TORTURE_AFTER_START=1`, the test hook that holds torture until
/// the start is over: refused (exit 2) with no torture mode to hold, and
/// gctorture read as the heap reads it (atoi: `1suffix` is a gap of 1), so
/// the check agrees with what the heap will do.
#[test]
fn the_torture_hold_needs_a_mode_and_reads_gctorture_as_the_heap_does() {
    let modes = ["R_GCTORTURE", "R_GCTORTURE_WAIT", "ROBIGO_GCTORTURE", "ROBIGO_GC_MOVE", "ROBIGO_RETRY_TORTURE"];
    let run = |env: &[(&str, &str)]| {
        let mut cmd = front_end(env);
        for m in modes {
            if !env.iter().any(|(k, _)| *k == m) {
                cmd.env_remove(m);
            }
        }
        cmd.args(["--vanilla", "-e", "cat(gctorture(), \"\\n\")"]).output().unwrap()
    };
    let refused = run(&[("ROBIGO_TORTURE_AFTER_START", "1")]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no torture mode is set"));
    // held through the start, armed for the script: gctorture is on there
    let held = run(&[("ROBIGO_TORTURE_AFTER_START", "1"), ("R_GCTORTURE", "1suffix")]);
    assert!(held.status.success(), "{}", String::from_utf8_lossy(&held.stderr));
    assert_eq!(String::from_utf8_lossy(&held.stdout).trim(), "TRUE");
    // and a value the heap reads as off is no mode
    let off = run(&[("ROBIGO_TORTURE_AFTER_START", "1"), ("R_GCTORTURE", "0x5")]);
    assert_eq!(off.status.code(), Some(2));
}

/// The spawns' private `HOME` is one per test process, so two runs of one
/// test binary at once (two checkouts, one cargo target directory) never
/// share or empty each other's: a new directory skips a name another
/// process has, and the process's own is one path, made once, for every
/// spawn.
#[test]
fn a_private_home_is_one_per_process_and_never_anothers() {
    let parent = db_tree::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "unique-dir-test");
    let pid = std::process::id();
    // (another process's, the same pid in another container)
    std::fs::create_dir(parent.join(format!("home-{pid}-0"))).unwrap();
    std::fs::write(parent.join(format!("home-{pid}-0")).join("theirs"), "").unwrap();
    let a = db_tree::unique_dir(&parent, "home");
    let b = db_tree::unique_dir(&parent, "home");
    assert_eq!(
        (a.file_name().unwrap(), b.file_name().unwrap()),
        (std::ffi::OsStr::new(&format!("home-{pid}-1")), std::ffi::OsStr::new(&format!("home-{pid}-2")))
    );
    assert_eq!(std::fs::read_dir(&a).unwrap().count(), 0, "a new directory is empty");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700, "the owner's alone");
    }
    // a parent that takes no directory: an error, and a HOME falls back to
    // cargo's temporary directory
    assert!(db_tree::try_unique_dir(Path::new("/proc"), "home").is_err());
    let fallback = db_tree::home_in(Path::new("/proc"), "unique-dir-test-fallback");
    assert_eq!(fallback.parent(), Some(std::path::absolute(env!("CARGO_TARGET_TMPDIR")).unwrap().as_path()));
    std::fs::remove_dir(&fallback).unwrap();
    assert!(parent.join(format!("home-{pid}-0")).join("theirs").exists(), "another's is untouched");
    std::fs::remove_dir_all(&parent).unwrap();
    // the process's own: the same path at every call, not made again
    let home = db_tree::private_home();
    std::fs::write(home.join("sentinel"), "").unwrap();
    assert_eq!(db_tree::private_home(), home);
    assert!(home.join("sentinel").exists(), "a later spawn keeps the process's HOME");
    std::fs::remove_file(home.join("sentinel")).unwrap();
}
