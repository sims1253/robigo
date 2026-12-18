//! A session for the C API's tests: an isolate with the evaluator and the
//! C API, its console captured, and `tests/support/capi_test.c` loaded:
//! built once per test binary with `cc -fPIC -shared` against GNU R's public
//! headers, robigo's `Rinternals.h` in front, as a package is.
//!
//! A [`Session::new`] has base, started GNU R's way ([`robigo_rtapi::boot`]:
//! base's database tree of cargo's robigo-rt, the system profile and the
//! rest of the start, the JIT's start), and so only in a process of its own:
//! the start writes the process environment (the Renviron files, the system
//! profile's `Sys.setenv`), which no test may do while libtest runs others
//! beside it. A test that needs one is wrapped in [`booted`], which runs it
//! again alone in a child of the test binary (the council's ruling 3 on
//! deleting M1's loader, 2026-11-29). A [`Session::bare`] has no base and
//! runs anywhere.

#![allow(dead_code)]

#[path = "db_tree.rs"]
pub mod db_tree;

use robigo_rt::Profile;
use robigo_rtcore::{Console, Cx, OwnedIsolate, RError, Ref, SharedBuf, View};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The repository root.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// The pinned GNU R tree (`scripts/r-src.sh`; `ROBIGO_RSRC` overrides).
pub fn rsrc() -> PathBuf {
    robigo_rt::base::source_dir().unwrap_or_else(|e| panic!("{e} (run scripts/r-src.sh)"))
}

/// Directory containing the staged `robigo_layout.h` written by `build.rs`.
fn layout_include() -> PathBuf {
    Path::new(env!("OUT_DIR")).join("include")
}

/// The include path a package is built with.
pub fn include_flags() -> Vec<String> {
    let r = root();
    vec![
        format!("-I{}", r.join("crates/robigo-rtapi/include").display()),
        format!("-I{}", r.join("crates/robigo-rtcore/include").display()),
        // robigo_layout.h, staged from robigo-heap's build (Defn.h reads it)
        format!("-I{}", layout_include().display()),
        format!("-I{}", rsrc().join("src/include").display()),
    ]
}

/// `tests/support/capi_test.c` built into a shared object, named by what
/// goes into it (the source, robigo's headers, the flags): the test
/// binaries' processes and later runs reuse one file, and a change builds
/// a new one.
pub fn support_so() -> &'static Path {
    static SO: OnceLock<PathBuf> = OnceLock::new();
    SO.get_or_init(|| {
        let src = root().join("crates/robigo-rtapi/tests/support/capi_test.c");
        let key = support_key(&src, &[]);
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("capi_test-{key:016x}.so"));
        build_support(&src, &[], &out);
        out
    })
}

/// `tests/support/<src>` built with `defines` (`-D...` flags) into
/// `<name>.so`, in a directory named by what goes into it: `dyn.load` names
/// an object by its file (`R_init_<name>`), so the name is the file's.
pub fn support_object(src: &str, name: &str, defines: &[&str]) -> PathBuf {
    let src = root().join("crates/robigo-rtapi/tests/support").join(src);
    let defines: Vec<String> = defines.iter().map(|d| d.to_string()).collect();
    let key = support_key(&src, &defines);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("capi_test-{name}-{key:016x}"));
    // (made in build_support, under the lock: another test's cleanup, made
    // under it too, would otherwise see the new directory empty and remove it)
    let out = dir.join(format!("{name}.so"));
    build_support(&src, &defines, &out);
    out
}

/// The compiler's own arguments, before the output's name.
const CC_ARGS: [&str; 4] = ["-fPIC", "-shared", "-O1", "-g"];

/// What a support object is built from, hashed: the source, robigo's
/// headers, the flags, the compiler (as named and as it reports itself) and
/// the pinned GNU R tree whose headers the flags name (its stamp).
fn support_key(src: &Path, extra: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let flags = include_flags();
    let mut h = std::hash::DefaultHasher::new();
    let mut inputs = vec![src.to_path_buf()];
    let layout = layout_include();
    for dir in [root().join("crates/robigo-rtapi/include"), root().join("crates/robigo-rtcore/include"), layout] {
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(&dir).expect("reading robigo's headers").map(|e| e.unwrap().path()).collect();
        files.sort();
        inputs.extend(files);
    }
    for f in &inputs {
        std::fs::read(f).unwrap_or_else(|e| panic!("reading {}: {e}", f.display())).hash(&mut h);
    }
    flags.hash(&mut h);
    extra.hash(&mut h);
    CC_ARGS.hash(&mut h);
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    cc.hash(&mut h);
    let version = std::process::Command::new(&cc).arg("--version").output().expect("running cc --version");
    version.stdout.hash(&mut h);
    std::fs::read(rsrc().join(".rsrc-pinned")).unwrap_or_default().hash(&mut h);
    h.finish()
}

/// Build `src` with `extra` flags into `out` unless it is there.
fn build_support(src: &Path, extra: &[String], out: &Path) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    // the lookup, the refresh, a build and the cleanup under one lock of
    // the directory's, which other processes take for theirs: a cleanup
    // never removes an object between another run's lookup and refresh
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("capi_test.lock"))
        .expect("opening the support objects' lock");
    lock.lock().expect("locking the support objects");
    std::fs::create_dir_all(out.parent().expect("a support object's directory"))
        .expect("making a support object's directory");
    if out.exists() {
        // each use dates the object (before it is loaded): the cleanup
        // below removes only what no run has used for a day
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(out) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    } else {
        // (built under a name of this process's, then renamed: another
        // process may build the same object at once)
        let tmp = PathBuf::from(format!("{}.{}", out.display(), std::process::id()));
        let st = std::process::Command::new(&cc)
            .args(CC_ARGS)
            .arg("-o")
            .arg(&tmp)
            .args(include_flags())
            .args(extra)
            .arg(src)
            .status()
            .expect("running cc");
        assert!(st.success(), "building {}", src.display());
        // (a rename that fails while another process's identical object
        // is in place leaves a usable one)
        if let Err(e) = std::fs::rename(&tmp, out) {
            let _ = std::fs::remove_file(&tmp);
            assert!(out.exists(), "renaming {}: {e}", tmp.display());
        }
        remove_stale_objects(dir, out);
    }
    drop(lock);
}

/// The support objects of other keys that no run has used for a day
/// removed, once a new one is built (under the directory's lock): the
/// directory is the target directory's, which checkouts share, and a run
/// dates the object it uses, under the lock, before loading it, so an
/// object another checkout uses stays. A directory of [`support_object`]'s
/// goes with its object.
pub fn remove_stale_objects(dir: &Path, keep: &Path) {
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let old = |p: &Path| {
        std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > day)
    };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if p == keep || keep.starts_with(&p) || !name.starts_with("capi_test-") {
            continue;
        }
        if p.is_dir() {
            let objects: Vec<PathBuf> =
                std::fs::read_dir(&p).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
            // (an empty directory is dated by itself: `all` of none is true,
            // and a directory made a moment ago must stay)
            let stale = if objects.is_empty() { old(&p) } else { objects.iter().all(|o| old(o)) };
            if stale {
                let _ = std::fs::remove_dir_all(&p);
            }
        } else if old(&p) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// `p` as an R string literal: a path that is UTF-8 and has no control
/// character (one that is not would be another path, or no literal).
pub fn lit(p: &Path) -> String {
    let s = p.to_str().unwrap_or_else(|| panic!("lit: {} is not UTF-8", p.display()));
    assert!(!s.chars().any(char::is_control), "lit: {s:?} has a control character");
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A described value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Real(Vec<f64>),
    Int(Vec<i32>),
    Lgl(Vec<i32>),
    Str(Vec<String>),
    List(Vec<Val>),
    Other(u8),
}

pub fn describe(x: Ref<'_>) -> Val {
    match x.view() {
        View::Null => Val::Null,
        View::Real(v) => Val::Real(v.as_slice().unwrap().to_vec()),
        View::Int(v) => Val::Int(v.as_slice().unwrap().to_vec()),
        View::Lgl(v) => Val::Lgl(v.as_slice().unwrap().iter().map(|l| l.0).collect()),
        View::Str(v) => {
            Val::Str(v.as_slice().unwrap().iter().map(|c| String::from_utf8_lossy(c.bytes()).into_owned()).collect())
        }
        View::List(v) => Val::List(v.as_slice().unwrap().iter().map(|&e| describe(e)).collect()),
        _ => Val::Other(x.sexptype()),
    }
}

pub fn int(x: i32) -> Val {
    Val::Int(vec![x])
}

pub fn str1(x: &str) -> Val {
    Val::Str(vec![x.to_owned()])
}

/// The message of the pending error `e`.
pub fn peek_message(cx: &Cx, e: &RError) -> String {
    let (v, _, _) = cx.exit_objects(e);
    match v.as_vector::<robigo_rtcore::Char<'_>>() {
        Some(s) if s.len() == 1 => String::from_utf8_lossy(s.get(0).bytes()).into_owned(),
        _ => format!("<exit {:?}>", cx.exit_info(e)),
    }
}

// ---- booted children ---------------------------------------------------------

/// The variable that makes a process a child of [`booted`]: its value is
/// the one test the child runs. A test binary started from that child for
/// another test (capi.rs's death tests) does not take itself for one, and
/// the child's other children (cc) are no test binaries.
const BOOTED: &str = "ROBIGO_RTAPI_BOOTED";

/// The variable that names, in a child of [`booted`], the `R_HOME` tree the
/// parent made: base's database tree of cargo's robigo-rt.
const BOOT_HOME: &str = "ROBIGO_RTAPI_BOOT_HOME";

/// The variable that names, in a child of [`booted`], the process that
/// started it: a process whose parent is another (a descendant that
/// inherited the markers) is no child of [`booted`].
const BOOTED_BY: &str = "ROBIGO_RTAPI_BOOTED_BY";

/// The variables whose values are paths the parent's working directory
/// resolves (the compiler's too: the support objects are built in the
/// child), made absolute for the child, which runs in a private home
/// ([`for_child`]).
const PATH_VARS: &[&str] = &[
    "ROBIGO_ORACLE_LIBRARY",
    "ROBIGO_BC_CROSSCHECK_REPORT",
    "ROBIGO_RSRC",
    "ROBIGO_RESEARCH_CACHE",
    "ROBIGO_GC_FREEZE_CHECK_REPORT",
    "ROBIGO_GC_PIN_REPORT",
    "CC",
];

/// `var`'s value `v` as the child must see it to mean what it means here:
/// a path made absolute against this process's working directory. Values
/// that are no path stay: an empty report (none, the default), and
/// ROBIGO_GC_PIN_REPORT's `0` (off) and `1` (to stderr: diag.rs). An empty
/// directory (ROBIGO_ORACLE_LIBRARY, ROBIGO_RSRC, ROBIGO_RESEARCH_CACHE)
/// names the working directory (its readers join onto it), so it becomes
/// this one. `CC` is a path only with a `/` in it; a bare name is looked up
/// in PATH, as here.
fn for_child(var: &str, v: std::ffi::OsString) -> std::ffi::OsString {
    let cwd = || std::env::current_dir().expect("the working directory").into_os_string();
    match (var, v.to_str()) {
        ("ROBIGO_ORACLE_LIBRARY" | "ROBIGO_RSRC" | "ROBIGO_RESEARCH_CACHE", Some("")) => cwd(),
        (_, Some("")) => v,
        ("ROBIGO_GC_PIN_REPORT", Some("0" | "1")) => v,
        ("CC", _) if !db_tree::cc_is_path(&v) => v,
        _ => std::path::absolute(&v).expect("an absolute path").into_os_string(),
    }
}

/// A directory removed when this goes, a panic's unwinding included.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How long a child of [`booted`] may run before it is killed with its
/// process group and reported as hung: well below every CI job that runs
/// these tests (the rt job's 28 minutes is the shortest), so a hang reports
/// its child's output before the runner kills the job, and far above the
/// longest child measured (rdb_crosscheck's compiles of base's closures,
/// about 20 s on the quick profile; a tortured boot without
/// `ROBIGO_TORTURE_AFTER_START` takes seconds per session).
const CHILD_SECS: u64 = 600;

/// The running test's name: libtest runs every test on a thread named for
/// it, whatever `--test-threads` (library/test's `run_test`), and its main
/// thread waits for it.
pub fn this_test() -> String {
    match std::thread::current().name() {
        Some(n) if n != "main" => n.to_owned(),
        n => panic!("robigo: a booted test runs on the thread libtest names for it, not on {n:?}"),
    }
}

/// Run the calling test's body `f` with base started GNU R's way: in this
/// process when it is the test's own child (the marker names this test),
/// else in that child, which this starts: the test binary again with
/// `--exact NAME --test-threads=1 --nocapture`, in a process group of its
/// own, killed with its children after [`CHILD_SECS`], its output relayed
/// (shown on a failure, or with `--nocapture`). The child's environment is
/// set here, on its command: base's database tree of cargo's robigo-rt
/// (made once per test process, [`db_tree::ensure_db_tree`], and named to
/// the child), `R_HOME` and its directories as the front end exports them
/// (`boot::export_r_home`), the conformance cases' settings
/// (`R_DEFAULT_PACKAGES=NULL`, `LANGUAGE=en`, `C.UTF-8`, UTC; robigo-
/// conformance's `command`), none of the user's start-up variables, a
/// private `HOME`, also its working directory ([`db_tree::command_in`]).
/// The observation modes stay: a step's torture applies to the child.
pub fn booted(f: impl FnOnce()) {
    let name = this_test();
    if in_booted_child(&name) {
        f();
    } else {
        run_child(&name);
    }
}

/// Whether this process is the child [`booted`] started for test `name`,
/// and runs that one test alone: the marker names the test, the process
/// that started it is this one's parent, and its arguments are exactly
/// those [`run_child`] gave (so libtest runs this test and no other, on
/// one test thread: the condition the environment's writes rest on).
fn in_booted_child(name: &str) -> bool {
    let parent = std::os::unix::process::parent_id().to_string();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::env::var_os(BOOTED).is_some_and(|v| v == name)
        && std::env::var_os(BOOTED_BY).is_some_and(|v| v == parent.as_str())
        && args == ["--exact", name, "--test-threads=1", "--nocapture"]
}

/// The tree a [`Session::new`] starts from; panics outside a child of
/// [`booted`] (or on another thread than its test's).
fn boot_home() -> PathBuf {
    let name = this_test();
    assert!(
        in_booted_child(&name),
        "robigo: Session::new starts base, which writes the process environment: it runs only in a child \
         process of its own test; wrap the body of `{name}` in common::booted(|| ...)"
    );
    PathBuf::from(std::env::var_os(BOOT_HOME).expect("robigo: a booted child without its tree"))
}

fn run_child(name: &str) {
    use std::os::unix::process::CommandExt;
    let checkout = db_tree::ensure_db_tree(Path::new(env!("CARGO_BIN_EXE_robigo-rt")));
    let home = checkout.join(".robigo/rt-home-db");
    let exe = std::env::current_exe().expect("the test binary");
    // (in a directory of its own: a fixed name in the temporary directory
    // could meet another run's)
    let logs = RemoveOnDrop(db_tree::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "booted-log"));
    let log = logs.0.join("out.log");
    let out = std::fs::File::create(&log).expect("the booted test's log");
    let err = out.try_clone().expect("the booted test's log");
    let mut cmd = db_tree::command_in(&exe, &checkout);
    cmd.args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(BOOTED, name)
        .env(BOOTED_BY, std::process::id().to_string())
        .env(BOOT_HOME, &home)
        // (boot::export_r_home's, which prepare_env makes again: the same)
        .env("R_HOME", &home)
        .env("R_SHARE_DIR", home.join("share"))
        .env("R_INCLUDE_DIR", home.join("include"))
        .env("R_DOC_DIR", home.join("doc"))
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("TZDIR")
        .current_dir(db_tree::private_home());
    for var in PATH_VARS {
        if let Some(v) = std::env::var_os(var) {
            cmd.env(var, for_child(var, v));
        }
    }
    cmd.process_group(0).stdin(std::process::Stdio::null()).stdout(out).stderr(err);
    let mut child = cmd.spawn().expect("the booted test's process");
    let pid = child.id() as i32;
    // the leader's end observed without reaping it (waitid's WNOWAIT): its
    // zombie keeps the group's id, so the kill below cannot reach a group
    // that reused it (robigo-rtcore's fork_tests.rs `isolated`)
    let until = Instant::now() + Duration::from_secs(CHILD_SECS);
    let ended = loop {
        // SAFETY: a zeroed siginfo is plain data, valid as an out-argument.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: P_PID of our own child, not reaped (WNOWAIT); `info` a
        // live out-argument.
        let r = unsafe {
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT | libc::WNOHANG)
        };
        // SAFETY: waitid filled `info` when it returned 0.
        if r == 0 && unsafe { info.si_pid() } == pid {
            break true;
        }
        if r != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            panic!("{name}: waitid: {}", std::io::Error::last_os_error());
        }
        if Instant::now() >= until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // the group's other members (what the test left running), killed, as is
    // the leader if it did not end; only then the leader reaped
    let others = group_members(pid);
    if !ended || !others.is_empty() {
        // SAFETY: our own process group, its id held by the unreaped leader.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let status = child.wait().expect("the booted test's status");
    // (bytes: a child's output need not be UTF-8)
    let bytes = std::fs::read(&log).unwrap_or_else(|e| panic!("{name}: reading its output {}: {e}", log.display()));
    let text = String::from_utf8_lossy(&bytes).into_owned();
    drop(logs);
    assert!(ended, "{name}: no end in {CHILD_SECS} s in its own process; its output:\n{text}");
    assert!(status.success(), "{name} failed in its own process ({status}); its output:\n{text}");
    // (libtest's summary of the one test: an exact name that matched none
    // says "0 passed")
    assert!(text.contains("test result: ok."), "{name}: its own process reported no passing run:\n{text}");
    assert!(text.contains("1 passed; 0 failed"), "{name}: its own process ran no such test:\n{text}");
    assert!(others.is_empty(), "{name}: processes {others:?} of its group outlived it");
    print!("{text}");
}

/// The processes of process group `pgid` other than `pgid` itself, from
/// `/proc/<pid>/stat` (its 5th field).
fn group_members(pgid: i32) -> Vec<i32> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if pid == pgid {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // after the command's closing parenthesis: state, ppid, pgrp
        let fields: Vec<&str> = stat.rsplit_once(')').map_or("", |(_, r)| r).split_whitespace().collect();
        if fields.get(2).and_then(|g| g.parse::<i32>().ok()) == Some(pgid) {
            out.push(pid);
        }
    }
    out
}

/// The front end's environment for a start from `home`
/// (`boot::prepare_env`: `R_HOME` and its directories, the system, site
/// and user Renviron files), once per process, before its first isolate.
fn prepare_env_once(home: &Path) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        // SAFETY: prepare_env's contract, that no other thread reads or
        // writes the environment meanwhile. This process is a child of
        // `booted` (boot_home checked its marker, its parent and its
        // arguments), which runs one test
        // (`--exact NAME --test-threads=1`): libtest runs it on a thread of
        // its own, this one, and its main thread waits in a channel's
        // `recv` until the test ends (library/test's run_tests, its
        // concurrency-1 loop), reading nothing; the Rust runtime starts no
        // thread. The threads the booted tests start come after their
        // Session::new: dynload.rs's `handshake` thread, which reads clib's
        // lock (`env_lock_is_free`), never the environment. (capi.rs's
        // `child_export_without_isolate` thread is in a test that boots
        // nothing.) The support objects the sessions load start none.
        unsafe { robigo_rtapi::boot::prepare_env(home, true) }
    });
}

pub struct Session {
    pub iso: OwnedIsolate,
    pub out: SharedBuf,
    pub err: SharedBuf,
}

impl Session {
    /// A session in profile `p` with base started as robigo-rt starts it
    /// for an Rscript (`--no-echo --no-restore`, not interactive; the
    /// binary's `run`, its `boot::start` options) from base's database
    /// tree, and the support library loaded. Only in a child of
    /// [`booted`] (it panics elsewhere). `ROBIGO_TORTURE_AFTER_START=1`
    /// holds the environment's torture through the start, as the binary
    /// holds it (rt-ci's torture steps set it): the start is tortured
    /// otherwise, as GNU R's is.
    pub fn new(p: Profile) -> Session {
        Session::start(Some(p))
    }

    /// [`Session::new`] whose profiles are GNU R's JIT decisions (none
    /// forced), as the binary's.
    pub fn jit() -> Session {
        Session::start(None)
    }

    fn start(p: Option<Profile>) -> Session {
        let home = boot_home();
        prepare_env_once(&home);
        if let Err(m) = robigo_rt::torture_after_start_check() {
            panic!("robigo-rt: {m}");
        }
        let mut iso = OwnedIsolate::new();
        // SAFETY: EnvWrites::assume's contract, for this process (a child
        // of `booted`, boot_home checked): the writes happen on this thread,
        // the test's. Of the process's other threads, libtest's main thread
        // waits in `recv` for the test's end and reads nothing; dynload.rs's
        // `handshake` thread reads clib's lock only, never the environment;
        // no other test runs here. A test's isolates live one at a time (a
        // Session per profile, each dropped before the next), and on a glibc
        // older than 2.41 clib's writer refuses a write while several live.
        // The support objects (tests/support/*.c) start no threads.
        iso.grant_env_writes(unsafe { robigo_rtcore::clib::EnvWrites::assume() });
        let (console, out, err) = Console::capture();
        let cx = iso.cx();
        // (the binary's order: the hold before the start allocates)
        if robigo_heap::torture_after_start_from_env() {
            cx.hold_torture_until_armed();
        }
        cx.replace_console(console);
        // the binary's setup before boot::start (robigo-rtapi's main.rs run)
        let loc = robigo_rtcore::clib::env_locale();
        let utf8 = if loc.codeset.eq_ignore_ascii_case(b"UTF-8") {
            true
        } else if loc.codeset == b"ANSI_X3.4-1968" {
            false
        } else {
            panic!("robigo-rt: a locale whose codeset is '{}'", String::from_utf8_lossy(&loc.codeset))
        };
        cx.set_locale(robigo_rtcore::Locale { utf8, ..robigo_rtcore::Locale::default() });
        cx.set_startup_locale_names(loc.names);
        cx.set_no_echo(true);
        cx.set_quiet(true);
        robigo_rtbuiltins::sysutils::seed_rand();
        robigo_rtbuiltins::sysutils::init_temp_dir(cx, true).unwrap_or_else(|m| panic!("Fatal error: {m}"));
        robigo_rt::install_with(cx, p);
        robigo_rtbuiltins::sysutils::set_interactive(cx, false);
        robigo_rtapi::install(cx);
        let o =
            robigo_rtapi::boot::Opts { site_file: true, init_file: true, restore: false, failed_locales: loc.failed };
        let started = robigo_rtapi::boot::start(cx, &home, o);
        cx.flush_console();
        let (o, e) = (out.take(), err.take());
        // (a start that wrote anything, a warning say, is no clean start)
        if started != Ok(robigo_rtapi::boot::Started::Ready) || !o.is_empty() || !e.is_empty() {
            panic!(
                "starting R from {}: {started:?}; its console:\n{}{}",
                home.display(),
                String::from_utf8_lossy(&o),
                String::from_utf8_lossy(&e)
            );
        }
        let mut s = Session { iso, out, err };
        // (the path as an R string literal)
        s.val(&format!("invisible(dyn.load({}))", lit(support_so())));
        // (the library's log is per thread: a test that failed before it
        // read the log must not leave entries for the next one)
        s.val("invisible(.Call(\"rt_log_take\"))");
        s
    }

    /// A session in profile `p` without base (the evaluator, its
    /// primitives and internals, and the C API), the support library loaded
    /// through `.Internal(dyn.load(...))`: anywhere, several at once. Its
    /// isolate is not given the process environment.
    pub fn bare(p: Profile) -> Session {
        let mut iso = OwnedIsolate::new();
        let (console, out, err) = Console::capture();
        let cx = iso.cx();
        cx.replace_console(console);
        robigo_rt::install_with(cx, Some(p));
        robigo_rtapi::install(cx);
        let mut s = Session { iso, out, err };
        s.val(&format!(".Internal(dyn.load({}, TRUE, TRUE, \"\"))", lit(support_so())));
        s.val(".Call(\"rt_log_take\")");
        s
    }

    pub fn cx(&mut self) -> &mut Cx {
        self.iso.cx()
    }

    /// [`run_in`] this session's isolate.
    pub fn run(&mut self, src: &str) -> Result<Val, String> {
        run_in(self.iso.cx(), src)
    }

    pub fn val(&mut self, src: &str) -> Val {
        match self.run(src) {
            Ok(v) => v,
            Err(m) => panic!("R error: {m}\nin:\n{src}"),
        }
    }

    pub fn err(&mut self, src: &str) -> String {
        match self.run(src) {
            Ok(v) => panic!("no error, value {v:?}\nin:\n{src}"),
            Err(m) => m,
        }
    }

    /// What the support library logged since the last call (`rt_log_take`).
    pub fn log(&mut self) -> Vec<String> {
        match self.val(".Call(\"rt_log_take\")") {
            Val::Str(v) => v[0].split(';').filter(|s| !s.is_empty()).map(str::to_owned).collect(),
            v => panic!("rt_log_take returned {v:?}"),
        }
    }

    /// The console's output stream since the last call.
    pub fn stdout(&mut self) -> String {
        self.iso.cx().flush_console();
        String::from_utf8_lossy(&self.out.take()).into_owned()
    }

    /// The console's error stream since the last call.
    pub fn stderr(&mut self) -> String {
        self.iso.cx().flush_console();
        String::from_utf8_lossy(&self.err.take()).into_owned()
    }
}

/// Evaluate every expression of `src` in `cx`'s global environment, each in
/// a top-level context as the REPL does: the last value, or the first
/// error's message. ([`Session::run`]; with a `Cx`, inside a test's own
/// scope.)
pub fn run_in(cx: &mut Cx, src: &str) -> Result<Val, String> {
    cx.scope(|cx, s| {
        let ex = s.out(cx);
        let exr = ex.root();
        if let Err(e) = robigo_rt::lower::parse(cx, src, ex) {
            let m = peek_message(cx, &e);
            cx.resolve_exit(e, None);
            return Err(m);
        }
        let n = exr.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let mut last = None;
        for i in 0..n {
            let e = s.root(cx, exr.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
            let o = s.out(cx);
            let or = o.root();
            let mut msg = None;
            let done = cx
                .toplevel(g, base, |cx| match robigo_rt::eval(cx, e, g, o) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        msg = Some(peek_message(cx, &e));
                        Err(e)
                    }
                })
                .expect("an exit that passed the top level");
            if !done {
                return Err(msg.unwrap_or_default());
            }
            last = Some(or);
        }
        Ok(last.map_or(Val::Null, |r| describe(r.bind(cx))))
    })
}
