//! A subscript of 2^63 on a vector that can grow in place (#1121): R code
//! gets an R error and keeps its vector. `Cx::grow_in_place` compared the
//! stretch, 2^63, as an `isize`; it wrapped negative and passed the
//! capacity test, so a list's fill wrote past the vector (a segfault) and
//! a double vector's length became 2^63.
//!
//! This is not a conformance case (`tests/rt`), because a case carries GNU
//! R's recorded output and GNU R has none to match: its own C overflows on
//! these subscripts (4.6.2 reports "attempt to set index
//! 9223372036854775807/-9223372036854775808 in SET_VECTOR_ELT" for the
//! list, gives the double vector length 0, and reports "[[ ]] subscript out
//! of bounds" for `[[<-`). robigo-rt raises its allocation error instead,
//! the error any length past `R_XLEN_T_MAX` gets.

#[path = "common/db_tree.rs"]
mod db_tree;

use std::os::unix::process::ExitStatusExt;

/// Each shape grows a vector past its length once, so that it has spare
/// capacity, then assigns at 2^63. The function prints the condition's
/// message, then the vector's length and its last element.
const SHAPES: [(&str, &str); 3] = [
    (
        "x[2^63] <- v on a list",
        r#"f <- function() {
    x <- vector("list", 100); x[[101]] <- 1; x[[102]] <- "sentinel"
    msg <- tryCatch({ x[2^63] <- 3; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(x), " ", x[[102]], "\n", sep = "")
}
f()"#,
    ),
    (
        "y[2^63] <- v on a double vector",
        r#"g <- function() {
    y <- numeric(100); y[101] <- 1; y[102] <- 42
    msg <- tryCatch({ y[2^63] <- 4; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(y), " ", y[102], "\n", sep = "")
}
g()"#,
    ),
    (
        "x[[2^63]] <- v on a list",
        r#"h <- function() {
    x <- vector("list", 100); x[[101]] <- 1; x[[102]] <- "sentinel"
    msg <- tryCatch({ x[[2^63]] <- 3; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(x), " ", x[[102]], "\n", sep = "")
}
h()"#,
    ),
];

#[test]
fn a_stretch_to_2_63_is_an_r_error_and_leaves_the_vector() {
    for (name, src) in SHAPES {
        let last = if src.contains("y[102] <- 42") { "42" } else { "sentinel" };
        // (the AST and byte code reach the stretch through different
        // callers of `[<-`/`[[<-`)
        for profile in [Some("eval"), Some("bc"), None] {
            let mut cmd = db_tree::rt_command();
            cmd.args(["-e", src]).env("LANGUAGE", "en").env("LC_ALL", "C.UTF-8").env("R_DEFAULT_PACKAGES", "NULL");
            match profile {
                Some(p) => cmd.env("ROBIGO_RT_PROFILE", p),
                None => cmd.env_remove("ROBIGO_RT_PROFILE"),
            };
            let o = cmd.output().expect("run robigo-rt");
            let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            let what = format!("{name} ({profile:?})");
            assert_eq!(o.status.signal(), None, "{what}: robigo-rt died of a signal: {err}");
            assert!(o.status.success(), "{what}: robigo-rt failed: {err}");
            let lines: Vec<&str> = out.lines().collect();
            assert_eq!(lines.len(), 2, "{what}: {out:?}");
            assert!(lines[0].starts_with("cannot allocate vector of size "), "{what}: no allocation error: {out:?}");
            assert_eq!(lines[1], format!("102 {last}"), "{what}: the vector changed: {out:?}");
        }
    }
}
