//! Pure-closure inlining (docs/g3.md §9.2, §12): calls from compiled code
//! that run inline keep everything the real calls make that R can see. The
//! sessions take GNU R's JIT decisions (no forced profile, which turns the
//! inliner off), so the closures are compiled after their first calls, and
//! each program runs again with `ROBIGO_NO_INLINE`'s switch off: values,
//! errors, `R_Visible`, `eval`'s and `bcEval`'s counts, and the depth limit
//! must not differ.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rtcore::{Cx, Ref};

#[derive(Debug, PartialEq)]
struct Seen {
    result: Result<(Val, bool), String>,
    evalcount: i32,
    bc_evalcount: i32,
}

fn seen(r: &mut Session, src: &str) -> Seen {
    let cx = r.cx();
    cx.evalcount().set(0);
    cx.bc_evalcount().set(0);
    let result = r.run(src);
    let cx = r.cx();
    Seen { result, evalcount: cx.evalcount().get(), bc_evalcount: cx.bc_evalcount().get() }
}

/// A session with the Tier 1 native JIT disabled from the start so
/// `inline_runs` measures `crate::inline` alone, including warm-up runs (a
/// natively compiled closure's `hdr.inline` mark is permanent and would
/// silence the VM inliner for it even after `set_config(Config::disabled())`).
fn jit_isolated() -> Session {
    let mut s = Session::jit();
    robigo_rt::native_jit::set_config(s.cx(), robigo_rt::native_jit::Config::disabled());
    s
}

/// `src` run with inlining on and then off: what each leaves, and the calls
/// run inline. Two runs first settle the JIT's decisions (a closure is
/// compiled at its second call), which would differ between the two
/// otherwise.
fn both(r: &mut Session, src: &str) -> (Seen, Seen, u64) {
    let _ = (r.run(src), r.run(src));
    let before = robigo_rt::inline_runs(r.cx());
    let on = seen(r, src);
    let runs = robigo_rt::inline_runs(r.cx()) - before;
    robigo_rt::set_inline(r.cx(), false);
    let off = seen(r, src);
    robigo_rt::set_inline(r.cx(), true);
    (on, off, runs)
}

fn closure(cx: &mut Cx, name: &str) -> robigo_heap::Sexp {
    cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, name.as_bytes()).unwrap();
        let g = s.root(cx, cx.global_env());
        let out = s.out(cx);
        let f = out.root();
        cx.find_var(sym, g, out).unwrap();
        let x = f.bind(cx).sexp();
        // SAFETY: a live closure, bound in the global environment.
        assert_eq!(unsafe { x.typ() }, robigo_heap::types::CLOSXP);
        x
    })
}

const PROGRAMS: &str = r#"
fib <- function(n) if (n < 2) n else fib(n - 1) + fib(n - 2)
tag <- function(x, label) if (label == "bc") x * 2 else x
sb <- function(x, scale = 1, label = "a") if (label == "zz") x else x * scale
pick <- function(x, y, z) if (x) y else z
lg <- function(a, b) c(a && b, a || b)
k <- function() 42
loop <- function(n) { s <- 0; for (i in 1:n) s <- s + tag(i * 0.25, "bc") + sb(i) + pick(i > 2, 1, 2); s }
weigh <- function(x, y) { z <- x * y; z + 1 }
w <- 100
ul <- function(x) { if (x > 5) w <- 1; w + x }
sw <- function(x) { x <- x * 2; if (x > 4) x else "small" }
locs <- function(n) { s <- 0; for (i in 1:n) s <- s + weigh(y = 2, x = i) + ul(i); s }
"#;

#[test]
fn inlined_calls_leave_what_real_calls_leave() {
    let mut r = jit_isolated();
    r.val(PROGRAMS);
    // the first calls compile the closures
    for _ in 0..3 {
        r.val("loop(10); fib(8); locs(3)");
    }
    let mut runs = 0;
    for src in [
        "fib(12)",
        "loop(30)",
        "c(k(), pick(1L, 3, 4), pick(0, 3, 4))",
        "lg(TRUE, NA)",
        "for (i in 1:5) z <- fib(i); z",
        "tag(1, NA_character_)",
        "tag(\"a\", \"bc\")",
        "sb(2, label = \"zz\")",
        "locs(12)",
        "c(sw(1), sw(5))",
        "weigh(\"a\", 2)",
    ] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        runs += n;
    }
    assert!(runs > 50, "inline runs: {runs}");
}

#[test]
fn debugged_closures_are_not_inlined() {
    let mut r = jit_isolated();
    r.val("f <- function(x) x + 1; g <- function() { s <- 0; for (i in 1:20) s <- s + f(i); s }");
    for _ in 0..3 {
        r.val("g()");
    }
    let n0 = robigo_rt::inline_runs(r.cx());
    assert_eq!(r.val("g()"), Val::Real(vec![230.0]));
    assert!(robigo_rt::inline_runs(r.cx()) > n0, "the warm loop runs f inline");
    // GNU R's debug, trace and step bits (and NOJIT): bits 0-3 of `extra`
    for bit in 0..4u16 {
        let f = closure(r.cx(), "f");
        // SAFETY: the closure is live; only robigo's own bits change.
        unsafe { f.set_extra(f.extra() | 1 << bit) };
        let n = robigo_rt::inline_runs(r.cx());
        assert_eq!(r.val("g()"), Val::Real(vec![230.0]));
        assert_eq!(robigo_rt::inline_runs(r.cx()), n, "f inlined with bit {bit}");
        let f = closure(r.cx(), "f");
        // SAFETY: as above.
        unsafe { f.set_extra(f.extra() & !(1 << bit)) };
    }
}

#[test]
fn and2nd_or2nd_keep_the_first_operand_inline_as_the_vm_does() {
    // byte code from `mkCode` (#976, #1003's seed 7 case): OR2ND and AND2ND
    // with no OR1ST or AND1ST before them, and below them an integer, 5L,
    // that ADD computed: an unboxed integer, as the second operand (LT or
    // GT's) is an unboxed logical, which an inline run takes. bcEval
    // (eval.c's AND2ND/OR2ND) writes the second operand over the first only
    // where it decides (`||`: not FALSE; `&&`: FALSE or NA): `or2` (3 < 0)
    // and `and2` (3 > 0) keep the 5L, `or2t` and `and2f` give TRUE and
    // FALSE. The inline run must leave what the VM leaves.
    // LDCONST 0, LDCONST 1, ADD 2, LDCONST 1, LDCONST 3, LT/GT 4,
    // OR2ND/AND2ND 5, RETURN
    let mut r = jit_isolated();
    r.val(
        r#"
mk <- function(op, rel) .Internal(bcClose(NULL, .Internal(mkCode(
  c(12L, 16L, 0L, 16L, 1L, 44L, 2L, 16L, 1L, 16L, 3L, rel, 4L, op, 5L, 1L),
  list(2L, 3L, quote(2L + 3L), 0L, quote(3L > 0L), quote(a || b)))), globalenv()))
or2 <- mk(91L, 53L)
and2 <- mk(89L, 56L)
or2t <- mk(91L, 56L)
and2f <- mk(89L, 53L)
h <- function(n) { s <- 0L; for (i in 1:n) s <- s + or2() + and2() + or2t() + and2f(); s }
"#,
    );
    for _ in 0..3 {
        r.val("h(2)");
    }
    let (on, off, runs) = both(&mut r, "h(4)");
    assert_eq!(on, off);
    // each iteration: 5 + 5 + TRUE + FALSE
    assert_eq!(on.result.map(|(v, _)| v), Ok(Val::Int(vec![44])));
    // (under gctorture a run gives up where a collection is due: fewer)
    assert!(runs >= if gctorture() { 1 } else { 16 }, "the four closures run inline: {runs}");
}

#[test]
fn the_depth_limit_falls_where_real_calls_put_it() {
    let mut r = jit_isolated();
    r.val("d <- function(n) if (n == 0) 0 else d(n - 1) + 1; h <- function(n) d(n)");
    for _ in 0..3 {
        r.val("h(5)");
    }
    let mut runs = 0;
    for limit in [40, 77] {
        r.cx().set_expressions(limit);
        let mut errs = 0;
        for n in 0..limit {
            let src = format!("h({n})");
            let (on, off, k) = both(&mut r, &src);
            assert_eq!(on, off, "{src} with expressions = {limit}");
            runs += k;
            errs += on.result.is_err() as u32;
        }
        assert!(errs > 0, "no depth error under expressions = {limit}");
    }
    r.cx().set_expressions(5000);
    assert!(runs > 0, "no inline run");
}

#[test]
fn code_reshaped_for_new_formals_is_judged_again() {
    let mut r = jit_isolated();
    r.val(
        "f <- function(x) x + 1; g <- function() { s <- 0; for (i in 1:20) s <- s + f(i); s }; \
         h <- function(a = 1, b = 2, c = 3, d = 4) NULL",
    );
    for _ in 0..3 {
        r.val("g()");
    }
    let n0 = robigo_rt::inline_runs(r.cx());
    assert_eq!(r.val("g()"), Val::Real(vec![230.0]));
    assert!(robigo_rt::inline_runs(r.cx()) > n0, "the warm loop runs f inline");
    let f = closure(r.cx(), "f");
    // (h's formals, as the new tail)
    let tl = closure(r.cx(), "h");
    r.cx().scope(|cx, s| {
        // SAFETY: f's and h's formals are live objects of this heap,
        // reachable from the global environment.
        let (cell, tail) =
            unsafe { (s.root(cx, Ref::from_sexp(f.car(), cx)), s.root(cx, Ref::from_sexp(tl.car(), cx))) };
        cx.set_cdr(cell, tail);
    });
    let (on, off, runs) = both(&mut r, "g()");
    assert_eq!(on, off);
    assert_eq!(on.result.map(|(v, _)| v), Ok(Val::Real(vec![230.0])));
    assert_eq!(runs, 0, "f ran inline with five formals");
}

/// A body that assigns a local runs inline; one that reassigns a formal
/// does not: the real call's promise for the formal, dropped from the
/// frame by the store, keeps references that an inline run would not make
/// (tests/rt/capi/inline-reshape.R shows them).
#[test]
fn bodies_that_reassign_a_formal_are_not_inlined() {
    let mut r = jit_isolated();
    r.val(PROGRAMS);
    for _ in 0..3 {
        r.val("weigh(1, 2); sw(1); sw(3)");
    }
    for (src, inline) in [("weigh(3, 4)", true), ("sw(1)", false), ("sw(3)", false)] {
        let (on, off, runs) = both(&mut r, &format!("for (i in 1:3) v <- {src}; v"));
        assert_eq!(on, off, "{src}");
        assert_eq!(runs > 0, inline, "{src}: {runs} inline runs");
    }
}

/// Closures GNU R's JIT never compiles (small, defined in a function: their
/// `Eval` code, GNU R's AST) that write their enclosure with `<<-` and
/// return `invisible(...)`. Their calls from compiled code run inline,
/// with each `<<-` buffered and committed at the end. A run that gives up
/// after a write, at an overflow warning or an error, drops it, and the
/// real call writes once.
const SUPER: &str = r#"
acct <- function() { bal <- 0; list(dep = function(x) { bal <<- bal + x; invisible(bal) }, get = function() bal) }
pair <- function() { n <- 0L; s <- 0; list(add = function(x) { n <<- n + 1L; s <<- s + x; invisible(s) }, get = function() c(n, s)) }
ov <- function() { bal <- 0L; list(dep = function(x) { bal <<- bal + 1L; invisible(x + 2147483647L) }, get = function() bal) }
bad <- function() { bal <- 0; list(dep = function(x) { bal <<- bal + 1; invisible(x + "a") }, get = function() bal) }
fresh <- function() function(x) { newglob <<- x; invisible(x) }
glob <- function() function(x) { tot <<- tot + x; invisible(tot) }
r1 <- function() { a <- acct(); for (i in 1:60) a$dep(i %% 7); a$get() }
r2 <- function() { a <- acct(); f <- function() a$dep(1); for (i in 1:5) v <- f(); c(v, a$get()) }
r3 <- function() { p <- pair(); for (i in 1:30) p$add(i); p$get() }
r4 <- function() { tot <<- 0; h <- glob(); for (i in 1:20) h(i); tot }
r5 <- function() { o <- ov(); for (i in 1:5) w <- tryCatch(o$dep(1L), warning = function(w) conditionMessage(w)); c(w, o$get()) }
r6 <- function() { b <- bad(); for (i in 1:5) e <- tryCatch(b$dep(1), error = function(e) conditionMessage(e)); c(e, b$get()) }
r7 <- function() { g <- fresh(); for (i in 1:5) g(i); newglob }
vis <- function() { a <- acct(); for (i in 1:3) a$dep(1); a$dep(1) }
"#;

/// Whether every allocation collects (rt-ci's gctorture step): a `<<-`
/// value's box is then refused in every inline run, which gives up.
fn gctorture() -> bool {
    std::env::var("ROBIGO_GCTORTURE").as_deref() == Ok("1")
}

#[test]
fn superassigning_eval_bodies_leave_what_real_calls_leave() {
    let mut r = jit_isolated();
    r.val(SUPER);
    let mut runs = 0;
    for (src, inline) in [
        ("r1()", true),
        ("r2()", true),
        ("r3()", true),
        ("r4()", true),
        ("vis()", true),
        ("r5()", false),
        ("r6()", false),
        // (the first `<<-` defines the global, in a real call; later ones
        // write it inline)
        ("r7()", true),
    ] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        if !gctorture() {
            assert_eq!(n > 0, inline, "{src}: {n} inline runs");
        }
        runs += n;
    }
    assert!(gctorture() || runs > 50, "inline runs: {runs}");
}

#[test]
fn locked_and_active_targets_are_left_to_the_real_call() {
    let mut r = jit_isolated();
    r.val(SUPER);
    r.val("a <- acct(); d <- a$dep; got <- NULL");
    r.val("aa <- (function() function(x) { ab <<- x; invisible(x) })()");
    r.val("l1 <- function() { for (i in 1:3) m <- tryCatch(a$dep(1), error = function(c) conditionMessage(c)); c(m, a$get()) }");
    r.val("l2 <- function() { got <<- NULL; for (i in 1:4) aa(i); got }");
    // the account's frame, `dep`'s environment: its `bal` locked
    let env = closure(r.cx(), "d");
    r.cx().scope(|cx, s| {
        // SAFETY: a live closure; its environment is a live frame.
        let e = s.root(cx, unsafe { Ref::from_sexp(env.tag(), cx) });
        let bal = cx.install_rooted(s, b"bal").unwrap();
        cx.lock_binding(bal, e).unwrap();
    });
    r.val("setter <- function(v) if (missing(v)) got else got <<- c(got, v)");
    r.cx().scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let sym = cx.install_rooted(s, b"setter").unwrap();
        let o = s.out(cx);
        let f = o.root();
        cx.find_var(sym, g, o).unwrap();
        let ab = cx.install_rooted(s, b"ab").unwrap();
        cx.make_active_binding(ab, f, g).unwrap();
    });
    for src in ["l1()", "l2()"] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        assert_eq!(n, 0, "{src}: {n} inline runs");
    }
}

#[test]
fn the_depth_limit_falls_where_real_calls_put_it_in_eval_bodies() {
    let mut r = jit_isolated();
    r.val(SUPER);
    r.val("a <- acct(); deep <- function(n) if (n == 0) a$dep(1) else deep(n - 1) + 0; h <- function(n) deep(n)");
    for _ in 0..3 {
        r.val("h(3)");
    }
    let mut runs = 0;
    for limit in [40, 77] {
        r.cx().set_expressions(limit);
        let mut errs = 0;
        for n in 0..limit {
            let src = format!("h({n})");
            let (on, off, k) = both(&mut r, &src);
            assert_eq!(on.result.is_err(), off.result.is_err(), "{src} with expressions = {limit}");
            if on.result.is_err() {
                assert_eq!(on, off, "{src} with expressions = {limit}");
            }
            runs += k;
            errs += on.result.is_err() as u32;
        }
        assert!(errs > 0, "no depth error under expressions = {limit}");
    }
    r.cx().set_expressions(5000);
    assert!(gctorture() || runs > 0, "no inline run");
}

#[test]
fn fused_steps_leave_what_their_instructions_leave() {
    let mut r = jit_isolated();
    r.val(
        "ci <- function(n) if (n < 2L) n else ci(n - 1L) + 1L; \
         ov <- function(n) if (n < 1L) n + 2147483647L else ov(n - 1L) + 0L; \
         fc <- function(n) if (n < 2) n else fc(n - 1) + fc(n - 2); \
         r1 <- function() c(ci(10L), fc(12), fc(0.5)); \
         r2 <- function() ci(1i); \
         r3 <- function() ci(NA_integer_); \
         r4 <- function() ov(3L); \
         r5 <- function() { s <- 0; for (i in 1:20) s <- s + fc(i %% 6); s }",
    );
    let mut runs = 0;
    for src in ["r1()", "r2()", "r3()", "r4()", "r5()"] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        runs += n;
    }
    assert!(runs > 20, "inline runs: {runs}");
}

#[test]
fn argument_shapes_leave_what_their_code_leaves() {
    let mut r = jit_isolated();
    r.val(
        "id <- function(x) x; add <- function(x) x + 1; \
         a1 <- function() { s <- 0; for (i in 1:20) s <- s + add(i) + add(2 * i) + add(i + i) + id(i - 1); s }; \
         a2 <- function() { s <- 0L; for (i in 1:5) s <- s + add(i + 2147483647L); is.na(s) }; \
         a3 <- function() { s <- 0; for (i in 1:5) s <- s + add(NA_real_ * i); is.na(s) }; \
         a4 <- function() { v <- \"a\"; add(v + 1) }; \
         a5 <- function() { s <- 0; for (i in 1:5) s <- s + add(i / 0) + add(-i %/% 2L); s }",
    );
    let mut runs = 0;
    for src in ["a1()", "a2()", "a3()", "a4()", "a5()"] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        runs += n;
    }
    assert!(runs > 50, "inline runs: {runs}");
}

#[test]
fn double_operands_leave_what_the_general_path_leaves() {
    let mut r = jit_isolated();
    r.val(
        "add <- function(x, y) x + y; sub <- function(x, y) x - y; mul <- function(x, y) x * y; \
         dvd <- function(x, y) x / y; pw <- function(x, y) x ^ y; md <- function(x, y) x %% y; \
         idv <- function(x, y) x %/% y; lt <- function(x, y) x < y; gt <- function(x, y) x > y; \
         ge <- function(x, y) x >= y; eq <- function(x, y) x == y; id <- function(x) x; \
         br <- function(n) if (n < 2) n else br(n - 1) + br(n - 2); \
         e <- function(x) if (is.na(x)) 10 + is.nan(x) else x; \
         ar <- function(a, b) { v <- NULL; for (k in 1:2) { p <- add(a, b); m <- sub(a, b); t <- mul(a, b); \
                                d <- dvd(a, b); w <- pw(a, b); o <- md(a, b); i <- idv(a, b); l <- lt(a, b); \
                                g <- gt(a, b); h <- ge(a, b); q <- eq(a, b); \
                                v <- list(e(p), e(m), e(t), e(d), e(w), e(o), e(i), e(l), e(g), e(h), e(q)) }; v }; \
         t1 <- function() list(ar(NA_real_, NaN), ar(NaN, NA_real_), ar(Inf, -Inf), ar(5L, 2), ar(TRUE, 2.5)); \
         t2 <- function() { v <- NULL; for (k in 1:2) { a <- br(10); b <- br(2.5); c <- br(-Inf); d <- br(1L); \
                            z <- sub(0, 0); y <- mul(-1, 0); v <- list(a, b, c, d, 1 / z, 1 / y) }; v }; \
         t3 <- function() { for (k in 1:2) v <- br(NaN); v }; \
         t4 <- function() { a <- NA_real_; b <- NaN; z <- -0; v <- NULL; \
                            for (k in 1:2) { p <- id(a + 1); q <- id(b + 1); m <- id(a - b); n <- id(b - a); \
                                             s <- id(z * 1); v <- list(e(p), e(q), e(m), e(n), 1 / s) }; v }",
    );
    // the inline runs each program must make: t1 the operators' callees
    // (11 per loop iteration, 5 operand pairs), t2 the fused steps and
    // arithmetic returns, t4 the argument shapes; t3 gives up (NaN in the
    // fused branch: `if`'s error is the real call's)
    for (src, least) in [("t1()", 80), ("t2()", 8), ("t3()", 0), ("t4()", 8)] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        assert!(n >= least, "{src}: inline runs {n}, fewer than {least}");
    }
}

#[test]
fn list_reads_leave_what_the_real_calls_leave() {
    let mut r = jit_isolated();
    r.val(
        "e1 <- function(x) x[[1]]; isn <- function(x) is.null(x); \
         check <- function(t) if (is.null(t[[1]])) 1 else 1 + check(t[[1]]) + check(t[[2]]); \
         l <- list(1, list(NULL, NULL)); tr <- list(list(list(NULL, NULL), list(NULL, NULL)), list(NULL, NULL)); \
         p1 <- function() { s <- 0; for (k in 1:5) s <- s + e1(l); s }; \
         p2 <- function() { s <- 0; for (k in 1:5) s <- s + isn(l); s }; \
         p3 <- function() { s <- 0; for (k in 1:5) s <- s + check(tr); s }",
    );
    // (each loop's calls: one run per iteration, `check`'s recursion
    // nested inside its run; under gctorture a due collection makes some
    // give up)
    for src in ["p1()", "p2()", "p3()"] {
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        assert!(n >= if gctorture() { 1 } else { 5 }, "{src}: inline runs {n}");
    }
}

const S3: &str = r#"
st <- function(x, cl) { class(x) <- cl; x }
stop <- function(m) .Internal(stop(FALSE, m))
area <- function(s, ...) UseMethod("area")
area.sq <- function(s, ...) s$side^2
area.rect <- function(s, scale = 1, ...) s$w * s$h * scale
area.numeric <- function(s, ...) s * 2
area.matrix <- function(s, ...) 1
area.default <- function(s, ...) 0
who <- function(x, y) UseMethod("who")
who.sq <- function(x, y) .Generic
who.rect <- function(x, y) y
who.foo <- function(x, y) { n <<- n + y; invisible(n) }
who.env <- function(x, y) x$v + y
who.dol <- function(x, y) x$v
both <- function(a, b) area(a) + area(b)
arg <- function(x) x + 1
none <- function(x) x$zz
part <- function(x) x$si
`$.dol` <- function(x, name) list(name, 1)
n <- 0
sq <- st(list(side = 3), "sq")
rc <- st(list(w = 2, h = 5), c("rect", "sq"))
foo <- st(1, "foo")
dol <- st(list(v = 1), "dol")
en <- .Internal(new.env(TRUE, globalenv(), 29L)); en$v <- 4; en$side <- 2; cen <- st(en, "env")
m <- 1:4; dim(m) <- c(2L, 2L)
"#;

#[test]
fn s3_calls_leave_what_the_real_calls_leave() {
    let mut r = jit_isolated();
    r.val(S3);
    // (inline: whether the calls are expected to run so; super_assign:
    // whether a callee uses `<<-`, whose box `gctorture()` refuses in every
    // inline run, leaving 0 inline runs)
    for (src, inline, super_assign) in [
        ("p <- function() { s <- 0; for (k in 1:5) s <- s + area(sq); s }; p()", true, false),
        (
            "p <- function() { s <- 0; for (k in 1:5) s <- s + area(rc) + area(rc, 3) + area(rc, scale = k); s }; p()",
            true,
            false,
        ),
        (
            "p <- function() { s <- 0; for (k in 1:5) s <- s + area(1.5) + area(k * 2) + area(m) + area(\"a\"); s }; p()",
            true,
            false,
        ),
        ("p <- function() { s <- 0; for (k in 1:5) s <- s + both(sq, rc); s }; p()", false, false),
        ("p <- function() { s <- 0; for (k in 1:5) s <- s + arg(sq$side) + arg(en$v); s }; p()", true, false),
        // `who.foo` uses `<<-`, so under `ROBIGO_GCTORTURE=1` every inline run falls back to the real call.
        ("p <- function() { n <<- 0; for (k in 1:5) who(foo, k); who(foo, 1) }; p()", true, true),
        ("p <- function() { s <- 0; for (k in 1:5) s <- s + who(cen, k); s }; p()", true, false),
        // (an argument no method reads is not forced; a forced one is, once)
        ("p <- function() { for (k in 1:5) area(sq, stop(\"no\")); area(sq) }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- who(rc, stop(\"yes\")); z }; p()", false, false),
        // what only the real call can do
        ("p <- function() { for (k in 1:5) z <- who(sq, k); z }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- who(dol, k); z }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- who(1, k); z }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- area(); z }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- part(sq); z }; p()", false, false),
        ("p <- function() { for (k in 1:5) z <- none(en); z }; p()", true, false),
        ("p <- function() { for (k in 1:5) z <- none(1); z }; p()", false, false),
        // a method in the caller's frame, and a method defined between calls
        (
            "p <- function() { area.sq <- function(s, ...) -1; s <- 0; for (k in 1:5) s <- s + area(sq); s }; p()",
            false,
            false,
        ),
        (
            "p <- function() { s <- 0; for (k in 1:9) { if (k == 6) area.new <<- function(s, ...) 7; \
             s <- s * 10 + area(st(1, \"new\")) }; .Internal(remove(\"area.new\", globalenv(), FALSE)); s }; p()",
            false,
            false,
        ),
    ] {
        for _ in 0..3 {
            let _ = r.run(src);
        }
        let (on, off, n) = both(&mut r, src);
        assert_eq!(on, off, "{src}");
        let min_runs = if !inline {
            0
        } else if gctorture() {
            if super_assign { 0 } else { 1 }
        } else {
            3
        };
        assert!(n >= min_runs, "{src}: inline runs {n}");
    }
}

#[test]
fn the_depth_limit_falls_where_real_s3_calls_put_it() {
    let mut r = jit_isolated();
    r.val(S3);
    r.val("deep <- function(k) if (k == 0) area(sq) + area(sq$side) else deep(k - 1)");
    r.val(".Internal(options(expressions = 60))");
    for _ in 0..4 {
        r.val("for (i in 1:5) deep(1)");
    }
    for k in 5..60 {
        let (on, off, _) = both(&mut r, &format!("deep({k})"));
        assert_eq!(on, off, "depth {k}");
    }
}
