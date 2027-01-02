#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;

fn s(x: &str) -> Val {
    str1(x)
}

#[test]
fn r_check_jit_marks_closures_as_gnu_r_does() {
    let mut r = Session::jit();
    r.val("small <- function() 1");
    assert_eq!(r.val("jitstate(small)"), s("unseen"));
    r.val("small()");
    assert_eq!(r.val("jitstate(small)"), s("maybe"));
    r.val("small()");
    assert_eq!(r.val("jitstate(small)"), s("compiled"));
    // a loop scores LOOP_JIT_SCORE: compiled at the first call
    r.val("big <- function() { for (i in 1:2) NULL; 1 }");
    r.val("big()");
    assert_eq!(r.val("jitstate(big)"), s("compiled"));
    // small and not top-level: NOJIT at once
    r.val("mk <- function() { if (FALSE) browser(); function() 1 }");
    r.val("inner <- mk()");
    r.val("inner()");
    assert_eq!(r.val("jitstate(inner)"), s("nojit"));
    // mk may call browser(): compiled never
    r.val("mk()");
    r.val("mk()");
    assert_eq!(r.val("jitstate(mk)"), s("nojit"));
    // big and not top-level: MAYBEJIT, then compiled
    r.val("mkbig <- function() { if (FALSE) browser(); function() { for (i in 1) NULL; 2 } }");
    r.val("b2 <- mkbig()");
    r.val("b2()");
    assert_eq!(r.val("jitstate(b2)"), s("maybe"));
    assert_eq!(r.val("b2()"), real(2.0));
    assert_eq!(r.val("jitstate(b2)"), s("compiled"));
}

#[test]
fn compiled_code_makes_compiled_closures_and_byte_code_promises() {
    let mut r = Session::jit();
    r.val("bt <- function(a) bindingtype(quote(a))");
    r.val("mk <- function() function() bt(1)");
    r.val("f1 <- mk()");
    assert_eq!(r.val("f1()"), s("delayed"));
    assert_eq!(r.val("jitstate(f1)"), s("nojit"));
    r.val("f2 <- mk()");
    assert_eq!(r.val("jitstate(mk)"), s("compiled"));
    assert_eq!(r.val("jitstate(f2)"), s("compiled"));
    assert_eq!(r.val("f2()"), s("value"));
    r.val("g <- function(x) { for (i in 1) NULL; h(x + 1) }");
    r.val("h <- function(y) list(bindingtype(quote(y)), y, bindingtype(quote(y)))");
    assert_eq!(r.val("g(1)"), Val::List(vec![s("delayed"), real(2.0), s("forced")]));
    assert_eq!(r.val("jitstate(g)"), s("compiled"));
}

#[test]
fn top_level_loops_are_compiled_as_they_start() {
    let mut r = Session::jit();
    r.val("bt <- function(a) bindingtype(quote(a))");
    assert_eq!(r.val("bt(1)"), s("delayed"));
    r.val("out <- NULL");
    r.val("for (i in 1:3) out <- bt(1)");
    assert_eq!(r.val("out"), s("value"));
    r.val("while (TRUE) { out <- bt(1); break }");
    assert_eq!(r.val("out"), s("value"));
    r.val("repeat { out <- bt(1); break }");
    assert_eq!(r.val("out"), s("value"));
    // a closure a compiled top-level loop makes is compiled
    r.val("for (i in 1) mkd <- function() bt(1)");
    assert_eq!(r.val("jitstate(mkd)"), s("compiled"));
    assert_eq!(r.val("mkd()"), s("value"));
    // a loop inside an interpreted function's frame is not
    r.val("loc <- function() { if (FALSE) browser(); for (i in 1) out <- bt(1); out }");
    assert_eq!(r.val("loc()"), s("delayed"));
}

#[test]
fn the_jit_cache_shares_code_and_refuses_other_environments() {
    let mut r = Session::jit();
    r.val("bt <- function(a) bindingtype(quote(a))");
    // Pre-compile `bt` before `t1` enters the direct-mapped JIT cache so a
    // 1-in-1024 `sym_id` hash collision between `bt` and `t1` across parallel
    // libtest threads cannot evict `t1` when `t2()` calls `bt(1)` below.
    r.val("bt(1); bt(1)");
    // compiled at its first call (a loop), entered in the cache
    r.val("t1 <- function() { for (i in 1) NULL; bt(1) }");
    assert_eq!(r.val("t1()"), s("value"));
    r.val("mk <- function() { z <- 1; if (FALSE) browser(); function() { for (i in 1) NULL; bt(1) } }");
    r.val("t2 <- mk()");
    assert_eq!(r.val("t2()"), s("delayed"));
    assert_eq!(r.val("jitstate(t2)"), s("maybe"));
    assert_eq!(r.val("t2()"), s("delayed"));
    assert_eq!(r.val("jitstate(t2)"), s("nojit"));
    // the same body and environment, other formals objects: the cached
    // code, with the decisions it was compiled with (`+` was base's)
    r.val("f <- function(x) x + 1");
    r.val("f(1)");
    r.val("f(1)");
    r.val("`+` <- function(e1, e2) 99");
    r.val("g <- function(x) x + 1");
    assert_eq!(r.val("g(1)"), real(99.0));
    assert_eq!(r.val("g(1)"), real(2.0));
    assert_eq!(r.val("jitstate(g)"), s("compiled"));
}

#[test]
fn cached_code_for_other_formals_reads_its_own_slots() {
    let mut r = Session::jit();
    r.val("f <- function(x, y) { z <- x + y * 10; z + x / 4 }");
    assert_eq!(r.val("f(1, 2)"), real(21.25));
    assert_eq!(r.val("f(1, 2)"), real(21.25));
    r.val("g <- function(y, x) { z <- x + y * 10; z + x / 4 }");
    assert_eq!(r.val("g(1, 2)"), real(12.5));
    assert_eq!(r.val("g(1, 2)"), real(12.5));
    assert_eq!(r.val("jitstate(g)"), s("compiled"));
    r.val("h <- function(x) { z <- x + y * 10; z + x / 4 }");
    r.val("y <- 3");
    assert_eq!(r.val("h(1)"), real(31.25));
    assert_eq!(r.val("h(1)"), real(31.25));
    assert_eq!(r.val("jitstate(h)"), s("compiled"));
    // g and h ran copies of the entry's code: f's own code is untouched
    assert_eq!(r.val("f(1, 2)"), real(21.25));
}

#[test]
fn environment_assignment_returns_a_compiled_closure_to_its_source() {
    let mut r = Session::jit();
    r.val("bt <- function(a) bindingtype(quote(a))");
    r.val("e <- function() bt(1)");
    assert_eq!(r.val("e()"), s("delayed"));
    assert_eq!(r.val("e()"), s("value"));
    assert_eq!(r.val("jitstate(e)"), s("compiled"));
    r.val("environment(e) <- globalenv()");
    // MAYBEJIT was cleared when it compiled: the JIT decides again
    assert_eq!(r.val("jitstate(e)"), s("unseen"));
    assert_eq!(r.val("e()"), s("delayed"));
    assert_eq!(r.val("e()"), s("value"));
    // the bits stay: NOJIT is kept
    r.val("mk <- function() { if (FALSE) browser(); function() bt(1) }");
    r.val("n <- mk()");
    r.val("n()");
    assert_eq!(r.val("jitstate(n)"), s("nojit"));
    r.val("environment(n) <- globalenv()");
    assert_eq!(r.val("jitstate(n)"), s("nojit"));
    // a copy shares the compiled body (duplicate)
    r.val("c1 <- function() bt(1)");
    r.val("c1(); c1()");
    r.val("c2 <- c1");
    r.val("environment(c2) <- globalenv()");
    assert_eq!(r.val("jitstate(c1)"), s("compiled"));
    assert_eq!(r.val("jitstate(c2)"), s("unseen"));
    assert_eq!(r.err("environment(c1) <- NULL"), "[<-] use of NULL environment is defunct");
    assert_eq!(r.err("environment(c1) <- 1"), "[<-] replacement object is not an environment");
}

#[test]
fn a_callback_from_a_compiled_internal_keeps_the_expression_it_is_at() {
    // the internal's expression (the `.Internal` call) is saved across the
    // activation its callback runs, and rooted there: rt-ci runs this
    // under gctorture with the moving collector
    let mut r = Session::jit();
    r.val("g <- function() { x <- 1; x + 1 }");
    r.val("f <- function() { for (i in 1) NULL; .Internal(do.call(g, list(), globalenv())) }");
    assert_eq!(r.val("f()"), real(2.0));
    assert_eq!(r.val("jitstate(f)"), s("compiled"));
    for _ in 0..3 {
        assert_eq!(r.val("f()"), real(2.0));
    }
    r.val("h <- function() { for (i in 1) NULL; .Internal(do.call(g, 1, globalenv())) }");
    let m = r.err("h()");
    assert!(m.starts_with("[h]"), "{m}");
}

#[test]
fn constant_folds_share_the_pools_identical_constants() {
    // cmp.R's constant folding: a fold's value joins the identical()
    // constant already in the pool (0 and -0 are one), folds nest (one
    // compile round each), a folded test drops the branch it does not take,
    // and a fold that errs is left to run. The rounds evaluate R code
    // between tries of one compile: rt-ci runs this under gctorture with
    // the moving collector.
    let mut r = Session::jit();
    let inf = real(f64::INFINITY);
    let ninf = real(f64::NEG_INFINITY);
    r.val("zero <- function() { a <- 0; b <- -0; for (i in 1) v <- b; 1 / v }");
    assert_eq!(r.val("zero()"), inf);
    assert_eq!(r.val("jitstate(zero)"), s("compiled"));
    r.val("alone <- function() { b <- -0; for (i in 1) v <- b; 1 / v }");
    assert_eq!(r.val("alone()"), ninf);
    r.val("nested <- function() { a <- 0; b <- -(-(-(1 - 1))); for (i in 1) v <- b; 1 / v }");
    assert_eq!(r.val("nested()"), inf);
    r.val("dead <- function() { if (2 < 1) a <- 0; b <- -0; for (i in 1) v <- b; 1 / v }");
    assert_eq!(r.val("dead()"), ninf);
    r.val("live <- function() { if (1 < 2) a <- 0 else a <- 1; b <- -0; for (i in 1) v <- b; 1 / v }");
    assert_eq!(r.val("live()"), inf);
    r.val("errs <- function(n) { for (i in 1) if (n > 5) 1 + \"a\"; n }");
    assert_eq!(r.val("errs(1)"), real(1.0));
    assert_eq!(r.val("jitstate(errs)"), s("compiled"));
    assert_eq!(r.err("errs(9)"), "[+] non-numeric argument to binary operator");
    // a top-level loop's code folds too
    r.val("for (i in 1) { a <- 0; b <- -0 }");
    assert_eq!(r.val("1 / b"), inf);
}

#[test]
fn the_jit_cache_keys_on_the_numeric_policy() {
    // Code compiled under one numeric policy is never another closure's
    // under the other: cmp.R folds `sum` of constants into the code, and
    // the fold's value depends on the policy (`sum(c(1e16, 1, -1e16))`).
    // Which code a closure got shows as in the test above: compiled before
    // `+` is shadowed, the cached code adds; compiled after, it calls the
    // shadowing `+`.
    use robigo_rtcore::NumericPolicy::{Exact, Fast};
    let mut r = Session::jit();
    r.val("f <- function(x) x + 1");
    r.val("f(1)");
    r.val("f(1)");
    assert_eq!(r.val("jitstate(f)"), s("compiled"));
    r.val("`+` <- function(e1, e2) 99");
    // under fast: compiled now, not exact's entry
    r.cx().switch_numeric_policy_for_tests(Fast);
    r.val("g <- function(x) x + 1");
    assert_eq!(r.val("g(1)"), real(99.0));
    assert_eq!(r.val("g(1)"), real(99.0));
    assert_eq!(r.val("jitstate(g)"), s("compiled"));
    // under exact again: exact's entry, not fast's
    r.cx().switch_numeric_policy_for_tests(Exact);
    r.val("h <- function(x) x + 1");
    assert_eq!(r.val("h(1)"), real(99.0));
    assert_eq!(r.val("h(1)"), real(2.0));
    // and under fast, fast's
    r.cx().switch_numeric_policy_for_tests(Fast);
    r.val("k <- function(x) x + 1");
    assert_eq!(r.val("k(1)"), real(99.0));
    assert_eq!(r.val("k(1)"), real(99.0));
    // `try_cmpfun_pure` and `cmpfun_in_frame` share the same salted key under
    // Fast: an identical body in a frame binding an extra name hits
    // `EnvMismatch` and is marked NOJIT (as in `tests/rt/jit/cache.R`).
    r.val("t1 <- function() { for (i in 1) NULL; 1L }");
    r.val("t1()");
    assert_eq!(r.val("jitstate(t1)"), s("compiled"));
    r.val("mk <- function() { z <- 1; if (FALSE) browser(); function() { for (i in 1) NULL; 1L } }");
    r.val("t2 <- mk()");
    r.val("t2()");
    r.val("t2()");
    assert_eq!(r.val("jitstate(t2)"), s("nojit"));
}

#[test]
fn switch_compiles_as_cmp_r_does() {
    let mut r = Session::jit();
    r.val("f <- function(x) { for (i in 1) NULL; switch(x, a = \"A\", b = , c = \"BC\", \"other\") }");
    for (x, want) in [("\"a\"", "A"), ("\"b\"", "BC"), ("\"c\"", "BC"), ("\"d\"", "other"), ("NA_character_", "other")]
    {
        assert_eq!(r.val(&format!("f({x})")), s(want), "{x}");
    }
    assert_eq!(r.val("jitstate(f)"), s("compiled"));
    // NA matches the name "NA"; EXPR's tag is ignored
    r.val("k <- function(x) { for (i in 1) NULL; switch(x, \"NA\" = \"na\", \"x\") }");
    assert_eq!(r.val("k(NA_character_)"), s("na"));
    r.val("t <- function() { for (i in 1) NULL; switch(a = \"b\", EXPR = \"a\", b = \"B\") }");
    assert_eq!(r.val("t()"), s("B"));
    r.val("h <- function(n) { for (i in 1) NULL; switch(n, \"one\", \"two\", \"three\") }");
    assert_eq!(r.val("h(2)"), s("two"));
    assert_eq!(r.val("h(2.9)"), s("two"));
    assert_eq!(r.val("h(7)"), Val::Null);
    assert_eq!(r.err("h(c(1, 2))"), "[switch] EXPR must be a length 1 vector");
    assert_eq!(r.err("h(\"a\")"), "[switch] numeric EXPR required for 'switch' without named alternatives");
}

#[test]
fn compiled_subsetting_dispatches_before_its_indices() {
    let mut r = Session::jit();
    r.val("x <- c(10, 20, 30)");
    r.val("f <- function(v, i) { for (k in 1) NULL; v[i] }");
    assert_eq!(r.val("f(x, 2)"), real(20.0));
    assert_eq!(r.val("jitstate(f)"), s("compiled"));
    r.val("g <- function(v, i) { for (k in 1) NULL; v[[i]] }");
    assert_eq!(r.val("g(x, 3)"), real(30.0));
    assert_eq!(r.err("g(x, 4)"), "[[[] subscript out of bounds");
    // an index bound to a missing argument is an empty index
    r.val("m <- function(i) { for (k in 1) NULL; x[i] }");
    assert_eq!(r.val("m()"), Val::Real(vec![10.0, 20.0, 30.0]));
    r.val("m2 <- function(j) m(j)");
    assert_eq!(r.val("m2()"), Val::Real(vec![10.0, 20.0, 30.0]));
    // `$` on a list, and on an object whose method sees the call's promises
    r.val("l <- list(1, 2)");
    r.val("names(l) <- c(\"p\", \"q\")");
    r.val("d <- function(v) { for (k in 1) NULL; v$q }");
    assert_eq!(r.val("d(l)"), real(2.0));
    r.val("`[.foo` <- function(x, i) list(record(\"method\"), i)");
    r.val("o <- 1");
    r.val("class(o) <- \"foo\"");
    r.val("h <- function(o, j) { for (k in 1) NULL; o[j + 1] }");
    assert_eq!(r.val("h(o, 1)"), Val::List(vec![Val::Null, real(2.0)]));
    assert_eq!(log_take(), vec!["method"]);
}

#[test]
fn compiled_complex_assignment_binds_no_tmp() {
    let mut r = Session::jit();
    r.val("f <- function() { x <- c(1, 2, 3); for (i in 1:2) x[i] <- i * 10; x }");
    assert_eq!(r.val("f()"), Val::Real(vec![10.0, 20.0, 3.0]));
    assert_eq!(r.val("jitstate(f)"), s("compiled"));
    r.val("g <- function() { l <- list(1, 2); for (i in 1) { names(l) <- c(\"a\", \"b\"); l$b <- 5; l[[\"a\"]] <- 4 }; l }");
    assert_eq!(r.val("g()"), Val::List(vec![real(4.0), real(5.0)]));
    r.val("y <- c(1, 2)");
    r.val("h <- function() { for (i in 1) y[2] <<- 7; y }");
    assert_eq!(r.val("h()"), Val::Real(vec![1.0, 7.0]));
    assert_eq!(r.val("y"), Val::Real(vec![1.0, 7.0]));
}

#[cfg(feature = "jit")]
fn materialize_env() -> bool {
    std::env::var_os("ROBIGO_MATERIALIZE").is_some_and(|v| !v.is_empty() && v != "0")
}

#[cfg(feature = "jit")]
fn native_jit_cfg() -> robigo_rt::native_jit::Config {
    robigo_rt::native_jit::Config::from_env()
}

#[test]
fn eval_tier_as_eval_preserves_ast_na_nan_order() {
    // 1. Native-loop path under Profile::AsEval: both eval_tier (256) and
    // native_jit::loops take over.
    {
        let mut r = Session::jit();
        let src = r#"
            e <- new.env()
            .Internal(eval(quote({
                a <- NaN
                b <- NA_integer_
                r1 <- 0
                r2 <- 0
                r3 <- 0
                r4 <- 0
                for (i in 1:600) {
                    r1 <- a + b
                    r2 <- b + a
                    r3 <- a * b
                    r4 <- b * a
                }
                c(is.na(r1) && !is.nan(r1), is.nan(r2), is.na(r3) && !is.nan(r3), is.nan(r4))
            }), e, NULL))
        "#;
        assert_eq!(r.val(src), Val::Lgl(vec![1, 1, 1, 1]), "native_jit AS_EVAL loop");
        #[cfg(feature = "jit")]
        if !materialize_env() && native_jit_cfg().loops {
            assert!(
                robigo_rt::native_jit::stats(r.cx()).loops_compiled > 0,
                "expected native_jit::loops to compile the Profile::AsEval loop"
            );
        }
    }

    // 2. Direct VM `Profile::AsEval` (`ops::arith2(..., false)`) path under
    // eval_tier without native_jit::loops compiling the loop (`c(...)` is
    // allowed by eval_tier but rejected by native_jit::loops).
    {
        let mut r = Session::jit();
        let src = r#"
            e <- new.env()
            .Internal(eval(quote({
                a <- NaN
                b <- NA_integer_
                r1 <- 0
                r2 <- 0
                r3 <- 0
                r4 <- 0
                d <- 0
                for (i in 1:600) {
                    r1 <- a + b
                    r2 <- b + a
                    r3 <- a * b
                    r4 <- b * a
                    if (i == 600L) d <- c(1, 2)
                }
                c(is.na(r1) && !is.nan(r1), is.nan(r2), is.na(r3) && !is.nan(r3), is.nan(r4))
            }), e, NULL))
        "#;
        assert_eq!(r.val(src), Val::Lgl(vec![1, 1, 1, 1]), "VM-only AS_EVAL loop");
        assert_eq!(
            robigo_rt::native_jit::stats(r.cx()).loops_compiled,
            0,
            "VM-only AS_EVAL test must stay in VM Profile::AsEval, not native_jit::loops"
        );
    }
}

#[test]
fn bcassign_elt_idx_and_eval_tier_guard_ddval() {
    let mut r = Session::jit();
    // Binding a variable literally named `..1` in the enclosing env must NOT
    // fool `bcassign::elt_idx_expr`'s `length(..1) + 1L` fast path.
    r.val("`..1` <- 1:10");
    r.val(
        "f <- function(...) {
            x <- c(0, 0, 0, 0)
            for (k in 1:2) x[length(..1) + 1L] <- 42
            x
        }",
    );
    assert_eq!(r.val("f(1:2)"), Val::Real(vec![0.0, 0.0, 42.0, 0.0]));
    assert_eq!(r.val("jitstate(f)"), s("compiled"));

    // `eval_tier` must reject `..1` as a `for` loop variable or assignment target
    // (evaluated cleanly by `Eval` without takeover).
    assert_eq!(
        r.val(
            "
            e <- new.env()
            .Internal(eval(quote({
                s <- 0
                for (..1 in 1:600) s <- s + 1
                s
            }), e, NULL))
            "
        ),
        real(600.0)
    );
    assert_eq!(
        r.val(
            "
            e <- new.env()
            .Internal(eval(quote({
                s <- 0
                for (i in 1:600) { ..1 <- i; s <- s + i }
                s
            }), e, NULL))
            "
        ),
        real(180300.0)
    );
}

#[test]
fn multistep_complex_assign_works_in_eval_and_bc() {
    for p in [robigo_rt::Profile::Eval, robigo_rt::Profile::Bc] {
        let mut r = Session::new(p);
        assert_eq!(
            r.val(
                "
                z <- list(c(1, 2, 3))
                z[[1L]][[2L]] <- 99
                z[[1L]]
                "
            ),
            Val::Real(vec![1.0, 99.0, 3.0]),
            "profile={p:?}"
        );
    }
}

#[test]
fn eval_tier_respects_locked_env_and_tmp_binding_on_complex_subassign() {
    let mut r = Session::jit();
    // 1. Locked environment (`lockEnvironment(e, bindings = FALSE)`) with an
    // existing unlocked binding `x`: place `x[1L] <- i` behind `if (i > 300L)`
    // so the loop reaches eval_tier's back-edge check at 256 (where takeover
    // would happen without the `holds()` guard), and then AST `applydefine`
    // tries to bind `*tmp*` at i = 301 and errors.
    let err = r.err(
        "
        e <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L; s <- 0 }), e, NULL))
        .Internal(lockEnvironment(e, FALSE))
        .Internal(eval(quote({ for (i in 1:600) { s <- s + i; if (i > 300L) x[1L] <- i } }), e, NULL))
        ",
    );
    assert!(err.contains("locked environment"), "expected locked environment error, got: {err}");

    // 2. Existing locked `*tmp*` binding in `e2`: `applydefine` must error at i = 301.
    let err_tmp = r.err(
        "
        e2 <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L; s <- 0; `*tmp*` <- 123 }), e2, NULL))
        .Internal(lockBinding(quote(`*tmp*`), e2))
        .Internal(eval(quote({ for (i in 1:600) { s <- s + i; if (i > 300L) x[1L] <- i } }), e2, NULL))
        ",
    );
    assert!(err_tmp.contains("`*tmp*`") && err_tmp.contains("locked"), "expected locked *tmp* error, got: {err_tmp}");

    // 3. Existing active `*tmp*` binding in `e3`: `applydefine` must error at i = 301.
    let err_active = r.err(
        "
        e3 <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L; s <- 0 }), e3, NULL))
        .Internal(makeActiveBinding(quote(`*tmp*`), function(v) 123, e3))
        .Internal(eval(quote({ for (i in 1:600) { s <- s + i; if (i > 300L) x[1L] <- i } }), e3, NULL))
        ",
    );
    assert!(
        err_active.contains("`*tmp*`") && err_active.contains("active binding"),
        "expected active *tmp* error, got: {err_active}"
    );
}

fn install_base_lapply(r: &mut Session) {
    // Bind `lapply` in `base_namespace()` (as in a full R session) so
    // `robigo_rtbuiltins::apply::do_lapply` recognizes it as base's `lapply`
    // and activates the native apply fast path (`try_apply` / `batch_lapply`).
    r.val(".__base_lapply__ <- function(X, FUN, ...) .Internal(lapply(X, FUN))");
    let cx = r.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let ns = s.root(cx, cx.base_namespace());
        let tmp_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".__base_lapply__")?.into()))).unwrap();
        let fun = s.capture(cx, |cx, o| cx.find_var_in_frame3(g, tmp_sym, true, o)).unwrap();
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"lapply")?.into()))).unwrap();
        cx.define_var(sym, fun, ns).unwrap();
    });
}

#[test]
fn native_closure_ldconst_numeric_preserves_shared_identity_in_lapply() {
    let mut r = Session::jit();
    install_base_lapply(&mut r);
    // Uncompiled (`Profile::Eval`) closure returning a numeric literal uses
    // `Op::LdConst`, which returns the shared constant-pool object on every
    // call (unlike `Profile::Bc`'s `Op::LdScalar`, which boxes freshly).
    r.val(
        "
        mk <- function() { if (FALSE) browser(); function(x) 7 }
        f <- mk()
        a <- lapply(1:2000, f)
        ",
    );
    assert_eq!(r.val("jitstate(f)"), s("nojit"));
    #[cfg(feature = "jit")]
    if !materialize_env() && native_jit_cfg().closures {
        assert!(
            robigo_rt::native_jit::stats(r.cx()).closures_compiled >= 1,
            "expected native_jit to compile the Eval LdConst closure"
        );
    }
    if !common::gc_move_on() {
        assert_eq!(r.val("tracemem(a[[1999L]]) == tracemem(a[[2000L]])"), Val::Lgl(vec![1]));
    }
}

#[test]
fn eval_tier_preserves_exact_eval_depth_under_tight_expressions_limit() {
    let mut r = Session::jit();
    // Keep recursion below `options(expressions = 25L)` so iterations 1..=300
    // run cleanly past eval_tier's back-edge check at 256, and place the deep
    // expression behind `if (i > 300L)`: pre-fix code would take over at 256
    // and miss the depth check, while fixed code declines takeover so Eval
    // triggers depth overflow at i = 301.
    r.val(".Internal(options(list(expressions = 25L)))");
    r.val("e <- new.env()");
    assert_eq!(
        r.val(
            "
            .Internal(eval(quote({
                s <- 0
                for (i in 1:300) {
                    s <- s + i
                    if (i > 300L) s <- s + ((((((((((((((((((i + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1)
                }
                s
            }), e, NULL))
            "
        ),
        real(45150.0),
        "first 300 iterations must stay under expressions limit so back-edge 256 is reached"
    );
    let err = r.err(
        "
        .Internal(eval(quote({
            s <- 0
            for (i in 1:600) {
                s <- s + i
                if (i > 300L) s <- s + ((((((((((((((((((i + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1) + 1)
            }
            s
        }), e, NULL))
        ",
    );
    assert!(
        err.contains("evaluation nested too deeply"),
        "expected depth overflow at i = 301 under tight expressions limit, got: {err}"
    );
}

#[test]
fn eval_tier_guards_rebound_const_names_t_and_pi() {
    let mut r = Session::jit();
    // Seed `T` and `pi` in `baseenv()` (which `Session::jit()` leaves empty
    // since it runs without base R's R scripts) and parent `e` by
    // `.BaseNamespaceEnv` (`base_namespace()`) so `cenv::is_base_var` actually
    // constant-folds `cenv::CONST_NAMES` into the cached `eval_tier` loop.
    {
        let cx = r.cx();
        cx.scope(|cx, s| {
            let base = s.root(cx, cx.base_env());
            let sym_t = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"T")?.into()))).unwrap();
            let val_t = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| robigo_rtcore::Lgl(1))?.finish().into())))
                .unwrap();
            cx.define_var(sym_t, val_t, base).unwrap();

            let sym_pi = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"pi")?.into()))).unwrap();
            let val_pi = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| std::f64::consts::PI)?.finish().into())))
                .unwrap();
            cx.define_var(sym_pi, val_pi, base).unwrap();
        });
    }
    r.val(
        "
        e <- .Internal(new.env(TRUE, .BaseNamespaceEnv, 29L))
        ex_t <- quote({ s <- 0; for (i in 1:600) { if (T) s <- s + 1 else s <- s + 2 }; s })
        ex_pi <- quote({ s <- 0; for (i in 1:600) s <- s + pi; s })
        ",
    );
    let c0 = robigo_rt::eval_tier_compile_count(r.cx());
    // Warm the eval_tier cache with base's `T` and `pi`.
    assert_eq!(r.val(".Internal(eval(ex_t, e, NULL))"), real(600.0));
    let pi_sum = match r.val(".Internal(eval(ex_pi, e, NULL))") {
        Val::Real(v) => v[0],
        other => panic!("expected real, got {other:?}"),
    };
    assert!((pi_sum - 600.0 * std::f64::consts::PI).abs() < 1e-9, "got {pi_sum}");
    #[cfg(feature = "jit")]
    if !materialize_env() && native_jit_cfg().loops {
        assert_eq!(
            robigo_rt::eval_tier_compile_count(r.cx()) - c0,
            2,
            "expected eval_tier takeover for both ex_t and ex_pi"
        );
        assert!(!robigo_rt::eval_tier_cached_reads_sym(r.cx(), b"T"), "expected T to be constant-folded");
        assert!(!robigo_rt::eval_tier_cached_reads_sym(r.cx(), b"pi"), "expected pi to be constant-folded");
    }

    // Now shadow/rebind `T` and `pi` in `e` and re-run the same expressions:
    // eval_tier's `holds()` must detect the rebinding and decline takeover
    // instead of returning stale constant-folded values!
    r.val(".Internal(eval(quote({ T <- FALSE; pi <- 3 }), e, NULL))");
    assert_eq!(r.val(".Internal(eval(ex_t, e, NULL))"), real(1200.0), "rebound T must not use folded TRUE");
    assert_eq!(r.val(".Internal(eval(ex_pi, e, NULL))"), real(1800.0), "rebound pi must not use folded base pi");
}

#[test]
fn eval_tier_base_rebind_const_names_invalidates_cached_fold() {
    let mut r = Session::jit();
    // Seed canonical `T`, `F`, and `pi` in `baseenv()`.
    {
        let cx = r.cx();
        cx.scope(|cx, s| {
            let base = s.root(cx, cx.base_env());
            let sym_t = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"T")?.into()))).unwrap();
            let val_t = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| robigo_rtcore::Lgl(1))?.finish().into())))
                .unwrap();
            cx.define_var(sym_t, val_t, base).unwrap();

            let sym_f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"F")?.into()))).unwrap();
            let val_f = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| robigo_rtcore::Lgl(0))?.finish().into())))
                .unwrap();
            cx.define_var(sym_f, val_f, base).unwrap();

            let sym_pi = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"pi")?.into()))).unwrap();
            let val_pi = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| std::f64::consts::PI)?.finish().into())))
                .unwrap();
            cx.define_var(sym_pi, val_pi, base).unwrap();
        });
    }
    // Parent `e` by `.BaseNamespaceEnv` (`base_namespace()`), NOT `globalenv()`,
    // because `cenv.rs` skips unguarded constant folding on the global search path.
    r.val(
        "
        e <- .Internal(new.env(TRUE, .BaseNamespaceEnv, 29L))
        ex_t <- quote({ s <- 0; for (i in 1:600) { if (T) s <- s + 1 else s <- s + 2 }; s })
        ex_f <- quote({ s <- 0; for (i in 1:600) { if (F) s <- s + 1 else s <- s + 2 }; s })
        ex_pi <- quote({ s <- 0; for (i in 1:600) s <- s + pi; s })
        ex_t_val <- quote({ x <- FALSE; for (i in 1:600) x <- T; x })
        ",
    );
    let c0 = robigo_rt::eval_tier_compile_count(r.cx());
    // Warm the eval_tier cache with base's canonical `T`, `F`, and `pi`.
    assert_eq!(r.val(".Internal(eval(ex_t, e, NULL))"), real(600.0));
    assert_eq!(r.val(".Internal(eval(ex_f, e, NULL))"), real(1200.0));
    let pi_sum = match r.val(".Internal(eval(ex_pi, e, NULL))") {
        Val::Real(v) => v[0],
        other => panic!("expected real, got {other:?}"),
    };
    assert!((pi_sum - 600.0 * std::f64::consts::PI).abs() < 1e-9, "got {pi_sum}");
    assert_eq!(r.val(".Internal(eval(ex_t_val, e, NULL))"), Val::Lgl(vec![1]));
    #[cfg(feature = "jit")]
    if !materialize_env() && native_jit_cfg().loops {
        assert_eq!(
            robigo_rt::eval_tier_compile_count(r.cx()) - c0,
            4,
            "expected eval_tier takeover for ex_t, ex_f, ex_pi, and ex_t_val"
        );
        assert!(!robigo_rt::eval_tier_cached_reads_sym(r.cx(), b"T"), "expected T to be constant-folded");
        assert!(!robigo_rt::eval_tier_cached_reads_sym(r.cx(), b"F"), "expected F to be constant-folded");
        assert!(!robigo_rt::eval_tier_cached_reads_sym(r.cx(), b"pi"), "expected pi to be constant-folded");
    }

    // 1. Rebind `T`, `F`, and `pi` directly inside `baseenv()` to different
    //    scalars: `holds()` must verify canonical base values, not just `v == base_v`!
    {
        let cx = r.cx();
        cx.scope(|cx, s| {
            let base = s.root(cx, cx.base_env());
            let sym_t = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"T")?.into()))).unwrap();
            let val_t = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| robigo_rtcore::Lgl(0))?.finish().into())))
                .unwrap();
            cx.define_var(sym_t, val_t, base).unwrap();

            let sym_f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"F")?.into()))).unwrap();
            let val_f = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| robigo_rtcore::Lgl(1))?.finish().into())))
                .unwrap();
            cx.define_var(sym_f, val_f, base).unwrap();

            let sym_pi = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"pi")?.into()))).unwrap();
            let val_pi =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(1, |_| 3.0f64)?.finish().into()))).unwrap();
            cx.define_var(sym_pi, val_pi, base).unwrap();
        });
    }
    assert_eq!(r.val(".Internal(eval(ex_t, e, NULL))"), real(1200.0), "base-rebound T must not use folded TRUE");
    assert_eq!(r.val(".Internal(eval(ex_f, e, NULL))"), real(600.0), "base-rebound F must not use folded FALSE");
    assert_eq!(r.val(".Internal(eval(ex_pi, e, NULL))"), real(1800.0), "base-rebound pi must not use folded base pi");

    // 2. Rebind base `T` to a character vector (`"hello"`), a raw `CHARSXP`
    //    (whose attrib slot holds a string hash, NOT a `Sexp`), `NULL`, and a
    //    closure (`function() 1`): `is_canonical_const` must check `v.typ()`
    //    before touching `attrib_raw()` or `std_len()` (no UB/crash).
    r.val(".Internal(assign('T', 'hello', baseenv(), FALSE))");
    assert_eq!(
        r.val(".Internal(eval(ex_t_val, e, NULL))"),
        s("hello"),
        "base-rebound string T must not use folded TRUE"
    );

    {
        let cx = r.cx();
        cx.scope(|cx, s| {
            let base = s.root(cx, cx.base_env());
            let sym_t = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"T")?.into()))).unwrap();
            let val_char = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.mk_char(b"hello", robigo_rtcore::Encoding::Native)?.as_ref()))
                })
                .unwrap();
            cx.define_var(sym_t, val_char, base).unwrap();
        });
    }
    assert_eq!(
        r.val("ch_t <- .Internal(eval(ex_t_val, e, NULL)); .Internal(typeof(ch_t))"),
        s("char"),
        "base-rebound CHARSXP T must not dereference attrib hash or use folded TRUE"
    );

    r.val(".Internal(assign('T', NULL, baseenv(), FALSE))");
    assert_eq!(r.val(".Internal(eval(ex_t_val, e, NULL))"), Val::Null, "base-rebound NULL T must not use folded TRUE");

    r.val(".Internal(assign('T', function() 1, baseenv(), FALSE))");
    assert_eq!(
        r.val("fn_t <- .Internal(eval(ex_t_val, e, NULL)); fn_t()"),
        real(1.0),
        "base-rebound closure T must not use folded TRUE"
    );

    // 3. Rebind base `T` to an S4 logical without a class attribute:
    //    `is_canonical_const` must reject `is_s4()` so `isS4(x)` observes `TRUE`.
    r.val(".Internal(assign('T', .Internal(setS4Object(TRUE, TRUE, 0L)), baseenv(), FALSE))");
    assert_eq!(
        r.val("s4_t <- .Internal(eval(ex_t_val, e, NULL)); isS4(s4_t)"),
        Val::Lgl(vec![1]),
        "base-rebound S4 logical T must preserve S4 bit and not use folded TRUE"
    );
}

#[test]
fn native_ast_apply_closure_preserves_ast_na_nan_order() {
    let mut r = Session::jit();
    install_base_lapply(&mut r);
    // Uncompiled (`Profile::Eval` / `nojit`) apply-closures compiled by
    // `compile_ast_apply_closure` via `emit_self_arg` must preserve GNU R AST
    // NaN/NA ordering (`NaN + NA_integer_ -> NA`, `NA_integer_ + NaN -> NaN`,
    // and likewise for `*`).
    r.val(
        "
        mk1 <- function() { if (FALSE) browser(); function(x) x + NA_integer_ }
        mk2 <- function() { if (FALSE) browser(); function(x) NA_integer_ + x }
        mk3 <- function() { if (FALSE) browser(); function(x) x * NA_integer_ }
        mk4 <- function() { if (FALSE) browser(); function(x) NA_integer_ * x }
        f1 <- mk1(); f2 <- mk2(); f3 <- mk3(); f4 <- mk4()
        xs <- rep(NaN, 2000L)
        a1 <- lapply(xs, f1)
        a2 <- lapply(xs, f2)
        a3 <- lapply(xs, f3)
        a4 <- lapply(xs, f4)
        ",
    );
    assert_eq!(r.val("jitstate(f1)"), s("nojit"));
    assert_eq!(r.val("jitstate(f2)"), s("nojit"));
    #[cfg(feature = "jit")]
    if !materialize_env() && native_jit_cfg().closures {
        assert!(
            robigo_rt::native_jit::stats(r.cx()).closures_compiled >= 4,
            "expected native_jit to compile all 4 AST apply closures"
        );
    }
    assert_eq!(
        r.val(
            "c(
                is.na(a1[[2000L]]) && !is.nan(a1[[2000L]]),
                is.nan(a2[[2000L]]),
                is.na(a3[[2000L]]) && !is.nan(a3[[2000L]]),
                is.nan(a4[[2000L]])
            )"
        ),
        Val::Lgl(vec![1, 1, 1, 1])
    );
}

#[test]
fn eval_tier_subassign_error_call_matches_eval() {
    let mut r_eval = Session::new(robigo_rt::Profile::Eval);
    let mut r_jit = Session::jit();
    let src = "
        e <- new.env()
        .Internal(eval(quote({
            x <- c(1, 2)
            s <- 0
            for (i in 1:600) {
                s <- s + i
                if (i > 300L) x[[1L]] <- 1:2
            }
        }), e, NULL))
    ";
    let e_eval = r_eval.err(src);
    let e_jit = r_jit.err(src);
    assert!(e_eval.starts_with("[<-]"), "expected full assignment call in Eval, got: {e_eval}");
    assert_eq!(e_jit, e_eval, "taken-over Eval loop subassign error call must match Eval");
}
