#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rt::Profile;

#[test]
fn a_dead_register_does_not_delay_a_finalizer() {
    for p in [Profile::Eval, Profile::Bc] {
        let mut r = Session::new(p);
        r.val(
            "f <- function() {
               reg.finalizer(new.env(), function(e) record(\"finalized\"))
               gc()
               record(\"after gc\")
             }
             f()",
        );
        assert_eq!(log_take(), vec!["finalized", "after gc"], "profile {p:?}");
    }
}

#[test]
fn statement_values_and_operands_are_cleared_at_last_use() {
    for p in [Profile::Eval, Profile::Bc] {
        let mut r = Session::new(p);
        r.val(
            "mk <- function() { e <- new.env(); reg.finalizer(e, function(e) record(\"fin\")); e }
             f <- function() {
               keep(mk())
               gc()
               record(\"after\")
             }
             f()",
        );
        assert_eq!(log_take(), vec!["fin", "after"], "profile {p:?}");
    }
}

#[test]
fn a_loop_bodys_dead_value_is_cleared() {
    for p in [Profile::Eval, Profile::Bc] {
        let mut r = Session::new(p);
        r.val(
            "mk <- function() { e <- new.env(); reg.finalizer(e, function(e) record(\"fin\")); e }
             f <- function() {
               for (i in 1:1) keep(mk())
               gc()
               record(\"after\")
             }
             f()",
        );
        assert_eq!(log_take(), vec!["fin", "after"], "profile {p:?}");
    }
}

#[test]
fn a_live_binding_keeps_its_object() {
    let mut r = Session::new(Profile::Eval);
    r.val(
        "f <- function() {
           e <- new.env()
           reg.finalizer(e, function(e) record(\"fin\"))
           gc()
           record(\"between\")
           e <- NULL
           gc()
           record(\"end\")
         }
         f()",
    );
    assert_eq!(log_take(), vec!["between", "fin", "end"]);
}

#[test]
fn the_eval_count_poll_runs_pending_finalizers() {
    let mut r = Session::new(Profile::Eval);
    r.val(
        "mk <- function() { reg.finalizer(new.env(), function(e) record(\"fin\")); NULL }
         mk()",
    );
    r.cx().collect();
    assert!(r.cx().finalizers_pending());
    r.val("n <- 0; while (n < 400) n <- n + 1; record(\"done\")");
    assert_eq!(log_take(), vec!["fin", "done"]);
}

#[test]
fn break_and_next_clear_the_temporaries_they_abandon() {
    for p in [Profile::Eval, Profile::Bc] {
        let mut r = Session::new(p);
        r.val("mk <- function() { e <- new.env(); reg.finalizer(e, function(e) record(\"fin\")); e }; brk <- function(x) x");
        r.val("f <- function() { repeat { keep(mk()) + { break } }; gc(); record(\"after\") }; f()");
        assert_eq!(log_take(), vec!["fin", "after"], "lexical break, profile {p:?}");
        r.val("f <- function() { repeat { keep(mk()) + brk(break) }; gc(); record(\"after\") }; f()");
        assert_eq!(log_take(), vec!["fin", "after"], "break through a promise, profile {p:?}");
        r.val("f <- function() { i <- 0; while (i < 1) { i <- i + 1; keep(mk()) + { next } }; gc(); record(\"after\") }; f()");
        assert_eq!(log_take(), vec!["fin", "after"], "lexical next, profile {p:?}");
    }
}

#[test]
fn next_polls_like_a_back_edge() {
    let mut r = Session::new(Profile::Bc);
    r.val("mk <- function() { reg.finalizer(new.env(), function(e) record(\"fin\")); NULL }; mk()");
    r.cx().collect();
    assert!(r.cx().finalizers_pending());
    r.val("n <- 0; repeat { n <- n + 1; if (n > 3000) break; next }; record(\"done\")");
    assert_eq!(log_take(), vec!["fin", "done"]);
}

#[test]
fn memory_limit_does_not_run_finalizers_during_allocation() {
    for p in [Profile::Eval, Profile::Bc] {
        let mut r = Session::new(p);
        assert!(r.cx().set_max_vsize(Some(64 * 1024 * 1024)));
        r.val(
            "hold <- .Internal(vector(\"double\", 3350000))
             mk <- function() {
               e <- new.env(parent = emptyenv())
               e$x <- .Internal(vector(\"double\", 5e6))
               reg.finalizer(e, function(x) record(\"fin\"))
               NULL
             }
             mk()",
        );
        let msg = r.err(".Internal(vector(\"double\", 100000))");
        assert!(msg.contains("vector memory limit"), "profile {p:?}: got {msg:?}");
        assert_eq!(log_take(), Vec::<String>::new(), "profile {p:?}: finalizer ran during allocation");
        assert!(r.cx().finalizers_pending(), "profile {p:?}: finalizer should remain pending");
        r.val("gc(); record(\"after\")");
        assert_eq!(log_take(), vec!["fin", "after"], "profile {p:?}");
    }
}
