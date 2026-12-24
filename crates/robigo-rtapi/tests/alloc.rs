#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

fn allocated(src: &str, profile: Option<&str>) -> (u64, u64) {
    let mut cmd = db_tree::rt_command();
    cmd.args(["-e", src]).env("LANGUAGE", "en").env("LC_ALL", "C.UTF-8").env("R_DEFAULT_PACKAGES", "NULL");
    // (rt-ci's `check` counts too, and panics on what it checks)
    if std::env::var("ROBIGO_GC_STATS").as_deref() != Ok("check") {
        cmd.env("ROBIGO_GC_STATS", "1");
    }
    // (the observation modes rt-ci runs the tests under allocate per step
    // on purpose: ROBIGO_NO_INPLACE=1 makes the loop value anew each time)
    cmd.env_remove("ROBIGO_NO_INPLACE").env_remove("ROBIGO_MATERIALIZE");
    match profile {
        Some(p) => cmd.env("ROBIGO_RT_PROFILE", p),
        None => cmd.env_remove("ROBIGO_RT_PROFILE"),
    };
    let o = cmd.output().expect("run robigo-rt");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "robigo-rt failed on {src:?}: {err}");
    let line = err
        .lines()
        .find_map(|l| l.strip_prefix("robigo gc: allocated "))
        .unwrap_or_else(|| panic!("no allocation count in {err}"));
    // "N objects, B bytes"
    let mut w = line.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty());
    let objects = w.next().unwrap().parse().unwrap();
    let bytes = w.next().unwrap().parse().unwrap();
    (objects, bytes)
}

#[test]
fn a_for_loop_over_a_compact_sequence_allocates_nothing_per_element() {
    let loops = [
        "f <- function(n) { for (i in 1:n) NULL; i }",
        "f <- function(n) { for (i in seq_len(n)) if (i < 0L) break; i }",
        "f <- function(n) { x <- 1:n; for (i in seq_along(x)) NULL; i }",
        "f <- function(n) { for (i in n:1) NULL; i }",
    ];
    for def in loops {
        for profile in [Some("eval"), Some("bc"), None] {
            let run = |n: u32| allocated(&format!("{def}; invisible(f(3)); x <- f({n})"), profile);
            let (small, large) = (run(2000), run(1_000_000));
            assert_eq!(small, large, "{def} ({profile:?}): n = 2000 allocates {small:?}, n = 1e6 {large:?}");
        }
    }
}
