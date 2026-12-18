//! The top level (`robigo_rt::repl`'s console) over base started GNU R's
//! way, each test in a child process of its own (`common::booted`): what it
//! prints of each statement's value, its errors and its deferred warnings,
//! and base's stubs (the names.c entries robigo-rt does not implement)
//! beside what it does.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
use common::*;
use robigo_rt::Profile;
use robigo_rt::repl::{Input, run_console};

/// Run `src` as a script on `s`'s console: (stdout, stderr, ran to the
/// end).
fn run(s: &mut Session, src: &str) -> (String, String, bool) {
    let ok = run_console(s.cx(), &mut Input::Bytes(src.as_bytes()));
    (s.stdout(), s.stderr(), ok)
}

#[test]
fn stubs_never_replace_what_robigo_rt_implements() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        // `+`, `if` and `<-` are implemented
        let (out, err, ok) = run(&mut s, "x <- 1; if (x > 0) x + 1\n");
        assert_eq!((out.as_str(), err.as_str(), ok), ("[1] 2\n", "", true));
    });
}

#[test]
fn the_top_level_prints_visible_values_and_reports_errors() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        let (out, err, ok) =
            run(&mut s, "1\nx <- 2; (x)\ninvisible_f <- function() x <- 3\ninvisible_f()\n\"a\\tb\"\nNULL; NA; 1L\n");
        assert_eq!(out, "[1] 1\n[1] 2\n[1] \"a\\tb\"\nNULL\n[1] NA\n[1] 1\n");
        assert_eq!((err.as_str(), ok), ("", true));
        // .Last.value is the last value, visible or not
        let (out, _, _) = run(&mut s, "invisible_f()\n.Last.value\n");
        assert_eq!(out, "[1] 3\n");
        // an error ends the script after what came before
        let (out, err, ok) = run(&mut s, "1\nnope\n2\n");
        assert_eq!((out.as_str(), err.as_str(), ok), ("[1] 1\n", "Error: object 'nope' not found\n", false));
        // a statement left open at the end of input
        let (_, err, ok) = run(&mut s, "f <- function(x) {\n");
        assert_eq!((err.as_str(), ok), ("Error: unexpected end of input\n", false));
        // a syntax error: the statements before it ran (the console parses
        // from the `;`)
        let (out, err, ok) = run(&mut s, "1; 2 3\n");
        assert_eq!(
            (out.as_str(), err.as_str(), ok),
            ("[1] 1\n", "Error: unexpected numeric constant in \" 2 3\"\n", false)
        );
        // a last line without a newline
        let (out, _, ok) = run(&mut s, "4");
        assert_eq!((out.as_str(), ok), ("[1] 4\n", true));
    });
}

#[test]
fn deferred_warnings_print_after_the_value() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        let (out, err, ok) = run(&mut s, "f <- function(x) x + 1L\nf(2147483647L)\n");
        assert_eq!(out, "[1] NA\n");
        assert_eq!(err, "Warning message:\nIn x + 1L : NAs produced by integer overflow\n");
        assert!(ok);
        let (_, err, _) = run(&mut s, "g <- function() { 2147483647L + 1L; 2147483647L - (-2L); 3 }\ng()\n");
        assert_eq!(
            err,
            "Warning messages:\n1: In 2147483647L + 1L : NAs produced by integer overflow\n\
             2: In 2147483647L - (-2L) : NAs produced by integer overflow\n"
        );
        // the warnings of a statement that then fails come after the error
        let (_, err, ok) = run(&mut s, "h <- function() { 2147483647L + 1L; nope }\nh()\n");
        assert!(!ok);
        assert_eq!(
            err,
            "Error in h() : object 'nope' not found\nIn addition: Warning message:\n\
             In 2147483647L + 1L : NAs produced by integer overflow\n"
        );
    });
}

/// A booted isolate is given the process environment (as the binary's is):
/// `Sys.setenv` and `Sys.unsetenv` write it, which the test reads back
/// from the process (its own child's, `common::booted`).
#[test]
fn sys_setenv_writes_the_environment_in_a_booted_session() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert!(std::env::var_os("ROBIGO_GRANTED_A").is_none());
        let (out, err, ok) = run(
            &mut s,
            "Sys.setenv(ROBIGO_GRANTED_A = 'x')\nSys.getenv('ROBIGO_GRANTED_A')\nSys.unsetenv('ROBIGO_GRANTED_A')\n",
        );
        assert_eq!((out.as_str(), err.as_str(), ok), ("[1] \"x\"\n", "", true));
        assert!(std::env::var_os("ROBIGO_GRANTED_A").is_none());
    });
}

/// A `Session::new` outside a child of `booted` refuses to start: its
/// start would write the environment of a process where other tests run.
#[test]
fn a_booted_session_outside_its_child_panics() {
    let r = std::panic::catch_unwind(|| Session::new(Profile::Eval));
    let e = r.err().expect("a booted session outside its child");
    let m = e.downcast_ref::<String>().cloned().unwrap_or_default();
    // (the name libtest gives the test: with its module path in tests/all.rs)
    let name = std::thread::current().name().map(str::to_owned).unwrap_or_default();
    assert!(name.ends_with("a_booted_session_outside_its_child_panics"), "{name}");
    assert!(m.contains(&format!("wrap the body of `{name}` in common::booted")), "{m}");
}

/// Printing a primitive resolves its header via `.ArgsEnv` / `.GenericArgsEnv`.
#[test]
fn printing_a_primitive_prints_its_signature() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        let (out, err, ok) = run(&mut s, "list(sum)\n");
        assert!(ok, "unexpected error: {err}");
        assert_eq!(out, "[[1]]\nfunction (..., na.rm = FALSE)  .Primitive(\"sum\")\n\n");
    });
}
