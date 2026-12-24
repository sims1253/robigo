#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

use std::os::unix::process::ExitStatusExt;

const SHAPES: [(&str, &str, &str); 5] = [
    (
        "x[2^63] <- v on a list",
        "sentinel",
        r#"f <- function() {
    x <- vector("list", 100); x[[101]] <- 1; x[[102]] <- "sentinel"
    msg <- tryCatch({ x[2^63] <- 3; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(x), " ", x[[102]], "\n", sep = "")
}
f()"#,
    ),
    (
        "y[2^63] <- v on a double vector",
        "42",
        r#"g <- function() {
    y <- numeric(100); y[101] <- 1; y[102] <- 42
    msg <- tryCatch({ y[2^63] <- 4; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(y), " ", y[102], "\n", sep = "")
}
g()"#,
    ),
    (
        "x[[2^63]] <- v on a list",
        "sentinel",
        r#"h <- function() {
    x <- vector("list", 100); x[[101]] <- 1; x[[102]] <- "sentinel"
    msg <- tryCatch({ x[[2^63]] <- 3; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(x), " ", x[[102]], "\n", sep = "")
}
h()"#,
    ),
    (
        "s[2^63] <- v on a character vector",
        "sentinel",
        r#"k <- function() {
    s <- character(100); s[101] <- "a"; s[102] <- "sentinel"
    msg <- tryCatch({ s[2^63] <- "z"; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(s), " ", s[102], "\n", sep = "")
}
k()"#,
    ),
    (
        "y[2^63] <- v on a named double vector (its names grow too)",
        "n102=42",
        r#"m <- function() {
    y <- numeric(100); names(y) <- paste0("n", 1:100)
    y[["n101"]] <- 1; y[["n102"]] <- 42
    msg <- tryCatch({ y[2^63] <- 4; "assigned" }, error = conditionMessage)
    cat(msg, "\n", length(y), " ", names(y)[102], "=", y[102], "\n", sep = "")
}
m()"#,
    ),
];

#[test]
fn a_stretch_to_2_63_is_an_r_error_and_leaves_the_vector() {
    for (name, last, src) in SHAPES {
        for profile in [Some("eval"), Some("bc"), None] {
            let mut cmd = db_tree::rt_command();
            db_tree::without_modes(&mut cmd);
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
            if name.contains("[[") {
                assert_eq!(lines[0], "[[ ]] subscript out of bounds", "{what}: wrong [[<- error: {out:?}");
            } else {
                assert!(lines[0].starts_with("cannot allocate vector of "), "{what}: no allocation error: {out:?}");
            }
            assert_eq!(lines[1], format!("102 {last}"), "{what}: the vector changed: {out:?}");
        }
    }
}

#[test]
fn language_and_pairlist_huge_stretch_is_an_r_error() {
    let src = r#"
x <- quote(f(a))
m1 <- tryCatch({ x[[2^63]] <- 1; "assigned" }, error = conditionMessage)
cat(m1, "\n", deparse(x), "\n", sep = "")
m1b <- tryCatch({ x[[2^31]] <- 1; "assigned" }, error = conditionMessage)
cat(m1b, "\n", deparse(x), "\n", sep = "")
p <- pairlist(1L, 2L)
m2 <- tryCatch({ p[[2^40]] <- 3L; "assigned" }, error = conditionMessage)
cat(m2, "\n", length(p), "\n", sep = "")
"#;
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["-e", src]).env("LANGUAGE", "en").env("LC_ALL", "C.UTF-8").env("R_DEFAULT_PACKAGES", "NULL");
    let o = cmd.output().expect("run robigo-rt");
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.status.signal(), None, "died of signal: {err}");
    assert!(o.status.success(), "failed: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "{out:?}");
    assert!(lines[0].starts_with("cannot allocate vector of length "), "{out:?}");
    assert_eq!(lines[1], "f(a)", "{out:?}");
    assert!(lines[2].starts_with("cannot allocate vector of length "), "{out:?}");
    assert_eq!(lines[3], "f(a)", "{out:?}");
    assert!(lines[4].starts_with("cannot allocate vector of length "), "{out:?}");
    assert_eq!(lines[5], "2", "{out:?}");
}

#[test]
fn large_enlarge_vector_uses_alloc_rooted_under_gctorture_check() {
    let src = r#"f <- function() {
    y <- numeric(100); y[2^22] <- 3; cat(length(y), "\n")
    z <- numeric(100); z[124827] <- 1; cat(length(z), "\n")
}
f()"#;
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["-e", src])
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("R_EXPAND_FRAC", "1.05")
        .env("ROBIGO_TORTURE_AFTER_START", "1")
        .env("ROBIGO_GCTORTURE", "1")
        .env("ROBIGO_GC_STATS", "check");
    let o = cmd.output().expect("run robigo-rt");
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.status.signal(), None, "died of signal: {err}");
    assert!(o.status.success(), "failed: {err}");
    assert_eq!(out.trim(), "4194304 \n124827", "{out:?}");
}
