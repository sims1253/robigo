//! A script read from stdin (`--file=-`) runs through the console REPL
//! (R: main.c:Rf_ReplIteration), which echoes each line unless
//! `--no-echo`. The expected bytes are GNU R 4.6.2's (`R --vanilla --quiet
//! [--no-echo] --file=-`, C.UTF-8).

mod common;

use std::io::Write;
use std::process::Stdio;

fn run(input: &[u8], echo: bool) -> (Option<i32>, Vec<u8>, String) {
    let mut args = vec!["--vanilla", "--quiet"];
    if !echo {
        args.push("--no-echo");
    }
    args.push("--file=-");
    let robigo = common::robigo_bin();
    let mut child = common::command(&robigo)
        .args(&args)
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn robigo");
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code(), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned())
}

const HALTED: &str = "Error: invalid multibyte character in parser (<input>:1:6)\nExecution halted\n";

#[test]
fn invalid_byte_in_stdin_script_halts() {
    // 0xFF announces a six-byte character, " cat(", which is invalid. The
    // echo shows the line as read; the error stops R before
    // end_Rmainloop, so no trailing newline follows it.
    assert_eq!(run(b"\xff cat(1)\n", true), (Some(1), b"> \xff cat(1)\n".to_vec(), HALTED.into()));
    assert_eq!(run(b"\xff cat(1)\n", false), (Some(1), Vec::new(), HALTED.into()));
}

#[test]
fn character_cut_short_at_chunk_start_ends_script_quietly() {
    // The bytes 0xFF announces run out: GNU R 4.6.2 asks for continuation
    // (`+ `) before hitting EOF, then ends with status 0 and end_Rmainloop's
    // newline in echo mode.
    assert_eq!(run(b"\xff ca\n", true), (Some(0), b"> \xff ca\n+ \n".to_vec(), String::new()));
    assert_eq!(run(b"\xff ca\n", false), (Some(0), Vec::new(), String::new()));
    assert_eq!(run(b"\xff\n", true), (Some(0), b"> \xff\n+ \n".to_vec(), String::new()));
    assert_eq!(run(b"1\n\xff\n", true), (Some(0), b"> 1\n[1] 1\n> \xff\n+ \n".to_vec(), String::new()));
    assert_eq!(run(b"1\n\xff\n", false), (Some(0), b"[1] 1\n".to_vec(), String::new()));
}

#[test]
fn stdin_script_end_prints_trailing_newline_when_echoing() {
    // end_Rmainloop: the end of input after the last prompt is a newline in
    // echo mode, nothing with --no-echo.
    assert_eq!(run(b"cat(1)\n", true), (Some(0), b"> cat(1)\n1> \n".to_vec(), String::new()));
    assert_eq!(run(b"cat(1)\n", false), (Some(0), b"1".to_vec(), String::new()));
    // an invalid byte in a comment is never decoded
    assert_eq!(run(b"# \xff\ncat(1)\n", true), (Some(0), b"> # \xff\n> cat(1)\n1> \n".to_vec(), String::new()));
}
