//! A start's inputs (`ROBIGO_START_INPUTS`, G6 stage 0, #1219): the three
//! canonical `--vanilla` starts record every input they read, a second
//! start with the same inputs compares equal, and each change that must
//! make a start differ (an environment variable, a file, a start-up file
//! that was absent, the working directory, the locale) does.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime};

use robigo_inputs::{Disposition, Entry, Record};

#[path = "common/db_tree.rs"]
mod db_tree;

fn rt_bin() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_robigo-rt")).expect("resolving robigo-rt's path")
}

/// The three canonical starts' `R_DEFAULT_PACKAGES` (`None`: unset, the
/// default six).
const STARTS: [(&str, Option<&str>); 3] =
    [("none", Some("NULL")), ("utils-stats", Some("utils,stats")), ("default", None)];

/// `robigo-rt --vanilla -e 1` (or, not `vanilla`, `--no-echo --restore -e 1`) in `cwd`, with `HOME` `home`, the packages
/// `pkgs`, and `env` on top: none of the runtime's modes, and none of the
/// recorder's variables but what `env` names.
fn start(cwd: &Path, home: &Path, pkgs: Option<&str>, vanilla: bool, env: &[(&str, &str)]) -> Output {
    start_e(cwd, home, pkgs, vanilla, env, "1")
}

/// [`start`] with the expression `expr` for `-e`.
fn start_e(cwd: &Path, home: &Path, pkgs: Option<&str>, vanilla: bool, env: &[(&str, &str)], expr: &str) -> Output {
    let mut cmd = db_tree::command_for(&rt_bin());
    db_tree::without_modes(&mut cmd);
    for v in [
        "R_HOME",
        "R_SHARE_DIR",
        "R_INCLUDE_DIR",
        "R_DOC_DIR",
        "ROBIGO_BOOT_VERBOSE",
        "ROBIGO_RT_BOOT",
        "ROBIGO_START_INPUTS",
        "ROBIGO_START_INPUTS_COMPARE",
        "ROBIGO_START_INPUTS_COMPARE_EXEC",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_COLLATE",
        "LC_TIME",
        "LC_MESSAGES",
        "LC_MONETARY",
        "LC_NUMERIC",
        "TZ",
    ] {
        cmd.env_remove(v);
    }
    cmd.env("HOME", home).env("LC_ALL", "C.UTF-8").current_dir(cwd);
    if let Some(p) = pkgs {
        cmd.env("R_DEFAULT_PACKAGES", p);
    }
    if vanilla {
        cmd.arg("--vanilla");
    } else {
        // (`-e` alone restores no .RData: `--restore` makes the start look
        // for it, as an interactive one does)
        cmd.args(["--no-echo", "--restore"]);
    }
    cmd.args(["-e", expr]);
    cmd.envs(env.iter().copied());
    cmd.output().expect("running robigo-rt")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// A start's record: its boundaries in order, each with its record.
fn read_record(file: &Path) -> Vec<(String, Record)> {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("reading {}: {e}", file.display()));
    robigo_inputs::record::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// The directories one case works in: its own working directory and home.
struct Dirs {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
}

impl Dirs {
    fn new(name: &str) -> Dirs {
        let root = db_tree::unique_dir(&std::env::temp_dir(), &format!("robigo-start-inputs-{name}"));
        let work = root.join("work");
        let home = root.join("home");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&home).unwrap();
        Dirs { root, work, home }
    }
    fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The verdict line the comparing start wrote for `boundary`.
fn verdict(err: &str, boundary: &str) -> String {
    let head = format!("robigo: start inputs {boundary}: ");
    err.lines()
        .find(|l| l.starts_with(&head))
        .unwrap_or_else(|| panic!("no verdict for {boundary} in:\n{err}"))
        .to_string()
}

fn assert_same(err: &str, boundary: &str) {
    let v = verdict(err, boundary);
    assert!(v.contains(": same ("), "{v}\n{err}");
}

/// The comparing start found `boundary` different, naming a changed
/// input whose line contains `what`.
fn assert_differs(err: &str, boundary: &str, what: &str) {
    let v = verdict(err, boundary);
    assert!(v.contains(": differ ("), "{v}\n{err}");
    assert!(
        err.lines().any(|l| (l.starts_with("robigo:   - ") || l.starts_with("robigo:   + ")) && l.contains(what)),
        "no changed input naming {what:?} in:\n{err}"
    );
}

/// Each canonical start records both boundaries, names nothing it cannot
/// compare as blocking, and a second start with the same inputs compares
/// equal and writes the same record.
#[test]
fn the_canonical_starts_compare_equal() {
    for (name, pkgs) in STARTS {
        let d = Dirs::new(name);
        let rec = d.file("rec");
        let o = start(&d.work, &d.home, pkgs, true, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
        assert!(o.status.success(), "{name}: {}", stderr(&o));
        assert_eq!(String::from_utf8_lossy(&o.stdout), "[1] 1\n", "{name}");
        let sections = read_record(&rec);
        let names: Vec<&str> = sections.iter().map(|(b, _)| b.as_str()).collect();
        assert_eq!(names, ["methods", "start"], "{name}");
        for (b, r) in &sections {
            let blocking: Vec<String> = r.entries().iter().filter(|e| e.blocks()).map(Entry::to_line).collect();
            assert!(blocking.is_empty(), "{name} {b}: inputs that cannot be snapshotted:\n{}", blocking.join("\n"));
            // each one the start rebuilds or keeps says how
            for e in r.volatile() {
                if let Entry::Volatile { disposition, .. } = e {
                    assert!(!matches!(disposition, Disposition::Blocks), "{name} {b}: {}", e.to_line());
                }
            }
        }
        let rec2 = d.file("rec2");
        if pkgs == Some("NULL") {
            // `NULL` has no `cmd` or `dlopen` entries: compares equal without opt-in exec.
            let o = start(
                &d.work,
                &d.home,
                pkgs,
                true,
                &[
                    ("ROBIGO_START_INPUTS", rec2.to_str().unwrap()),
                    ("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()),
                ],
            );
            let err = stderr(&o);
            assert!(o.status.success(), "{name}: {err}");
            assert_same(&err, "methods");
            assert_same(&err, "start");
        } else {
            // Without opt-in, recorded `cmd` entries (`utils:::.osVersion()`) are not executed.
            let o_no_exec =
                start(&d.work, &d.home, pkgs, true, &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap())]);
            let err_no_exec = stderr(&o_no_exec);
            assert!(o_no_exec.status.success(), "{name}: {err_no_exec}");
            assert_same(&err_no_exec, "methods");
            assert_differs(&err_no_exec, "start", "cmd ");

            // With explicit opt-in, recorded commands are replayed and both boundaries match.
            let o = start(
                &d.work,
                &d.home,
                pkgs,
                true,
                &[
                    ("ROBIGO_START_INPUTS", rec2.to_str().unwrap()),
                    ("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()),
                    ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1"),
                ],
            );
            let err = stderr(&o);
            assert!(o.status.success(), "{name}: {err}");
            assert_same(&err, "methods");
            assert_same(&err, "start");
        }
        assert_eq!(
            std::fs::read_to_string(&rec).unwrap(),
            std::fs::read_to_string(&rec2).unwrap(),
            "{name}: two starts with the same inputs wrote different records"
        );
    }
}

/// `--vanilla`'s default start against a record, with `env` changed.
fn compare_vanilla(d: &Dirs, rec: &Path, cwd: &Path, env: &[(&str, &str)]) -> String {
    let mut all =
        vec![("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")];
    all.extend_from_slice(env);
    stderr(&start(cwd, &d.home, None, true, &all))
}

/// A recorded environment variable, set or unset, changed; and the locale.
#[test]
fn a_changed_variable_or_locale_differs() {
    let d = Dirs::new("env");
    let rec = d.file("rec");
    let o = start(&d.work, &d.home, None, true, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    let sections = read_record(&rec);
    let start_rec = &sections.iter().find(|(b, _)| b == "start").unwrap().1;
    // a variable the start read and found unset
    let unset = start_rec
        .entries()
        .iter()
        .find_map(|e| match e {
            Entry::Env { name, value: None } if name.starts_with(b"R_") => {
                Some(String::from_utf8(name.clone()).unwrap())
            }
            _ => None,
        })
        .expect("the start reads an unset R_ variable");
    let err = compare_vanilla(&d, &rec, &d.work, &[(&unset, "x")]);
    assert_differs(&err, "start", &unset);
    // one it read set: HOME
    assert!(start_rec.entries().iter().any(|e| matches!(e, Entry::Env { name, value: Some(_) } if name == b"HOME")));
    let other = d.file("home2");
    std::fs::create_dir(&other).unwrap();
    let err = stderr(&start(
        &d.work,
        &other,
        None,
        true,
        &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")],
    ));
    assert_differs(&err, "start", "HOME");
    // the locale
    let err = compare_vanilla(&d, &rec, &d.work, &[("LC_ALL", "C")]);
    assert_differs(&err, "methods", "LC_ALL");
    assert!(err.lines().any(|l| l.starts_with("robigo:   - locale ")), "the locale's own entry differs too:\n{err}");
}

/// A non-vanilla start reads the user's start-up files: each one it found
/// absent, created, makes it differ; so does one it read, touched; and the
/// working directory it looked in, changed.
#[test]
fn a_start_up_file_created_or_touched_or_another_directory_differs() {
    let d = Dirs::new("files");
    let rec = d.file("rec");
    let o = start(&d.work, &d.home, None, false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    let compare = |cwd: &Path| {
        stderr(&start(
            cwd,
            &d.home,
            None,
            false,
            &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")],
        ))
    };
    assert_same(&compare(&d.work), "start");
    for (dir, file) in [(&d.work, ".Rprofile"), (&d.home, ".Rprofile"), (&d.home, ".Renviron"), (&d.work, ".RData")] {
        let p = dir.join(file);
        std::fs::write(&p, "").unwrap();
        let err = compare(&d.work);
        // (an empty .RData does not load: only its presence is the change)
        std::fs::remove_file(&p).unwrap();
        assert_differs(&err, "start", file);
    }
    // another working directory
    let other = d.file("work2");
    std::fs::create_dir(&other).unwrap();
    assert_differs(&compare(&other), "start", "cwd ");

    // a file it read, touched
    let renv = d.home.join(".Renviron");
    std::fs::write(&renv, "ROBIGO_START_INPUTS_TEST=1\n").unwrap();
    let o = start(&d.work, &d.home, None, false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_same(&compare(&d.work), "start");
    let f = std::fs::File::options().write(true).open(&renv).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(10)).unwrap();
    drop(f);
    assert_differs(&compare(&d.work), "start", ".Renviron");
}

/// The command line is an input only of a start that reads it: another
/// `-e` compares equal, unless a start-up file called `commandArgs()`.
#[test]
fn the_command_line_is_an_input_once_commandargs_reads_it() {
    let d = Dirs::new("argv");
    let rec = d.file("rec");
    let record = || {
        let o = start(&d.work, &d.home, None, false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
        assert!(o.status.success(), "{}", stderr(&o));
    };
    let compare_2 = || {
        let o = start_e(
            &d.work,
            &d.home,
            None,
            false,
            &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")],
            "2",
        );
        stderr(&o)
    };
    record();
    assert_same(&compare_2(), "start");
    std::fs::write(d.home.join(".Rprofile"), "invisible(commandArgs())\n").unwrap();
    record();
    let err = compare_2();
    assert_differs(&err, "start", "given argv ");
}

/// `file.info()` hands R code a file's whole `stat`: a start whose profile
/// calls it compares equal while nothing changed, and differs when the
/// file's access time (`touch -a`) or its mode (`chmod`) did. A file the
/// start read before it asked has an access time the start may have moved
/// itself, which no comparison before the start can predict: the start
/// cannot be snapshotted.
#[test]
fn file_info_sees_the_access_time_and_the_mode() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dirs::new("info");
    let rec = d.file("rec");
    let f = d.file("watched");
    std::fs::write(&f, "x\n").unwrap();
    let profile = d.home.join(".Rprofile");
    let fq = format!("{:?}", f.to_str().unwrap());
    let record = || {
        let o = start(&d.work, &d.home, None, false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
        assert!(o.status.success(), "{}", stderr(&o));
    };
    let compare = || {
        stderr(&start(
            &d.work,
            &d.home,
            None,
            false,
            &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")],
        ))
    };
    std::fs::write(&profile, format!("invisible(file.info({fq}))\n")).unwrap();
    record();
    let start_rec = read_record(&rec).into_iter().find(|(b, _)| b == "start").unwrap().1;
    assert!(
        start_rec.entries().iter().any(
            |e| matches!(e, Entry::Owner { path, atime: true, probe: Ok(_) } if path.as_slice() == f.as_os_str().as_encoded_bytes())
        ),
        "no info entry for {}",
        f.display()
    );
    // a second start, nothing changed: the same, twice (the comparison and
    // the start read nothing of the file)
    assert_same(&compare(), "start");
    assert_same(&compare(), "start");
    // touch -a
    let atime = SystemTime::now() + Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_accessed(atime))
        .unwrap();
    assert_differs(&compare(), "start", "watched");
    // chmod
    record();
    assert_same(&compare(), "start");
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_differs(&compare(), "start", "watched");
    // read first, then asked: the access time is the start's own doing
    std::fs::write(&profile, format!("invisible(readLines({fq})); invisible(file.info({fq}))\n")).unwrap();
    record();
    let err = compare();
    let v = verdict(&err, "start");
    assert!(v.contains(": cannot be snapshotted ("), "{v}\n{err}");
    assert!(err.lines().any(|l| l.starts_with("robigo:   ! volatile clock ") && l.contains("watched")), "{err}");
}

/// Whether the tests run as root, whose `access(2)` ignores the mode bits.
fn root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// `file.access(F, 2)` is recorded as the answer R code saw, not as the
/// `stat` and ids `access(2)` answers from (which miss a read-only mount,
/// ACLs, capabilities): a start whose profile asks compares equal while
/// the answer stands, even with the file rewritten, and differs once write
/// permission is taken away.
#[test]
fn file_access_is_compared_by_its_answer() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dirs::new("access");
    let rec = d.file("rec");
    let f = d.file("watched");
    std::fs::write(&f, "x\n").unwrap();
    let fq = format!("{:?}", f.to_str().unwrap());
    std::fs::write(d.home.join(".Rprofile"), format!("invisible(file.access({fq}, 2))\n")).unwrap();
    let o = start(&d.work, &d.home, None, false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    let lines: Vec<String> = read_record(&rec)
        .into_iter()
        .find(|(b, _)| b == "start")
        .unwrap()
        .1
        .entries()
        .iter()
        .map(Entry::to_line)
        .collect();
    let fe = robigo_inputs::record::esc(f.as_os_str().as_encoded_bytes());
    assert!(lines.contains(&format!("test access:2 {fe} 1")), "no access entry for {fe}:\n{}", lines.join("\n"));
    assert!(!lines.iter().any(|l| l.contains(&fe) && !l.starts_with("test ")), "{}", lines.join("\n"));
    let compare = || {
        stderr(&start(
            &d.work,
            &d.home,
            None,
            false,
            &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()), ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1")],
        ))
    };
    assert_same(&compare(), "start");
    // rewritten: its size and times changed, the answer did not
    std::fs::write(&f, "a longer line\n").unwrap();
    assert_same(&compare(), "start");
    if root() {
        return;
    }
    // chmod a-w
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert_differs(&compare(), "start", "test access:2 ");
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_same(&compare(), "start");
}

/// With `TMPDIR` set, `R_isWriteableDir(TMPDIR)` is recorded as its answer:
/// the session directory the start makes there moves the directory's
/// times, which are no input, so a start compares equal with its own
/// record; the directory made read-only differs.
#[test]
fn a_start_with_tmpdir_compares_equal_with_its_own_record() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dirs::new("tmpdir");
    let rec = d.file("rec");
    let tmp = d.file("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let t = tmp.to_str().unwrap();
    let o = start(&d.work, &d.home, None, true, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap()), ("TMPDIR", t)]);
    assert!(o.status.success(), "{}", stderr(&o));
    let lines: Vec<String> = read_record(&rec)
        .into_iter()
        .find(|(b, _)| b == "start")
        .unwrap()
        .1
        .entries()
        .iter()
        .map(Entry::to_line)
        .collect();
    let te = robigo_inputs::record::esc(tmp.as_os_str().as_encoded_bytes());
    assert!(lines.contains(&format!("test writeable-dir {te} 1")), "{}", lines.join("\n"));
    let compare = || {
        let o = start(
            &d.work,
            &d.home,
            None,
            true,
            &[
                ("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap()),
                ("ROBIGO_START_INPUTS_COMPARE_EXEC", "1"),
                ("TMPDIR", t),
            ],
        );
        stderr(&o)
    };
    let err = compare();
    assert_same(&err, "methods");
    assert_same(&err, "start");
    if root() {
        return;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = compare();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_differs(&err, "start", "test writeable-dir ");
}

/// Comparing against an untrusted record file must NOT execute recorded `cmd`
/// entries unless `ROBIGO_START_INPUTS_COMPARE_EXEC=1` is explicitly set.
#[test]
fn untrusted_record_command_is_not_executed_without_opt_in() {
    let d = Dirs::new("noexec");
    let rec = d.file("evil.rec");
    let sentinel = d.file("pwned");
    let cmd = format!("touch {}", sentinel.display());
    let mut r = Record::new();
    r.add(Entry::Command { cmd: cmd.into_bytes(), intern: false, status: 0, output: (0, 0) });
    std::fs::write(&rec, robigo_inputs::record::to_text(&[("start".to_string(), r)])).unwrap();
    let o = start(&d.work, &d.home, Some("NULL"), true, &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap())]);
    let err = stderr(&o);
    assert!(o.status.success(), "{err}");
    assert!(!sentinel.exists(), "untrusted record command must not execute without opt-in");
    assert_differs(&err, "start", "recorded%20command");
}

/// `file.copy()` tests destination existence using a `test` entry rather than
/// recording a full `stat` entry for the destination path.
#[test]
fn file_copy_destination_checks_record_test_entries_not_stat() {
    let d = Dirs::new("filecopy");
    let rec = d.file("rec");
    let src = d.file("src.txt");
    let dst_dir = d.file("dst");
    std::fs::create_dir(&dst_dir).unwrap();
    let dst = dst_dir.join("src.txt");
    std::fs::write(&src, "hello\n").unwrap();
    std::fs::write(&dst, "existing\n").unwrap();
    let sq = format!("{:?}", src.to_str().unwrap());
    let dq = format!("{:?}", dst_dir.to_str().unwrap());
    std::fs::write(d.home.join(".Rprofile"), format!("invisible(file.copy({sq}, {dq}, overwrite = FALSE))\n")).unwrap();
    let o = start(&d.work, &d.home, Some("NULL"), false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    let lines: Vec<String> = read_record(&rec)
        .into_iter()
        .find(|(b, _)| b == "start")
        .unwrap()
        .1
        .entries()
        .iter()
        .map(Entry::to_line)
        .collect();
    let de = robigo_inputs::record::esc(dst.as_os_str().as_encoded_bytes());
    assert!(lines.contains(&format!("test exists {de} 1")), "missing test exists for {de}:\n{}", lines.join("\n"));
    assert!(
        !lines.iter().any(|l| l.starts_with(&format!("file {de} "))),
        "destination should not record full stat:\n{}",
        lines.join("\n")
    );
}

/// A start whose `.Renviron` sets a locale variable compares equal with its
/// own record (record-side and compare-side env_written filtering agree).
#[test]
fn renviron_locale_variable_compares_equal() {
    let d = Dirs::new("renv-locale");
    let rec = d.file("rec");
    std::fs::write(d.home.join(".Renviron"), "LC_TIME=C\n").unwrap();
    let o = start(&d.work, &d.home, Some("NULL"), false, &[("ROBIGO_START_INPUTS", rec.to_str().unwrap())]);
    assert!(o.status.success(), "{}", stderr(&o));
    let o = start(&d.work, &d.home, Some("NULL"), false, &[("ROBIGO_START_INPUTS_COMPARE", rec.to_str().unwrap())]);
    let err = stderr(&o);
    assert!(o.status.success(), "{err}");
    assert_same(&err, "methods");
    assert_same(&err, "start");
}
