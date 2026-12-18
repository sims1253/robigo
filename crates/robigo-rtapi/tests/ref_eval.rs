//! Differential tests for `ROBIGO_REF_EVAL=1` (`docs/g3.md` §9.1, §16):
//! compares the naive AST reference evaluator over `LANGSXP` against the
//! default VM (`R_ENABLE_JIT=0`) on stdout, stderr, and exit status, plus a
//! targeted `ROBIGO_GCTORTURE=1` run.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use std::path::Path;
use std::process::{Command, Output};

#[path = "common/db_tree.rs"]
mod db_tree;

const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// Clean environment for deterministic differential comparison between the
/// default VM and `ROBIGO_REF_EVAL=1`.
fn base_cmd(ref_eval: bool) -> Command {
    let mut cmd = db_tree::rt_command();
    for k in [
        "R_ENABLE_JIT",
        "R_DISABLE_BYTECODE",
        "ROBIGO_RT_PROFILE",
        "ROBIGO_RT_COMPILER",
        "ROBIGO_JIT_STATS",
        "ROBIGO_BC_CROSSCHECK",
        "ROBIGO_TRANSLATION_CACHE",
        "ROBIGO_TRANSLATION_CACHE_STATS",
        "ROBIGO_GC_STATS",
        "ROBIGO_REF_EVAL",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("R_ENABLE_JIT", "0")
        .env("ROBIGO_REF_EVAL", if ref_eval { "1" } else { "0" })
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("TZDIR");
    cmd
}

fn run_script(script: &Path, ref_eval: bool, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = base_cmd(ref_eval);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.arg("--vanilla")
        .arg(script)
        .current_dir(script.parent().expect("script has parent"))
        .output()
        .unwrap_or_else(|e| panic!("running robigo-rt on {}: {e}", script.display()))
}

fn run_expr(expr: &str, ref_eval: bool, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = base_cmd(ref_eval);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.args(["--vanilla", "-e", expr]).output().unwrap_or_else(|e| panic!("running robigo-rt -e: {e}"))
}

fn assert_identical(label: &str, vm: &Output, re: &Output) {
    let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    assert_eq!(
        vm.status.code(),
        re.status.code(),
        "{label}: exit status differs (vm={:?}, ref_eval={:?})\nvm stdout:\n{}\nref_eval stdout:\n{}\nvm stderr:\n{}\nref_eval stderr:\n{}",
        vm.status.code(),
        re.status.code(),
        s(&vm.stdout),
        s(&re.stdout),
        s(&vm.stderr),
        s(&re.stderr),
    );
    assert_eq!(
        s(&vm.stdout),
        s(&re.stdout),
        "{label}: stdout differs\nvm stderr:\n{}\nref_eval stderr:\n{}",
        s(&vm.stderr),
        s(&re.stderr),
    );
    assert_eq!(s(&vm.stderr), s(&re.stderr), "{label}: stderr differs");
}

/// Representative subset of `tests/rt/` covering closures, promises, lazy eval,
/// scoping, `on.exit`, `tryCatch`, `return()`, loops, complex assignments, S3
/// dispatch, `switch`, `...`, `Recall`, `missing`, `substitute`, and `Tailcall`.
const RT_CASES: &[&str] = &[
    "tests/rt/smoke/one.R",
    "tests/rt/args/missing-arg-error.R",
    "tests/rt/args/on-exit-match.R",
    "tests/rt/args/substitute-match.R",
    "tests/rt/args/substitute-partial.R",
    "tests/rt/args/unused-argused.R",
    "tests/rt/assign/complex.R",
    "tests/rt/assign/on-exit.R",
    "tests/rt/assign/substitute.R",
    "tests/rt/conditions/calling-handlers.R",
    "tests/rt/conditions/onexit-handler-result.R",
    "tests/rt/conditions/onexit-unwind.R",
    "tests/rt/conditions/partial-match-args.R",
    "tests/rt/conditions/restarts.R",
    "tests/rt/conditions/return-value.R",
    "tests/rt/conditions/trycatch-error.R",
    "tests/rt/conditions/trycatch-finally.R",
    "tests/rt/context/match-call.R",
    "tests/rt/context/sys.R",
    "tests/rt/dots/dots.R",
    "tests/rt/dots/dots-error.R",
    "tests/rt/env/closure-frames.R",
    "tests/rt/env/delayed-assign.R",
    "tests/rt/eval/call.R",
    "tests/rt/eval/recall.R",
    "tests/rt/eval/with-visible.R",
    "tests/rt/s3/dispatch-args.R",
    "tests/rt/s3/group-ops.R",
    "tests/rt/s3/nextmethod.R",
    "tests/rt/s3/special-method-call.R",
    "tests/rt/s3/usemethod.R",
    "tests/rt/switch/switch.R",
    "tests/rt/tailcall/tailcall.R",
];

#[test]
fn ref_eval_matches_vm_on_rt_cases() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut failures = Vec::new();
    for rel in RT_CASES {
        let path = root.join(rel);
        assert!(path.exists(), "missing test script: {}", path.display());
        let vm = run_script(&path, false, &[]);
        let re = run_script(&path, true, &[]);
        if vm.status.code() != re.status.code() || vm.stdout != re.stdout || vm.stderr != re.stderr {
            let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            failures.push(format!(
                "=== {rel} ===\nvm status={:?}, ref_eval status={:?}\n--- vm stdout ---\n{}\n--- ref_eval stdout ---\n{}\n--- vm stderr ---\n{}\n--- ref_eval stderr ---\n{}",
                vm.status.code(),
                re.status.code(),
                s(&vm.stdout),
                s(&re.stdout),
                s(&vm.stderr),
                s(&re.stderr),
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} RT cases differed:\n\n{}",
        failures.len(),
        RT_CASES.len(),
        failures.join("\n\n")
    );
}

/// Direct exercise of all 17 language specials (`if`, `for`, `while`, `repeat`,
/// `break`, `next`, `return`, `function`, `<-`, `=`, `<<-`, `{`, `quote`,
/// `missing`, `&&`, `||`, `.Internal`) and their edge cases.
#[test]
fn ref_eval_matches_vm_on_language_specials() {
    let script = r#"
# if / else & visibility
print(withVisible(if (TRUE) 1 else 2))
print(withVisible(if (FALSE) 1 else 2))
print(withVisible(if (FALSE) 1))

# braces
print(withVisible({}))
print(withVisible({ x <- 10; x + 5 }))
print(withVisible({ x <- 10 }))

# for over integer seq, double, character, list, NULL, break, next
s <- 0L
for (i in 1:10) {
    if (i %% 2L == 0L) next
    if (i > 7L) break
    s <- s + i
}
cat("for-int:", s, "i=", i, "\n")

lst <- list(1L, "two", TRUE)
out <- character()
for (x in lst) out <- c(out, typeof(x))
cat("for-list:", paste(out, collapse = ","), "\n")

z <- 99L
for (z in NULL) z <- 1L
cat("for-null:", is.null(z), "\n")

# while and repeat with break/next
k <- 0L
acc <- 0L
while (k < 6L) {
    k <- k + 1L
    if (k == 3L) next
    if (k == 5L) break
    acc <- acc + k
}
cat("while:", acc, k, "\n")

r <- 0L
repeat {
    r <- r + 1L
    if (r < 4L) next
    break
}
cat("repeat:", r, "\n")

# && / || short-circuiting and NA
side <- 0L
bump <- function(v) { side <<- side + 1L; v }
cat("and:", FALSE && bump(TRUE), TRUE && NA, NA && FALSE, NA && TRUE, "side=", side, "\n")
cat("or:", TRUE || bump(FALSE), FALSE || NA, NA || TRUE, NA || FALSE, "side=", side, "\n")

# closures, lexical scoping, lazy promises, return(), <<-
make_counter <- function(start = 0L) {
    n <- start
    function(step = 1L) {
        if (step == 0L) return(n)
        n <<- n + step
        n
    }
}
ctr <- make_counter(10L)
cat("counter:", ctr(), ctr(5L), ctr(0L), "\n")

# lazy promise evaluation order
ev_log <- character()
lazy_f <- function(a, b = { ev_log <<- c(ev_log, "def_b"); 2L }) {
    ev_log <<- c(ev_log, "body")
    b + a
}
v <- lazy_f({ ev_log <<- c(ev_log, "arg_a"); 3L })
cat("lazy:", v, paste(ev_log, collapse = ","), "\n")

# missing() with chains and defaults
m1 <- function(a, b = 1L) c(missing(a), missing(b))
m2 <- function(x) m1(x)
cat("missing:", m1(), m1(1L), m2(), m2(1L), "\n")

# quote, string LHS assignment, complex assignment
cat("quote:", deparse(quote(a + b)), "\n")
"str_var" <- 42L
cat("str_lhs:", str_var, "\n")
xs <- list(a = c(1L, 2L, 3L))
xs$a[2L] <- 99L
cat("complex:", xs$a, "\n")
# invalid for() sequence resets loop variable to NULL before raising (eval.c:2800),
# including empty environments like new.env()
fv <- 3L
e <- tryCatch(for (fv in globalenv()) NULL, error = conditionMessage)
cat("for-invalid:", e, is.null(fv), "\n")
fv2 <- 4L
e2 <- tryCatch(for (fv2 in new.env()) NULL, error = conditionMessage)
cat("for-invalid-empty-env:", e2, is.null(fv2), "\n")

# flat `{` block uses constant value-stack space
big_blk <- as.call(c(list(as.name("{")), rep(list(1L), 20000L)))
cat("big-brace:", eval(big_blk), "\n")
"#;
    let vm = run_expr(script, false, &[]);
    let re = run_expr(script, true, &[]);
    assert_identical("language_specials", &vm, &re);
    assert!(vm.status.success(), "script failed: {}", String::from_utf8_lossy(&vm.stderr));
}

/// Proves `ROBIGO_REF_EVAL=1` actually runs the reference AST path (not ignored)
/// and checks GNU R semantics on `for` over a factor and `if` on non-vector
/// conditions.
#[test]
fn ref_eval_activates_reference_path() {
    let jit_script = r#"
f <- function(x) { s <- 0L; for (i in 1:x) s <- s + i; s }
cat(f(5L), f(5L), f(5L), "\n", sep = ",")
"#;
    let env = [("R_ENABLE_JIT", "3"), ("ROBIGO_JIT_STATS", "1")];
    let vm_jit = run_expr(jit_script, false, &env);
    let re_jit = run_expr(jit_script, true, &env);
    assert!(vm_jit.status.success(), "vm jit_script failed: {}", String::from_utf8_lossy(&vm_jit.stderr));
    assert!(re_jit.status.success(), "ref_eval jit_script failed: {}", String::from_utf8_lossy(&re_jit.stderr));
    assert_eq!(String::from_utf8_lossy(&vm_jit.stdout), "15,15,15,\n");
    assert_eq!(String::from_utf8_lossy(&re_jit.stdout), "15,15,15,\n");
    let vm_err = String::from_utf8_lossy(&vm_jit.stderr);
    let re_err = String::from_utf8_lossy(&re_jit.stderr);
    assert!(vm_err.contains("V2 compiles 1: closures 1"), "expected VM JIT compile: {vm_err}");
    assert!(
        re_err.contains("V2 compiles 0: closures 0, loops 0") && re_err.contains("translations 0"),
        "expected ROBIGO_REF_EVAL=1 to bypass VM/JIT: {re_err}"
    );

    let factor_script = r#"
res <- character()
for (x in factor(c("b", "a", "b"))) res <- c(res, x)
cat(paste(res, collapse = ","), "\n", sep = "")
"#;
    let vm = run_expr(factor_script, false, &[]);
    let re = run_expr(factor_script, true, &[]);
    assert_identical("factor-for", &vm, &re);
    assert!(re.status.success(), "ref_eval should iterate over factor labels: {}", String::from_utf8_lossy(&re.stderr));
    assert_eq!(String::from_utf8_lossy(&re.stdout), "b,a,b\n");

    let cond_script = r#"
cat(tryCatch(if (identity) 2, error = conditionMessage), "\n", sep = "")
cat(tryCatch(if (new.env()) 2, error = conditionMessage), "\n", sep = "")
f_dots_def <- function(... = 1L) list(...)
cat(tryCatch(f_dots_def(), error = conditionMessage), "\n", sep = "")
"#;
    let re_cond = run_expr(cond_script, true, &[]);
    assert!(re_cond.status.success(), "cond_script failed: {}", String::from_utf8_lossy(&re_cond.stderr));
    assert_eq!(
        String::from_utf8_lossy(&re_cond.stdout),
        "argument is not interpretable as logical\nargument is of length zero\n'...' used in an incorrect context\n"
    );
}

/// Targeted `ROBIGO_GCTORTURE=1` verification of `ROBIGO_REF_EVAL=1`
/// (armed after startup via `ROBIGO_TORTURE_AFTER_START=1`).
#[test]
fn ref_eval_passes_under_gctorture() {
    let script = r#"
f <- function(x, y = x + 1L, ...) {
    on.exit(cat("exit:", x, "\n"), add = TRUE)
    dots <- list(...)
    s <- 0L
    for (i in seq_len(y)) {
        if (i == 2L) next
        s <- s + i
    }
    list(s = s, dots = dots, m = missing(y))
}
a <- list(v = c(1L, 2L, 3L))
a$v[2L] <- 7L
r <- tryCatch(f(3L, z = a$v), error = function(e) e)
cat("res:", r$s, r$dots$z, r$m, "\n")

# S3 dispatch under gctorture
g <- function(x) UseMethod("g")
g.foo <- function(x) paste0("foo:", x)
cat("s3:", g(structure(1L, class = "foo")), "\n")
"#;
    let vm = run_expr(script, false, &[]);
    let re_torture = run_expr(script, true, &[("ROBIGO_GCTORTURE", "1"), ("ROBIGO_TORTURE_AFTER_START", "1")]);
    assert_identical("gctorture", &vm, &re_torture);
    assert!(re_torture.status.success(), "gctorture failed: {}", String::from_utf8_lossy(&re_torture.stderr));
}
