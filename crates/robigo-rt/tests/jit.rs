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

#[test]
fn eval_tier_as_eval_preserves_ast_na_nan_order() {
    for native_on in [false, true] {
        let mut r = Session::jit();
        if !native_on {
            robigo_rt::native_jit::set_config(r.cx(), robigo_rt::native_jit::Config::disabled());
        }
        // In GNU R AST semantics, `NaN + NA_integer_` and `NaN * NA_integer_`
        // return NA (not NaN), while `NA_integer_ + NaN` and `NA_integer_ * NaN`
        // return NaN. Runs >= 600 iterations so both eval_tier (256) and
        // native_jit::loops take over under AS_EVAL.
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
        assert_eq!(r.val(src), Val::Lgl(vec![1, 1, 1, 1]), "native_on={native_on}");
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
    // existing unlocked binding `x`: AST `applydefine` tries to bind `*tmp*`
    // and must error, NOT succeed via eval_tier bytecode takeover.
    let err = r.err(
        "
        e <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L }), e, NULL))
        .Internal(lockEnvironment(e, FALSE))
        .Internal(eval(quote({ for (i in 1:600) x[1L] <- i }), e, NULL))
        ",
    );
    assert!(err.contains("locked environment"), "expected locked environment error, got: {err}");

    // 2. Existing locked `*tmp*` binding in `e`: `applydefine` must error.
    let err_tmp = r.err(
        "
        e2 <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L; `*tmp*` <- 123 }), e2, NULL))
        .Internal(lockBinding(quote(`*tmp*`), e2))
        .Internal(eval(quote({ for (i in 1:600) x[1L] <- i }), e2, NULL))
        ",
    );
    assert!(err_tmp.contains("`*tmp*`") && err_tmp.contains("locked"), "expected locked *tmp* error, got: {err_tmp}");

    // 3. Existing active `*tmp*` binding in `e3`: `applydefine` must error.
    let err_active = r.err(
        "
        e3 <- new.env()
        .Internal(eval(quote({ x <- c(0, 0); i <- 1L }), e3, NULL))
        .Internal(makeActiveBinding(quote(`*tmp*`), function(v) 123, e3))
        .Internal(eval(quote({ for (i in 1:600) x[1L] <- i }), e3, NULL))
        ",
    );
    assert!(
        err_active.contains("`*tmp*`") && err_active.contains("active binding"),
        "expected active *tmp* error, got: {err_active}"
    );
}

#[test]
fn native_closure_ldconst_numeric_preserves_shared_identity_in_lapply() {
    let mut r = Session::jit();
    // Uncompiled (`Profile::Eval`) closure returning a numeric literal uses
    // `Op::LdConst`, which returns the shared constant-pool object on every
    // call (unlike `Profile::Bc`'s `Op::LdScalar`, which boxes freshly).
    r.val(
        "
        lapply <- function(X, FUN, ...) .Internal(lapply(X, FUN))
        mk <- function() { if (FALSE) browser(); function(x) 7 }
        f <- mk()
        a <- lapply(1:2000, f)
        ",
    );
    assert_eq!(r.val("jitstate(f)"), s("nojit"));
    assert_eq!(r.val("tracemem(a[[1999L]]) == tracemem(a[[2000L]])"), Val::Lgl(vec![1]));
}

#[test]
fn eval_tier_preserves_exact_eval_depth_under_tight_expressions_limit() {
    let mut r = Session::jit();
    // Deeply nested Eval loop under a tight `options(expressions = ...)` limit
    // must still honor GNU R's expression depth check without stale depth drift.
    let err = r.err(
        "
        .Internal(options(list(expressions = 25L)))
        e <- new.env()
        rec <- function(k) {
            if (FALSE) browser()
            if (k > 0L) rec(k - 1L)
            else .Internal(eval(quote({
                s <- 0
                for (i in 1:600) s <- s + ((((((i + 1) + 1) + 1) + 1) + 1) + 1)
                s
            }), e, NULL))
        }
        rec(10L)
        ",
    );
    assert!(
        err.contains("evaluation nested too deeply"),
        "expected depth overflow under tight expressions limit, got: {err}"
    );
}
