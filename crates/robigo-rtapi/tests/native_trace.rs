//! `ROBIGO_NATIVE_TRACE` (src/native_trace, issue #202) over robigo-rt
//! with a package's shared object (`tests/support/native_trace_test.c`,
//! built with `-g`), each case a robigo-rt process of its own:
//!
//! - an `Rf_error`, an accessor's type error, a segfault and an `abort`
//!   from the object each write a record whose frames name the object's
//!   functions, and, built with `native-trace-dwarf`, its file and lines;
//! - a C stack overflow is reported from the alternate signal stack, and
//!   Rust's own stack-overflow report and abort still follow;
//! - api.c's unwind tables let no C++ exception through: one thrown by
//!   package code api.c calls still ends in `std::terminate`
//!   (`native_trace_cxx.cpp`, barrier.c);
//! - with the variable unset, nothing is written and the process's output
//!   and status are what they are with it set: the trace changes nothing
//!   else.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", target_arch = "x86_64", not(miri)))]

mod common;
use common::db_tree;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

fn object() -> PathBuf {
    common::support_object("native_trace_test.c", "native_trace_test", &[])
}

/// The line of `native_trace_test.c` marked `/* MARK */`.
fn line_of(mark: &str) -> usize {
    let src = std::fs::read_to_string(common::root().join("crates/robigo-rtapi/tests/support/native_trace_test.c"))
        .expect("reading native_trace_test.c");
    let tag = format!("/* {mark} */");
    src.lines().position(|l| l.contains(&tag)).expect("a marked line") + 1
}

struct Run {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    signal: Option<i32>,
    /// The trace file's text, or None if there is none.
    trace: Option<String>,
    /// The trace files the run left in its working directory.
    left: Vec<String>,
}

/// A run's `ROBIGO_NATIVE_TRACE`.
#[derive(Clone, Copy, Debug)]
enum TraceTo<'a> {
    /// Unset.
    Unset,
    /// A value that writes no file: `0` (off) or `fd:N`.
    NoFile(&'a str),
    /// `1`: the default file, in the run's directory.
    Default,
    /// A named file.
    File(&'a Path),
}

/// `.Call("nt_call", code)` in robigo-rt, in a fresh directory, with
/// `ROBIGO_NATIVE_TRACE` as `trace` says.
fn run(code: i32, trace: TraceTo) -> Run {
    run_expr(&object(), &format!(".Call(\"nt_call\", {code}L)"), trace)
}

/// `expr` after loading `so`, as [`run`]. Without rt-ci's observation
/// modes ([`db_tree::without_modes`]): the trace is the subject, and a
/// boot under torture or an injected failure would change the output the
/// tests compare.
fn run_expr(so: &Path, expr: &str, trace: TraceTo) -> Run {
    let dir = db_tree::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "native-trace");
    let expr = format!("invisible(dyn.load({})); {expr}", common::lit(so));
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["--vanilla", "--quiet", "-e", &expr])
        .current_dir(&dir)
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env_remove("R_HOME")
        .env_remove("ROBIGO_NATIVE_TRACE");
    match trace {
        TraceTo::Unset => {}
        TraceTo::NoFile(v) => {
            cmd.env("ROBIGO_NATIVE_TRACE", v);
        }
        TraceTo::Default => {
            cmd.env("ROBIGO_NATIVE_TRACE", "1");
        }
        TraceTo::File(f) => {
            cmd.env("ROBIGO_NATIVE_TRACE", f);
        }
    }
    let o = cmd.output().expect("running robigo-rt");
    let mut left: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    // (only the trace files: a core file may be there too)
    left.retain(|f| f.starts_with("robigo-native-trace."));
    let file = match trace {
        TraceTo::Default => left.first().map(|f| dir.join(f)),
        TraceTo::File(f) => Some(f.to_path_buf()),
        TraceTo::Unset | TraceTo::NoFile(_) => None,
    };
    let trace = file.and_then(|f| std::fs::read_to_string(f).ok());
    let _ = std::fs::remove_dir_all(&dir);
    Run { stdout: o.stdout, stderr: o.stderr, code: o.status.code(), signal: o.status.signal(), trace, left }
}

/// The trace of `code` in the default file, checked to be the only file
/// the run left, named for a pid.
fn traced(code: i32) -> (Run, String) {
    let r = run(code, TraceTo::Default);
    assert_eq!(r.left.len(), 1, "files left: {:?}; stderr: {}", r.left, String::from_utf8_lossy(&r.stderr));
    let name = &r.left[0];
    assert!(name.starts_with("robigo-native-trace.") && name.ends_with(".log"), "the default file's name: {name}");
    let t = r.trace.clone().expect("the trace file");
    (r, t)
}

/// The frame lines of `t`, as `#i ... in NAME+0x...`.
fn names(t: &str) -> Vec<String> {
    t.lines()
        .filter(|l| l.trim_start().starts_with('#'))
        .filter_map(|l| l.split(" in ").nth(1)?.split('+').next().map(str::to_string))
        .collect()
}

/// `fun` is among the frames, and the frames after `first` (the export's
/// caller) are in call order: nt_inner, then nt_call. With DWARF, the
/// line `mark` names the file and line.
fn check_frames(t: &str, first: Option<&str>, mark: &str) {
    let n = names(t);
    let inner = n.iter().position(|f| f == "nt_inner").unwrap_or_else(|| panic!("no nt_inner frame:\n{t}"));
    let call = n.iter().position(|f| f == "nt_call").unwrap_or_else(|| panic!("no nt_call frame:\n{t}"));
    assert!(inner < call, "nt_inner below nt_call:\n{t}");
    if let Some(first) = first {
        assert_eq!(n.first().map(String::as_str), Some(first), "the first frame:\n{t}");
    }
    assert!(t.contains("native_trace_test.so+0x"), "the object and offset:\n{t}");
    if cfg!(feature = "native-trace-dwarf") {
        let at = format!(
            "nt_inner at {}:{}",
            common::root().join("crates/robigo-rtapi/tests/support/native_trace_test.c").display(),
            line_of(mark)
        );
        let short = format!("native_trace_test.c:{}", line_of(mark));
        assert!(t.contains(&at) || t.lines().any(|l| l.contains("nt_inner at ") && l.ends_with(&short)), "{at}:\n{t}");
    }
}

#[test]
fn an_rf_error_is_traced_to_the_package_function() {
    let (r, t) = traced(1);
    assert_eq!(r.code, Some(1), "{}", String::from_utf8_lossy(&r.stderr));
    let head = t.lines().next().unwrap();
    assert!(head.starts_with("robigo native trace (pid "), "{t}");
    assert!(head.ends_with("): error leaving C code through the C API: nt_inner: failing on purpose"), "{t}");
    check_frames(&t, Some("Rf_error"), "NT_ERROR");
}

#[test]
fn an_accessor_error_is_traced() {
    let (_, t) = traced(4);
    assert!(
        t.lines().next().unwrap().contains(
            "error leaving C code through the C API: INTEGER() can only be applied to a 'integer', not a 'NULL'"
        ),
        "{t}"
    );
    check_frames(&t, Some("INTEGER"), "NT_ACCESSOR");
}

#[test]
fn a_segfault_is_traced_and_still_kills() {
    let (r, t) = traced(2);
    assert_eq!(r.signal, Some(libc::SIGSEGV), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(t.lines().next().unwrap().ends_with("caught SIGSEGV (11), fault address 0x0"), "{t}");
    // the fault's own pc first
    check_frames(&t, Some("nt_inner"), "NT_SEGV");
}

#[test]
fn an_abort_is_traced_and_still_kills() {
    let (r, t) = traced(3);
    assert_eq!(r.signal, Some(libc::SIGABRT), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(t.lines().next().unwrap().ends_with("caught SIGABRT (6)"), "{t}");
    check_frames(&t, None, "NT_ABORT");
}

#[test]
fn a_stack_overflow_is_traced_and_rusts_report_follows() {
    let off = run(5, TraceTo::Unset);
    let (on, t) = traced(5);
    for r in [&off, &on] {
        assert_eq!(r.signal, Some(libc::SIGABRT), "{}", String::from_utf8_lossy(&r.stderr));
        let err = String::from_utf8_lossy(&r.stderr);
        assert!(err.contains("has overflowed its stack\nfatal runtime error: stack overflow"), "{err}");
    }
    assert!(t.lines().next().unwrap().contains("caught SIGSEGV (11), fault address 0x"), "{t}");
    // more frames than a record holds: all MAX_FRAMES (64,
    // src/native_trace/mod.rs), then the CUT footer (src/native_trace/render.rs)
    let n = names(&t);
    assert_eq!(n.len(), 64, "64 frames:\n{t}");
    assert!(n.iter().all(|f| f == "nt_deep"), "{t}");
    assert_eq!(t.lines().last(), Some("  ..  (the trace stops here: not all frames shown)"), "{t}");
}

/// Unset (or `0`), nothing is installed or written; set, only the trace
/// stream differs: stdout, stderr and the status are the same.
#[test]
fn output_is_unchanged_by_the_variable() {
    for code in [1, 2, 4] {
        let off = run(code, TraceTo::Unset);
        assert!(off.left.is_empty(), "files left with the variable unset: {:?}", off.left);
        let zero = run(code, TraceTo::NoFile("0"));
        assert!(zero.left.is_empty(), "files left with ROBIGO_NATIVE_TRACE=0: {:?}", zero.left);
        let (on, _) = traced(code);
        for r in [&zero, &on] {
            assert_eq!(r.stdout, off.stdout, "stdout, code {code}");
            assert_eq!(r.stderr, off.stderr, "stderr, code {code}");
            assert_eq!((r.code, r.signal), (off.code, off.signal), "status, code {code}");
        }
    }
}

/// A named file is appended to; `fd:N` writes to that descriptor (here
/// stderr, after GNU R's own output of the error).
#[test]
fn the_variable_names_the_stream() {
    let dir = db_tree::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "native-trace-file");
    let f = dir.join("t.log");
    std::fs::write(&f, "before\n").unwrap();
    let r = run(1, TraceTo::File(&f));
    let r_dir = run(1, TraceTo::NoFile(dir.to_str().unwrap()));
    let _ = std::fs::remove_dir_all(&dir);
    let t = r.trace.expect("the named file");
    assert!(t.starts_with("before\nrobigo native trace (pid "), "{t}");
    assert!(r.left.is_empty(), "{:?}", r.left);
    let dir_err = String::from_utf8_lossy(&r_dir.stderr);
    assert!(
        dir_err.contains("robigo: ROBIGO_NATIVE_TRACE: cannot open") && dir_err.contains("native traces are off"),
        "{dir_err}"
    );

    let r = run(1, TraceTo::NoFile("fd:2"));
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(err.contains("robigo native trace (pid ") && err.contains(" in nt_inner+"), "{err}");

    let r = run(1, TraceTo::NoFile("fd:999"));
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(
        err.starts_with("robigo: ROBIGO_NATIVE_TRACE: file descriptor 999 is not open; native traces are off\n"),
        "{err}"
    );
}

/// api.c's unwind tables let no C++ exception cross its frames: one thrown
/// by the package code api.c calls (R_withCallingErrorHandler's body,
/// R_UnwindProtect's cleanup, R_mapAttrib's FUN) ends in std::terminate at barrier.c's frame,
/// even under a package `catch` (without the barrier that catch takes it,
/// past robigo's handler stack); a package's own throw and catch, and an R
/// error through R_UnwindProtect, are unaffected. With traces on or off.
#[test]
fn cxx_exceptions_stop_at_the_barrier() {
    // (link flags, not -D defines: support_object hands its flags to cc as
    // they are)
    let so = common::support_object("native_trace_cxx.cpp", "native_trace_cxx", &["-Wl,--no-as-needed", "-lstdc++"]);
    for trace in [TraceTo::Unset, TraceTo::NoFile("fd:2")] {
        let r = run_expr(&so, "print(.Call(\"nx_own_catch\"))", trace);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "[1] 3\n", "{trace:?}");
        let r = run_expr(&so, "cat(tryCatch(.Call(\"nx_unwind_error\"), error = conditionMessage), \"\\n\")", trace);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "an R error under R_UnwindProtect \n", "{trace:?}");
        for (f, args) in [("nx_body_throws", ""), ("nx_cleanup_throws", ""), ("nx_map_throws", ", structure(1, a = 2)")]
        {
            let r = run_expr(&so, &format!("print(.Call(\"{f}\"{args}))"), trace);
            let err = String::from_utf8_lossy(&r.stderr);
            assert_eq!(r.signal, Some(libc::SIGABRT), "{f}, {trace:?}: {err}");
            assert!(err.contains("terminate called after throwing an instance of 'int'"), "{f}, {trace:?}: {err}");
            assert_eq!(r.stdout, b"", "{f}, {trace:?}");
        }
    }
}

/// A segfault inside an API function, from a bad object a package passed:
/// the walk out of robigo's code ends at the export's stub, and the
/// package's frames follow from the segment chain.
#[test]
fn a_fault_inside_the_api_shows_the_package_call() {
    let (r, t) = traced(6);
    assert_eq!(r.signal, Some(libc::SIGSEGV), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(t.contains("\n  ..  (robigo's own frames)\n"), "{t}");
    check_frames(&t, None, "NT_BAD_SEXP");
}

/// A call through a null function pointer: the pc is in no object, and the
/// walk starts from the caller.
#[test]
fn a_call_through_a_null_pointer_is_traced() {
    let (r, t) = traced(7);
    assert_eq!(r.signal, Some(libc::SIGSEGV), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(t.lines().nth(1).unwrap().ends_with("0x0000000000000000 (in no loaded object)"), "{t}");
    check_frames(&t, None, "NT_NULL_CALL");
}

/// An error in an R_UnwindProtect callback: its record has the callback's
/// frames and, past robigo's, the package code that called
/// R_UnwindProtect.
#[test]
fn a_callbacks_error_shows_the_code_around_the_api_call() {
    let (r, t) = traced(8);
    assert_eq!(r.code, Some(1), "{}", String::from_utf8_lossy(&r.stderr));
    let first = t.split("\nrobigo native trace").next().unwrap();
    assert!(first.contains("failing under R_UnwindProtect"), "{t}");
    assert!(first.contains(" in Rf_error+"), "{first}");
    assert!(first.contains("\n  ..  (robigo's own frames)\n"), "{first}");
    check_frames(first, None, "NT_UNWIND");
}

/// A pipe sink whose reader is gone, with SIGPIPE's default disposition
/// (a package can restore it): the record's write fails, and the process
/// does what it would have done without traces, a crash dies of its own
/// signal and an error is an error (not SIGPIPE).
#[test]
fn a_closed_pipe_sink_kills_nothing() {
    struct FdGuard(i32);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            // SAFETY: our own descriptor, closed once, on panic paths too.
            unsafe { libc::close(self.0) };
        }
    }
    let mut fds = [0; 2];
    // Close-on-exec at first: a test spawning a child in parallel must not
    // keep the reader alive. Only the writer is passed on.
    // SAFETY: a valid array of two descriptors for pipe2 to fill; then our
    // own descriptors: the reader is gone before any write.
    unsafe {
        assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
        libc::close(fds[0]);
        assert_eq!(libc::fcntl(fds[1], libc::F_SETFD, 0), 0);
    }
    let writer = FdGuard(fds[1]);
    let sink = format!("fd:{}", writer.0);
    let so = object();
    let call = |code: i32| {
        let expr = format!("invisible(.Call(\"nt_pipe_default\")); .Call(\"nt_call\", {code}L)");
        run_expr(&so, &expr, TraceTo::NoFile(&sink))
    };
    let crash = call(2);
    let error = call(1);
    drop(writer);
    assert_eq!(crash.signal, Some(libc::SIGSEGV), "{}", String::from_utf8_lossy(&crash.stderr));
    assert_eq!((error.code, error.signal), (Some(1), None), "{}", String::from_utf8_lossy(&error.stderr));
    let said = String::from_utf8_lossy(&error.stderr);
    assert!(said.contains("nt_inner: failing on purpose"), "{said}");
    assert!(!said.contains("native traces are off"), "the sink was refused: {said}");
}

/// A run that records nothing leaves no file.
#[test]
fn no_record_no_file() {
    let r = run(0, TraceTo::Default);
    assert_eq!(r.code, Some(0), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(r.left.is_empty(), "{:?}", r.left);
}

/// A relative file name is the start's working directory's, whatever
/// `setwd()` did before the first record.
#[test]
fn a_relative_file_is_where_the_run_started() {
    let so = object();
    let dir = db_tree::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "native-trace-rel");
    std::fs::create_dir(dir.join("sub")).unwrap();
    let expr = format!("invisible(dyn.load({})); setwd(\"sub\"); .Call(\"nt_call\", 1L)", common::lit(&so));
    let mut cmd = db_tree::rt_command();
    let o = db_tree::without_modes(&mut cmd)
        .args(["--vanilla", "--quiet", "-e", &expr])
        .current_dir(&dir)
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env_remove("R_HOME")
        .env("ROBIGO_NATIVE_TRACE", "t.log")
        .output()
        .expect("running robigo-rt");
    let t = std::fs::read_to_string(dir.join("t.log"))
        .unwrap_or_else(|e| panic!("reading the trace: {e}; stderr: {}", String::from_utf8_lossy(&o.stderr)));
    let stray = dir.join("sub/t.log").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(t.contains(" in nt_inner+"), "{t}; stderr: {}", String::from_utf8_lossy(&o.stderr));
    assert!(!stray, "a trace file in the directory setwd() chose");
}
