//! The `robigo-rt` front end's environment (m2m3-plan F7b): `R_HOME` and the
//! directories under it, as GNU R's `R` script exports them.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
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

/// RAII temporary directory removed on drop (even when an assertion panics).
struct TempDir(std::path::PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The start-up options robigo-rt has nothing for are refused before the
/// tree is looked for: `--verbose` before the script (R's `R_Verbose` under
/// `-f`, Rscript's report under `-e`), `-d`/`--debugger`/`--debugger-args`,
/// `-g`/`--gui` (with GNU R's `ERROR: unknown GUI` for unknown names), and
/// the R_common_command_line options `--encoding`, `--min-nsize`,
/// `--min-vsize`, `--max-ppsize`, and `--max-connections`. After an `-e` in
/// robigo mode, those options belong to the script (`commandArgs(TRUE)`), so
/// the start goes on to the missing tree. And `R -d --help` reports `-d`'s
/// missing argument instead of printing usage (R.sh.in order).
#[test]
fn unimplemented_start_up_options_are_refused() {
    let dir = TempDir(db_tree::home_in(&std::env::temp_dir(), "robigo-rt-no-tree-refused"));
    let cases: [(&[&str], &str); 15] = [
        (&["--verbose", "-f", "x.R"], "--verbose (R_Verbose)"),
        (&["--verbose", "-e", "1"], "--verbose (Rscript's report of the R command it runs)"),
        (&["--r-front", "-d", "gdb", "-e", "1"], "'R -d' (-d)"),
        (&["--r-front", "--debugger=valgrind", "-e", "1"], "'R -d' (--debugger)"),
        (&["--r-front", "--debugger-args=-q", "-e", "1"], "'R -d' (--debugger-args)"),
        (&["--r-front", "--debugger-args", "-q", "-e", "1"], "'R -d' (--debugger-args)"),
        (&["--r-front", "-g", "X11", "-e", "1"], "'R -g' (--gui)"),
        (&["--r-front", "--gui=Tk", "-e", "1"], "'R -g' (--gui)"),
        (&["--r-front", "--encoding=latin1", "-e", "1"], "'--encoding'"),
        (&["--r-front", "--encoding", "latin1", "-e", "1"], "'--encoding'"),
        (&["--r-front", "--min-nsize=1M", "-e", "1"], "'--min-nsize'"),
        (&["--r-front", "--min-vsize=4M", "-e", "1"], "'--min-vsize'"),
        (&["--r-front", "--max-ppsize=100000", "-e", "1"], "'--max-ppsize'"),
        (&["--r-front", "--max-connections=256", "-e", "1"], "'--max-connections'"),
        (&["--max-connections", "256", "-e", "1"], "'--max-connections'"),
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
    // R.sh.in errors: missing argument for -d before --help, unknown GUI
    let r_sh_errors: [(&[&str], &str); 3] = [
        (&["--r-front", "-d", "--help"], "ERROR: option '-d' requires an argument\n"),
        (&["--r-front", "-g", "--help"], "ERROR: option '-g' requires an argument\n"),
        (&["--r-front", "-g", "bogus", "-e", "1"], "ERROR: unknown GUI bogus\n"),
    ];
    for (args, want_err) in r_sh_errors {
        let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())]).args(args).output().expect("running robigo-rt");
        assert_eq!(
            (
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
                out.status.code()
            ),
            (String::new(), want_err.to_owned(), Some(1)),
            "{args:?}"
        );
    }
    // Space-form value-taking options do not prevent --version or -h from succeeding.
    let ver = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())])
        .args(["--r-front", "--encoding", "latin1", "--version"])
        .output()
        .expect("running robigo-rt");
    assert_eq!(ver.status.code(), Some(0), "{}", String::from_utf8_lossy(&ver.stderr));
    assert!(String::from_utf8_lossy(&ver.stdout).starts_with("R version 4.6.2"));
    let help = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())])
        .args(["--r-front", "--encoding", "latin1", "-h"])
        .output()
        .expect("running robigo-rt");
    assert_eq!(help.status.code(), Some(0), "{}", String::from_utf8_lossy(&help.stderr));
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: R [options]"));
    // Invalid ROBIGO_RT_BOOT is still rejected when --arch triggers lazy R_HOME resolution.
    let bad_boot = front_end(&[("ROBIGO_RT_BOOT", "bogus")])
        .args(["--r-front", "--arch", "foo", "-h"])
        .output()
        .expect("running robigo-rt");
    assert_eq!(bad_boot.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_boot.stderr).contains("ROBIGO_RT_BOOT is 'bogus'"));
    // After -e in robigo mode, --verbose / --encoding belong to script args
    for extra in ["--verbose", "--encoding=latin1"] {
        let out = front_end(&[("ROBIGO_RT_CHECKOUT", dir.as_os_str())])
            .args(["-e", "1", extra])
            .output()
            .expect("running robigo-rt");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("robigo-rt: R_HOME ("), "{extra}: {err:?}");
        assert_eq!(out.status.code(), Some(2));
    }
}

/// `--save`, `--restore`, and `R CMD BATCH`: saving the workspace to `.RData`
/// on clean exit and restoring it on startup, including `R CMD BATCH` end to end.
#[test]
fn save_restore_and_r_cmd_batch() {
    let dir = TempDir(db_tree::home_in(&std::env::temp_dir(), "robigo-rt-save-restore"));
    let run = |args: &[&str]| {
        let mut cmd = front_end::<&str>(&[]);
        db_tree::without_modes(&mut cmd);
        let out = cmd.args(args).current_dir(&*dir).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };

    // 1. `--save` saves `.RData` on clean exit; `--restore` loads it on next start.
    let s1 = run(&["--r-front", "--quiet", "--no-restore", "--save", "-e", "saved_val <- 41L + 1L"]);
    assert_eq!(s1.2, Some(0), "{s1:?}");
    assert!(dir.join(".RData").is_file(), ".RData was not written by --save");

    let r1 = run(&["--r-front", "--quiet", "--restore", "--no-save", "-e", "cat(saved_val, '\\n', sep = '')"]);
    assert_eq!(r1.2, Some(0), "{r1:?}");
    assert!(r1.0.contains("42\n"), "{r1:?}");

    // `--no-restore` does not load `.RData`.
    let nr =
        run(&["--r-front", "--quiet", "--no-restore", "--no-save", "-e", "cat(exists('saved_val'), '\\n', sep = '')"]);
    assert_eq!(nr.2, Some(0), "{nr:?}");
    assert!(nr.0.contains("FALSE\n"), "{nr:?}");

    // 2. An error exit does NOT overwrite `.RData`.
    let err_run = run(&["--r-front", "--quiet", "--restore", "--save", "-e", "saved_val <- 999L; stop('boom')"]);
    assert_eq!(err_run.2, Some(1), "{err_run:?}");
    let r2 = run(&["--r-front", "--quiet", "--restore", "--no-save", "-e", "cat(saved_val, '\\n', sep = '')"]);
    assert_eq!(r2.2, Some(0), "{r2:?}");
    assert!(r2.0.contains("42\n"), "error exit should not have overwritten .RData: {r2:?}");

    // 3. `R CMD BATCH` end to end: restores saved_val, computes next_val,
    // writes transcript + proc.time() to `.Rout`, and saves `.RData`.
    std::fs::write(dir.join("job.R"), "next_val <- saved_val * 2L\ncat('next=', next_val, '\\n', sep = '')\n").unwrap();
    let batch = run(&["--r-front", "CMD", "BATCH", "job.R"]);
    assert_eq!(batch.2, Some(0), "{batch:?}");
    let rout = std::fs::read_to_string(dir.join("job.Rout")).expect("reading job.Rout");
    assert!(rout.contains("[Previously saved workspace restored]"), "BATCH did not restore .RData:\n{rout}");
    assert!(rout.contains("next=84\n"), "BATCH did not evaluate job.R:\n{rout}");
    assert!(rout.contains("> proc.time()\n"), "BATCH did not run .Last.sys timing:\n{rout}");

    // Verify BATCH saved `next_val` into `.RData`.
    let r3 = run(&["--r-front", "--quiet", "--restore", "--no-save", "-e", "cat(next_val, '\\n', sep = '')"]);
    assert_eq!(r3.2, Some(0), "{r3:?}");
    assert!(r3.0.contains("84\n"), "BATCH did not save .RData: {r3:?}");
}

/// robigo's `etc/Renviron` gives robigo its own `R_LIBS_USER` and
/// `R_LIBS_SITE`, apart from GNU R's `~/R/<platform>-library/4.6` and
/// `/usr/local/lib/R/site-library`, so robigo never loads GNU R's packages.
#[test]
fn r_libs_user_and_site_are_robigo_s_own() {
    let dir = TempDir(db_tree::home_in(&std::env::temp_dir(), "robigo-rt-own-libs"));
    let platform = match std::env::consts::ARCH {
        "x86_64" => "x86_64-pc-linux-gnu".to_string(),
        other => format!("{other}-unknown-linux-gnu"),
    };
    let gnur_user = dir.join(format!("R/{platform}-library/4.6"));
    let robigo_user = dir.join(format!("R/robigo-{platform}-library/4.6"));
    std::fs::create_dir_all(&gnur_user).unwrap();
    std::fs::create_dir_all(&robigo_user).unwrap();

    let mut cmd = front_end(&[("HOME", dir.as_os_str())]);
    db_tree::without_modes(&mut cmd);
    for v in ["R_LIBS", "R_LIBS_USER", "R_LIBS_SITE"] {
        cmd.env_remove(v);
    }
    let out = cmd
        .args([
            "-e",
            r#"cat(Sys.getenv("R_LIBS_USER"), Sys.getenv("R_LIBS_SITE"), file.path(R.home(), "site-library"), paste(.libPaths(), collapse = ":"), sep = "\n")"#,
        ])
        .output()
        .expect("running robigo-rt");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(lines[0], format!("~/R/robigo-{platform}-library/4.6"), "{lines:?}");
    assert_eq!(lines[1], format!("/usr/local/lib/robigo/site-library:{}", lines[2]), "{lines:?}");
    assert!(!lines[1].contains('%'), "unexpanded specifier in R_LIBS_SITE: {lines:?}");
    assert!(!lines[1].contains("/usr/local/lib/R/site-library"), "{lines:?}");
    assert!(lines[3].contains(&format!("/R/robigo-{platform}-library/4.6")), "{lines:?}");
    assert!(!lines[3].contains(&format!("/R/{platform}-library/4.6")), "{lines:?}");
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

/// `R CMD`'s `--numeric=` outranks the Renviron files of the sessions its
/// tool runs (R_HOME's `bin/R`), as the option does in a session's own
/// command line (`ROBIGO_NUMERIC_OPTION` carries it there and each session
/// removes it; its child processes inherit `ROBIGO_NUMERIC`). Each case
/// runs in a copy of the checkout's database tree (symbolic links, with
/// its own `etc/Renviron` and a `bin/session` tool) that
/// `ROBIGO_RT_CHECKOUT` names.
#[test]
fn r_cmd_forwards_the_numeric_option_past_the_renviron_files() {
    let tree = db_tree::ensure_db_tree(&rt_bin()).join(".robigo/rt-home-db");
    let dir = db_tree::home_in(&std::env::temp_dir(), "robigo-rt-numeric-cmd");
    // a checkout whose tree's system Renviron ends with `renviron`, with a
    // tool `R CMD session` (bin/Rcmd runs it) that runs R_HOME's bin/R
    // --no-echo on its arguments, as INSTALL runs it, in a session that
    // reads the user Renviron (as INSTALL's --vanilla one does not)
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
                if n != "Renviron" {
                    std::os::unix::fs::symlink(&e, home.join(sub).join(&n)).unwrap();
                }
            }
        }
        let sys = std::fs::read_to_string(tree.join("etc/Renviron")).unwrap();
        std::fs::write(home.join("etc/Renviron"), format!("{sys}{renviron}\n")).unwrap();
        if stand_in {
            use std::os::unix::fs::PermissionsExt;
            let r = home.join("bin/session");
            std::fs::write(&r, "#!/bin/sh\nexec \"${R_HOME}/bin/R\" --no-echo \"$@\"\n").unwrap();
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
        // the tree's INSTALL: its system Renviron's unknown value does not
        // stop a valid option
        run(&real_bogus, false, &["--numeric=fast", "CMD", "INSTALL", "--help"]),
        run(&real_bogus, false, &["CMD", "INSTALL", "--help"]),
        // a session that reads the user Renviron: the option outranks it,
        // and without the option the Renviron's value counts
        run(&stand_in, true, &["--numeric=fast", "CMD", "session", "-e", probe]),
        run(&stand_in, true, &["CMD", "session", "-e", probe]),
        run(&stand_in_bogus, false, &["--numeric=fast", "CMD", "session", "-e", probe]),
        // the session's child process inherits the policy
        run(&stand_in, true, &["--numeric=fast", "CMD", "session", "-e", child]),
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

/// R CMD INSTALL from a session started in en_US.UTF-8 (`LANG`, with
/// `scripts/locale-path.sh`'s `LOCPATH`: its en_US.UTF-8 is glibc's
/// C.UTF-8, docs/verification.md's Locale fixtures). The session is first
/// shown to be that locale. INSTALL installs a package under `LANG` and
/// again under `LC_ALL` (which outranks the `LC_COLLATE=C` its front end
/// sets, as src/scripts/INSTALL does); the package records, as its code is
/// run at install time, the environment's `LC_COLLATE`, the session's and
/// `R_DEFAULT_PACKAGES`, which GNU R 4.6.2 gives as `"C" "C" ""` and
/// `"C" "en_US.UTF-8" ""`. It loads and sorts in the session's collation
/// and, after `Sys.setlocale("LC_COLLATE", "C")`, in C's.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn r_cmd_install_runs_in_an_en_us_session() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/locale-path.sh");
    let out = Command::new(&script).output().expect("running scripts/locale-path.sh");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let locpath = std::path::PathBuf::from(String::from_utf8(out.stdout).unwrap().trim_end());
    let dir = db_tree::home_in(&std::env::temp_dir(), "robigo-rt-install-en-us");
    let pkg = dir.join("pkgt");
    for d in [pkg.join("R"), dir.join("lib")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        pkg.join("DESCRIPTION"),
        "Package: pkgt\nVersion: 0.1\nTitle: T\nDescription: T.\nLicense: GPL-2\nAuthor: a\nMaintainer: a <a@b.c>\n",
    )
    .unwrap();
    std::fs::write(pkg.join("NAMESPACE"), "export(f)\n").unwrap();
    std::fs::write(
        pkg.join("R/f.R"),
        "f <- function() sort(c(\"b\", \"A\", \"a\"))\n\
         at_install <- c(Sys.getenv(\"LC_COLLATE\", NA), Sys.getlocale(\"LC_COLLATE\"), \
         Sys.getenv(\"R_DEFAULT_PACKAGES\", NA))\n",
    )
    .unwrap();
    let run_in = |var: &str, args: &[&str]| {
        let mut cmd = front_end(&[(var, std::ffi::OsStr::new("en_US.UTF-8")), ("LOCPATH", locpath.as_os_str())]);
        // (what it tests is the locale and the front end, not the collector:
        // under the gctorture step's modes this test ran past an hour)
        db_tree::without_modes(&mut cmd);
        for v in ["LC_ALL", "LC_COLLATE", "LC_CTYPE", "LC_TIME", "LC_MONETARY", "LC_MESSAGES", "R_ICU_LOCALE"] {
            if v != var {
                cmd.env_remove(v);
            }
        }
        cmd.env_remove("LANG");
        cmd.env(var, "en_US.UTF-8");
        let out = cmd.args(args).current_dir(&dir).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    let run = |args: &[&str]| run_in("LANG", args);
    let session =
        run(&["-e", r#"cat(Sys.getlocale("LC_CTYPE"), Sys.getlocale("LC_COLLATE"), l10n_info()$`UTF-8`, "\n")"#]);
    let at_install = r#"print(pkgt:::at_install)"#;
    let install = run(&["CMD", "INSTALL", "-l", "lib", "pkgt"]);
    let recorded = run(&["-e", &format!(".libPaths(\"lib\"); {at_install}")]);
    let install_all = run_in("LC_ALL", &["CMD", "INSTALL", "-l", "lib", "pkgt"]);
    let recorded_all = run(&["-e", &format!(".libPaths(\"lib\"); {at_install}")]);
    // the package's sort in the session's collation, then in C's after
    // Sys.setlocale (the change INSTALL makes where its front end did not
    // set LC_COLLATE)
    let load = run(&[
        "-e",
        r#"library(pkgt, lib.loc = "lib"); print(f()); invisible(Sys.setlocale("LC_COLLATE", "C")); print(f())"#,
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(session, ("en_US.UTF-8 en_US.UTF-8 TRUE \n".to_owned(), String::new(), Some(0)));
    assert!(install.2 == Some(0) && install.1.ends_with("* DONE (pkgt)\n"), "{install:?}");
    assert!(install_all.2 == Some(0) && install_all.1.ends_with("* DONE (pkgt)\n"), "{install_all:?}");
    assert_eq!(recorded, ("[1] \"C\" \"C\" \"\" \n".to_owned(), String::new(), Some(0)));
    assert_eq!(
        recorded_all,
        ("[1] \"C\"           \"en_US.UTF-8\" \"\"           \n".to_owned(), String::new(), Some(0))
    );
    assert_eq!(load, ("[1] \"a\" \"A\" \"b\"\n[1] \"A\" \"a\" \"b\"\n".to_owned(), String::new(), Some(0)));
}

/// R CMD exports `R_OSTYPE=unix` (src/scripts/Rcmd.in:16-17) for what it
/// runs: a package's `configure` writes it into the package's R code and
/// the package's code records it at install time; GNU R 4.6.2 gives both
/// as `"unix"`. A session outside R CMD has none (NA).
#[test]
fn r_cmd_exports_r_ostype() {
    // (cargo's own scratch directory: the configure script must be
    // executable where it is, and a noexec /tmp would refuse it)
    let dir = db_tree::home_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "robigo-rt-install-ostype");
    let pkg = dir.join("pkgo");
    for d in [pkg.join("R"), dir.join("lib")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        pkg.join("DESCRIPTION"),
        "Package: pkgo\nVersion: 0.1\nTitle: T\nDescription: T.\nLicense: GPL-2\nAuthor: a\nMaintainer: a <a@b.c>\n",
    )
    .unwrap();
    std::fs::write(pkg.join("NAMESPACE"), "export(f)\n").unwrap();
    std::fs::write(pkg.join("configure"), "#!/bin/sh\necho \"configured <- \\\"$R_OSTYPE\\\"\" > R/configured.R\n")
        .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(pkg.join("configure"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        pkg.join("R/f.R"),
        "f <- function() c(configure = configured, install = at_install)\n\
         at_install <- Sys.getenv(\"R_OSTYPE\", NA)\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        let mut cmd = front_end::<&str>(&[]);
        // (the front end's environment is what is tested, not the collector)
        db_tree::without_modes(&mut cmd);
        cmd.env_remove("R_OSTYPE");
        let out = cmd.args(args).current_dir(&dir).output().expect("running robigo-rt");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    // (the status: `_R_INSTALL_NO_DONE_` drops the "* DONE" line; the load
    // below shows what was installed)
    let install = run(&["CMD", "INSTALL", "-l", "lib", "pkgo"]);
    assert_eq!(install.2, Some(0), "{install:?}");
    let recorded = run(&["-e", r#".libPaths("lib"); print(pkgo::f()); print(Sys.getenv("R_OSTYPE", NA))"#]);
    assert_eq!(
        recorded,
        ("configure   install \n   \"unix\"    \"unix\" \n[1] NA\n".to_owned(), String::new(), Some(0))
    );
    // (after the assertions: a failing one leaves the install tree to look at)
    let _ = std::fs::remove_dir_all(&dir);
}

/// sortVector (a factor's levels) raises `Scollate`'s refusal, as `sort`
/// does, rather than ordering the bytes: under `R_ICU_LOCALE=de` (set after
/// startup, then a reset), whose ICU collator robigo does not have.
#[test]
fn sort_vector_raises_a_collation_refusal() {
    let out = db_tree::without_modes(&mut front_end(&[("LC_ALL", "C.UTF-8")]))
        .args([
            "--vanilla",
            "-e",
            r#"invisible(loadNamespace("utils")); Sys.setenv(R_ICU_LOCALE = "de")
               invisible(Sys.setlocale("LC_COLLATE", "C.UTF-8"))
               for (f in list(function(x) levels(utils::type.convert(x, as.is = FALSE)), sort))
                   print(tryCatch(f(c("b", "a")), error = conditionMessage))"#,
        ])
        .output()
        .expect("running robigo-rt");
    let m = "[1] \"robigo: ICU collation in the locale R_ICU_LOCALE names is not implemented yet\"\n";
    assert_eq!(
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()),
        (format!("{m}{m}"), String::new())
    );
}

/// `Rf_sortVector` with one string ICU cannot take (not FCD) among more
/// than twenty, which `isUnsorted` does not reach: GNU R's `ssort2` stops
/// at the first refusal. A comparison that answered `Equal` for the
/// failing pairs only made Rust's `sort_by` panic (not a total order).
#[test]
fn sort_vector_stops_at_the_first_refusal() {
    let out = db_tree::without_modes(&mut front_end(&[("LC_ALL", "C.UTF-8")]))
        .args([
            "--vanilla",
            "-e",
            r#"invisible(loadNamespace("utils"))
               for (k in c(7, 11, 17, 23)) {
                   x <- sprintf("s%02d", (1:40 * k) %% 41); x[20] <- "a\u0301\u0327"
                   print(tryCatch(levels(utils::type.convert(x, as.is = FALSE)), error = conditionMessage))
               }"#,
        ])
        .output()
        .expect("running robigo-rt");
    let m = "[1] \"robigo: ordering strings not in FCD form (ICU collates them unnormalized, ICU4X only normalized) is not implemented yet\"\n";
    assert_eq!(
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()),
        (m.repeat(4), String::new())
    );
}

/// `icuSetCollate(locale = "none")` leaves no collator, so Scollate falls
/// to `strcoll` in LC_COLLATE: with glibc's real en_US.UTF-8 data the
/// cases interleave ("a" "A" "b" "B", GNU R 4.6.2 with `localedef`'s
/// en_US.UTF-8), where bytes put the capitals first. The conformance
/// fixture's en_US.UTF-8 is C.UTF-8's data, so no recording can tell the
/// two apart; this test needs the machine's own en_US.UTF-8.
#[test]
fn icu_none_collates_with_strcoll() {
    let have = std::process::Command::new("locale")
        .arg("-a")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l == "en_US.utf8" || l == "en_US.UTF-8"))
        .unwrap_or(false);
    if !have {
        eprintln!("SKIPPED icu_none_collates_with_strcoll: this machine has no en_US.UTF-8 locale data");
        return;
    }
    let out = db_tree::without_modes(&mut front_end(&[("LC_ALL", "en_US.UTF-8")]))
        .env_remove("LOCPATH")
        .args([
            "--vanilla",
            "-e",
            r#"icuSetCollate(locale = "none"); x <- c("b", "B", "a", "A")
               print(sort(x)); print(x < "B"); print(levels(utils::type.convert(x, as.is = FALSE)))"#,
        ])
        .output()
        .expect("running robigo-rt");
    assert_eq!(
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()),
        (
            "[1] \"a\" \"A\" \"b\" \"B\"\n[1]  TRUE FALSE  TRUE  TRUE\n[1] \"a\" \"A\" \"b\" \"B\"\n".to_owned(),
            String::new()
        )
    );
}
