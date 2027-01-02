//! robigo-rt's command line as `R`'s: `-f FILE`'s transcript (each line read
//! written after its prompt, as `Rstd_ReadConsole` does when R is not
//! interactive) and the start-up errors, against GNU R 4.6.2's. Each case's
//! expected output was recorded with `R` in the oracle image
//! (`scripts/oracle-run.sh 4.6.2`), with the same arguments, in the
//! environment the conformance suites use (`LANGUAGE=en LC_ALL=C.UTF-8
//! TZ=UTC R_DEFAULT_PACKAGES=NULL`). The corpora in echo mode check the
//! transcript over whole files; these cases check the reader's edges.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[path = "common/db_tree.rs"]
mod db_tree;

fn inputs() -> Vec<(&'static str, Vec<u8>)> {
    let long = format!("x <- c({})\nlength(x)\n", vec!["1"; 2100].join(", "));
    vec![
        // a statement per `;`, a continued one, a comment, a blank line
        (
            "echo.R",
            b"x <- 1; y <- 2\nx +\n  y\n# a comment\n\nf <- function() {\n  1\n}\nf()\nprint(\"a\"); 3\n".to_vec(),
        ),
        ("nonl.R", b"cat(\"no newline\")".to_vec()),
        ("crlf.R", b"x <- 1\r\nx\r\n".to_vec()),
        ("error.R", b"stop(\"boom\")\n1\n".to_vec()),
        // fgets reads at most CONSOLE_BUFFER_SIZE - 1 bytes of a line
        ("long.R", long.into_bytes()),
        // strlen ends the line read at a NUL
        ("nul.R", b"x <- 1\x00junk\n2\n".to_vec()),
        // an empty read, parsed all the same (PARSE_EOF)
        ("nul0.R", b"\x00junk\n1\n".to_vec()),
        // R_NoEcho, as the console reads it at each prompt
        ("opt.R", b"getOption(\"echo\")\noptions(echo = FALSE)\n1\noptions(echo = TRUE)\n2\n".to_vec()),
        ("optna.R", b"options(echo = NA)\n3\n".to_vec()),
        ("last.R", b".Last <- function() cat(\"bye\\n\")\n1\n".to_vec()),
        ("stdin.R", b"1 + 1\n".to_vec()),
        // --interactive against -f and -e, in either order
        ("fi-file.R", b"cat(\"file\", interactive(), \"\\n\")\nstop(\"boom\")\ncat(\"after file\\n\")\n".to_vec()),
        ("fi-stdin.R", b"cat(\"stdin\", interactive(), \"\\n\")\nstop(\"boom2\")\ncat(\"after stdin\\n\")\n".to_vec()),
        // the interactive console (`R --no-readline --interactive`): the
        // prompts, no echo, an error that does not end the session, warnings
        // interactive: the line taken up to its first NUL (Rf_ReplIteration)
        ("interactive-nul.R", b"1;\x00junk\n2\n".to_vec()),
        // interactive: the error's traceback saved (jump_to_top_ex, R_Interactive)
        ("interactive-tb.R", b"options(keep.source = FALSE)\nf <- function() stop(\"boom\")\nf()\ntraceback()\n".to_vec()),
        ("interactive.R", b"1 + 1\ninteractive()\nx <- 2; x * 3\nstop(\"boom\")\nx\nf <- function(a) {\n  a + 1\n}\nf(1)\nwarning(\"careful\")\nlog(-1)\n\"after\"\n".to_vec()),
    ]
}

type Case = (&'static str, Vec<&'static str>, Option<&'static str>, Vec<u8>, &'static [u8], i32);

const GREETING: &[u8] = b"\nR version 4.6.2 (2026-10-29) -- \"Diversified Portfolio\"\nCopyright (C) 2026 The R Foundation for Statistical Computing\nPlatform: x86_64-pc-linux-gnu\n\nR is free software and comes with ABSOLUTELY NO WARRANTY.\nYou are welcome to redistribute it under certain conditions.\nType 'license()' or 'licence()' for distribution details.\n\nR is a collaborative project with many contributors.\nType 'contributors()' for more information and\n'citation()' on how to cite R or R packages in publications.\n\nType 'demo()' for some demos, 'help()' for on-line help, or\n'help.start()' for an HTML browser interface to help.\nType 'q()' to quit R.\n\n";

fn cases(long_src: &[u8]) -> Vec<Case> {
    const ECHO: &[u8] = b"> x <- 1; y <- 2\n> x +\n+   y\n[1] 3\n> # a comment\n> \n> f <- function() {\n+   1\n+ }\n> f()\n[1] 1\n> print(\"a\"); 3\n[1] \"a\"\n[1] 3\n> \n";
    let q = |f: &'static str| vec!["--vanilla", "--quiet", "--no-save", "-f", f];
    // the first 4095 bytes, then the rest of the line after a continuation prompt
    let first = long_src.iter().position(|&b| b == b'\n').unwrap() + 1;
    let long = [b"> ", &long_src[..4095], b"+ ", &long_src[4095..first], b"> length(x)\n[1] 2100\n> \n"].concat();
    let mut v: Vec<Case> = vec![
        ("echo", q("echo.R"), None, ECHO.to_vec(), b"", 0),
        ("nonl", q("nonl.R"), None, b"> cat(\"no newline\")\nno newline> \n".to_vec(), b"", 0),
        ("crlf", q("crlf.R"), None, b"> x <- 1\n> x\n[1] 1\n> \n".to_vec(), b"", 0),
        ("error", q("error.R"), None, b"> stop(\"boom\")\n".to_vec(), b"Error: boom\nExecution halted\n", 1),
        ("long", q("long.R"), None, long, b"", 0),
        ("nul", q("nul.R"), None, b"> x <- 1+ 2\n> \n".to_vec(), b"", 0),
        ("nul0", q("nul0.R"), None, b"> + 1\n[1] 1\n> \n".to_vec(), b"", 0),
        (
            "opt-f",
            q("opt.R"),
            None,
            b"> getOption(\"echo\")\n[1] TRUE\n> options(echo = FALSE)\n[1] 1\n> 2\n[1] 2\n> \n".to_vec(),
            b"",
            0,
        ),
        ("optna-f", q("optna.R"), None, b"> options(echo = NA)\n> 3\n[1] 3\n> \n".to_vec(), b"", 0),
        // Rscript: R_NoEcho until options(echo = TRUE)
        ("opt-rscript", vec!["--vanilla", "opt.R"], None, b"[1] FALSE\n[1] 1\n> 2\n[1] 2\n> \n".to_vec(), b"", 0),
        // end_Rmainloop's newline comes before .Last
        ("last", q("last.R"), None, b"> .Last <- function() cat(\"bye\\n\")\n> 1\n[1] 1\n> \nbye\n".to_vec(), b"", 0),
        (
            "no-echo",
            vec!["--vanilla", "--no-echo", "-f", "echo.R"],
            None,
            b"[1] 3\n[1] 1\n[1] \"a\"\n[1] 3\n".to_vec(),
            b"",
            0,
        ),
        ("file-eq", vec!["--vanilla", "--quiet", "--file=echo.R"], None, ECHO.to_vec(), b"", 0),
        (
            "interactive-nul",
            vec!["--no-readline", "--interactive", "--no-save", "--quiet"],
            Some("interactive-nul.R"),
            b"> [1] 1\n> [1] 2\n> \n".to_vec(),
            b"",
            0,
        ),
        (
            "interactive-tb",
            vec!["--no-readline", "--interactive", "--no-save", "--quiet"],
            Some("interactive-tb.R"),
            b"> > > > 2: stop(\"boom\")\n1: f()\n> \n".to_vec(),
            b"Error in f() : boom\n",
            0,
        ),
        (
            "interactive",
            vec!["--no-readline", "--interactive", "--no-save", "--quiet"],
            Some("interactive.R"),
            b"> [1] 2\n> [1] TRUE\n> [1] 6\n> > [1] 2\n> + + > [1] 2\n> > [1] NaN\n> [1] \"after\"\n> \n".to_vec(),
            b"Error: boom\nWarning message:\ncareful \nWarning message:\nIn log(-1) : NaNs produced\n",
            0,
        ),
        // --interactive ends the unix front end's own options: a -f or -e
        // after it is not seen, and R reads stdin interactively; one before
        // it makes R not interactive (system.c: R_Interactive && ...).
        // R_common_command_line's options count wherever they stand.
        (
            "interactive-then-f",
            vec!["--no-save", "--no-readline", "--quiet", "--interactive", "-f", "fi-file.R"],
            Some("fi-stdin.R"),
            b"> stdin TRUE \n> > after stdin\n> \n".to_vec(),
            b"Error: boom2\n",
            0,
        ),
        (
            "f-then-interactive",
            vec!["--no-save", "--no-readline", "--quiet", "-f", "fi-file.R", "--interactive"],
            Some("fi-stdin.R"),
            b"> cat(\"file\", interactive(), \"\\n\")\nfile FALSE \n> stop(\"boom\")\n".to_vec(),
            b"Error: boom\nExecution halted\n",
            1,
        ),
        (
            "interactive-then-e",
            vec!["--no-save", "--no-readline", "--quiet", "--interactive", "-e", "1"],
            Some("fi-stdin.R"),
            b"> stdin TRUE \n> > after stdin\n> \n".to_vec(),
            b"Error: boom2\n",
            0,
        ),
        (
            "interactive-then-quiet",
            vec!["--no-save", "--no-readline", "--interactive", "--quiet"],
            Some("fi-stdin.R"),
            b"> stdin TRUE \n> > after stdin\n> \n".to_vec(),
            b"Error: boom2\n",
            0,
        ),
        (
            "file-stdin",
            vec!["--vanilla", "--quiet", "--file=-"],
            Some("stdin.R"),
            b"> 1 + 1\n[1] 2\n> \n".to_vec(),
            b"",
            0,
        ),
        // the R front end's check (R.sh.in)
        (
            "f-dash",
            vec!["--vanilla", "--quiet", "-f", "-"],
            Some("stdin.R"),
            Vec::new(),
            b"ERROR: option '-f' requires a filename argument\n",
            1,
        ),
        (
            "e-and-f",
            vec!["--r-front", "--vanilla", "--quiet", "-e", "1", "-f", "echo.R"],
            None,
            b"Fatal error: cannot use -e with -f or --file\n".to_vec(),
            b"",
            2,
        ),
        (
            "f-and-e",
            vec!["--vanilla", "--quiet", "-f", "echo.R", "-e", "1"],
            None,
            b"Fatal error: cannot use -e with -f or --file\n".to_vec(),
            b"",
            2,
        ),
        (
            "extra",
            vec!["--vanilla", "--quiet", "-f", "stdin.R", "extra"],
            None,
            b"ARGUMENT 'extra' __ignored__\n\n> 1 + 1\n[1] 2\n> \n".to_vec(),
            b"",
            0,
        ),
        (
            "args",
            vec!["--vanilla", "--quiet", "-f", "stdin.R", "--args", "a", "b"],
            None,
            b"> 1 + 1\n[1] 2\n> \n".to_vec(),
            b"",
            0,
        ),
        (
            "missing",
            q("nope.R"),
            None,
            b"Fatal error: cannot open file 'nope.R': No such file or directory\n".to_vec(),
            b"",
            2,
        ),
        (
            "stdin-no-echo",
            vec!["--vanilla", "--no-echo"],
            Some("echo.R"),
            b"[1] 3\n[1] 1\n[1] \"a\"\n[1] 3\n".to_vec(),
            b"",
            0,
        ),
        ("stdin-quiet", vec!["--vanilla", "--quiet"], Some("stdin.R"), b"> 1 + 1\n[1] 2\n> \n".to_vec(), b"", 0),
        // --args ends the options in any mode
        ("stdin-args", vec!["--vanilla", "--no-echo", "--args", "a"], Some("stdin.R"), b"[1] 2\n".to_vec(), b"", 0),
        // --no-echo is SA_NOSAVE too
        ("stdin-no-echo-save", vec!["--no-echo"], Some("stdin.R"), b"[1] 2\n".to_vec(), b"", 0),
        // stdin needs the save action named, a FILE implies it
        (
            "stdin-no-save",
            vec!["--quiet"],
            Some("stdin.R"),
            Vec::new(),
            b"Fatal error: you must specify '--save', '--no-save' or '--vanilla'\n",
            2,
        ),
        ("f-implies-no-save", vec!["--quiet", "-f", "stdin.R"], None, b"> 1 + 1\n[1] 2\n> \n".to_vec(), b"", 0),
        (
            "rscript-missing",
            vec!["nope.R"],
            None,
            b"Fatal error: cannot open file 'nope.R': No such file or directory\n".to_vec(),
            b"",
            2,
        ),
    ];
    if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64")) {
        let greet: [Case; 2] = [
            (
                "greeting-f",
                vec!["--vanilla", "--no-save", "-f", "stdin.R"],
                None,
                [GREETING, b"> 1 + 1\n[1] 2\n> \n"].concat(),
                b"",
                0,
            ),
            (
                "greeting-stdin",
                vec!["--vanilla", "--no-save"],
                Some("stdin.R"),
                [GREETING, b"> 1 + 1\n[1] 2\n> \n"].concat(),
                b"",
                0,
            ),
        ];
        v.extend(greet);
    }
    v
}

/// `robigo-rt ARGS` in `dir`: (stdout, stderr, status). The child inherits
/// the verification modes scripts/rt-ci.py runs the tests under (gctorture,
/// the moving collector, the observation modes, `ROBIGO_GC_STATS=check`'s
/// panics), so the cases hold under each; the reports those modes write to
/// stderr are not the program's and are left out.
fn run(dir: &Path, args: &[&str], stdin: Option<&str>) -> (Vec<u8>, Vec<u8>, i32) {
    run_env(dir, args, stdin, &[])
}

fn run_env(dir: &Path, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> (Vec<u8>, Vec<u8>, i32) {
    let mut cmd = db_tree::rt_command();
    cmd.args(args).current_dir(dir).env("LANGUAGE", "en").env("LC_ALL", "C.UTF-8").env("TZ", "UTC");
    // (an inherited R_HOME, GNU R's, robigo-rt ignores with a warning on
    // stdout)
    cmd.env("R_DEFAULT_PACKAGES", "NULL")
        .env_remove("R_HOME")
        .env_remove("ROBIGO_FAIL_ALLOC_AT")
        .env_remove("ROBIGO_BOOT_VERBOSE");
    // the pin report to stderr (`1`); to a file it stays, as rt-ci's check
    if std::env::var_os("ROBIGO_GC_PIN_REPORT").is_some_and(|v| v == "1") {
        cmd.env_remove("ROBIGO_GC_PIN_REPORT");
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("run robigo-rt");
    let input = stdin.map(|f| std::fs::read(dir.join(f)).unwrap()).unwrap_or_default();
    // from a thread, so a large input cannot block against a full stdout
    // pipe; a program that exits before reading all of it (an error, q())
    // leaves the rest unread, as GNU R does, and the transcript is the judge
    let mut pipe = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || match pipe.write_all(&input) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => r,
    });
    let o = child.wait_with_output().unwrap();
    writer.join().unwrap().expect("write robigo-rt's stdin");
    // ROBIGO_GC_STATS' report (the heap's, when the isolate is dropped)
    let err: Vec<u8> = o
        .stderr
        .split_inclusive(|&b| b == b'\n')
        .filter(|l| !l.starts_with(b"robigo gc: "))
        .flatten()
        .copied()
        .collect();
    (o.stdout, err, o.status.code().unwrap_or(-1))
}

#[test]
fn the_command_line_and_transcript_are_gnu_rs() {
    let dir: PathBuf = std::env::temp_dir().join(format!("robigo-rt-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let inputs = inputs();
    for (name, src) in &inputs {
        std::fs::write(dir.join(name), src).unwrap();
    }
    let long_src = &inputs.iter().find(|(n, _)| *n == "long.R").unwrap().1;
    let mut failed = Vec::new();
    for (name, args, stdin, out, err, status) in cases(long_src) {
        let got = run(&dir, &args, stdin);
        if got != (out.clone(), err.to_vec(), status) {
            failed.push(format!(
                "{name}: got\n  stdout {:?}\n  stderr {:?}\n  status {}\nwant\n  stdout {:?}\n  stderr {:?}\n  status {status}",
                String::from_utf8_lossy(&got.0),
                String::from_utf8_lossy(&got.1),
                got.2,
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(err),
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A locale the C library does not have: setup_Rmainloop's deferred
/// warnings, one per category, "During startup - " (GNU R 4.6.2's, on the
/// oracle), and the C locale; quiet when neither LANG nor LC_ALL is set.
#[test]
fn a_missing_locale_warns_during_startup_and_uses_c() {
    let expr = "cat(l10n_info()[[4]], '\\n')";
    let (out, err, status) =
        run_env(&std::env::temp_dir(), &["--vanilla", "-e", expr], None, &[("LC_ALL", "xx_YY.UTF-8")]);
    let mut want = String::from("During startup - Warning messages:\n");
    for (i, c) in ["LC_CTYPE", "LC_COLLATE", "LC_TIME", "LC_MESSAGES", "LC_MONETARY", "LC_PAPER", "LC_MEASUREMENT"]
        .iter()
        .enumerate()
    {
        want.push_str(&format!("{}: Setting {c} failed, using \"C\" \n", i + 1));
    }
    assert_eq!(String::from_utf8_lossy(&err), want);
    assert_eq!((String::from_utf8_lossy(&out).as_ref(), status), ("ANSI_X3.4-1968 \n", 0));
}

/// A missing locale under a profile's `options(warn = 2)`: the first
/// deferred warning is an error on the top level, and `check_session_exit`
/// halts a script before it runs, also when the profile unsets LC_ALL and
/// LANG (the warnings were queued before it ran). With an `options(error)`
/// handler R goes on: back after `.First.sys`'s `SETJMP`, it raises the
/// warnings again from the first, which pass once the handler has lowered
/// `warn`, after one retry or two, and the start ends as usual (GNU R
/// 4.6.2's, on the oracle).
#[test]
fn a_deferred_warning_made_an_error_halts_a_script_or_is_raised_again() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-cli-deferred-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let converted = "Error: (converted from warning) Setting LC_CTYPE failed, using \"C\"\n";
    let mut warned = String::from("During startup - Warning messages:\n");
    for (i, c) in ["LC_CTYPE", "LC_COLLATE", "LC_TIME", "LC_MESSAGES", "LC_MONETARY", "LC_PAPER", "LC_MEASUREMENT"]
        .iter()
        .enumerate()
    {
        warned.push_str(&format!("{}: Setting {c} failed, using \"C\" \n", i + 1));
    }
    let args = ["--no-environ", "--no-site-file", "-e", "cat('script ran', if (exists('n')) n, '\\n')"];
    let halted = (String::new(), format!("{converted}Execution halted\n"), 1);
    for (profile, want) in [
        ("options(warn = 2)\n", halted.clone()),
        ("options(warn = 2); Sys.unsetenv(c(\"LC_ALL\", \"LANG\"))\n", halted.clone()),
        (
            "options(warn = 2, error = function() options(warn = 0))\n",
            ("script ran \n".to_string(), format!("{converted}{warned}"), 0),
        ),
        // (two retries: the warnings pass on the third pass)
        (
            "n <- 0\noptions(warn = 2, error = function() { n <<- n + 1; if (n >= 2) options(warn = 0) })\n",
            ("script ran 2 \n".to_string(), format!("{converted}{converted}{warned}"), 0),
        ),
    ] {
        let prof = dir.join("profile.R");
        std::fs::write(&prof, profile).unwrap();
        let p = prof.to_str().unwrap();
        let (out, err, status) = run_env(
            &dir,
            &args,
            None,
            &[("LC_ALL", "xx_YY.UTF-8"), ("R_PROFILE_USER", p), ("HOME", dir.to_str().unwrap())],
        );
        assert_eq!(
            (String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned(), status),
            want,
            "{profile:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under `LC_ALL=C`, GNU R's lexer does not skip a no-break space (it
/// raises "invalid multibyte character in parser"), with any `n`: a finite
/// `n` must not let the port's Unicode lexer skip it into a value. The text
/// is checked whole, so the refusal also covers bytes after the requested
/// expressions (more than GNU R rejects).
#[test]
fn a_c_locale_refuses_non_ascii_outside_strings_whatever_n() {
    let refused =
        "robigo: non-ASCII characters outside strings and comments in a non-UTF-8 locale are not implemented yet";
    // (the bytes 31 20 C2 A0 0A, C2 A0 0A and 31 0A C3 A9 0A, as escapes)
    for bytes in [r"1 \xc2\xa0\n", r"\xc2\xa0\n", r"1\n\xc3\xa9\n"] {
        let expr = format!("cat(tryCatch(deparse(parse(text = \"{bytes}\", n = 1)), error = conditionMessage), '\\n')");
        let (out, _, status) = run_env(&std::env::temp_dir(), &["--vanilla", "-e", &expr], None, &[("LC_ALL", "C")]);
        assert_eq!((String::from_utf8_lossy(&out).as_ref(), status), (format!("{refused} \n").as_str(), 0), "{bytes}");
    }
}

#[test]
fn the_save_check_does_not_wait_for_stdin() {
    let mut cmd = db_tree::rt_command();
    cmd.arg("--quiet").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("run robigo-rt");
    // (stdin stays open until the child has exited)
    let held = child.stdin.take();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break Some(st);
        }
        if start.elapsed() > std::time::Duration::from_secs(20) {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    drop(held);
    let out = child.wait_with_output().unwrap();
    assert_eq!(status.and_then(|s| s.code()), Some(2), "robigo-rt waited for stdin to end");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Fatal error: you must specify '--save', '--no-save' or '--vanilla'\n"
    );
}

#[test]
fn interactive_r_without_a_save_action_starts() {
    let (out, err, status) = run(&std::env::temp_dir(), &["--interactive", "--quiet"], None);
    assert_eq!(status, 0, "stderr: {}", String::from_utf8_lossy(&err));
    assert!(err.is_empty(), "stderr: {}", String::from_utf8_lossy(&err));
    assert!(String::from_utf8_lossy(&out).contains("> "), "stdout: {}", String::from_utf8_lossy(&out));
}

/// The console reads stdin as the session goes, a line at a time as
/// `fgets` does: a statement's value shows while the pipe is still open
/// (an R that read all of stdin first would wait for its end), in the
/// interactive console and in R reading stdin as a script alike.
#[test]
fn the_console_answers_before_stdin_ends() {
    use std::io::{Read, Write};
    for args in [&["--vanilla", "--quiet"][..], &["--no-readline", "--interactive", "--vanilla", "--quiet"][..]] {
        let mut cmd = db_tree::rt_command();
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().expect("run robigo-rt");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"1 + 1\n").unwrap();
        stdin.flush().unwrap();
        // read stdout until the value shows, with the pipe still open
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut b = [0u8; 256];
            while let Ok(n) = stdout.read(&mut b) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&b[..n]);
                if got.windows(6).any(|w| w == b"[1] 2\n") {
                    let _ = tx.send(got);
                    return;
                }
            }
            // (the sender dropped here ends the wait at once: no value)
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(60));
        drop(stdin);
        if got.is_err() {
            // (a console that never answered may never end either)
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(got.is_ok(), "{args:?}: no value before stdin ended");
    }
}

/// `options(keep.source = TRUE)` is accepted (options.c: a logical of
/// length one, else "invalid value for 'keep.source'"), and the console
/// keeps source references from the next statement on (R_Parse1Buffer).
/// `R_KEEP_PKG_SOURCE=yes` starts `keep.source.pkgs` TRUE, as options.c's
/// InitOptions does (`keep.source` is Common.R's `interactive()`), and
/// sys.source then keeps them (loadNamespace's path).
#[test]
fn keep_source_true_is_accepted_and_keep_pkg_source_read() {
    let expr = "options(keep.source = TRUE); f <- function(x)  x # k\nf; cat(getOption('keep.source'), '\n')";
    let (out, err, status) = run(&std::env::temp_dir(), &["--vanilla", "-e", expr], None);
    // (the srcref ends at the body: the comment after it is not the
    // function's; GNU R 4.6.2's output)
    assert_eq!(String::from_utf8_lossy(&out), "function(x)  x\nTRUE \n");
    assert_eq!((String::from_utf8_lossy(&err).as_ref(), status), ("", 0));
    let expr = "cat(getOption('keep.source'), getOption('keep.source.pkgs'), '\\n')";
    for (v, want) in [("yes", "FALSE TRUE \n"), ("no", "FALSE FALSE \n"), ("YES", "FALSE FALSE \n")] {
        let (out, _, status) =
            run_env(&std::env::temp_dir(), &["--vanilla", "-e", expr], None, &[("R_KEEP_PKG_SOURCE", v)]);
        assert_eq!((String::from_utf8_lossy(&out).as_ref(), status), (want, 0), "R_KEEP_PKG_SOURCE={v}");
    }
    let dir = std::env::temp_dir();
    let f = dir.join(format!("robigo-rt-cli-keep-pkg-source-{}.R", std::process::id()));
    std::fs::write(&f, "g <- function(y)   y  # kept\n").unwrap();
    let expr = format!(
        "e <- new.env(); sys.source('{}', envir = e, keep.source = getOption('keep.source.pkgs')); e$g",
        f.display()
    );
    let (out, _, status) = run_env(&dir, &["--vanilla", "-e", &expr], None, &[("R_KEEP_PKG_SOURCE", "yes")]);
    let _ = std::fs::remove_file(&f);
    // (then its environment's line, an address)
    let out = String::from_utf8_lossy(&out);
    assert!(out.starts_with("function(y)   y\n<environment: 0x") && status == 0, "{out:?} {status}");
}

/// An empty `R_TRANSLATIONS` is GNU R 4.6.2's fatal start-up error
/// (main.c's BindDomain: `Rasprintf_malloc` of "" fails): "Fatal error:
/// allocation failure in BindDomain" on stdout, status 2 (R_Suicide).
#[test]
fn an_empty_r_translations_is_fatal() {
    let (out, err, status) = run_env(&std::env::temp_dir(), &["--vanilla", "-e", "1"], None, &[("R_TRANSLATIONS", "")]);
    assert_eq!(String::from_utf8_lossy(&out), "Fatal error: allocation failure in BindDomain\n");
    assert_eq!(String::from_utf8_lossy(&err), "");
    assert_eq!(status, 2);
}

/// R_CleanTempDir at every orderly end (repl.rs `clean_up_tail`): with
/// `TMPDIR` a fresh directory, nothing is left in it after the end of `-e`,
/// `quit()`, an error at the top level (the halt) or BindDomain's suicide;
/// and an exit finalizer, which runs first, still sees the directory. (A
/// panic or an abort removes nothing, as in GNU R.)
#[test]
fn the_session_temp_dir_is_removed_at_every_orderly_end() {
    let fin = "e <- new.env(); reg.finalizer(e, function(e) cat('fin', dir.exists(tempdir()), '\\n'), onexit = TRUE)";
    let cases: [(&str, &[&str], &[(&str, &str)]); 5] = [
        ("the end", &["--vanilla", "-e", "cat(dir.exists(tempdir()), '\\n')"], &[]),
        ("quit()", &["--vanilla", "-e", "invisible(tempdir()); quit('no', 3)"], &[]),
        ("an error", &["--vanilla", "-e", "invisible(tempdir()); stop('x')"], &[]),
        ("BindDomain's suicide", &["--vanilla", "-e", "1"], &[("R_TRANSLATIONS", "")]),
        ("an exit finalizer", &["--vanilla", "-e", fin], &[]),
    ];
    for (k, (what, args, env)) in cases.iter().enumerate() {
        let tmp = std::env::temp_dir().join(format!("robigo-tmpdir-test-{}-{k}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let t = tmp.to_str().unwrap().to_owned();
        let mut env: Vec<(&str, &str)> = env.to_vec();
        env.push(("TMPDIR", &t));
        let (out, err, status) = run_env(&std::env::temp_dir(), args, None, &env);
        let left: Vec<_> = std::fs::read_dir(&tmp).unwrap().flatten().map(|e| e.file_name()).collect();
        let _ = std::fs::remove_dir_all(&tmp);
        let (out, err) = (String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
        assert!(left.is_empty(), "{what}: {left:?} left in TMPDIR (status {status}; stdout {out:?}; stderr {err:?})");
        if *what == "an exit finalizer" {
            assert!(out.contains("fin TRUE"), "{what}: the finalizer did not see the directory: {out:?} {err:?}");
        }
        if *what == "the end" {
            assert!(out.contains("TRUE"), "{what}: no session directory: {out:?} {err:?}");
        }
    }
}

#[test]
fn connections_unserialize_and_startup_sigint_match_gnu_r() {
    let script = r#"
p1 <- tempfile(); writeBin(as.raw(1:10), p1)
stopifnot(identical(tryCatch(readBin(gzfile(p1), "raw", 10), error = conditionMessage), "can only read from a binary connection"))

p2 <- tempfile(); writeBin(charToRaw("x\r"), p2)
con2 <- file(p2)
stopifnot(identical(readLines(con2, 1), "x"), identical(readLines(con2, 1), "x"))
close(con2)

p3 <- tempfile(); con3 <- file(p3, "w"); serialize(1L, con3, ascii = TRUE); close(con3)
con3 <- file(p3, "r")
stopifnot(identical(unserialize(con3), 1L))
stopifnot(identical(tryCatch(unserialize(con3), error = conditionMessage), "unknown input format"))
close(con3)

p4 <- tempfile(); writeBin(c(charToRaw("RDX3\nX\n"), as.raw(0)), p4)
tryCatch(load(p4, new.env(), verbose = TRUE), error = function(e) NULL)
cat("AFTER_LOAD_HDR\n")
invisible(unserialize(serialize(list(a = 1L), NULL)))
p5 <- tempfile(); writeBin(c(charToRaw("RDX2\n"), serialize(as.name("xxx"), NULL, version = 2L)[1:18]), p5)
tryCatch(load(p5, new.env(), verbose = TRUE), error = function(e) NULL)
cat("AFTER_LOAD_NESTED\n")
invisible(unserialize(serialize(list(a = 1L), NULL)))
cat("OK\n")
"#;
    let (out, err, status) = run_env(&std::env::temp_dir(), &["--vanilla", "-e", script], None, &[]);
    let out_s = String::from_utf8_lossy(&out);
    assert_eq!(status, 0, "stdout: {out_s}\nstderr: {}", String::from_utf8_lossy(&err));
    let (_, rest) = out_s.split_once("AFTER_LOAD_HDR\n").expect("AFTER_LOAD_HDR marker");
    let (after_hdr, after_nested) = rest.split_once("AFTER_LOAD_NESTED\n").expect("AFTER_LOAD_NESTED marker");
    assert!(after_hdr.contains("  [1]\n"), "header-error unserialize should print [1] trace: {after_hdr:?}");
    assert!(!after_nested.contains("[1]"), "nested-error unserialize should suppress trace: {after_nested:?}");
    assert!(after_nested.contains("OK"), "stdout: {out_s}");

    let prof = std::env::temp_dir().join(format!("robigo-sigint-prof-{}.R", std::process::id()));
    std::fs::write(
        &prof,
        "options(interrupt = function() cat('CAUGHT_SIGINT\\n'))\ntools::pskill(Sys.getpid(), tools::SIGINT)\n",
    )
    .unwrap();
    let prof_str = prof.to_str().unwrap().to_owned();
    let (out, err, status) =
        run_env(&std::env::temp_dir(), &["--no-save", "-e", "cat('NO\\n')"], None, &[("R_PROFILE_USER", &prof_str)]);
    let _ = std::fs::remove_file(&prof);
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 1, "expected halt status 1, got {status}; out={out_s:?} err={err_s:?}");
    assert!(out_s.contains("CAUGHT_SIGINT"), "interrupt handler did not run: out={out_s:?} err={err_s:?}");
    assert!(!out_s.contains("NO"), "script should not run after startup interrupt: out={out_s:?}");
}

#[test]
fn parse_subcommand_oracle_parity_and_check_mode() {
    let dir = std::env::temp_dir().join(format!("robigo-parse-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    let ok = write("ok.R", b"x <- 1 + 2\n");
    let utf8hi = write("utf8hi.R", b"x <- \"\xf4\x90\x80\x80\"\n");
    let special_hi = write("special_hi.R", b"a %\xf4\x90\x80\x80% b\n");
    let backtick_hi = write("backtick_hi.R", b"`\xf4\x90\x80\x80`\n");
    let pipe_bad = write("pipe.R", b"x |> f()[1]\n");
    let under_bad = write("under.R", b"_\n");
    let nest_bad = write("nest.R", format!("{}1{}\n", "(".repeat(60), ")".repeat(60)).as_bytes());
    let latin1_bad = write("latin1.R", b"x <- \"\xe9\"\n");
    let trunc_no_nl = write("trunc_no_nl.R", b"\xf4\x90\x80");
    let raw_esc_bad = write("raw_esc.R", b"\"\\\xf4\x90\x80\x80\"\n");

    // Valid files: dump mode prints tree, --check prints nothing and exits 0.
    for p in [&ok, &utf8hi, &special_hi, &backtick_hi] {
        let ps = p.to_str().unwrap();
        let (out, err, status) = run_env(&dir, &["parse", ps], None, &[]);
        assert_eq!(status, 0, "{ps}: err={:?}", String::from_utf8_lossy(&err));
        assert!(!out.is_empty(), "{ps}: expected parse dump");
        assert!(!out.windows(4).any(|w| w == b"\\032"), "{ps}: leaked \\032 in {:?}", String::from_utf8_lossy(&out));
        let (out, err, status) = run_env(&dir, &["parse", "--check", ps], None, &[]);
        assert_eq!(status, 0, "{ps} --check: err={:?}", String::from_utf8_lossy(&err));
        assert!(out.is_empty() && err.is_empty(), "{ps} --check: expected quiet exit 0");
    }

    // Rejected files: dump mode prints error and exits 1, --check is silent and exits 1.
    for (p, needle) in [
        (&pipe_bad, "function '[' not supported in RHS call of a pipe"),
        (&under_bad, "invalid use of pipe placeholder"),
        (&nest_bad, "contextstack overflow"),
        (&latin1_bad, "invalid multibyte character in parser"),
        (&trunc_no_nl, "invalid multibyte character in parser"),
    ] {
        let ps = p.to_str().unwrap();
        let (out, err, status) = run_env(&dir, &["parse", ps], None, &[]);
        assert_eq!(status, 1, "{ps}: expected exit 1, out={:?}", String::from_utf8_lossy(&out));
        let err_s = String::from_utf8_lossy(&err);
        assert!(err_s.contains(needle), "{ps}: expected {needle:?} in {err_s:?}");
        let (out, err, status) = run_env(&dir, &["parse", "--check", ps], None, &[]);
        assert_eq!(status, 1, "{ps} --check: expected exit 1");
        assert!(out.is_empty() && err.is_empty(), "{ps} --check: expected quiet exit 1");
    }

    // S6: unrecognized escape preserves raw byte 0xf4 on stderr (not U+FFFD).
    let ps = raw_esc_bad.to_str().unwrap();
    let (_out, err, status) = run_env(&dir, &["parse", ps], None, &[]);
    assert_eq!(status, 1);
    assert!(err.windows(4).any(|w| w == b"'\\\xf4'"), "expected raw 0xf4 in stderr: {err:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shared_auto_always_differences_match_gnu_r() {
    let script = r#"
# f2: deparse(call("\xff")) raises invalid multibyte string
stopifnot(identical(
  tryCatch(deparse(call("\xff")), error = conditionMessage),
  "invalid multibyte string at '<ff>'"
))

# f9: on.exit validates `add` before evaluating `after`
f9 <- function() on.exit(NULL, add = pairlist(1), after = z_does_not_exist)
stopifnot(identical(
  tryCatch(f9(), error = conditionMessage),
  "invalid 'add' argument"
))

# f10: identifier >= 8191 bytes raises input buffer overflow (8190 fits with NUL)
stopifnot(length(parse(text = paste0(strrep("a", 8190), " <- 1"))) == 1L)
stopifnot(identical(
  tryCatch(parse(text = paste0(strrep("a", 8191), " <- 1")), error = conditionMessage),
  "input buffer overflow (<input>:1:8191)"
))
stopifnot(identical(
  tryCatch(parse(text = paste0(strrep("a", 8192), " <- 1")), error = conditionMessage),
  "input buffer overflow (<input>:1:8192)"
))
stopifnot(identical(
  tryCatch(parse(text = paste0(strrep("a", 8191), "\xc3("), encoding = "UTF-8"), error = conditionMessage),
  "invalid multibyte character in parser (<input>:1:8193)"
))
stopifnot(length(parse(text = paste0(strrep("\u00e9", 4095), " <- 1"))) == 1L)
stopifnot(identical(
  tryCatch(parse(text = paste0(strrep("\u00e9", 4096), " <- 1")), error = conditionMessage),
  "input buffer overflow (<input>:1:4096)"
))

# f11: `$` with `...` as object (atomic, list, empty, trailing force, S3 tags)
f11 <- function(...) ...$a
stopifnot(identical(f11(list(a = 42L)), 42L))
stopifnot(identical(tryCatch(f11(1), error = conditionMessage), "$ operator is invalid for atomic vectors"))
stopifnot(identical(tryCatch(f11(), error = conditionMessage), "$ operator is invalid for atomic vectors"))
stopifnot(identical(tryCatch(f11(list(a = 42L), stop("boom")), error = conditionMessage), "boom"))
stopifnot(identical(
  tryCatch(f11(structure(list(a = 42L), class = "nodollarmeth"), stop("boom2")), error = conditionMessage),
  "boom2"
))
`$.dotsbox` <- function(x, name) paste0("s3:", name)
obj <- structure(list(), class = "dotsbox")
stopifnot(identical(f11(obj), "s3:a"))
stopifnot(grepl("unused argument", tryCatch(f11(z = obj), error = conditionMessage)))
f11_named <- function(...) `$`(..., name = a)
stopifnot(identical(f11_named(obj), "s3:a"))

# f14: [[Inf]]<- and [[1e300]]<- raise subscript out of bounds (not huge alloc)
y <- list(1)
stopifnot(identical(tryCatch({ y[[Inf]] <- 1 }, error = conditionMessage), "[[ ]] subscript out of bounds"))
stopifnot(identical(tryCatch({ y[[1e300]] <- 1 }, error = conditionMessage), "[[ ]] subscript out of bounds"))
cat("ALL_1114_OK\n")
"#;
    let (out, err, status) = run_env(&std::env::temp_dir(), &["--vanilla", "-e", script], None, &[]);
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert!(out_s.contains("ALL_1114_OK"), "stdout={out_s:?}\nstderr={err_s:?}");
}

// #1136's edge cases, as three tests rather than one: the script in each
// compiler mode and the return() probes. libtest runs them side by side, so
// rt-ci's two gctorture crate-test steps (modes shard) no longer wait on the
// six robigo-rt runs one after another: as one test it came last, alone,
// for 18.7 and 12.5 minutes of the steps' 26.1 and 16.3 on a slow runner
// (CI job 149021232004, 2026-12-10), most of it the script's `always` run
// (cmp.R compiles every closure under gctorture).
const C1_1136_SCRIPT: &str = r#"
# #1136 (1): `next` from a `for` sequence in an assignment's value inside a
# loop with no flagged context translates cleanly instead of failing with
# "the translation cannot follow"; unexecuted sites return normally and
# executed sites raise the explicit runtime not-implemented error.
f1 <- compiler::cmpfun(function() {
  y <- list(1, 2)
  O <- list()
  y[[{ return(18); repeat { O[[1L]] <- for (i in next) 1 }; 1 }]] <- 9
})
stopifnot(identical(f1(), 18))

f1_branch <- compiler::cmpfun(function(take) {
  y <- list(1, 2)
  O <- list()
  y[[{ repeat { if (!take) return(18L); O[[1L]] <- for (i in next) 1 }; 1 }]] <- 9
})
stopifnot(identical(f1_branch(FALSE), 18L))
err_take <- tryCatch(f1_branch(TRUE), error = conditionMessage)
stopifnot(grepl("left the value of a complex assignment", err_take))

# Jumping out of INCLNKSTK to STEPFOR or breaking out of the loop without a
# flagged LoopCtx also raises the runtime refusal rather than diverging.
f1_stepfor <- compiler::cmpfun(function() {
  y <- list(1, 2)
  O <- list()
  y[[{ for (k in 1:3) O[[1L]] <- for (i in next) 1; 1L }]] <- 9
  y
})
stopifnot(grepl("left the value of a complex assignment", tryCatch(f1_stepfor(), error = conditionMessage)))

f1_break <- compiler::cmpfun(function() {
  y <- list(1, 2)
  O <- list()
  y[[{ repeat { O[[1L]] <- for (i in break) 1 }; 1L }]] <- 9
  y
})
stopifnot(grepl("left the value of a complex assignment", tryCatch(f1_break(), error = conditionMessage)))

# #1136 (3): `y[[function() return(45)]] <- 1` reports invalid subscript type
# across vectors, lists, pairlists, and calls.
for (yinit in list(pairlist(1), quote(a + b), list(1, 2), 1:2)) {
  f3 <- compiler::cmpfun(function(y) { y[[function() return(45)]] <- 1 })
  msg <- tryCatch(f3(yinit), error = conditionMessage)
  stopifnot(identical(msg, "invalid subscript type 'closure'"))
}

# #1136 (4): active-binding call counts in complex assignments match GNU R
# (STARTASSIGN routes active bindings through EnsureLocal).
e4 <- new.env(parent = emptyenv())
reads <- 0L; writes <- 0L; val <- list(a = 1L)
makeActiveBinding("x", function(v) {
  if (missing(v)) { reads <<- reads + 1L; val } else { writes <<- writes + 1L; val <<- v }
}, e4)
eval(compiler::compile(quote({ x$a <- 2L; x[["a"]] <- 3L })), envir = e4)
stopifnot(identical(reads, 4L), identical(writes, 4L))

e4s <- new.env(parent = baseenv())
r2 <- 0L; w2 <- 0L; val2 <- list(a = 1L)
makeActiveBinding("shared", function(v) {
  if (missing(v)) { r2 <<- r2 + 1L; val2 } else { w2 <<- w2 + 1L; val2 <<- v }
}, e4s)
f4s <- compiler::cmpfun(function() { shared$a <<- 2L; shared[["a"]] <<- 3L })
environment(f4s) <- e4s
f4s()
stopifnot(identical(r2, 2L), identical(w2, 2L))

cat("ALL_1136_OK\n")
"#;

fn c1_1136_script(mode: &str) {
    let (out, err, status) =
        run_env(&std::env::temp_dir(), &["--vanilla", "-e", C1_1136_SCRIPT], None, &[("ROBIGO_RT_COMPILER", mode)]);
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "mode={mode} stdout={out_s:?}\nstderr={err_s:?}");
    assert!(out_s.contains("ALL_1136_OK"), "mode={mode} stdout={out_s:?}\nstderr={err_s:?}");
}

#[test]
fn c1_complex_assignment_edge_cases_1136_auto() {
    c1_1136_script("auto");
}

#[test]
fn c1_complex_assignment_edge_cases_1136_always() {
    c1_1136_script("always");
}

#[test]
fn c1_complex_assignment_edge_cases_1136_returnjmp() {
    // #1136 (2): top-level RETURNJMP reports `Error in return(i) : ...`,
    // while promise RETURNJMP inside `identity(return(i))` reports
    // `Error in identity(return(i)) : ...` (R: errors.c:getCurrentCall).
    for mode in ["auto", "always"] {
        let (_out, err, status) = run_env(
            &std::env::temp_dir(),
            &["--vanilla", "-e", "for (i in 1:2) { eval(quote(1)); return(i) }"],
            None,
            &[("ROBIGO_RT_COMPILER", mode)],
        );
        let err_s = String::from_utf8_lossy(&err);
        assert_ne!(status, 0);
        assert!(
            err_s.contains("Error in return(i) : no function to return from, jumping to top level"),
            "mode={mode} stderr={err_s:?}"
        );

        let (_out2, err2, status2) = run_env(
            &std::env::temp_dir(),
            &["--vanilla", "-e", "for (i in 1:2) { eval(quote(1)); identity(return(i)) }"],
            None,
            &[("ROBIGO_RT_COMPILER", mode)],
        );
        let err2_s = String::from_utf8_lossy(&err2);
        assert_ne!(status2, 0);
        assert!(
            err2_s.contains("Error in identity(return(i)) :")
                && err2_s.contains("no function to return from, jumping to top level"),
            "mode={mode} stderr={err2_s:?}"
        );
    }
}

#[test]
fn parse_conn_streaming_and_raw_binary_unread() {
    let script = r##"
# #1090: closed gzfile with corrupt CRC32 stops at first syntax error with 0 warnings
f <- tempfile(fileext = ".gz")
con <- gzfile(f, "wb")
writeBin(charToRaw(")\n1\n"), con)
close(con)
raw <- readBin(f, "raw", file.info(f)$size)
raw[length(raw) - 7L] <- as.raw(bitwXor(as.integer(raw[length(raw) - 7L]), 1L))
writeBin(raw, f)
warns <- character()
err <- tryCatch(
  withCallingHandlers(parse(gzfile(f)), warning = function(w) {
    warns <<- c(warns, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(warns) == 0L, grepl("unexpected '\\)'", err))
unlink(f)

# #593: gzfile("rb") readChar after parse error preserves raw CR and lookahead byte
f2 <- tempfile(fileext = ".gz")
c2 <- gzfile(f2, "wb")
writeBin(charToRaw("1 )z\r7\r"), c2)
close(c2)
c2 <- gzfile(f2, "rb")
stopifnot(grepl("unexpected '\\)'", tryCatch(parse(c2, n = 1), error = conditionMessage)))
stopifnot(identical(readChar(c2, 2, useBytes = TRUE), "z\r"))
stopifnot(identical(readChar(c2, 2, useBytes = TRUE), "7\r"))
close(c2)
unlink(f2)

# #593: file("rb", encoding = "latin1") readBin after parse error returns raw 0xe9
f3 <- tempfile()
writeBin(c(charToRaw("1 )z\r"), as.raw(0xe9), charToRaw("\r")), f3)
c3 <- file(f3, "rb", encoding = "latin1")
stopifnot(grepl("unexpected '\\)'", tryCatch(parse(c3, n = 1), error = conditionMessage)))
stopifnot(identical(readBin(c3, "raw", 10), c(charToRaw("z\r"), as.raw(0xe9), charToRaw("\r"))))
close(c3)
unlink(f3)

# #593: text readLines after parse error still maps CR to lines
f4 <- tempfile(fileext = ".gz")
c4 <- gzfile(f4, "wb")
writeBin(charToRaw("1 )z\r7\r"), c4)
close(c4)
c4 <- gzfile(f4, "rb")
stopifnot(grepl("unexpected '\\)'", tryCatch(parse(c4, n = 1), error = conditionMessage)))
stopifnot(identical(readLines(c4), c("z", "7")))
close(c4)
unlink(f4)

# #1090 (Sol R1 #1): closed gzfile containing ")x\n" with corrupt CRC emits 0 warnings
f5 <- tempfile(fileext = ".gz")
c5 <- gzfile(f5, "wb")
writeBin(charToRaw(")x\n"), c5)
close(c5)
raw5 <- readBin(f5, "raw", file.info(f5)$size)
raw5[length(raw5) - 7L] <- as.raw(bitwXor(as.integer(raw5[length(raw5) - 7L]), 1L))
writeBin(raw5, f5)
warns5 <- character()
err5 <- tryCatch(
  withCallingHandlers(parse(gzfile(f5)), warning = function(w) {
    warns5 <<- c(warns5, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(warns5) == 0L, grepl("unexpected '\\)'", err5))
unlink(f5)

# #593 (Sol R1 #3): "1\r" EOF sentinel does not fabricate 0xff; "1\r2\n" readLines does not duplicate "2"
f6 <- tempfile(fileext = ".gz")
c6 <- gzfile(f6, "wb"); writeBin(charToRaw("1\r"), c6); close(c6)
c6 <- gzfile(f6, "rb")
stopifnot(identical(as.character(parse(c6, n = 1)), "1"))
stopifnot(identical(readBin(c6, "raw", 10), raw(0)))
close(c6); unlink(f6)

f7 <- tempfile(fileext = ".gz")
c7 <- gzfile(f7, "wb"); writeBin(charToRaw("1\r2\n"), c7); close(c7)
c7 <- gzfile(f7, "rb")
stopifnot(identical(as.character(parse(c7, n = 1)), "1"))
stopifnot(identical(readLines(c7, n = 1), "2"))
close(c7); unlink(f7)

# #593 (Sol R1 #4): rawConnection preserves raw bytes after parse error
rc <- rawConnection(charToRaw("1 )z\r7\r"), "rb")
stopifnot(grepl("unexpected '\\)'", tryCatch(parse(rc, n = 1), error = conditionMessage)))
stopifnot(identical(readBin(rc, "raw", 10), charToRaw("z\r7\r")))
close(rc)

# #593 (Sol R1 #5): text-mode "r" gzfile readChar does not replay text unread bytes
f8 <- tempfile(fileext = ".gz")
c8 <- gzfile(f8, "wb"); writeBin(charToRaw("1 )abc\nnext\n"), c8); close(c8)
c8 <- gzfile(f8, "r")
stopifnot(grepl("unexpected '\\)'", tryCatch(parse(c8, n = 1), error = conditionMessage)))
stopifnot(identical(suppressWarnings(readChar(c8, 10, useBytes = TRUE)), character(0)))
stopifnot(identical(readLines(c8), c("abc", "next")))
close(c8); unlink(f8)

# #1090 (Sol R2 #1): multi-line expression stops at closing line without reading next line
f9 <- tempfile(fileext = ".gz")
c9 <- gzfile(f9, "wb"); writeBin(charToRaw("c(\n1,\n)\n2\n"), c9); close(c9)
raw9 <- readBin(f9, "raw", file.info(f9)$size)
raw9[length(raw9) - 7L] <- as.raw(bitwXor(as.integer(raw9[length(raw9) - 7L]), 1L))
writeBin(raw9, f9)
c9 <- gzfile(f9, "rb")
warns9 <- character()
expr9 <- withCallingHandlers(parse(c9, n = 1), warning = function(w) {
  warns9 <<- c(warns9, conditionMessage(w))
  invokeRestart("muffleWarning")
})
stopifnot(length(warns9) == 0L, length(expr9) == 1L)
close(c9); unlink(f9)

# #593 (Sol R2 #2): partial binary read does not reorder remaining unread data for readLines
rc2 <- rawConnection(charToRaw("1 abc def\nnext\n"), "rb")
stopifnot(grepl("unexpected symbol", tryCatch(parse(rc2, n = 1), error = conditionMessage)))
stopifnot(identical(readBin(rc2, "raw", 1L), charToRaw("d")))
stopifnot(identical(readLines(rc2), c("ef", "next")))
stopifnot(identical(readBin(rc2, "raw", 10L), raw(0)))
close(rc2)

# #593 (Sol R2 #3): binary read after bare-CR parse does not replay saved text lookahead
f10 <- tempfile(fileext = ".gz")
c10 <- gzfile(f10, "wb"); writeBin(charToRaw("1\r2\n"), c10); close(c10)
c10 <- gzfile(f10, "rb")
stopifnot(identical(as.character(parse(c10, n = 1)), "1"))
stopifnot(identical(readBin(c10, "raw", 10L), as.raw(0x0a)))
close(c10); unlink(f10)

# #1090 (Sol R2 #4): mismatched delimiter "(]\n" stops before corrupt gzip CRC with 0 warnings
f11 <- tempfile(fileext = ".gz")
c11 <- gzfile(f11, "wb"); writeBin(charToRaw("(]\n"), c11); close(c11)
raw11 <- readBin(f11, "raw", file.info(f11)$size)
raw11[length(raw11) - 7L] <- as.raw(bitwXor(as.integer(raw11[length(raw11) - 7L]), 1L))
writeBin(raw11, f11)
c11 <- gzfile(f11, "rb")
warns11 <- character()
err11 <- tryCatch(
  withCallingHandlers(parse(c11), warning = function(w) {
    warns11 <<- c(warns11, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(warns11) == 0L, grepl("unexpected '\\]'", err11))
close(c11); unlink(f11)

# #593 (Sol R3 #1): nested parse inside gzip warning handler does not panic
f12 <- tempfile(fileext = ".gz")
c12 <- gzfile(f12, "wb"); writeBin(charToRaw("1 abc def\n"), c12); close(c12)
raw12 <- readBin(f12, "raw", file.info(f12)$size)
raw12[length(raw12) - 7L] <- as.raw(bitwXor(as.integer(raw12[length(raw12) - 7L]), 1L))
writeBin(raw12, f12)
c12 <- gzfile(f12, "rb")
err12 <- tryCatch(
  withCallingHandlers(parse(c12, n = 1L), warning = function(w) {
    tryCatch(suppressWarnings(parse(c12, n = 1L)), error = function(e) NULL)
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(grepl("unexpected symbol", err12))
close(c12); unlink(f12)

# #1090 (Sol R3 #2): raw string literal and syntax error inside open delimiter stop before corrupt CRC
f13 <- tempfile(fileext = ".gz")
c13 <- gzfile(f13, "wb"); writeBin(charToRaw('r"|\na"b\nc|"\n2\n'), c13); close(c13)
raw13 <- readBin(f13, "raw", file.info(f13)$size)
raw13[length(raw13) - 7L] <- as.raw(bitwXor(as.integer(raw13[length(raw13) - 7L]), 1L))
writeBin(raw13, f13)
c13 <- gzfile(f13, "rb")
warns13 <- character()
expr13 <- withCallingHandlers(parse(c13, n = 1L), warning = function(w) {
  warns13 <<- c(warns13, conditionMessage(w))
  invokeRestart("muffleWarning")
})
stopifnot(length(warns13) == 0L, identical(eval(expr13), "\na\"b\nc"))
close(c13); unlink(f13)

f14 <- tempfile(fileext = ".gz")
c14 <- gzfile(f14, "wb"); writeBin(charToRaw("f(\n1,\n2 3\nx\n"), c14); close(c14)
raw14 <- readBin(f14, "raw", file.info(f14)$size)
raw14[length(raw14) - 7L] <- as.raw(bitwXor(as.integer(raw14[length(raw14) - 7L]), 1L))
writeBin(raw14, f14)
c14 <- gzfile(f14, "rb")
warns14 <- character()
err14 <- tryCatch(
  withCallingHandlers(parse(c14, n = 1L), warning = function(w) {
    warns14 <<- c(warns14, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(warns14) == 0L, grepl("unexpected numeric constant", err14))
close(c14); unlink(f14)

# #593 (Sol R3 #3): two consecutive parse errors preserve remaining binary bytes for readBin
rc3 <- rawConnection(charToRaw("1 abc 2 def xyz\nnext\n"), "rb")
stopifnot(grepl("unexpected symbol", tryCatch(parse(rc3, n = 1L), error = conditionMessage)))
stopifnot(grepl("unexpected symbol", tryCatch(parse(rc3, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc3, "raw", 100L), charToRaw("xyz\nnext\n")))
close(rc3)

# #593 (Sol R3 #4): binary unserialize() reads unread bytes left by parse error
rc4 <- rawConnection(c(charToRaw("1 abc "), serialize(42L, NULL)), "rb")
stopifnot(grepl("unexpected symbol", tryCatch(parse(rc4, n = 1L), error = conditionMessage)))
stopifnot(identical(unserialize(rc4), 42L))
close(rc4)

# #1090 (Sol R4 #1): pipe writing "1 2 x" with no newline errors immediately without blocking.
# Timing bound is the regression detector: over-reading would block until the child's sleep(3) closes the pipe.
p1 <- pipe("sh -c 'printf \"1 2 x\"; sleep 3'", "r")
t0 <- proc.time()[["elapsed"]]
err_p1 <- tryCatch(parse(p1, n = 1L), error = conditionMessage)
dt <- proc.time()[["elapsed"]] - t0
stopifnot(grepl("unexpected numeric constant", err_p1), dt < 2.0)
tryCatch(close(p1), error = function(e) NULL)

# #1090 (Sol R4 #2): >64-line syntax error inside open delimiter and %[inside% after 4 KiB
f15 <- tempfile(fileext = ".gz")
c15 <- gzfile(f15, "wb"); writeBin(charToRaw(paste0("f(\n", strrep("1,\n", 63L), "2 3\nx\n")), c15); close(c15)
raw15 <- readBin(f15, "raw", file.info(f15)$size)
raw15[length(raw15) - 7L] <- as.raw(bitwXor(as.integer(raw15[length(raw15) - 7L]), 1L))
writeBin(raw15, f15)
c15 <- gzfile(f15, "rb")
warns15 <- character()
err15 <- tryCatch(
  withCallingHandlers(parse(c15, n = 1L), warning = function(w) {
    warns15 <<- c(warns15, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(warns15) == 0L, grepl("unexpected numeric constant", err15))
close(c15); unlink(f15)

f16 <- tempfile(fileext = ".gz")
c16 <- gzfile(f16, "wb"); writeBin(charToRaw(paste0(strrep(" ", 4100L), "1 %[inside% 2\n3\n")), c16); close(c16)
raw16 <- readBin(f16, "raw", file.info(f16)$size)
raw16[length(raw16) - 7L] <- as.raw(bitwXor(as.integer(raw16[length(raw16) - 7L]), 1L))
writeBin(raw16, f16)
c16 <- gzfile(f16, "rb")
warns16 <- character()
expr16 <- withCallingHandlers(parse(c16, n = 1L), warning = function(w) {
  warns16 <<- c(warns16, conditionMessage(w))
  invokeRestart("muffleWarning")
})
stopifnot(length(warns16) == 0L, length(expr16) == 1L)
close(c16); unlink(f16)

# #1090 (Sol R4 #3): last pushed-back line retains pushback status after parse error
tc <- textConnection("after")
pushBack("1 abc def", tc)
stopifnot(grepl("unexpected symbol", tryCatch(parse(tc, n = 1L), error = conditionMessage)))
stopifnot(identical(pushBackLength(tc), 1L))
clearPushBack(tc)
stopifnot(identical(readLines(tc), "after"))
close(tc)

# #1090 (Sol R4 #4): if (TRUE) followed by many blank lines stays O(N)
tc2 <- textConnection(paste0("if (TRUE)", strrep("\n", 2000L), "42L\n"))
stopifnot(identical(eval(parse(tc2, n = 1L)), 42L))
close(tc2)

# #1090 (Sol R5 #1): invalid string escape stops immediately without consuming tail or blocking
rc5 <- rawConnection(charToRaw('"\\qTAIL"\n2\n'), "rb")
stopifnot(grepl("unrecognized escape", tryCatch(parse(rc5, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc5, "raw", 100L), charToRaw('TAIL"\n2\n')))
close(rc5)

# #1090 (Sol R5 #2): Unicode whitespace U+2003 does not terminate expression early
rc6 <- rawConnection(charToRaw("1\u2003+ 2\n3\n"), "rb")
stopifnot(identical(eval(parse(rc6, n = 1L)), 3))
stopifnot(identical(readBin(rc6, "raw", 100L), charToRaw("3\n")))
close(rc6)

# #1090 (Sol R5 #4): lexer warning under options(warn = 2L) stops before consuming rest of statement
rc7 <- rawConnection(charToRaw("1.2L + 3\n4\n"), "rb")
old_w <- options(warn = 2L)
stopifnot(grepl("integer literal", tryCatch(parse(rc7, n = 1L), error = conditionMessage)))
options(old_w)
stopifnot(identical(readBin(rc7, "raw", 100L), charToRaw(" + 3\n4\n")))
close(rc7)

# #1090 (Sol R5 #5): malformed hex 0x.1.2 stops at second dot; 9000-byte ident hits buffer overflow
rc8 <- rawConnection(charToRaw("0x.1.2TAIL\n3\n"), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc8, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc8, "raw", 100L), charToRaw("2TAIL\n3\n")))
close(rc8)

rc9 <- rawConnection(charToRaw(paste0(strrep("a", 9000L), "\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc9, n = 1L), error = conditionMessage)))
close(rc9)

# #1090 (Sol R6 #1): "\ " accepted; "\400", "\U00110000", and backtick "\u" rejected immediately
rc10 <- rawConnection(charToRaw('"a\\ b"\n2\n'), "rb")
stopifnot(identical(eval(parse(rc10, n = 1L)), "a b"))
stopifnot(identical(readBin(rc10, "raw", 100L), charToRaw("2\n")))
close(rc10)

rc11 <- rawConnection(charToRaw('"\\400TAIL"\n'), "rb")
stopifnot(grepl("out of range|octal", tryCatch(parse(rc11, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc11, "raw", 100L), charToRaw('TAIL"\n')))
close(rc11)

rc12 <- rawConnection(charToRaw('"\\U00110000TAIL"\n'), "rb")
stopifnot(grepl("invalid \\\\U", tryCatch(parse(rc12, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc12, "raw", 100L), charToRaw('TAIL"\n')))
close(rc12)

rc13 <- rawConnection(charToRaw('`\\u0041TAIL`\n'), "rb")
stopifnot(grepl("unicode|escape|backtick|symbol", tolower(tryCatch(parse(rc13, n = 1L), error = conditionMessage))))
close(rc13)

# #1090 (Sol R6 #2): #line directive with multi-line quoted filename
rc14 <- rawConnection(charToRaw('#line 10 "foo\n)\nbar"\n2\n3\n'), "rb")
stopifnot(identical(eval(parse(rc14, n = 1L)), 2))
stopifnot(identical(readBin(rc14, "raw", 100L), charToRaw("3\n")))
close(rc14)

# #1090 (Sol R6 #3): hex literal with no mantissa (0xp) stops at p
rc15 <- rawConnection(charToRaw("0xp123TAIL\n3\n"), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc15, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc15, "raw", 100L), charToRaw("123TAIL\n3\n")))
close(rc15)

# #1090 (Sol R6 #4): 8191-byte ident/number and %...% hit input buffer overflow
rc16 <- rawConnection(charToRaw(paste0(strrep("a", 8191L), " 1\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc16, n = 1L), error = conditionMessage)))
close(rc16)

rc17 <- rawConnection(charToRaw(paste0("1 %", strrep("a", 8190L), "% 2\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc17, n = 1L), error = conditionMessage)))
close(rc17)

# #1090 (Sol R6 #5 & Sol R7 #2): open binary file warning handler sees exact seek position (4)
f17 <- tempfile()
writeBin(charToRaw("1.2L + 3\n4\n"), f17)
c17 <- file(f17, "rb")
seen_seek <- NA_real_
expr17 <- withCallingHandlers(parse(c17, n = 1L), warning = function(w) {
  seen_seek <<- seek(c17)
  invokeRestart("muffleWarning")
})
stopifnot(identical(seen_seek, 4), identical(eval(expr17), 4.2))
stopifnot(identical(readBin(c17, "raw", 100L), charToRaw("4\n")))
close(c17)
c17b <- file(f17, "rb")
old_w2 <- options(warn = 2L)
stopifnot(grepl("integer literal", tryCatch(parse(c17b, n = 1L), error = conditionMessage)))
options(old_w2)
stopifnot(identical(readBin(c17b, "raw", 100L), charToRaw(" + 3\n4\n")))
close(c17b); unlink(f17)

# #1090 (Sol R7 #1): #line10 at col 1 works; inline `1 #line 10 "foo` is an ordinary comment
rc18 <- rawConnection(charToRaw('#line10 "foo\n)\nbar"\n2\n3\n'), "rb")
stopifnot(identical(eval(parse(rc18, n = 1L)), 2))
stopifnot(identical(readBin(rc18, "raw", 100L), charToRaw("3\n")))
close(rc18)

rc19 <- rawConnection(charToRaw('1 #line 10 "foo\n2\n3\n'), "rb")
stopifnot(identical(eval(parse(rc19, n = 1L)), 1))
stopifnot(identical(readBin(rc19, "raw", 100L), charToRaw("2\n3\n")))
close(rc19)

# #1090 (Sol R7 #3): 0x.p1 is valid (0)
rc20 <- rawConnection(charToRaw("0x.p1\n2\n"), "rb")
stopifnot(identical(eval(parse(rc20, n = 1L)), 0))
stopifnot(identical(readBin(rc20, "raw", 100L), charToRaw("2\n")))
close(rc20)

# #1090 (Sol R7 #4): malformed UTF-8 inside quotes stops immediately without consuming tail
rc21 <- rawConnection(c(charToRaw('"'), as.raw(c(0xc3, 0x61)), charToRaw('TAIL"\n3\n')), "rb")
stopifnot(grepl("invalid multibyte", tryCatch(parse(rc21, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc21, "raw", 100L), charToRaw('TAIL"\n3\n')))
close(rc21)

# #1090 (Sol R7 #5): 8191-byte ident consumes space before overflow; 1 % + 8190 a + \n reports unexpected input
rc22 <- rawConnection(charToRaw(paste0(strrep("a", 8191L), " TAIL\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc22, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc22, "raw", 100L), charToRaw("TAIL\n")))
close(rc22)

rc23 <- rawConnection(charToRaw(paste0("1 %", strrep("a", 8190L), "\nTAIL\n")), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc23, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc23, "raw", 100L), charToRaw("TAIL\n")))
close(rc23)

# #1090 (Sol R8 #1): closed file(path) warning handler sees seek(con) == 4
f18 <- tempfile()
writeBin(charToRaw("1.2L + 3\n4\n"), f18)
c18 <- file(f18)
seen_seek18 <- NA_real_
expr18 <- withCallingHandlers(parse(c18, n = 1L), warning = function(w) {
  seen_seek18 <<- seek(c18)
  invokeRestart("muffleWarning")
})
stopifnot(identical(seen_seek18, 4), identical(eval(expr18), 4.2))
unlink(f18)

# #1090 (Sol R8 #2): #line 10L with multi-line filename
rc24 <- rawConnection(charToRaw('#line 10L "foo\n)\nbar"\n1\n2\n'), "rb")
stopifnot(identical(eval(parse(rc24, n = 1L)), 1))
stopifnot(identical(readBin(rc24, "raw", 100L), charToRaw("2\n")))
close(rc24)

# #1090 (Sol R8 #3): raw string invalid UTF-8 stops early; extended UTF-8 f4 90 80 80 in quotes parses
rc25 <- rawConnection(c(charToRaw('r"('), as.raw(c(0xc3, 0x61)), charToRaw('TAIL)"\n')), "rb")
stopifnot(grepl("invalid multibyte", tryCatch(parse(rc25, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc25, "raw", 100L), charToRaw('TAIL)"\n')))
close(rc25)

rc26 <- rawConnection(c(charToRaw('"'), as.raw(c(0xf4, 0x90, 0x80, 0x80)), charToRaw('"\n2\n')), "rb")
stopifnot(identical(length(parse(rc26, n = 1L)), 1L))
stopifnot(identical(readBin(rc26, "raw", 100L), charToRaw("2\n")))
close(rc26)

# #1090 (Sol R8 #4): 1eπTAIL\n reports unexpected input and leaves TAIL\n
rc27 <- rawConnection(c(charToRaw("1e"), as.raw(c(0xcf, 0x80)), charToRaw("TAIL\n")), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc27, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc27, "raw", 100L), charToRaw("TAIL\n")))
close(rc27)

# #1090 (Sol R8 #5): 8191 zeros + e!TAIL\n raises buffer overflow and leaves !TAIL\n
rc28 <- rawConnection(charToRaw(paste0(strrep("0", 8191L), "e!TAIL\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc28, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc28, "raw", 100L), charToRaw("!TAIL\n")))
close(rc28)

# #1090 (Sol R9 #1): #line 1e\n1\n2\n returns expression(2)
rc29 <- rawConnection(charToRaw("#line 1e\n1\n2\n"), "rb")
stopifnot(identical(eval(parse(rc29, n = 1L)), 2))
close(rc29)

# #1090 (Sol R9 #2): 0xff in quoted string reads 6 bytes and leaves TAIL"\n
rc30 <- rawConnection(c(charToRaw('"'), as.raw(0xff), charToRaw('abcdeTAIL"\n')), "rb")
stopifnot(grepl("invalid multibyte", tryCatch(parse(rc30, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc30, "raw", 100L), charToRaw('TAIL"\n')))
close(rc30)

# #1090 (Sol R9 #3): invalid UTF-8 in #line whitespace stops at byte 8
rc31 <- rawConnection(c(charToRaw("#line "), as.raw(c(0xc3, 0x61)), charToRaw("TAIL\n1\n2\n")), "rb")
stopifnot(grepl("invalid multibyte", tryCatch(parse(rc31, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc31, "raw", 100L), charToRaw("TAIL\n1\n2\n")))
close(rc31)

# #1090 (Sol R9 #4): 0x + 8188 zeros + p-!TAIL\n raises buffer overflow and leaves !TAIL\n
rc32 <- rawConnection(charToRaw(paste0("0x", strrep("0", 8188L), "p-!TAIL\n")), "rb")
stopifnot(grepl("input buffer overflow", tryCatch(parse(rc32, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc32, "raw", 100L), charToRaw("!TAIL\n")))
close(rc32)

# #1090 (Sol R9 #5): 0xπTAIL\n reports unexpected input and leaves TAIL\n
rc33 <- rawConnection(c(charToRaw("0x"), as.raw(c(0xcf, 0x80)), charToRaw("TAIL\n")), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc33, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc33, "raw", 100L), charToRaw("TAIL\n")))
close(rc33)

# #1090 (Sol R9 #6): 1<<<TAIL\n leaves TAIL\n unread
rc34 <- rawConnection(charToRaw("1<<<TAIL\n"), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc34, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc34, "raw", 100L), charToRaw("TAIL\n")))
close(rc34)

# #1090 (Sol R10 #1): #line 1e "\qTAIL"\n1\n2\n raises unrecognizedEscape and leaves TAIL"\n1\n2\n
rc35 <- rawConnection(charToRaw('#line 1e "\\qTAIL"\n1\n2\n'), "rb")
stopifnot(grepl("unrecognized escape", tryCatch(parse(rc35, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc35, "raw", 100L), charToRaw('TAIL"\n1\n2\n')))
close(rc35)

# #1090 (Sol R10 #2 & R11 #5): #line with 8192 zeros raises input buffer overflow at col 8198
rc36 <- rawConnection(charToRaw(paste0("#line ", strrep("0", 8192L), "TAIL\n1\n2\n")), "rb")
stopifnot(grepl("input buffer overflow.*:1:8198", tryCatch(parse(rc36, n = 1L), error = conditionMessage)))
close(rc36)

# #1090 (Sol R10 #3 & R11 #2): embedded NUL in plain string stops at quote; with \u it truncates and continues
rc37 <- rawConnection(c(charToRaw('"a'), as.raw(0L), charToRaw('b" + 1.2L\n2\n')), "rb")
w37 <- character()
err37 <- tryCatch(
  withCallingHandlers(parse(rc37, n = 1L), warning = function(w) {
    w37 <<- c(w37, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = conditionMessage
)
stopifnot(length(w37) == 0L, grepl("embedded nul", err37))
stopifnot(identical(readBin(rc37, "raw", 100L), charToRaw(" + 1.2L\n2\n")))
close(rc37)

rc37b <- rawConnection(c(charToRaw('"a'), as.raw(0L), charToRaw('\\u0042" + 1.2L\n2\n')), "rb")
w37b <- character()
expr37b <- withCallingHandlers(parse(rc37b, n = 1L), warning = function(w) {
  w37b <<- c(w37b, conditionMessage(w))
  invokeRestart("muffleWarning")
})
stopifnot(length(w37b) == 1L, length(expr37b) == 1L)
stopifnot(identical(readBin(rc37b, "raw", 100L), charToRaw("2\n")))
close(rc37b)

# #1090 (Sol R11 #3 & R12 #6): embedded NUL in #line filename & 1 "a\0b" raises error with 'a\0b' suffix
rc37c <- rawConnection(c(charToRaw('#line 10 "a'), as.raw(0L), charToRaw('b"\n1\n2\n')), "rb")
stopifnot(grepl("embedded nul in string: 'a\\\\0b'", tryCatch(parse(rc37c, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc37c, "raw", 100L), charToRaw("\n1\n2\n")))
close(rc37c)

rc37e <- rawConnection(c(charToRaw('1 "a'), as.raw(0L), charToRaw('b"\n2\n')), "rb")
stopifnot(grepl("embedded nul in string: 'a\\\\0b'", tryCatch(parse(rc37e, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc37e, "raw", 100L), charToRaw("\n2\n")))
close(rc37e)

# #1090 (Sol R11 #4 & R12 #5): literal bidi U+202E reports col 5 and condition$value == "\u202e"
rc37d <- rawConnection(c(charToRaw('"one'), as.raw(c(0xe2, 0x80, 0xae)), charToRaw('two" + 1.2L\n2\n')), "rb")
w37d <- character()
cond37d <- tryCatch(
  withCallingHandlers(parse(rc37d, n = 1L), warning = function(w) {
    w37d <<- c(w37d, conditionMessage(w))
    invokeRestart("muffleWarning")
  }),
  error = identity
)
stopifnot(length(w37d) == 0L, grepl("bidi formatting not allowed.*:1:5", conditionMessage(cond37d)))
stopifnot(identical(cond37d$value, "\u202e"), identical(Encoding(cond37d$value), "UTF-8"))
stopifnot(identical(readBin(rc37d, "raw", 100L), charToRaw('two" + 1.2L\n2\n')))
close(rc37d)

# #1090 (Sol R13 #4): raw-string bidi condition also marks Encoding(value) == "UTF-8"
rc37f <- rawConnection(c(charToRaw('r"(a'), as.raw(c(0xe2, 0x80, 0xae)), charToRaw('b)"\n')), "rb")
cond37f <- tryCatch(parse(rc37f, n = 1L), error = identity)
stopifnot(identical(cond37f$value, "\u202e"), identical(Encoding(cond37f$value), "UTF-8"))
close(rc37f)

# #1090 (Sol R13 #5): embedded-NUL uses EncodeString octal (\001\0\177)
rc37g <- rawConnection(c(charToRaw('"'), as.raw(c(0x01, 0x00, 0x7f)), charToRaw('"\n')), "rb")
err37g <- tryCatch(parse(rc37g, n = 1L), error = conditionMessage)
stopifnot(grepl("embedded nul in string: '\\\\001\\\\0\\\\177'", err37g))
close(rc37g)

# #1090 (Sol R12 #2 & R13 #2): numeric buffer overflow boundaries
rc39 <- rawConnection(charToRaw(paste0("#line ", strrep("0", 8190L), "e+!TAIL\n2\n")), "rb")
stopifnot(grepl("input buffer overflow.*:1:8198", tryCatch(parse(rc39, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc39, "raw", 100L), charToRaw("!TAIL\n2\n")))
close(rc39)

rc39b <- rawConnection(charToRaw(paste0("#line ", strrep("0", 8190L), "e!TAIL\n2\n")), "rb")
stopifnot(identical(eval(parse(rc39b, n = 1L)), 2))
close(rc39b)

stopifnot(grepl("input buffer overflow.*:1:8197", tryCatch(parse(text = paste0("#line ", strrep("0", 8190L), "LTAIL")), error = conditionMessage)))
stopifnot(grepl("input buffer overflow.*:1:8197", tryCatch(parse(text = paste0("#line ", strrep("0", 8190L), "iTAIL")), error = conditionMessage)))
stopifnot(grepl("input buffer overflow", tryCatch(parse(text = paste0("#line 0x", strrep("0", 8190L), "..\n2\n")), error = conditionMessage)))

# #1090 (Sol R14 #1): #line + 8190 zeros + e + c3 a9 + TAIL\n2\n raises invalidMBCS at 8199 and leaves TAIL\n2\n
buf40b <- c(charToRaw(paste0("#line ", strrep("0", 8190L), "e")), as.raw(c(0xc3, 0xa9)), charToRaw("TAIL\n2\n"))
rc40b <- rawConnection(buf40b, "rb")
cond40b <- tryCatch(parse(rc40b, n = 1L), error = identity)
stopifnot(inherits(cond40b, "invalidMBCS"), grepl(":1:8199", conditionMessage(cond40b)))
stopifnot(identical(readBin(rc40b, "raw", 100L), charToRaw("TAIL\n2\n")))
close(rc40b)

rc40 <- rawConnection(charToRaw(paste0("#line ", strrep("0", 8191L), "TAIL\n2\n")), "rb")
stopifnot(grepl("input buffer overflow.*:1:8198", tryCatch(parse(rc40, n = 1L), error = conditionMessage)))
close(rc40)

# #1090 (Sol R12 #3): backtick NUL truncates (`a\0b` -> a; `\0a` -> zero-length variable name at closing backtick)
rc41 <- rawConnection(c(charToRaw("`a"), as.raw(0L), charToRaw("b`\n2\n")), "rb")
stopifnot(identical(parse(rc41, n = 1L)[[1L]], as.name("a")))
stopifnot(identical(readBin(rc41, "raw", 100L), charToRaw("2\n")))
close(rc41)

rc42 <- rawConnection(c(charToRaw("`"), as.raw(0L), charToRaw("a` + 1.2L\n2\n")), "rb")
stopifnot(grepl("zero-length variable name", tryCatch(parse(rc42, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc42, "raw", 100L), charToRaw(" + 1.2L\n2\n")))
close(rc42)

# #1090 (Sol R10 #4): 0x + 8188 zeros + p!TAIL\n reports unexpected input (not overflow)
rc38 <- rawConnection(charToRaw(paste0("0x", strrep("0", 8188L), "p!TAIL\n")), "rb")
stopifnot(grepl("unexpected input", tryCatch(parse(rc38, n = 1L), error = conditionMessage)))
stopifnot(identical(readBin(rc38, "raw", 100L), charToRaw("TAIL\n")))
close(rc38)

cat("CONN_593_1090_OK\n")
"##;
    let (out, err, status) = run_env(&std::env::temp_dir(), &["--vanilla", "-e", script], None, &[]);
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert!(out_s.contains("CONN_593_1090_OK"), "stdout={out_s:?}\nstderr={err_s:?}");

    let c_locale_script = r##"
rc1 <- rawConnection(c(charToRaw('"'), as.raw(0xff), charToRaw('a"\n2\n')), "rb")
stopifnot(identical(length(parse(rc1, n = 1L)), 1L))
stopifnot(identical(readBin(rc1, "raw", 100L), charToRaw("2\n")))
close(rc1)
rc2 <- rawConnection(c(charToRaw('r"('), as.raw(0xff), charToRaw('a)"\n2\n')), "rb")
stopifnot(identical(length(parse(rc2, n = 1L)), 1L))
stopifnot(identical(readBin(rc2, "raw", 100L), charToRaw("2\n")))
close(rc2)
options(keep.parse.data = TRUE)
rc3 <- rawConnection(c(charToRaw('"a'), as.raw(c(0xe2, 0x80, 0xae)), charToRaw('b"\n')), "rb")
e3 <- parse(rc3, n = 1L, keep.source = TRUE, srcfile = srcfile("test.R"))
stopifnot(identical(length(e3), 1L), nrow(utils::getParseData(e3)) > 0L)
close(rc3)
rc3b <- rawConnection(c(charToRaw('"a'), as.raw(0xff), charToRaw('b"\n')), "rb")
e3b <- parse(rc3b, n = 1L, keep.source = TRUE, srcfile = srcfile("test.R"))
pd3b <- utils::getParseData(e3b)
str_row <- pd3b[pd3b$token == "STR_CONST", "text"]
stopifnot(identical(charToRaw(str_row), c(charToRaw('"a'), as.raw(0xff), charToRaw('b"'))))
close(rc3b)
rc4 <- rawConnection(c(charToRaw('"\\u0042'), as.raw(0xff), charToRaw('a"\n')), "rb")
s4 <- eval(parse(rc4, n = 1L))
stopifnot(identical(charToRaw(s4), as.raw(c(0x42, 0xef, 0xbf, 0xbd, 0x61))))
close(rc4)
rc4b <- rawConnection(c(charToRaw('"\\u0042'), as.raw(c(0xc3, 0xa9)), charToRaw('"\n')), "rb")
s4b <- eval(parse(rc4b, n = 1L))
stopifnot(identical(charToRaw(s4b), as.raw(c(0x42, 0xef, 0xbf, 0xbd, 0xef, 0xbf, 0xbd))))
close(rc4b)
rc4c <- rawConnection(c(charToRaw('"'), as.raw(c(0xc3, 0xa9)), charToRaw('\\u0042"\n')), "rb")
s4c <- eval(parse(rc4c, n = 1L))
stopifnot(identical(charToRaw(s4c), as.raw(c(0xef, 0xbf, 0xbd, 0xef, 0xbf, 0xbd, 0x42))))
close(rc4c)
rc5 <- rawConnection(c(as.raw(0xff), charToRaw("TAIL\n2\n")), "rb")
cond5 <- tryCatch(parse(rc5, n = 1L), error = identity)
stopifnot(inherits(cond5, "invalidMBCS"), grepl("invalid multibyte character in parser.*:1:1", conditionMessage(cond5)))
stopifnot(identical(readBin(rc5, "raw", 100L), charToRaw("TAIL\n2\n")))
close(rc5)
rc6 <- rawConnection(c(charToRaw("#line "), as.raw(0xff), charToRaw("TAIL\n2\n")), "rb")
stopifnot(identical(eval(parse(rc6, n = 1L)), 2))
close(rc6)
rc7 <- rawConnection(c(charToRaw('"'), as.raw(c(0xff, 0x00)), charToRaw('"\n')), "rb")
stopifnot(grepl("embedded nul in string", tryCatch(parse(rc7, n = 1L), error = conditionMessage)))
close(rc7)
rc7b <- rawConnection(c(charToRaw('"\\xc3\\xa9'), as.raw(0L), charToRaw('"\n')), "rb")
stopifnot(identical(tryCatch(parse(rc7b, n = 1L, encoding = "UTF-8"), error = conditionMessage), "embedded nul in string: '\\303\\251\\0'"))
close(rc7b)
rc7c <- rawConnection(c(charToRaw('"'), as.raw(c(0xc3, 0xa9, 0x00)), charToRaw('"\n')), "rb")
stopifnot(identical(tryCatch(parse(rc7c, n = 1L, encoding = "UTF-8"), error = conditionMessage), "embedded nul in string: '<U+00E9>'"))
close(rc7c)
rc7d <- rawConnection(c(charToRaw('"a'), as.raw(0L), charToRaw('b"\n')), "rb")
stopifnot(identical(tryCatch(parse(rc7d, n = 1L, encoding = "UTF-8"), error = conditionMessage), "embedded nul in string: 'a\\0b'"))
close(rc7d)
rc7e <- rawConnection(c(charToRaw('r"(a'), as.raw(0L), charToRaw('b)"\n')), "rb")
stopifnot(identical(tryCatch(parse(rc7e, n = 1L, encoding = "UTF-8"), error = conditionMessage), "embedded nul in string: 'a\\0b'"))
close(rc7e)
cat("C_LOCALE_OK\n")
"##;
    let (out2, err2, status2) =
        run_env(&std::env::temp_dir(), &["--vanilla", "-e", c_locale_script], None, &[("LC_ALL", "C")]);
    let out2_s = String::from_utf8_lossy(&out2);
    let err2_s = String::from_utf8_lossy(&err2);
    assert_eq!(status2, 0, "stdout={out2_s:?}\nstderr={err2_s:?}");
    assert!(out2_s.contains("C_LOCALE_OK"), "stdout={out2_s:?}\nstderr={err2_s:?}");
}

#[test]
fn rscript_default_packages_overrides_env_and_attaches_requested() {
    let dir = std::env::temp_dir();
    // --default-packages=NULL overrides a non-NULL R_DEFAULT_PACKAGES.
    let (out, err, status) = run_env(
        &dir,
        &["--rscript-front", "--vanilla", "--default-packages=NULL", "-e", "print(search())"],
        None,
        &[("R_DEFAULT_PACKAGES", "stats,utils,methods")],
    );
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert!(err_s.is_empty(), "stderr={err_s:?}");
    assert!(
        out_s.contains("\".GlobalEnv\"") && out_s.contains("\"Autoloads\"") && out_s.contains("\"package:base\""),
        "{out_s:?}"
    );
    for absent in [
        "package:stats",
        "package:utils",
        "package:methods",
        "package:datasets",
        "package:graphics",
        "package:grDevices",
    ] {
        assert!(!out_s.contains(absent), "unexpected {absent} in {out_s:?}");
    }

    // --default-packages=utils attaches package:utils (not stats or methods).
    let (out, err, status) = run_env(
        &dir,
        &["--rscript-front", "--vanilla", "--default-packages=utils", "-e", "print(search())"],
        None,
        &[("R_DEFAULT_PACKAGES", "NULL")],
    );
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert!(err_s.is_empty(), "stderr={err_s:?}");
    assert!(out_s.contains("\"package:utils\""), "missing package:utils in {out_s:?}");
    assert!(!out_s.contains("package:stats"), "unexpected package:stats in {out_s:?}");
    assert!(!out_s.contains("package:methods"), "unexpected package:methods in {out_s:?}");

    // Under FrontEnd::R, --default-packages= is NOT recognized (GNU R only
    // handles it in Rscript.c): warns unknown option and leaves packages unchanged.
    let (out, err, status) = run_env(
        &dir,
        &["--r-front", "--default-packages=NULL", "--vanilla", "-e", "print(search())"],
        None,
        &[("R_DEFAULT_PACKAGES", "utils")],
    );
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert!(err_s.is_empty(), "stderr={err_s:?}");
    assert!(out_s.contains("WARNING: unknown option '--default-packages=NULL'\n"), "{out_s:?}");
    assert!(out_s.contains("\"package:utils\""), "R front end must ignore --default-packages=NULL: {out_s:?}");
}

#[test]
fn rscript_dash_runs_stdin_with_trailing_args() {
    let dir = std::env::temp_dir().join(format!("robigo-rt-rscript-dash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("stdin.R");
    std::fs::write(&script, b"cat(paste(commandArgs(TRUE), collapse = ','), '\\n', sep = '')\n").unwrap();
    let (out, err, status) = run(&dir, &["--rscript-front", "--vanilla", "-", "--foo", "bar"], Some("stdin.R"));
    let _ = std::fs::remove_dir_all(&dir);
    let out_s = String::from_utf8_lossy(&out);
    let err_s = String::from_utf8_lossy(&err);
    assert_eq!(status, 0, "stdout={out_s:?}\nstderr={err_s:?}");
    assert_eq!(out_s, "--foo,bar\n");
    assert!(err_s.is_empty(), "stderr={err_s:?}");
}

const EXPECTED_RSCRIPT_USAGE: &str = concat!(
    "Usage: Rscript [options] file [args]\n",
    "   or: Rscript [options] -e expr [-e expr2 ...] [args]\n",
    "A binary front-end to R, for use in scripting applications.\n\n",
    "Options:\n",
    "  --help              Print usage and exit\n",
    "  --version           Print version and exit\n",
    "  --verbose           Print information on progress\n",
    "  --default-packages=LIST  Attach these packages on startup;\n",
    "                        a comma-separated LIST of package names, or 'NULL'\n",
    "and options to R (in addition to --no-echo --no-restore), for example:\n",
    "  --save              Do save workspace at the end of the session\n",
    "  --no-environ        Don't read the site and user environment files\n",
    "  --no-site-file      Don't read the site-wide Rprofile\n",
    "  --no-init-file      Don't read the user R profile\n",
    "  --restore           Do restore previously saved objects at startup\n",
    "  --vanilla           Combine --no-save, --no-restore, --no-site-file,\n",
    "                        --no-init-file and --no-environ\n",
    "\nExpressions (one or more '-e <expr>') may be used *instead* of 'file'.\n",
    "Any additional 'args' can be accessed from R via 'commandArgs(TRUE)'.\n",
    "See also  ?Rscript  from within R.\n",
);

#[test]
fn rscript_missing_args_and_help_match_gnu_r() {
    let dir = std::env::temp_dir();

    // Bare Rscript prints full usage to stdout and exits 1 (R: unix/Rscript.c:main).
    let (out, err, status) = run(&dir, &["--rscript-front"], None);
    assert_eq!(status, 1);
    assert_eq!(String::from_utf8_lossy(&out), EXPECTED_RSCRIPT_USAGE);
    assert_eq!(String::from_utf8_lossy(&err), "");

    // Rscript --help / -h prints full usage to stdout and exits 0.
    for flag in ["--help", "-h"] {
        let (out, err, status) = run(&dir, &["--rscript-front", flag], None);
        assert_eq!(status, 0, "{flag}");
        assert_eq!(String::from_utf8_lossy(&out), EXPECTED_RSCRIPT_USAGE, "{flag}");
        assert_eq!(String::from_utf8_lossy(&err), "", "{flag}");
    }

    // Rscript with options but no script or -e reports missing file name and exits 1.
    for args in [&["--rscript-front", "--vanilla"][..], &["--rscript-front", "--vanilla", "--args"][..]] {
        let (out, err, status) = run(&dir, args, None);
        assert_eq!(status, 1, "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out), "", "{args:?}");
        assert_eq!(String::from_utf8_lossy(&err), "file name is missing\n", "{args:?}");
    }

    // Rscript -e without an expression matches Rscript.c exact message and exit 1.
    for args in [&["--rscript-front", "-e"][..], &["--rscript-front", "--vanilla", "-e"][..]] {
        let (out, err, status) = run(&dir, args, None);
        assert_eq!(status, 1, "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out), "", "{args:?}");
        assert_eq!(String::from_utf8_lossy(&err), "-e not followed by an expression\n", "{args:?}");
    }
}

#[test]
fn robigo_and_parse_help_exit_zero_with_usage() {
    let dir = std::env::temp_dir();

    let (out, err, status) = run(&dir, &["--help"], None);
    let out_s = String::from_utf8_lossy(&out);
    assert_eq!(status, 0, "stderr={}", String::from_utf8_lossy(&err));
    assert!(err.is_empty(), "stderr={}", String::from_utf8_lossy(&err));
    for needle in [
        "Usage: robigo-rt [options]",
        "parse [--check] file",
        "CMD command [args]",
        "--numeric=exact|fast",
        "--dap[=HOST:PORT]",
        "--default-packages=LIST",
        "--vanilla",
        "--save, --no-save",
        "--no-environ",
        "--no-site-file",
        "--no-init-file",
        "--restore",
        "--no-restore-data",
        "--no-restore-history",
        "-q, --quiet, --silent",
        "-s, --no-echo, --slave",
        "--interactive",
        "--no-readline",
        "-f FILE, --file=FILE",
        "--args",
        "--arch=NAME",
        "ROBIGO_JIT",
        "ROBIGO_NUMERIC",
        "ROBIGO_START_IMAGE",
    ] {
        assert!(out_s.contains(needle), "missing {needle:?} in robigo --help:\n{out_s}");
    }

    for flag in ["--help", "-h"] {
        let (out, err, status) = run(&dir, &["parse", flag], None);
        let out_s = String::from_utf8_lossy(&out);
        assert_eq!(status, 0, "{flag}: stderr={}", String::from_utf8_lossy(&err));
        assert!(err.is_empty(), "{flag}: stderr={}", String::from_utf8_lossy(&err));
        assert!(out_s.starts_with("Usage: robigo-rt parse [--check] [--] file\n"), "{flag}: {out_s:?}");
    }
}

#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn slave_pty_no_echo_no_ansi_and_preserves_write_ahead() {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::time::{Duration, Instant};

    struct Pty {
        master: std::fs::File,
        slave_fd: i32,
    }

    impl Pty {
        fn open(raw_input: bool, keep_echo: bool) -> Self {
            let (mut master, mut slave) = (-1, -1);
            // SAFETY: valid out pointers; null name/termios/winsize are valid for POSIX openpty.
            let rc = unsafe {
                libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
            // SAFETY: `termios` is plain C data initialized by tcgetattr.
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: valid mutable pointer.
            assert_eq!(unsafe { libc::tcgetattr(slave, &mut t) }, 0);
            if keep_echo {
                t.c_lflag |= libc::ECHO | libc::ECHONL;
            } else {
                t.c_lflag &= !(libc::ECHO | libc::ECHONL);
            }
            if raw_input {
                t.c_lflag &= !libc::ICANON;
                t.c_iflag &= !libc::ICRNL;
            }
            // SAFETY: `t` was obtained from tcgetattr on `slave`.
            assert_eq!(unsafe { libc::tcsetattr(slave, libc::TCSANOW, &t) }, 0);
            // Set master non-blocking for bounded reads with timeout.
            // SAFETY: valid master fd.
            let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
            assert!(flags >= 0);
            // SAFETY: valid master fd.
            assert_eq!(unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) }, 0);
            // SAFETY: `master` is an owned open fd returned by openpty.
            Self { master: unsafe { std::fs::File::from_raw_fd(master) }, slave_fd: slave }
        }

        fn dup_slave_file(&self) -> std::fs::File {
            // SAFETY: dup returns a fresh owned fd or -1 (checked immediately).
            let fd = unsafe { libc::dup(self.slave_fd) };
            assert!(fd >= 0, "dup failed: {}", std::io::Error::last_os_error());
            // SAFETY: `fd` is a fresh owned fd returned by dup.
            unsafe { std::fs::File::from_raw_fd(fd) }
        }

        fn spawn(&mut self, args: &[&str]) -> std::process::Child {
            let mut cmd = db_tree::rt_command();
            db_tree::without_modes(&mut cmd);
            cmd.args(args)
                .env("LANGUAGE", "en")
                .env("LC_ALL", "C.UTF-8")
                .env("TZ", "UTC")
                .env("R_DEFAULT_PACKAGES", "NULL")
                .env_remove("R_HOME")
                .env_remove("ROBIGO_FAIL_ALLOC_AT")
                .env_remove("ROBIGO_BOOT_VERBOSE");
            // Wrap each dup immediately in `File` so any earlier fd closes on panic/error.
            let f_in = self.dup_slave_file();
            let f_out = self.dup_slave_file();
            let f_err = self.dup_slave_file();
            cmd.stdin(Stdio::from(f_in)).stdout(Stdio::from(f_out)).stderr(Stdio::from(f_err));
            let child = cmd.spawn().expect("spawn robigo-rt on pty");
            // Close parent's copy of slave fd so master sees EOF/EIO when child exits.
            // SAFETY: `self.slave_fd` is owned by `Pty`.
            unsafe { libc::close(self.slave_fd) };
            self.slave_fd = -1;
            child
        }

        fn wait_echo_off(&self, timeout: Duration) {
            let deadline = Instant::now() + timeout;
            loop {
                // SAFETY: `termios` is plain C data initialized by tcgetattr.
                let mut t: libc::termios = unsafe { std::mem::zeroed() };
                // SAFETY: on Linux, tcgetattr on the pty master returns the slave's termios.
                let rc = unsafe { libc::tcgetattr(self.master.as_raw_fd(), &mut t) };
                assert_eq!(rc, 0, "tcgetattr(master) failed: {}", std::io::Error::last_os_error());
                if (t.c_lflag & (libc::ECHO | libc::ECHONL)) == 0 {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for NoEchoGuard to clear ECHO|ECHONL");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn read_until(&mut self, buf: &mut Vec<u8>, needle: &[u8], timeout: Duration) {
            let deadline = Instant::now() + timeout;
            let mut tmp = [0u8; 4096];
            while !buf.windows(needle.len()).any(|w| w == needle) {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {:?}; got {:?}",
                    String::from_utf8_lossy(needle),
                    String::from_utf8_lossy(buf)
                );
                match self.master.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => panic!("pty master read error: {e}"),
                }
            }
        }

        fn read_to_end(&mut self, buf: &mut Vec<u8>, timeout: Duration) {
            let deadline = Instant::now() + timeout;
            let mut tmp = [0u8; 4096];
            loop {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for pty EOF; got {:?}",
                    String::from_utf8_lossy(buf)
                );
                match self.master.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => panic!("pty master read error: {e}"),
                }
            }
        }
    }

    impl Drop for Pty {
        fn drop(&mut self) {
            if self.slave_fd >= 0 {
                // SAFETY: `self.slave_fd` is owned and not yet closed.
                unsafe { libc::close(self.slave_fd) };
            }
        }
    }

    // 1. `--slave` on a PTY with ECHO|ECHONL initially ENABLED: wait until
    // `NoEchoGuard` clears ECHO|ECHONL inside `read_line_no_echo_tty`, then
    // send input + write-ahead byte `X`. Assert zero echo, zero ANSI redraws,
    // zero prompt, and `X` left unread in the kernel PTY buffer for raw fd 0.
    let mut pty = Pty::open(true, true);
    let mut child = pty.spawn(&["--vanilla", "--slave"]);
    pty.wait_echo_off(Duration::from_secs(30));

    let payload = b"{ cat(\"BEFORE\\n\"); con <- file(\"/dev/stdin\", \"rb\"); b <- readBin(con, \"raw\", 1L); close(con); cat(\"GOT_RAW:\", rawToChar(b), \"\\n\", sep = \"\") }\nX";
    pty.master.write_all(payload).unwrap();
    pty.master.flush().unwrap();

    let mut out = Vec::new();
    pty.read_until(&mut out, b"GOT_RAW:X", Duration::from_secs(30));
    let out_s = String::from_utf8_lossy(&out);
    assert!(out_s.contains("BEFORE"), "missing BEFORE: {out_s:?}");
    assert!(out_s.contains("GOT_RAW:X"), "write-ahead byte was swallowed: {out_s:?}");
    assert!(!out.windows(3).any(|w| w == b"\x1b[K"), "unexpected ANSI redraw in --slave output: {out_s:?}");
    assert!(!out_s.contains("\x1b["), "unexpected ANSI escape in --slave output: {out_s:?}");
    assert!(!out_s.contains("> "), "unexpected prompt in --slave output: {out_s:?}");
    assert!(!out_s.contains("cat(\"BEFORE"), "input line was echoed in --slave output: {out_s:?}");

    pty.wait_echo_off(Duration::from_secs(30));
    pty.master.write_all(b"q(\"no\")\n").unwrap();
    pty.master.flush().unwrap();
    pty.read_to_end(&mut out, Duration::from_secs(30));
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "exit status={status:?}, output={:?}", String::from_utf8_lossy(&out));

    // 2. Interactive mode (`!cx.no_echo()`) on a PTY still works cleanly.
    let mut pty_i = Pty::open(false, false);
    let mut child_i = pty_i.spawn(&["--vanilla", "--quiet"]);
    let mut out_i = Vec::new();
    pty_i.read_until(&mut out_i, b"> ", Duration::from_secs(30));
    pty_i.master.write_all(b"cat(\"INT_OK\\n\")\n").unwrap();
    pty_i.master.flush().unwrap();
    pty_i.read_until(&mut out_i, b"INT_OK", Duration::from_secs(30));
    pty_i.master.write_all(b"q(\"no\")\n").unwrap();
    pty_i.master.flush().unwrap();
    pty_i.read_to_end(&mut out_i, Duration::from_secs(30));
    let status_i = child_i.wait().unwrap();
    assert_eq!(status_i.code(), Some(0), "exit status={status_i:?}, output={:?}", String::from_utf8_lossy(&out_i));
}
