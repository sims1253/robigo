//! The reader (`robigo_rt::reader`'s `R_ParseVector`) and the top level
//! (`robigo_rt::repl`) in process, on isolates without base: what needs
//! base runs in robigo-rtapi's booted tests (tests/toplevel.rs).

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_rt::reader::{ParseStatus, parse_bytes, parse_vector};
use robigo_rt::repl::run_console;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, OwnedIsolate, Ref};

/// Run `src` as a script: (stdout, stderr, ran to the end).
fn run(cx: &mut Cx, src: &str) -> (String, String, bool) {
    let (c, out, err) = robigo_rtcore::Console::capture();
    let old = cx.replace_console(c);
    let ok = run_console(cx, &mut robigo_rt::repl::Input::Bytes(src.as_bytes()));
    cx.replace_console(old);
    (String::from_utf8(out.take()).unwrap(), String::from_utf8(err.take()).unwrap(), ok)
}

fn strings(cx: &mut Cx, lines: &[&str], n: i32) -> (ParseStatus, Option<robigo_rt::reader::ParseFailure>, usize) {
    cx.scope(|cx, s| {
        let t = s.out(cx);
        let tr = t.root();
        cx.build(t, |cx| {
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(lines.len())?;
            for (i, l) in lines.iter().enumerate() {
                v.set(i, cx.mk_char(l.as_bytes(), robigo_rtcore::Encoding::Native)?);
            }
            Ok(v.finish().as_ref())
        })
        .unwrap();
        let o = s.out(cx);
        let or = o.root();
        let (st, f) = parse_vector(cx, tr, n, o).unwrap();
        let v: Ref<'_> = or.bind(cx);
        let len = if v.sexptype() == EXPRSXP { v.len().unwrap() } else { usize::MAX };
        (st, f, len)
    })
}

#[test]
fn r_parse_vector_statuses() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    // capi eval.c's call
    assert_eq!(strings(cx, &["1 + 2 * 3\nsqrt(16)"], -1), (ParseStatus::Ok, None, 2));
    assert_eq!(strings(cx, &["1", "2", "# c"], -1), (ParseStatus::Ok, None, 2));
    assert_eq!(strings(cx, &["1; 2; 3"], 2), (ParseStatus::Ok, None, 2));
    assert_eq!(strings(cx, &[], -1), (ParseStatus::Ok, None, 0));
    let (st, f, len) = strings(cx, &["f(1,"], -1);
    assert_eq!((st, len), (ParseStatus::Incomplete, usize::MAX));
    assert!(f.is_some());
    let (st, f, len) = strings(cx, &["1", "2 3"], -1);
    assert_eq!((st, len), (ParseStatus::Error, usize::MAX));
    let f = f.unwrap();
    assert_eq!((f.line, f.message.as_str()), (2, "unexpected numeric constant"));
    // an expression of the result evaluates
    let out = cx.scope(|cx, s| {
        let o = s.out(cx);
        let or = o.root();
        parse_bytes(cx, b"6 * 7", -1, o).unwrap();
        let e = s.root(cx, or.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let g = s.root(cx, cx.global_env());
        let v = s.out(cx);
        let vr = v.root();
        robigo_rt::eval(cx, e, g, v).unwrap();
        vr.bind(cx).as_vector::<f64>().unwrap().get(0)
    });
    assert_eq!(out, 42.0);
}

/// gram.y's classed parse errors are signalled from inside the parse, as
/// raiseParseError/raiseLexError signal them: R_ParseVector's caller gets
/// the error, not a status.
#[test]
fn r_parse_vector_signals_parse_error_conditions() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    for src in ["function(a, a) 1", "1 |> f(_)", "\"\\q\""] {
        let r = cx.scope(|cx, s| {
            let o = s.out(cx);
            parse_bytes(cx, src.as_bytes(), -1, o).map(|r| r.0)
        });
        assert!(r.is_err(), "{src}: {r:?}");
    }
    // a grammar error is still a status
    assert_eq!(strings(cx, &["x y"], -1).0, ParseStatus::Error);
}

/// The lexer's warnings of the tokens R_Parse reads: none past the n-th
/// expression, and those before a syntax error.
#[test]
fn r_parse_vector_warns_for_what_it_reads() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    let mut parse = |src: &str, n: i32| -> (ParseStatus, usize) {
        cx.clear_warnings();
        let st = cx.scope(|cx, s| {
            let o = s.out(cx);
            parse_bytes(cx, src.as_bytes(), n, o).unwrap().0
        });
        (st, cx.collected_warnings().len())
    };
    assert_eq!(parse("1; 1.1L", 1), (ParseStatus::Ok, 0));
    assert_eq!(parse("1; 1.1L", -1), (ParseStatus::Ok, 1));
    assert_eq!(parse("1.1L; )", -1), (ParseStatus::Error, 1));
    assert_eq!(parse("1.1L; f(2.5L,", -1), (ParseStatus::Incomplete, 2));
}

/// An isolate the embedder gave no `clib::EnvWrites` (as here) refuses
/// `Sys.setenv` and `Sys.unsetenv` before writing anything (their
/// `.Internal`s, which base's closures call).
#[test]
fn sys_setenv_refuses_in_an_isolate_not_given_the_environment() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    assert!(std::env::var_os("ROBIGO_NO_GRANT_A").is_none() && std::env::var_os("ROBIGO_NO_GRANT_B").is_none());
    let home = std::env::var_os("HOME");
    assert!(home.is_some(), "the test needs HOME set");
    let (_, err, ok) =
        run(cx, ".Internal(Sys.setenv(c(\"ROBIGO_NO_GRANT_A\", \"ROBIGO_NO_GRANT_B\"), c(\"x\", \"y\")))\n");
    assert!(!ok);
    assert!(
        err.contains(
            "robigo: Sys.setenv() in an isolate that was not given the process environment is not implemented yet"
        ),
        "{err}"
    );
    let (_, err, ok) = run(cx, ".Internal(Sys.unsetenv(\"HOME\"))\n");
    assert!(!ok);
    assert!(
        err.contains(
            "robigo: Sys.unsetenv() in an isolate that was not given the process environment is not implemented yet"
        ),
        "{err}"
    );
    assert!(std::env::var_os("ROBIGO_NO_GRANT_A").is_none() && std::env::var_os("ROBIGO_NO_GRANT_B").is_none());
    assert_eq!(std::env::var_os("HOME"), home, "Sys.unsetenv() unset HOME");
}

/// WASI OS-facility contracts: `Sys.umask` warns without `HAVE_UMASK`,
/// `system()` / `pipe()` surface `ENOSYS`, `capabilities()` reflects absent
/// OS facilities, and `R.version` reports `wasm32-unknown-wasi`.
#[cfg(target_os = "wasi")]
#[test]
fn wasi_os_facilities_behave_as_specified() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);

    let (_, err, ok) = run(cx, ".Internal(Sys.umask(NA_integer_))\n");
    assert!(ok, "{err}");
    assert!(err.contains("insufficient OS support on this platform"), "{err}");

    let (_, err, ok) = run(cx, ".Internal(system(\"echo hi\", TRUE, 0L, TRUE))\n");
    assert!(!ok);
    assert!(err.contains("cannot popen 'echo hi'"), "{err}");

    let (out, err, ok) = run(cx, "(.Internal(system(\"echo hi\", FALSE, 0L, TRUE)))\n");
    assert!(ok, "{err}");
    assert!(err.contains("error in running command"), "{err}");
    assert!(out.contains("127"), "{out}");

    let (_, err, ok) = run(cx, ".Internal(pipe(\"echo hi\", \"r\", \"\"))\n");
    assert!(!ok);
    assert!(err.contains("cannot open pipe() cmd 'echo hi'"), "{err}");

    let (out, err, ok) = run(cx, ".Internal(Version())$platform\n");
    assert!(ok, "{err}");
    assert!(out.contains("wasm32-unknown-wasi"), "{out}");

    let (out, err, ok) = run(cx, ".Internal(capabilities())[c(\"sockets\", \"fifo\", \"libcurl\", \"iconv\")]\n");
    assert!(ok, "{err}");
    assert!(out.contains("FALSE") && out.contains("TRUE"), "{out}");
}
