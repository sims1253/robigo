#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

use robigo_rt::dispatch_log::SearchKind;

#[path = "common/db_tree.rs"]
mod db_tree;

const SCRIPT: &str = r#"b <- quote(x + 1L)
class(b) <- c("review_call", "inner_call")
f <- function(x) NULL
body(f) <- b
other <- function(x) NextMethod("length")
`[[.review_call` <- function(x, ...) { other(x); NextMethod() }
`[[.inner_call` <- function(x, ...) NextMethod()
invisible(compiler::cmpfun(f))
cat("done\n")
"#;

#[test]
fn a_nextmethod_line_names_the_classes_after_the_current_methods() {
    let dir = db_tree::unique_dir(&std::env::temp_dir(), "robigo-dispatch-log");
    let (script, log) = (dir.join("nm.R"), dir.join("dispatch.txt"));
    std::fs::write(&script, SCRIPT).unwrap();
    let mut cmd = db_tree::rt_command();
    let out = db_tree::without_modes(&mut cmd)
        .args(["--vanilla", "-f"])
        .arg(&script)
        .current_dir(&dir)
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("ROBIGO_DISPATCH_LOG", &log)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("done\n"),
        "robigo-rt: {}\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let kinds: Vec<&str> = SearchKind::ALL.iter().map(|k| k.as_str()).collect();
    let mut next = std::collections::BTreeSet::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 6, "{line}");
        assert!(kinds.contains(&f[0]), "a kind SearchKind does not spell: {line}");
        if f[0] == "NextMethod" {
            assert_eq!(f[3], "explicit", "{line}");
            next.insert((f[1].to_owned(), f[2].to_owned()));
        }
    }
    let want =
        [("[[|[[", "inner_call;"), ("[[|[[", "review_call;inner_call"), ("length|length", "review_call,inner_call")];
    let want: std::collections::BTreeSet<_> = want.iter().map(|&(g, c)| (g.to_owned(), c.to_owned())).collect();
    assert_eq!(next, want, "{text}");
}
