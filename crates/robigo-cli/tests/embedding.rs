//! libR.so: programs that embed R (docs/distribution.md, "Run R", "In
//! process"; docs/verification.md, "Embedding").
//!
//! robigo-libr is a dev-dependency (`crate-type = ["rlib", "cdylib"]`), so
//! cargo builds its `cdylib` (`librobigo_libr.so`) next to this test and we
//! stage it directly as `libR.so`. The cases (tests/embedding/cases) are GNU R
//! 4.6.2's tests/Embedding
//! programs, compiled from its sources (scripts/r-src.sh) against the R
//! headers the database tree installs for packages, and two of this
//! repository's: evalargs.c, which loads a package with C code installed
//! by `robigo CMD INSTALL`, and dlopen.c, which loads libR.so the way rpy2
//! does (dlopen with RTLD_LOCAL, no headers, the console through
//! ptr_R_WriteConsoleEx). Each runs like tests/embedding/run-case.py runs
//! GNU R's for tests/embedding/record.sh, and its output must be GNU R's
//! (tests/embedding/expected).

// (Linux only: scripts/libr.sh links an ELF libR.so; Cargo.toml's
// dev-dependencies for it are Linux's)
#![cfg(target_os = "linux")]

mod common;

use robigo_libr as _;

use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// What the cases share: libR.so, the compiled programs, the R_HOME tree,
/// and the library embedpkg is installed in.
struct Fixture {
    lib: PathBuf,
    bin: PathBuf,
    home: PathBuf,
    pkglib: PathBuf,
    work: PathBuf,
    /// GNU R's tests/Embedding, for error.R and foo.R
    gnur: PathBuf,
}

const GNUR_PROGRAMS: &[&str] = &["Rtest", "RNamedCall", "RParseEval", "Rpackage", "Rerror", "Rplot", "Rpostscript"];

fn here() -> PathBuf {
    common::root().join("tests/embedding")
}

/// robigo-libr's Cargo-built `cdylib` among this test's dependencies (the
/// newest, as a rebuild leaves the old one): beside the test in cargo's `deps`
/// layout, or in `target/<profile>/librobigo_libr.so`.
fn cdylib() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let mut dirs = vec![exe.parent().unwrap().to_path_buf()];
    if let Some(parent) = exe.parent().and_then(Path::parent) {
        dirs.push(parent.to_path_buf());
    }
    if let Some(build) = exe.ancestors().find(|a| a.file_name().is_some_and(|n| n == "build")) {
        if let Ok(rd) = std::fs::read_dir(build.join("robigo-libr")) {
            dirs.extend(rd.filter_map(Result::ok).map(|e| e.path().join("out")));
        }
    }
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            (n == "librobigo_libr.so" || n.starts_with("librobigo_libr-")) && n.ends_with(".so")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
        .unwrap_or_else(|| {
            panic!("no librobigo_libr*.so near {} (robigo-libr is a cdylib dev-dependency)", exe.display())
        })
}

fn run(cmd: &mut Command, what: &str) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{what} failed ({}):\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn cc() -> Command {
    Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
}

fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        let root = common::root();
        let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("embedding");
        let _ = std::fs::remove_dir_all(&work);
        let (lib, bin, pkglib) = (work.join("lib"), work.join("bin"), work.join("pkglib"));
        for d in [&lib, &bin, &pkglib] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::copy(cdylib(), lib.join("libR.so")).expect("staging Cargo-built librobigo_libr.so as libR.so");
        let checkout = common::ensure_db_tree(&common::robigo_bin());
        let home = checkout.join(".robigo/rt-home-db");
        let rsrc = run(&mut Command::new(root.join("scripts/r-src.sh")), "scripts/r-src.sh");
        let gnur = PathBuf::from(rsrc.lines().last().unwrap_or_default()).join("tests/Embedding");

        // as GNU R's tests/Embedding/Makefile.in, with what `R CMD config
        // --cppflags` and `--ldflags` print for an install with libR.so
        let include =
            [format!("-I{}", home.join("include").display()), format!("-I{}", home.join("include/gnur").display())];
        let link = [format!("-L{}", lib.display()), "-lR".into(), format!("-Wl,-rpath,{}", lib.display())];
        let program = |name: &str, srcs: &[PathBuf], libs: &[String]| {
            run(
                cc().args(["-O1", "-o"]).arg(bin.join(name)).args(&include).args(srcs).args(libs),
                &format!("compiling {name}"),
            );
        };
        for p in GNUR_PROGRAMS {
            program(p, &[gnur.join(format!("{p}.c")), gnur.join("embeddedRCall.c")], &link);
        }
        program("tryEval", &[gnur.join("tryEval.c")], &link);
        program("evalargs", &[here().join("evalargs.c")], &link);
        program("callbacks", &[here().join("callbacks.c")], &link);
        program("repl", &[here().join("repl.c")], &link);
        program("repl_dll", &[here().join("repl_dll.c")], &link);
        program("setparams", &[here().join("setparams.c")], &link);
        program("exports", &[here().join("exports.c")], &link);
        program("dlopen", &[here().join("dlopen.c")], &["-ldl".into()]);

        // embedpkg links libR.so (its Makevars): what GNU R's LIBR is in an
        // install with the shared library. Its test load runs in the
        // robigo executable, which is libR.so by its SONAME. (From a copy:
        // INSTALL builds in the source directory.)
        let pkg = work.join("embedpkg");
        for rel in ["DESCRIPTION", "NAMESPACE", "R/embedpkg.R", "src/embedpkg.c", "src/Makevars"] {
            std::fs::create_dir_all(pkg.join(rel).parent().unwrap()).unwrap();
            std::fs::copy(here().join("embedpkg").join(rel), pkg.join(rel)).unwrap();
        }
        run(
            common::command(&common::robigo_bin())
                .args(["CMD", "INSTALL", "-l"])
                .arg(&pkglib)
                .arg(&pkg)
                .env("EMBED_LIBR", format!("-L{} -lR", lib.display())),
            "robigo CMD INSTALL embedpkg",
        );
        Fixture { lib, bin, home, pkglib, work, gnur }
    })
}

/// A terminal for the program's stdin (GNU R starts non-interactive
/// without --no-save only on a terminal): both ends, the primary kept open
/// while the program runs.
fn pty() -> (OwnedFd, OwnedFd) {
    let (mut primary, mut secondary) = (-1, -1);
    // SAFETY: openpty writes two descriptors through the pointers, which
    // point at live locals; the name, termios and winsize may be null.
    let r = unsafe {
        libc::openpty(&mut primary, &mut secondary, std::ptr::null_mut(), std::ptr::null(), std::ptr::null())
    };
    assert_eq!(r, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty succeeded, so both are open descriptors nothing else owns.
    unsafe { (OwnedFd::from_raw_fd(primary), OwnedFd::from_raw_fd(secondary)) }
}

/// `cmd` with run-case.py's environment: nothing but PATH, the locale, the
/// time zone, a private HOME, and the case's R_HOME, R_LIBS and
/// EMBED_LIBR_SO; and ROBIGO_LIBR_STUB_ABORT, so that a host whose
/// workflow reaches one of libR's "not implemented yet" stubs ends there
/// (robigo-rtapi's api.c), even where it would catch the R error.
fn case_command(f: &Fixture, program: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    common::isolate(&mut cmd);
    cmd.current_dir(dir)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("LANGUAGE", "en")
        .env("TZ", "UTC")
        .env("R_HOME", &f.home)
        .env("R_LIBS", &f.pkglib)
        .env("EMBED_LIBR_SO", f.lib.join("libR.so"))
        .env("ROBIGO_LIBR_STUB_ABORT", "1");
    cmd
}

/// What the trap prints (robigo-rtapi's api.c, `robigo_libr_stub_called`).
const STUB_TRAP: &str = "(ROBIGO_LIBR_STUB_ABORT)";

/// How long a case may run: a program that waits at a prompt (the
/// terminal never sends a line) or loops must not hang the test. A case
/// takes about a second on an 8-core VM, and one under valgrind about 30.
const CASE_DEADLINE: Duration = Duration::from_secs(120);
const VALGRIND_DEADLINE: Duration = Duration::from_secs(600);

/// Runs a case's command with a terminal as stdin; its output in
/// run-case.py's format. Past `deadline` its process group is killed and
/// reaped, and the test fails with what it wrote.
fn run_case(mut cmd: Command, deadline: Duration) -> String {
    use std::io::Read;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let (_primary, secondary) = pty();
    // (its own process group, so that the kill reaches what it started,
    // which would hold the pipes open)
    let mut child = cmd
        .stdin(Stdio::from(secondary))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap_or_else(|e| panic!("spawning {:?}: {e}", cmd.get_program()));
    let drain = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            b
        })
    };
    let out = drain(Box::new(child.stdout.take().unwrap()));
    let err = drain(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let pgid = i32::try_from(child.id()).unwrap();
    // Past the deadline, or once the leader has exited (seen without
    // reaping it, WNOWAIT: it stays a zombie, so its pid, the group's id,
    // cannot be reused before the kill), its process group is killed: what
    // it left behind would hold the pipes open and the drains with them.
    let timed_out = loop {
        // SAFETY: an all-zero siginfo_t is storage for waitid to fill.
        let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid of our own child, into a live local; WNOHANG
        // returns at once, WNOWAIT leaves it to child.wait.
        let probed = unsafe {
            libc::waitid(libc::P_PID, child.id() as libc::id_t, &mut si, libc::WEXITED | libc::WNOWAIT | libc::WNOHANG)
        };
        // SAFETY: waitid filled `si` (si_pid stays 0 while the child runs).
        if probed == 0 && unsafe { si.si_pid() } == pgid {
            break false;
        }
        if probed != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                // (the group's kill first: the drains end with it)
                // SAFETY: as below, the group of our unreaped child.
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
                let _ = child.wait();
                panic!("{:?}: waitid: {e}", cmd.get_program());
            }
        }
        if start.elapsed() > deadline {
            break true;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // SAFETY: kill(2) of the group the child leads (process_group(0)), not
    // reaped yet.
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
    let status = child.wait().unwrap();
    if timed_out {
        let (out, err) = (out.join().unwrap(), err.join().unwrap());
        panic!(
            "{:?} did not end within {deadline:?}: killed\n--- stdout\n{}--- stderr\n{}",
            cmd.get_program(),
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        );
    }
    let (out, err) = (out.join().unwrap(), err.join().unwrap());
    let status = status.code().unwrap_or_else(|| -status.signal().unwrap_or(0));
    format!(
        "--- stdout\n{}--- stderr\n{}--- status {status}\n",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    )
}

/// A fresh directory for a case, holding error.R and foo.R.
fn case_dir(f: &Fixture, name: &str) -> PathBuf {
    let dir = f.work.join("run").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for r in ["error.R", "foo.R"] {
        std::fs::copy(f.gnur.join(r), dir.join(r)).unwrap();
    }
    dir
}

fn cases() -> Vec<Vec<String>> {
    std::fs::read_to_string(here().join("cases"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

/// Every case's output is GNU R's.
#[test]
fn embedding_cases_match_gnu_r() {
    let f = fixture();
    let mut failed = Vec::new();
    for case in cases() {
        let (name, program, args) = match case.as_slice() {
            [name, program, args @ ..] => (name, program, args),
            _ => panic!("tests/embedding/cases: a line that is not NAME<TAB>PROGRAM<TAB>ARG...: {case:?}"),
        };
        let mut cmd = case_command(f, &f.bin.join(program), &case_dir(f, name));
        cmd.args(args);
        let got = run_case(cmd, CASE_DEADLINE);
        let want = std::fs::read_to_string(here().join("expected").join(format!("{name}.out"))).unwrap();
        if let Some(line) = got.lines().find(|l| l.contains(STUB_TRAP)) {
            failed.push(format!("=== {name}: the host reached a libR stub: {line}\n{got}"));
        } else if got != want {
            failed.push(format!("=== {name}\n--- GNU R 4.6.2\n{want}\n--- robigo\n{got}"));
        }
    }
    assert!(failed.is_empty(), "{} of the embedding cases differ from GNU R:\n{}", failed.len(), failed.join("\n"));
}

/// `nm`'s symbols of `path`, `--defined-only` or `--undefined-only` as
/// `which` says (with `-D`: the dynamic table), as (name, address) with
/// any version suffix dropped.
fn nm(path: &Path, args: &[&str]) -> Vec<(String, String)> {
    let out = run(Command::new("nm").args(args).arg(path), &format!("nm {}", path.display()));
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (addr, name) = match f.as_slice() {
                [addr, _kind, name] => (*addr, *name),
                [_kind, name] => ("", *name),
                _ => return None,
            };
            Some((name.split('@').next().unwrap_or(name).to_string(), addr.to_string()))
        })
        .collect()
}

/// Every libR symbol the hosts use is a port, not one of libR's weak "not
/// implemented yet" stubs (robigo-rtapi's build.rs: NAME is a weak alias of
/// `robigo_libr_stub_NAME`, at the same address, until a port replaces
/// it), which a clean link or `dlopen` no longer tells apart: the programs
/// linked with `-lR` and embedpkg's library by their imports, dlopen.c by
/// the names it looks up (its `SYM(type, NAME)`).
#[test]
fn hosts_use_no_libr_stub() {
    let f = fixture();
    let lib: std::collections::HashMap<String, String> =
        nm(&f.lib.join("libR.so"), &["--defined-only"]).into_iter().collect();
    let stub = |name: &str| lib.get(&format!("robigo_libr_stub_{name}")).is_some_and(|a| lib.get(name) == Some(a));
    // (the stubs are there to be told apart: a libR.so without them would
    // pass this test for nothing)
    assert!(lib.keys().any(|n| n.starts_with("robigo_libr_stub_")), "libR.so has no robigo_libr_stub_* symbols");
    let mut hosts: Vec<(String, Vec<String>)> = Vec::new();
    let mut linked: Vec<PathBuf> = GNUR_PROGRAMS.iter().map(|p| f.bin.join(p)).collect();
    linked.extend(
        ["tryEval", "evalargs", "callbacks", "repl", "repl_dll", "setparams", "exports"].map(|p| f.bin.join(p)),
    );
    linked.push(f.pkglib.join("embedpkg/libs/embedpkg.so"));
    for p in linked {
        let names = nm(&p, &["-D", "--undefined-only"]).into_iter().map(|(n, _)| n).collect();
        hosts.push((p.display().to_string(), names));
    }
    let src = std::fs::read_to_string(here().join("dlopen.c")).unwrap();
    let looked_up: Vec<String> = src
        .lines()
        .filter_map(|l| l.trim().strip_prefix("SYM("))
        .filter_map(|l| l.rsplit(',').next())
        .map(|n| n.trim().trim_end_matches(')').to_string())
        .filter(|n| !n.is_empty())
        .collect();
    assert!(looked_up.iter().any(|n| n == "setup_Rmainloop"), "dlopen.c's SYM lines not found: {looked_up:?}");
    hosts.push(("dlopen.c".into(), looked_up));
    let mut found = Vec::new();
    for (host, names) in &hosts {
        for n in names.iter().filter(|n| stub(n)) {
            found.push(format!("{host}: {n}"));
        }
    }
    assert!(found.is_empty(), "hosts use libR stubs (not implemented yet):\n{}", found.join("\n"));
}

/// The package that links libR.so loads in the robigo executable without a
/// second runtime: the loader takes the executable, whose SONAME is
/// libR.so, for the package's DT_NEEDED libR.so.
#[test]
fn package_linked_with_lib_r_loads_in_the_executable() {
    let f = fixture();
    let script = "library(embedpkg, lib.loc = Sys.getenv('EMBED_PKGLIB')); print(twice(1:3)); \
                  maps <- readLines('/proc/self/maps'); \
                  cat('libR.so mapped:', any(grepl('libR[.]so', maps)), '\\n')";
    let mut cmd = common::command(&common::robigo_bin());
    cmd.args(["--vanilla", "--quiet", "-e", script]).env("EMBED_PKGLIB", &f.pkglib);
    // (bounded, as every case: a runtime that waits or loops fails the test)
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(got.contains("[1] 2 4 6\n"), "{got}");
    assert!(got.contains("libR.so mapped: FALSE \n"), "{got}");
}

/// init → eval (a value, an R error, a C error) → end → exit under
/// valgrind's memcheck, when there is a valgrind (ROBIGO_VALGRIND, else
/// `valgrind` on PATH). Its uninitialised-value checks are off: the
/// collector scans the C stack conservatively, which reads what memcheck
/// calls uninitialised.
#[test]
fn init_eval_end_exit_under_valgrind() {
    let valgrind = std::env::var_os("ROBIGO_VALGRIND").map(PathBuf::from).or_else(|| {
        std::env::var_os("PATH")
            .and_then(|p| std::env::split_paths(&p).map(|d| d.join("valgrind")).find(|v| v.is_file()))
    });
    let Some(valgrind) = valgrind else {
        eprintln!("skipped: no valgrind (ROBIGO_VALGRIND or PATH)");
        return;
    };
    let f = fixture();
    let mut cmd = case_command(f, &valgrind, &case_dir(f, "valgrind"));
    cmd.args(["--error-exitcode=99", "--undef-value-errors=no", "--leak-check=no", "-q"])
        .arg(f.bin.join("evalargs"))
        .args(["1 + 1", "stop('an R error')", "library(embedpkg); checkpos(-1L)", "twice(1:3)"]);
    let got = run_case(cmd, VALGRIND_DEADLINE);
    assert!(got.contains("[1] 2\n") && got.contains("[1] 2 4 6\n"), "{got}");
    assert!(got.ends_with("--- status 0\n"), "{got}");
}

/// Issue #1238: an embedded `libR.so` session without an active host
/// `R_ProcessEvents` callback compiles and runs native loops and batch apply
/// without constantly bailing to the VM, while one that installs
/// `ptr_R_ProcessEvents` (`dlopen`) still fires its callback inside loops and
/// still compiles native loops.
#[test]
fn embedded_native_loops_do_not_bail_and_process_events_still_fires() {
    let f = fixture();

    // 1. Default embedded session (`evalargs`, no ptr_R_ProcessEvents / R_PolledEvents):
    //    a 20,000-iteration loop (nearly 20x the 1024 poll cadence) and a 5,000-element
    //    vapply must compile and stay native with zero loop deopts / closure bails.
    let mut cmd = case_command(f, &f.bin.join("evalargs"), &case_dir(f, "jit-no-cb"));
    cmd.env("ROBIGO_JIT_OPT", "trace").args([
        "f <- function(n) { s <- 0; for (i in 1:n) s <- s + i * 2; s }; f(20000L)",
        "h <- function(x) x * 2 + 1; sum(vapply(1:5000L, h, numeric(1)))",
    ]);
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(got.contains("[1] 400020000\n"), "{got}");
    assert!(got.contains("[1] 25010000\n"), "{got}");
    assert!(got.contains("robigo-jit: compiled loop"), "expected native loop compilation under libR.so:\n{got}");
    assert!(
        !got.contains("robigo-jit: deopt loop"),
        "native loop under libR.so without ptr_R_ProcessEvents must not deopt:\n{got}"
    );
    assert!(
        got.contains("robigo-jit: compiled apply closure"),
        "expected native apply compilation under libR.so:\n{got}"
    );
    assert!(!got.contains("robigo-jit: bail closure"), "native closure under libR.so must not bail:\n{got}");

    // 2. Embedded session with ptr_R_ProcessEvents installed (`dlopen`):
    //    R_ProcessEvents still fires in a loop AND a numeric loop still compiles
    //    natively and produces the exact result.
    let mut cmd = case_command(f, &f.bin.join("dlopen"), &case_dir(f, "jit-with-cb"));
    cmd.env("ROBIGO_JIT_OPT", "trace").arg("f <- function(n) { s <- 0; for (i in 1:n) s <- s + i * 2; s }; f(20000L)");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(
        got.contains("[host] R_ProcessEvents in a loop: yes\n"),
        "ptr_R_ProcessEvents must still fire in a loop:\n{got}"
    );
    assert!(got.contains("[out] [1] 400020000\n"), "{got}");
    assert!(
        got.contains("robigo-jit: compiled loop"),
        "expected native loop compilation even with ptr_R_ProcessEvents set:\n{got}"
    );
}

/// Direct `R_ReplDLLinit(); while (R_ReplDLLdo1() > 0)` (without an outer
/// `R_ToplevelExec`) recovers cleanly from uncaught runtime and parse errors
/// instead of aborting or corrupting the stack, and continues to EOF (-1).
#[test]
fn direct_repl_dll_recovers_from_errors() {
    let f = fixture();
    let mut cmd = case_command(f, &f.bin.join("repl_dll"), &case_dir(f, "repl_dll_direct"));
    cmd.arg("--direct");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(got.contains("[out] [1] 3\n"), "{got}");
    assert!(got.contains("[out] [1] 15\n"), "{got}");
    assert!(got.contains("[direct iter 4 ret=2]\n"), "{got}");
    assert!(got.contains("[out] [1] 42\n"), "{got}");
    assert!(got.contains("[err] Error: dll boom\n"), "{got}");
    assert!(got.contains("[out] [1] 43\n"), "{got}");
    assert!(got.contains("[direct done ret=-1]\n"), "{got}");
}

/// Direct `R_ReplDLLinit(); while (R_ReplDLLdo1() > 0)` recovers cleanly back
/// to the embedding REPL loop when `quit()`'s `.Last()` errors, skipping
/// caller `on.exit()` and dropping the remainder of the input line (#1331).
#[test]
fn direct_repl_dll_recovers_from_quit_last_error() {
    let f = fixture();
    let mut cmd = case_command(f, &f.bin.join("repl_dll"), &case_dir(f, "repl_dll_quit_recovery"));
    cmd.arg("--quit-recovery");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(got.contains("[err] Error in .Last() : dll last failed\n"), "{got}");
    assert!(!got.contains("ONEXIT"), "{got}");
    assert!(!got.contains("AFTER"), "{got}");
    assert!(got.contains("[out] still-here\n"), "{got}");
    assert!(got.contains("[direct done ret=-1]\n"), "{got}");
}

/// An embedded session via `libR.so` reuses the `.rtc` translation cache
/// written by the `robigo` binary for the same tree (`hit > 0` under
/// `ROBIGO_TRANSLATION_CACHE_STATS=1`), without reading `/proc/self/exe`.
/// Turning the cache off or switching `ROBIGO_NUMERIC=fast` cleanly misses.
#[test]
fn embedded_session_hits_translation_cache() {
    let f = fixture();
    let parse_hits = |got: &str| -> usize {
        let line = got
            .lines()
            .find(|l| l.starts_with("translation cache: hit "))
            .unwrap_or_else(|| panic!("no translation cache stats line in:\n{got}"));
        line["translation cache: hit ".len()..].split(',').next().unwrap().parse().unwrap()
    };

    // Normal embedded session against the tree cache written by `robigo`: must get hits.
    let mut cmd = case_command(f, &f.bin.join("evalargs"), &case_dir(f, "tcache_hit"));
    cmd.env("ROBIGO_TRANSLATION_CACHE_STATS", "1").arg("sum(1:10)");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert!(got.contains("[1] 55\n"), "{got}");
    assert!(parse_hits(&got) > 0, "embedded session got zero .rtc cache hits:\n{got}");

    // ROBIGO_TRANSLATION_CACHE=0: 0 hits.
    let mut cmd = case_command(f, &f.bin.join("evalargs"), &case_dir(f, "tcache_off"));
    cmd.env("ROBIGO_TRANSLATION_CACHE", "0").env("ROBIGO_TRANSLATION_CACHE_STATS", "1").arg("sum(1:10)");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert_eq!(parse_hits(&got), 0, "cache disabled should have 0 hits:\n{got}");

    // ROBIGO_NUMERIC=fast against an exact-policy tree cache: cleanly misses (0 hits).
    let mut cmd = case_command(f, &f.bin.join("evalargs"), &case_dir(f, "tcache_fast"));
    cmd.env("ROBIGO_NUMERIC", "fast").env("ROBIGO_TRANSLATION_CACHE_STATS", "1").arg("sum(1:10)");
    let got = run_case(cmd, CASE_DEADLINE);
    assert!(got.ends_with("--- status 0\n"), "{got}");
    assert_eq!(parse_hits(&got), 0, "fast policy should not hit exact cache:\n{got}");
}

/// `nm -D --defined-only` on both `libR.so` and the `robigo` executable matches
/// their generated export allowlists (`libr-exports.ver` and `rtapi-exports.ver`)
/// with zero unintended `robigo_*` or Rust internal symbol leaks (Part of #1275).
#[test]
fn libr_and_robigo_dynamic_symbols_match_export_allowlists() {
    let f = fixture();
    let root = common::root();
    let script = root.join("scripts/check-exports.py");
    for (path, target) in [(f.lib.join("libR.so"), "libr"), (common::robigo_bin(), "rtapi")] {
        run(
            Command::new("python3").arg(&script).arg("--binary").arg(&path).args(["--target", target, "--stats"]),
            &format!("check-exports.py ({target}) on {}", path.display()),
        );
    }
}
