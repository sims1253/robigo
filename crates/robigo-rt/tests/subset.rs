#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rt::Profile;

fn sessions() -> [Session; 2] {
    [Session::new(Profile::Eval), Session::new(Profile::Bc)]
}

fn reals(xs: &[f64]) -> Val {
    Val::Real(xs.to_vec())
}

fn ints(xs: &[i32]) -> Val {
    Val::Int(xs.to_vec())
}

fn strs(xs: &[&str]) -> Val {
    Val::Str(xs.iter().map(|s| s.to_string()).collect())
}

const NA_REAL_BITS: u64 = 0x7FF00000000007A2;

fn na_real() -> f64 {
    f64::from_bits(NA_REAL_BITS)
}

/// Doubles compared bit for bit (NA is a NaN payload).
fn same(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Real(x), Val::Real(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| p.to_bits() == q.to_bits() || (p == q))
        }
        (Val::List(x), Val::List(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn check(s: &mut Session, src: &str, want: Val) {
    let got = s.val(src);
    assert!(same(&got, &want), "{src}\n got {got:?}\nwant {want:?}");
}

#[test]
fn subsetting_vectors() {
    for mut s in sessions() {
        s.val("x <- c(10, 20, 30)");
        check(&mut s, "x[2]", reals(&[20.0]));
        check(&mut s, "x[c(3, 1)]", reals(&[30.0, 10.0]));
        check(&mut s, "x[-1]", reals(&[20.0, 30.0]));
        check(&mut s, "x[c(TRUE, FALSE)]", reals(&[10.0, 30.0]));
        check(&mut s, "x[5]", reals(&[na_real()]));
        check(&mut s, "x[0]", reals(&[]));
        check(&mut s, "x[]", reals(&[10.0, 20.0, 30.0]));
        s.val("y <- c(a = 1L, b = 2L, c = 3L)");
        check(&mut s, "y['b']", ints(&[2]));
        check(&mut s, "names(y['b'])", strs(&["b"]));
        check(&mut s, "y[c('c', 'z')]", ints(&[3, NA]));
        check(&mut s, "names(y[c('c', 'z')])", strs(&["c", "NA"]));
        check(&mut s, "y[[2]]", ints(&[2]));
        check(&mut s, "y[['c']]", ints(&[3]));
        check(&mut s, "names(y[[3]])", Val::Null);
    }
}

#[test]
fn subsetting_lists_and_environments() {
    for mut s in sessions() {
        s.val("l <- list(a = 1, b = 'x', c = list(d = 4))");
        check(&mut s, "l$a", reals(&[1.0]));
        check(&mut s, "l[['c']]$d", reals(&[4.0]));
        check(&mut s, "l[['c']][['d']]", reals(&[4.0]));
        check(&mut s, "l$zz", Val::Null);
        // no partial match: 'a' is no completion of 'ab'
        check(&mut s, "l$ab", Val::Null);
        check(&mut s, "l[c('b', 'a')]", Val::List(vec![str1("x"), real(1.0)]));
        check(&mut s, "names(l[c('b', 'a')])", strs(&["b", "a"]));
        check(&mut s, "l[[c(3, 1)]]", reals(&[4.0]));
        s.val("e <- new.env(); e$a <- 1; e[['b']] <- 2");
        check(&mut s, "e$a + e[['b']]", reals(&[3.0]));
        check(&mut s, "e$zz", Val::Null);
    }
}

#[test]
fn subassignment() {
    for mut s in sessions() {
        check(&mut s, "z <- 1:3; z[2] <- 10L; z", ints(&[1, 10, 3]));
        check(&mut s, "z[5] <- 7L; z", ints(&[1, 10, 3, NA, 7]));
        check(&mut s, "z[2] <- 2.5; z", reals(&[1.0, 2.5, 3.0, na_real(), 7.0]));
        check(&mut s, "w <- c(1, 2, 3); w[[2]] <- 9; w", reals(&[1.0, 9.0, 3.0]));
        check(&mut s, "w[c(1, 3)] <- c(-1, -3); w", reals(&[-1.0, 9.0, -3.0]));
        check(&mut s, "w[c(FALSE, TRUE, FALSE)] <- 0; w", reals(&[-1.0, 0.0, -3.0]));
        check(&mut s, "v <- list(); v$p <- 1; v[['q']] <- 'two'; v$p <- NULL; v", Val::List(vec![str1("two")]));
        check(&mut s, "names(v)", strs(&["q"]));
        check(&mut s, "s <- 'a'; s[3] <- 'c'; s", strs(&["a", "NA", "c"]));
        check(&mut s, "q <- NULL; q[3] <- 1; q", reals(&[na_real(), na_real(), 1.0]));
        check(&mut s, "r <- NULL; r$a <- 1; r", Val::List(vec![real(1.0)]));
        check(&mut s, "t2 <- NULL; t2[['k']] <- 5; t2", Val::List(vec![real(5.0)]));
        check(&mut s, "lst <- list(1, 2, 3); lst[[2]] <- NULL; lst", Val::List(vec![real(1.0), real(3.0)]));
        check(&mut s, "lst[2] <- list(NULL); lst", Val::List(vec![real(1.0), Val::Null]));
        check(&mut s, "a5 <- c(a = 1, b = 2); a5[['c']] <- 3; names(a5)", strs(&["a", "b", "c"]));
        check(&mut s, "a5[c('d', 'a')] <- c(10, 20); a5", reals(&[20.0, 2.0, 3.0, 10.0]));
        check(&mut s, "names(a5)", strs(&["a", "b", "c", "d"]));
    }
}

#[test]
fn complex_assignment() {
    for mut s in sessions() {
        check(&mut s, "n <- c(1, 2, 3); names(n) <- c('x', 'y', 'z'); names(n)", strs(&["x", "y", "z"]));
        check(&mut s, "names(n)[2] <- 'B'; names(n)", strs(&["x", "B", "z"]));
        check(&mut s, "n", reals(&[1.0, 2.0, 3.0]));
        check(
            &mut s,
            "m <- list(a = list(b = list(c = 1))); m$a$b$c <- 2; m[['a']][['b']][['d']] <- 3; m$a$b",
            Val::List(vec![real(2.0), real(3.0)]),
        );
        check(&mut s, "names(m$a$b)", strs(&["c", "d"]));
        // a closure's argument is copied before it is written
        check(&mut s, "f <- function(x) { x[1] <- 100; x }; o <- c(1, 2); f(o)", reals(&[100.0, 2.0]));
        check(&mut s, "o", reals(&[1.0, 2.0]));
        check(&mut s, "g <- function() { k <- 1:3; k[[2]] <- 5L; k }; g()", ints(&[1, 5, 3]));
        check(&mut s, "h <- function(v) { v$a <- 2; v }; ll <- list(a = 1); h(ll)", Val::List(vec![real(2.0)]));
        check(&mut s, "ll", Val::List(vec![real(1.0)]));
        // a user's replacement function, through `*tmp*`
        check(
            &mut s,
            "`second<-` <- function(x, value) { x[2] <- value; x }; u <- 1:3; second(u) <- 9L; u",
            ints(&[1, 9, 3]),
        );
        // the value of an assignment is its right-hand side, invisible
        let (v, vis) = s.run("p <- c(1, 2); p[2] <- 5").unwrap();
        assert!(same(&v, &real(5.0)) && !vis);
        // the AST's `*tmp*` holds the target while the index is
        // evaluated, and is gone after; compiled code binds none
        // (bcEval's STARTASSIGN keeps the target on its stack)
        if robigo_rt::eval::profile(s.cx()) == Some(Profile::Eval) {
            check(&mut s, "gg <- function(x) { x[{ record(`*tmp*`); 2 }] <- 10L; x }; gg(1:3)", ints(&[1, 10, 3]));
            assert_eq!(log_take(), vec!["Int([1, 2, 3])"]);
        } else {
            assert_eq!(
                s.err("gg <- function(x) { x[{ record(`*tmp*`); 2 }] <- 10L; x }; gg(1:3)"),
                "[gg] object '*tmp*' not found"
            );
        }
        assert_eq!(s.err("`*tmp*`"), "object '*tmp*' not found");
        // the right-hand side's promise keeps its expression while a getter
        // runs (a replacement function sees it through substitute)
        s.val("g <- function(x) x; `g<-` <- function(x, value) value; `f<-` <- function(x, value) substitute(value)");
        check(&mut s, "y <- 1; f(g(y)) <- 2 + 3; length(y)", int(3));
        assert_eq!(s.val("y[[1]]"), Val::Other(1));
        check(&mut s, "y[[3]]", real(3.0));
        // `$<-` NULL on a pairlist's first element: the rest is the result
        check(&mut s, "p <- pairlist(a = 1, b = 2, c = 3); p$a <- NULL; names(p)", strs(&["b", "c"]));
        check(&mut s, "p$b", real(2.0));
        check(&mut s, "p$c <- NULL; names(p)", str1("b"));
        check(&mut s, "length(p)", int(1));
        // a value pending in a builtin's arguments is not written in place
        check(&mut s, "x <- c(1, 2); list(x, { x[1] <- 5; x })[[1]]", reals(&[1.0, 2.0]));
    }
}

#[test]
fn subassignment_errors_report_gnu_rs_calls() {
    for mut s in sessions() {
        s.val("x <- 1:3");
        assert_eq!(s.err("x[[5]] <- 1:2"), "[<-] more elements supplied than there are to replace");
        assert_eq!(
            s.err("x[2] <- quote(a)"),
            "[<-] incompatible types (from integer to symbol) in subassignment type fix"
        );
        assert_eq!(s.err("x[[c(1, 2)]] <- 1"), "[[[<-] attempt to select more than one element in vectorIndex");
        assert_eq!(s.err("x[[0]] <- 1L"), "[<-] attempt to select less than one element in OneIndex <real>");
        assert_eq!(s.err("x[c(NA, 1)] <- 1:2"), "[<-] NAs are not allowed in subscripted assignments");
        assert_eq!(s.err("undefined_thing[1] <- 2"), "object 'undefined_thing' not found");
        assert_eq!(s.err("x[c(-1, 2)]"), "[[] only 0's may be mixed with negative subscripts");
        assert_eq!(s.err("(1:3)[[4]]"), "[[[] subscript out of bounds");
        assert_eq!(s.err("(1:3)$a"), "[$] $ operator is invalid for atomic vectors");
        assert_eq!(s.err("e <- new.env(); e[[1]]"), "[[[] wrong arguments for subsetting an environment");
    }
}

fn s4_object(s: &mut Session, name: &str) {
    use robigo_rtcore::{Ref, types::OBJSXP};
    let cx = s.cx();
    cx.scope(|cx, sc| {
        let o = sc.out(cx);
        let obj = o.root();
        cx.build(o, |cx| {
            let nil = cx.nil().sexp();
            // SAFETY: R_NilValue fields; the node is fresh, and `build` roots
            // it in `obj` when the closure returns (a retry collects only
            // after the closure has returned).
            let x = unsafe { cx.alloc_node_raw(OBJSXP, nil, nil, nil)? };
            // SAFETY: fresh.
            Ok(unsafe { Ref::from_sexp(x, cx) })
        })?;
        cx.set_s4_bit(obj, true);
        let o = sc.out(cx);
        let sym = o.root();
        cx.build(o, |cx| Ok(cx.install(name.as_bytes())?.as_ref()))?;
        let g = sc.root(cx, cx.global_env());
        cx.define_var(sym, obj, g)
    })
    .unwrap();
}

/// A primitive or an S4 object as the value of `x[i, j] <- v`: GNU R reads
/// its length as a primitive's `R_FunTab` offset, which robigo's primitives
/// do not carry, or an S4 object's unset word, so robigo says so (any other
/// non-vector value is tests/rt/subset's cases).
#[test]
fn a_primitive_or_s4_object_as_a_matrix_assignment_value_is_not_implemented_yet() {
    for mut s in sessions() {
        s.val("m <- c(1, 1); dim(m) <- c(2L, 1L); a <- c(1, 1); dim(a) <- c(2L, 1L, 1L)");
        for src in ["m[, 1] <- sum", "m[1, 1] <- `if`", "a[, 1, 1] <- sum"] {
            let e = s.err(src);
            assert!(
                e.contains("robigo: a primitive as the value of a matrix or array assignment is not implemented yet"),
                "{src}: {e}"
            );
        }
        // an S4 object's length word is not set in GNU R (robigo-rt makes
        // no OBJSXP from R code yet: one is bound here)
        s4_object(&mut s, "o");
        for src in ["m[, 1] <- o", "a[, 1, 1] <- o"] {
            let e = s.err(src);
            assert!(
                e.contains("robigo: an S4 object as the value of a matrix or array assignment is not implemented yet"),
                "{src}: {e}"
            );
        }
    }
}

#[test]
fn switch_selects_and_falls_through() {
    for mut s in sessions() {
        check(&mut s, "switch('b', a = 1, b = 2, 3)", reals(&[2.0]));
        check(&mut s, "switch('z', a = 1, b = 2, 3)", reals(&[3.0]));
        check(&mut s, "switch(2, 'x', 'y', 'z')", str1("y"));
        check(&mut s, "switch('a', a = , b = 'ab', 'd')", str1("ab"));
        let (v, vis) = s.run("switch('q', a = 1)").unwrap();
        assert!(v == Val::Null && !vis);
        // a `next` and a `return` in an alternative
        check(&mut s, "k <- 0; for (i in 1:4) switch(i, next, k <- k + 1, next, k <- k + 10); k", reals(&[11.0]));
        check(&mut s, "fr <- function(x) { switch(x, a = return('early')); 'late' }; fr('a')", str1("early"));
    }
}

#[test]
fn switch_as_integer_coercions_and_warnings() {
    for mut s in sessions() {
        // Numeric, logical, raw, complex (real-only), NA, length-1 list
        check(&mut s, "switch(2.9, 'a', 'b', 'c')", str1("b"));
        check(&mut s, "switch(TRUE, 'a', 'b')", str1("a"));
        let (v, vis) = s.run("switch(FALSE, 'a', 'b')").unwrap();
        assert!(v == Val::Null && !vis);
        let (v, vis) = s.run("switch(NA, 'a', 'b')").unwrap();
        assert!(v == Val::Null && !vis);
        let (v, vis) = s.run("switch(NA_real_, 'a', 'b')").unwrap();
        assert!(v == Val::Null && !vis);
        let (v, vis) = s.run("switch(NaN, 'a', 'b')").unwrap();
        assert!(v == Val::Null && !vis);
        let (v, vis) = s.run("switch(list(1), 'a', 'b')").unwrap();
        assert!(v == Val::Null && !vis);
        // Raw: asInteger converts RAW_ELT(x, 0) to int without error
        check(&mut s, "switch(.Internal(charToRaw('\\002')), 'a', 'b', 'c')", str1("b"));
        // Complex without imaginary part: no warning
        check(&mut s, "switch(2+0i, 'a', 'b', 'c')", str1("b"));
        // Complex with non-zero imaginary part: selects real part and warns
        s.cx().clear_warnings();
        check(&mut s, "switch(2+3i, 'a', 'b', 'c')", str1("b"));
        assert_eq!(s.cx().collected_warnings().len(), 1);
        // Factor: treated as integer with warning
        s.val("f <- 2L; attr(f, 'levels') <- c('a', 'b'); attr(f, 'class') <- 'factor'");
        s.cx().clear_warnings();
        check(&mut s, "switch(f, 'first', 'second')", str1("second"));
        assert_eq!(s.cx().collected_warnings().len(), 1);
        // Non-integer with class "factor": GNU R `isFactor` requires `INTSXP`, so zero warning
        // (attach the class attribute directly like C `SET_ATTRIB` / `copyAttributes`, since
        // `class<-` itself rejects setting `"factor"` on non-integer vectors).
        s.cx().scope(|cx, sc| {
            let g = sc.root(cx, cx.global_env());
            let f_str =
                sc.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"b", robigo_rtcore::Encoding::Native))).unwrap();
            let cls_str = sc
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let v = cx.mk_string(b"factor", robigo_rtcore::Encoding::Native)?;
                        cx.cons_tagged(v, cx.nil(), cx.sym(robigo_rtcore::RSym::Class))
                    })
                })
                .unwrap();
            cx.set_attrib_list(f_str, cls_str);
            cx.set_object_bit(f_str, true);
            assert!(robigo_rtbuiltins::attrib::inherits(f_str.bind(cx), b"factor"));
            let sym_str = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"f_str")?.into()))).unwrap();
            cx.define_var(sym_str, f_str, g).unwrap();

            let f_real = sc.capture(cx, |cx, o| cx.build_scalar(o, 2.0f64)).unwrap();
            let cls_real = sc
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let v = cx.mk_string(b"factor", robigo_rtcore::Encoding::Native)?;
                        cx.cons_tagged(v, cx.nil(), cx.sym(robigo_rtcore::RSym::Class))
                    })
                })
                .unwrap();
            cx.set_attrib_list(f_real, cls_real);
            cx.set_object_bit(f_real, true);
            assert!(robigo_rtbuiltins::attrib::inherits(f_real.bind(cx), b"factor"));
            let sym_real = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"f_real")?.into()))).unwrap();
            cx.define_var(sym_real, f_real, g).unwrap();
        });
        s.cx().clear_warnings();
        check(&mut s, "switch(f_str, a = 1, b = 2)", reals(&[2.0]));
        check(&mut s, "switch(f_real, 'a', 'b')", str1("b"));
        assert!(s.cx().collected_warnings().is_empty());

        // Verify exact warning texts via warn = 2L
        s.val(".Internal(options(list(warn = 2L)))");
        let w_imag = s.err("switch(2+1i, 'a', 'b')");
        assert!(w_imag.contains("imaginary parts discarded in coercion"), "got: {w_imag}");
        let w_range = s.err("switch(1e20, 'a', 'b')");
        assert!(w_range.contains("NAs introduced by coercion to integer range"), "got: {w_range}");
        let w_cplx_range = s.err("switch(1e20+0i, 'a', 'b')");
        assert!(w_cplx_range.contains("NAs introduced by coercion to integer range"), "got: {w_cplx_range}");
        let w_factor = s.err("switch(f, 'first', 'second')");
        assert!(w_factor.contains("EXPR is a \"factor\", treated as integer."), "got: {w_factor}");
        // Clean values must NOT warn under warn = 2L
        check(&mut s, "switch(2+0i, 'a', 'b')", str1("b"));
        check(&mut s, "switch(.Internal(charToRaw('\\001')), 'a', 'b')", str1("a"));
        check(&mut s, "switch('b', a = 1, b = 2)", reals(&[2.0]));
        check(&mut s, "switch(f_str, a = 1, b = 2)", reals(&[2.0]));
        check(&mut s, "switch(f_real, 'a', 'b')", str1("b"));
    }
}

#[test]
fn identical_on_promises() {
    for mut s in sessions() {
        s.val(
            "environment <- function(fun = NULL) .Internal(environment(fun))
             id <- function(x, y) .Internal(identical(x, y, TRUE, TRUE, TRUE, TRUE, FALSE, TRUE, FALSE))
             grab_dots <- function(...) .Internal(get('...', environment(), 'any', FALSE))
             grab_forced <- function(...) { v <- ..1; .Internal(get('...', environment(), 'any', FALSE)) }",
        );
        // Unforced promises in `...` with side-effecting expressions: MUST NOT force!
        check(
            &mut s,
            "d1 <- grab_dots(record('boom')); d2 <- grab_dots(record('boom')); id(d1, d2)",
            Val::Lgl(vec![1]),
        );
        assert_eq!(log_take(), Vec::<String>::new());

        // Differing unforced expressions
        check(&mut s, "id(grab_dots(1 + 2), grab_dots(1 + 3))", Val::Lgl(vec![0]));

        // Different local envs where bindings substitute identically vs differently
        s.val(
            "mk_a <- function(a) grab_dots(a + 1)
             mk_b <- function(b) grab_dots(b + 1)",
        );
        check(&mut s, "id(mk_a(10), mk_b(10))", Val::Lgl(vec![1]));
        check(&mut s, "id(mk_a(10), mk_b(20))", Val::Lgl(vec![0]));

        // Forced vs unforced promises in `...`: forcing clears PRENV to NULL
        s.val(
            "mk_forced <- function(a) grab_forced(a + 1)
             mk_unforced <- function(a) grab_dots(a + 1)",
        );
        check(&mut s, "id(mk_forced(10), mk_unforced(10))", Val::Lgl(vec![0]));
        check(&mut s, "id(mk_forced(10), mk_forced(20))", Val::Lgl(vec![1]));
        check(&mut s, "id(mk_unforced(10), mk_unforced(10))", Val::Lgl(vec![1]));
        check(&mut s, "id(mk_unforced(10), mk_unforced(20))", Val::Lgl(vec![0]));

        // Promise (inside DOTSXP) vs non-promise: returns FALSE without forcing
        check(&mut s, "id(grab_dots(record('nope')), 1)", Val::Lgl(vec![0]));
        assert_eq!(log_take(), Vec::<String>::new());
    }
}

#[test]
fn substitute_and_on_exit() {
    for mut s in sessions() {
        s.val("sf <- function(x, y) substitute(x + y)");
        let v = s.val("deparsed <- sf(a * 2, b); deparsed[[1]]");
        assert_eq!(v, Val::Other(1)); // the symbol `+`
        check(&mut s, "length(deparsed)", int(3));
        check(&mut s, "length(deparsed[[2]])", int(3));
        check(&mut s, "sd <- function(x = 3 * 4) substitute(x); length(sd())", int(3));
        s.val("oe <- function() { on.exit(record('bye')); record('hi'); 1 }");
        check(&mut s, "oe()", real(1.0));
        assert_eq!(log_take(), vec!["hi", "bye"]);
        s.val(
            "oe2 <- function() { on.exit(record('1')); on.exit(record('2'), add = TRUE); \
             on.exit(record('0'), add = TRUE, after = FALSE); NULL }",
        );
        s.val("oe2()");
        assert_eq!(log_take(), vec!["0", "1", "2"]);

        // GNU R `do_substitute` (`coerce.c:2920-2923`) wraps `CONS(expr, R_NilValue)`
        // and calls `substituteList`, so `substitute(...)` splices `...` and returns `CAR`.
        s.val("sdots <- function(...) substitute(...)");
        check(&mut s, "sdots(1)", real(1.0));
        check(&mut s, "sdots(a = 10, b = 20)", real(10.0));
        check(&mut s, "sdots()", Val::Null);
        // At top level (`R_GlobalEnv`), `substitute(...)` yields the `...` symbol.
        assert_eq!(s.val("substitute(...)"), Val::Other(1)); // SYMSXP
        // Unbound `...` placeholder (`coerce.c:2861`): `LCONS(R_DotsSymbol, R_NilValue)`
        // drops any tag (`SET_TAG` at `coerce.c:2877` is in the `else` branch).
        check(&mut s, "is.null(names(substitute(f(x = ...), list())))", Val::Lgl(vec![1]));
        // Direct `substitute_sexp` (`coerce.c:2825-2826`) on bare `...` when `...` is bound
        // to a `DOTSXP` raises `"'...' used in an incorrect context"`.
        s.val("environment <- function(fun = NULL) .Internal(environment(fun))");
        s.val("dots_env <- (function(...) environment())(1)");
        let dots_err = s.cx().scope(|cx, sc| {
            let g = sc.root(cx, cx.global_env());
            let sym_env = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"dots_env")?.into()))).unwrap();
            let env = sc.capture(cx, |cx, o| cx.find_var_in_frame3(g, sym_env, true, o)).unwrap();
            let dots = sc.root(cx, cx.sym(robigo_rtcore::RSym::Dots).as_ref());
            let out = sc.out(cx);
            robigo_rt::substitute_sexp(cx, dots, env, out)
        });
        assert!(dots_err.is_err(), "GNU R coerce.c:2825 errors on Rf_substitute(R_DotsSymbol, env_with_dots)");
    }
}

/// `EnlargeVector`'s growth (docs/g3.md §4): an unshared vector grows in
/// place while it has room, else it is reallocated 5% larger, so a vector
/// grown by one element at a time moves exactly as often as GNU R's. The
/// counts are GNU R 4.6.2's (`.Internal(inspect(x))`'s address after each
/// step): 59 moves for 200 list elements, 91 for 1000 doubles.
///
/// The test reads addresses, so under `ROBIGO_GC_MOVE` (collections
/// move objects) it skips and says so in the log: the other passes count
/// it. The counts are production identities (docs/g3.md §15.3 E5): it runs
/// with `ROBIGO_NO_INPLACE` off whatever the environment says, and again
/// with it on, where every step moves.
#[test]
fn growth_reallocates_as_gnu_r_does() {
    if gc_move_on() {
        // to the stream itself: libtest captures `eprintln!` of a passing test
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "growth_reallocates_as_gnu_r_does: skipped, under ROBIGO_GC_MOVE an address does not identify an object"
        );
        return;
    }
    for (no_inplace, moves) in [(false, [59.0, 91.0]), (true, [200.0, 1000.0])] {
        growth(no_inplace, moves);
    }
}

fn growth(no_inplace: bool, moves: [f64; 2]) {
    for mut s in sessions() {
        s.cx().set_no_inplace(no_inplace);
        check(
            &mut s,
            "l <- list(); n <- 0; prev <- 0; \
             for (i in 1:200) { l[[i]] <- i; a <- addr(l); if (a != prev) n <- n + 1; prev <- a }; n",
            real(moves[0]),
        );
        check(&mut s, "length(l)", int(200));
        check(&mut s, "l[[200]]", int(200));
        check(
            &mut s,
            "v <- c(1)[0]; n <- 0; prev <- 0; \
             for (i in 1:1000) { v[i] <- i; a <- addr(v); if (a != prev) n <- n + 1; prev <- a }; n",
            real(moves[1]),
        );
        check(&mut s, "v[c(1, 1000)]", reals(&[1.0, 1000.0]));
        // the same inside a closure, where the target is a local
        check(
            &mut s,
            "f <- function() { v <- c(1)[0]; n <- 0; prev <- 0; \
             for (i in 1:1000) { v[i] <- i; a <- addr(v); if (a != prev) n <- n + 1; prev <- a }; n }; f()",
            real(moves[1]),
        );
        // and with names, which grow alike
        check(
            &mut s,
            "w <- c(a = 1); for (i in 1:30) w[[.Internal(paste0(list('k', i), NULL, FALSE))]] <- i; length(w)",
            int(31),
        );
        check(&mut s, "names(w)[c(1, 2, 31)]", strs(&["a", "k1", "k30"]));
        check(&mut s, "w[['k30']]", reals(&[30.0]));
    }
}

/// A link raised on a value while later arguments are evaluated is dropped
/// when one of them fails, not left on the value for good (GNU R's jumps
/// reset the stack's protection as they pass it): `evalList`'s values,
/// `R_DispatchOrEvalSP`'s object, `applydefine`'s right-hand side. A leaked
/// link makes the value look shared, so a later assignment copies it.
#[test]
fn links_are_dropped_on_an_early_exit() {
    for mut s in sessions() {
        s.val("x <- c(1, 2); y <- c(3, 4); r0 <- refcnt(x); q0 <- refcnt(y)");
        // evalList: `...` makes the builtin's arguments evaluate at run time
        s.val("f <- function(...) count(x, ..., nope)");
        assert_eq!(s.err("f()"), "[f] object 'nope' not found");
        check(&mut s, "refcnt(x) - r0", int(0));
        // `[`'s object while its index fails
        assert_eq!(s.err("x[nope]"), "object 'nope' not found");
        check(&mut s, "refcnt(x) - r0", int(0));
        // complex assignment's right-hand side while the setter fails
        assert_eq!(s.err("z <- list(); z[[nope]] <- y"), "object 'nope' not found");
        check(&mut s, "refcnt(y) - q0", int(0));
    }
}

/// cmp.R's byte code (GNU R 4.6.2's `compiler::cmpfun`, rebuilt with
/// `mkCode` and `bcClose` from `.Internal(disassemble(...))`, as cmp.R's
/// assembler makes it) of a loop that is an argument, a `next` or `break`
/// taken out of a complex assignment's value:
///
/// ```r
/// fnext <- function(n) { O <- list(); id(for (i in 1:n) O[[i]] <- if (i == 2L) next else i); O }
/// fbreak <- function(n) { O <- list(); id(for (i in 1:n) O[[i]] <- if (i == 2L) break else i); O }
/// wcond <- function(n) { O <- list(); i <- 0L; id(while (i < n) { i <- i + 1L; O[[i]] <- if (i == 2L) next else i }); O }
/// rclear <- function(n) { O <- list(); i <- 0L; id(repeat { i <- i + 1L; if (i > n) break; O[[i]] <- if (i == 2L) next else i; if (i == 3L) id(next) }); O }
/// ```
const LINK_JUMPS: &str = r#"
fnext <- .Internal(bcClose(.Internal(formals(function(n) NULL)), .Internal(mkCode(c(12L, 123L, 1L, 8L, 26L, 2L, 39L, 1L, 22L, 3L, 4L, 23L, 5L, 29L, 7L, 38L, 6L, 4L, 20L, 3L, 1L), list(quote({
    O <- list()
    id(for (i in 1:n) O[[i]] <- if (i == 2L) 
        next
    else i)
    O
}), quote(list()), quote(list), quote(O), quote(O <- list()), quote(id), quote(id(for (i in 1:n) O[[i]] <- if (i == 2L) next else i)), .Internal(mkCode(c(12L, 16L, 1L, 20L, 2L, 120L, 3L, 11L, 0L, 4L, 11L, 7L, 1L, 47L, 2L, 45L, 127L, 20L, 4L, 16L, 6L, 51L, 7L, 3L, 8L, 30L, 2L, 45L, 2L, 32L, 20L, 4L, 61L, 10L, 111L, 11L, 41L, 92L, 4L, 108L, 11L, 62L, 10L, 128L, 4L, 12L, 16L, 8L, 1L, 13L, 15L, 1L), list(quote(for (i in 1:n) O[[i]] <- if (i == 2L) next else i), 1, quote(n), quote(1:n), quote(i), quote(O[[i]] <- if (i == 2L) next else i), 2L, quote(i == 2L), quote(if (i == 2L) next else i), quote(next), quote(O), quote(`[[<-`(`*tmp*`, i, value = if (i == 2L) next else i)), quote(`[[<-`(O, i, value = if (i == 2L) next else i)), `class<-`(c(NA, 1L, 1L, 2L, 2L, 3L, 3L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 5L, 4L, 4L, 6L, 6L, 7L, 7L, 8L, 8L, 8L, 9L, 9L, 8L, 8L, 4L, 4L, 5L, 5L, 12L, 12L, 12L, 4L, 4L, 12L, 12L, 5L, 5L, 5L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L), "expressionsIndex")))), `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 4L, 4L, 4L, 6L, 6L, 6L, 6L, 6L, 6L, 6L, 3L, 3L, 3L), "expressionsIndex")))), globalenv()))
fbreak <- .Internal(bcClose(.Internal(formals(function(n) NULL)), .Internal(mkCode(c(12L, 123L, 1L, 8L, 26L, 2L, 39L, 1L, 22L, 3L, 4L, 23L, 5L, 29L, 7L, 38L, 6L, 4L, 20L, 3L, 1L), list(quote({
    O <- list()
    id(for (i in 1:n) O[[i]] <- if (i == 2L) 
        break
    else i)
    O
}), quote(list()), quote(list), quote(O), quote(O <- list()), quote(id), quote(id(for (i in 1:n) O[[i]] <- if (i == 2L) break else i)), .Internal(mkCode(c(12L, 16L, 1L, 20L, 2L, 120L, 3L, 11L, 0L, 4L, 11L, 7L, 1L, 47L, 2L, 45L, 127L, 20L, 4L, 16L, 6L, 51L, 7L, 3L, 8L, 30L, 2L, 47L, 2L, 32L, 20L, 4L, 61L, 10L, 111L, 11L, 41L, 92L, 4L, 108L, 11L, 62L, 10L, 128L, 4L, 12L, 16L, 8L, 1L, 13L, 15L, 1L), list(quote(for (i in 1:n) O[[i]] <- if (i == 2L) break else i), 1, quote(n), quote(1:n), quote(i), quote(O[[i]] <- if (i == 2L) break else i), 2L, quote(i == 2L), quote(if (i == 2L) break else i), quote(break), quote(O), quote(`[[<-`(`*tmp*`, i, value = if (i == 2L) break else i)), quote(`[[<-`(O, i, value = if (i == 2L) break else i)), `class<-`(c(NA, 1L, 1L, 2L, 2L, 3L, 3L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 5L, 4L, 4L, 6L, 6L, 7L, 7L, 8L, 8L, 8L, 9L, 9L, 8L, 8L, 4L, 4L, 5L, 5L, 12L, 12L, 12L, 4L, 4L, 12L, 12L, 5L, 5L, 5L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L), "expressionsIndex")))), `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 4L, 4L, 4L, 6L, 6L, 6L, 6L, 6L, 6L, 6L, 3L, 3L, 3L), "expressionsIndex")))), globalenv()))
wcond <- .Internal(bcClose(.Internal(formals(function(n) NULL)), .Internal(mkCode(c(12L, 123L, 1L, 8L, 26L, 2L, 39L, 1L, 22L, 3L, 4L, 16L, 5L, 22L, 6L, 4L, 23L, 8L, 29L, 10L, 38L, 9L, 4L, 20L, 3L, 1L), list(quote({
    O <- list()
    i <- 0L
    id(while (i < n) {
        i <- i + 1L
        O[[i]] <- if (i == 2L) 
            next
        else i
    })
    O
}), quote(list()), quote(list), quote(O), quote(O <- list()), 0L, quote(i), quote(i <- 0L), quote(id), quote(id(while (i < n) {
    i <- i + 1L
    O[[i]] <- if (i == 2L) 
        next
    else i
})), .Internal(mkCode(c(12L, 7L, 0L, 53L, 20L, 1L, 20L, 2L, 53L, 3L, 3L, 0L, 53L, 20L, 1L, 16L, 4L, 44L, 5L, 22L, 1L, 4L, 127L, 20L, 1L, 16L, 8L, 51L, 9L, 3L, 10L, 36L, 2L, 4L, 2L, 38L, 20L, 1L, 61L, 12L, 111L, 13L, 47L, 92L, 1L, 108L, 13L, 62L, 12L, 128L, 4L, 2L, 4L, 8L, 0L, 17L, 15L, 1L), list(quote(while (i < n) {
    i <- i + 1L
    O[[i]] <- if (i == 2L) 
        next
    else i
}), quote(i), quote(n), quote(i < n), 1L, quote(i + 1L), quote(i <- i + 1L), quote(O[[i]] <- if (i == 2L) next else i), 2L, quote(i == 2L), quote(if (i == 2L) next else i), quote(next), quote(O), quote(`[[<-`(`*tmp*`, i, value = if (i == 2L) next else i)), quote(`[[<-`(O, i, value = if (i == 2L) next else i)), `class<-`(c(NA, 0L, 0L, 0L, 1L, 1L, 2L, 2L, 3L, 3L, 0L, 0L, 0L, 1L, 1L, 4L, 4L, 5L, 5L, 6L, 6L, 6L, 7L, 1L, 1L, 8L, 8L, 9L, 9L, 10L, 10L, 10L, 11L, 11L, 10L, 10L, 1L, 1L, 7L, 7L, 14L, 14L, 14L, 1L, 1L, 14L, 14L, 7L, 7L, 7L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L), "expressionsIndex")))), `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 4L, 4L, 4L, 5L, 5L, 7L, 7L, 7L, 9L, 9L, 9L, 9L, 9L, 9L, 9L, 3L, 3L, 3L), "expressionsIndex")))), globalenv()))
rclear <- .Internal(bcClose(.Internal(formals(function(n) NULL)), .Internal(mkCode(c(12L, 123L, 1L, 8L, 26L, 2L, 39L, 1L, 22L, 3L, 4L, 16L, 5L, 22L, 6L, 4L, 23L, 8L, 29L, 10L, 38L, 9L, 4L, 20L, 3L, 1L), list(quote({
    O <- list()
    i <- 0L
    id(repeat {
        i <- i + 1L
        if (i > n) 
            break
        O[[i]] <- if (i == 2L) 
            next
        else i
        if (i == 3L) 
            id(next)
    })
    O
}), quote(list()), quote(list), quote(O), quote(O <- list()), 0L, quote(i), quote(i <- 0L), quote(id), quote(id(repeat {
    i <- i + 1L
    if (i > n) 
        break
    O[[i]] <- if (i == 2L) 
        next
    else i
    if (i == 3L) 
        id(next)
})), .Internal(mkCode(c(12L, 7L, 0L, 78L, 20L, 1L, 16L, 2L, 44L, 3L, 22L, 1L, 4L, 20L, 1L, 20L, 5L, 56L, 6L, 3L, 7L, 26L, 2L, 78L, 2L, 27L, 17L, 4L, 127L, 20L, 1L, 16L, 10L, 51L, 11L, 3L, 12L, 42L, 2L, 4L, 2L, 44L, 20L, 1L, 61L, 14L, 111L, 15L, 53L, 92L, 1L, 108L, 15L, 62L, 14L, 128L, 4L, 20L, 1L, 16L, 17L, 51L, 18L, 3L, 19L, 74L, 23L, 20L, 29L, 22L, 38L, 21L, 2L, 75L, 17L, 4L, 2L, 4L, 8L, 0L, 17L, 15L, 1L), list(quote(repeat {
    i <- i + 1L
    if (i > n) 
        break
    O[[i]] <- if (i == 2L) 
        next
    else i
    if (i == 3L) 
        id(next)
}), quote(i), 1L, quote(i + 1L), quote(i <- i + 1L), quote(n), quote(i > n), quote(if (i > n) break), quote(break), quote(O[[i]] <- if (i == 2L) next else i), 2L, quote(i == 2L), quote(if (i == 2L) next else i), quote(next), quote(O), quote(`[[<-`(`*tmp*`, i, value = if (i == 2L) next else i)), quote(`[[<-`(O, i, value = if (i == 2L) next else i)), 3L, quote(i == 3L), quote(if (i == 3L) id(next)), quote(id), quote(id(next)), .Internal(mkCode(c(12L, 40L, 0L, 1L), list(quote(next), `class<-`(c(NA, 0L, 0L, 0L), "expressionsIndex")))), `class<-`(c(NA, 0L, 0L, 0L, 1L, 1L, 2L, 2L, 3L, 3L, 4L, 4L, 4L, 1L, 1L, 5L, 5L, 6L, 6L, 7L, 7L, 7L, 8L, 8L, 7L, 7L, 7L, 7L, 9L, 1L, 1L, 10L, 10L, 11L, 11L, 12L, 12L, 12L, 13L, 13L, 12L, 12L, 1L, 1L, 9L, 9L, 16L, 16L, 16L, 1L, 1L, 16L, 16L, 9L, 9L, 9L, 9L, 1L, 1L, 17L, 17L, 18L, 18L, 19L, 19L, 19L, 21L, 21L, 21L, 21L, 21L, 21L, 19L, 19L, 19L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L), "expressionsIndex")))), `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 4L, 4L, 4L, 5L, 5L, 7L, 7L, 7L, 9L, 9L, 9L, 9L, 9L, 9L, 9L, 3L, 3L, 3L), "expressionsIndex")))), globalenv()))
"#;

/// The translation's flag for bcEval's stale `INCLNKSTK` entry (#1115): a
/// `next` or `break` taken out of a complex assignment's value, in a loop
/// that is an argument, leaves the entry on bcEval's stack, and the loop's
/// own step or end reads its state with the entry above it, where GNU R
/// 4.6.2 fails (an error such as "invalid sequence argument in for loop",
/// a C stack overflow or a segfault, as the stack's contents fall): the
/// translation sets
/// its flag before the jump and raises at the step (`fnext`) or the end
/// (`fbreak`; `wcond`, left by its condition). A context `next` (from a
/// promise: findcontext drops the stack's entries) clears the flag, so a
/// plain `break` after it ends the loop with GNU R's value (`rclear`).
#[test]
fn a_loops_step_or_end_after_a_jump_out_of_an_assignments_value_raises() {
    let mut s = Session::jit();
    s.val("id <- function(v) v");
    s.val(LINK_JUMPS);
    let refusal = "robigo: a loop's step or end after a 'break' or 'next' left the value of a complex assignment, in a \
                   loop of an argument is not implemented yet";
    for f in ["fnext", "fbreak", "wcond"] {
        for _ in 0..2 {
            let e = s.err(&format!("{f}(5L)"));
            assert!(e.contains(refusal), "{f}: {e}");
        }
    }
    for _ in 0..2 {
        check(&mut s, "rclear(5L)", Val::List(vec![int(1), Val::Null, int(3), int(4), int(5)]));
    }
}

/// cmp.R's byte code of `function(n) { y <- list(1, 2); y[[{ return(5); 1 }]]
/// <- 1; 7 }` (GNU R 4.6.2's `compiler::cmpfun`, rebuilt as for
/// [`LINK_JUMPS`]) with the `POP; LDCONST 1` after the index's RETURN made
/// `GOTO 33; VISIBLE`: a jump from the dead code after the RETURN out of the
/// complex assignment, to the function's last `LDCONST 7`. cmp.R never
/// emits one (make.argContext sets `gotoOK` to FALSE, so an argument's
/// jumps are context jumps). GNU R returns 5 (its RETURN runs first); the
/// translation walks the dead code to find where the assignment ends, and
/// refuses the exit as malformed byte code, loudly.
const EXIT_GOTO: &str = r#"
gexit <- .Internal(bcClose(.Internal(formals(function(n) NULL)), .Internal(mkCode(c(12L, 123L, 1L, 12L, 26L, 2L, 34L, 3L, 34L, 4L, 39L, 1L, 22L, 5L, 4L, 16L, 3L, 61L, 5L, 111L, 8L, 30L, 16L, 10L, 1L, 2L, 33L, 94L, 108L, 8L, 62L, 5L, 4L, 16L, 12L, 1L), list(quote({
    y <- list(1, 2)
    y[[{
        return(5)
        1
    }]] <- 1
    7
}), quote(list(1, 2)), quote(list), 1, 2, quote(y), quote(y <- list(1, 2)), quote(y[[{
    return(5)
    1
}]] <- 1), quote(`[[<-`(`*tmp*`, {
    return(5)
    1
}, value = 1)), quote(`[[<-`(y, {
    return(5)
    1
}, value = 1)), 5, quote(return(5)), 7, `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 6L, 6L, 6L, 3L, 3L, 7L, 7L, 9L, 9L, 9L, 10L, 10L, 11L, 11L, 3L, 3L, 9L, 9L, 7L, 7L, 7L, 12L, 12L, 12L), "expressionsIndex")))), globalenv()))
"#;

#[test]
fn a_goto_out_of_a_complex_assignment_from_dead_code_is_malformed() {
    let mut s = Session::jit();
    s.val(EXIT_GOTO);
    for _ in 0..2 {
        let e = s.err("gexit(1L)");
        assert!(e.contains("robigo: malformed byte code"), "{e}");
    }
}

/// cmp.R's byte code of `repeat { if (c) eval(1); y[[return(3)]] <- 9 }`
/// compiled at top level (GNU R 4.6.2's `compiler::compile`, rebuilt as for
/// [`LINK_JUMPS`]), with the index's RETURNJMP made RETURN: cmp.R gives the
/// loop a context (`eval` in its body) and compiles the RETURN in it as
/// RETURNJMP (needRETURNJMP), so a RETURN there is hand-made. GNU R's RETURN
/// leaves bcEval with the loop's context still on its stack and returns 3;
/// the translation refuses it loudly rather than end the loop's region with
/// the code's value.
const LOOP_CONTEXT_RETURN: &str = r#"
bloop <- .Internal(mkCode(c(12L, 7L, 0L, 36L, 20L, 1L, 3L, 2L, 17L, 23L, 3L, 34L, 5L, 38L, 4L, 2L, 18L, 17L, 4L, 16L, 6L, 61L, 7L, 111L, 9L, 31L, 16L, 11L, 1L, 108L, 9L, 62L, 7L, 4L, 2L, 4L, 8L, 0L, 17L, 15L, 1L), list(quote(repeat {
    if (c) 
        eval(1)
    y[[return(3)]] <- 9
}), quote(c), quote(if (c) eval(1)), quote(eval), quote(eval(1)), 1, 9, quote(y), quote(y[[return(3)]] <- 9), quote(`[[<-`(`*tmp*`, return(3), value = 9)), quote(`[[<-`(y, return(3), value = 9)), 3, quote(return(3)), `class<-`(c(NA, 0L, 0L, 0L, 1L, 1L, 2L, 2L, 2L, 4L, 4L, 4L, 4L, 4L, 4L, 2L, 2L, 2L, 2L, 6L, 6L, 8L, 8L, 10L, 10L, 10L, 11L, 11L, 12L, 10L, 10L, 8L, 8L, 0L, 0L, 0L, 0L, 0L, 0L, 0L, 0L), "expressionsIndex"))))
"#;

#[test]
fn a_return_in_an_arguments_code_inside_a_loop_context_refuses() {
    let mut s = Session::jit();
    s.val(LOOP_CONTEXT_RETURN);
    s.val("y <- list(1, 2); c <- FALSE");
    for _ in 0..2 {
        let e = s.err(".Internal(eval(bloop, globalenv(), NULL))");
        assert!(
            e.contains(
                "robigo: translating a RETURN in an argument's code inside a loop's context (STARTASSIGN) is not \
                 implemented yet"
            ),
            "{e}"
        );
    }
}

/// cmp.R's byte code of `{ y <- list(1, 2); y[[if (k) return(invisible(6))
/// else 1L]] <- 1; 7 }` compiled at top level (GNU R 4.6.2's
/// `compiler::compile`, rebuilt as for [`LINK_JUMPS`]). With `k` TRUE the
/// index's RETURN lands in the record `Op::BcAssignTop` runs the plan in,
/// and the code ends with 6, invisible as the operand left it (bcEval's
/// RETURN); with `k` FALSE the assignment runs and the code goes on to 7.
/// The same in the body of a closure made of it (`bcClose`), and run bare
/// again after the closure ran.
const TOP_RETURN: &str = r#"
top_return <- .Internal(mkCode(c(12L, 123L, 1L, 12L, 26L, 2L, 34L, 3L, 34L, 4L, 39L, 1L, 22L, 5L, 4L, 16L, 3L, 61L, 5L, 111L, 8L, 43L, 20L, 10L, 3L, 11L, 39L, 123L, 12L, 36L, 26L, 13L, 34L, 14L, 39L, 12L, 1L, 2L, 41L, 16L, 16L, 108L, 8L, 62L, 5L, 4L, 16L, 17L, 1L), list(quote({
    y <- list(1, 2)
    y[[if (k) 
        return(invisible(6))
    else 1L]] <- 1
    7
}), quote(list(1, 2)), quote(list), 1, 2, quote(y), quote(y <- list(1, 2)), quote(y[[if (k) return(invisible(6)) else 1L]] <- 1), quote(`[[<-`(`*tmp*`, if (k) return(invisible(6)) else 1L, value = 1)), quote(`[[<-`(y, if (k) return(invisible(6)) else 1L, value = 1)), quote(k), quote(if (k) return(invisible(6)) else 1L), quote(invisible(6)), quote(invisible), 6, quote(return(invisible(6))), 1L, 7, `class<-`(c(NA, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 1L, 6L, 6L, 6L, 3L, 3L, 7L, 7L, 9L, 9L, 9L, 10L, 10L, 11L, 11L, 11L, 12L, 12L, 12L, 12L, 12L, 12L, 12L, 12L, 12L, 15L, 11L, 11L, 16L, 16L, 9L, 9L, 7L, 7L, 7L, 17L, 17L, 17L), "expressionsIndex"))))
"#;

#[test]
fn a_return_in_an_index_ends_the_code_it_is_part_of_with_its_value() {
    let mut s = Session::jit();
    s.val(TOP_RETURN);
    s.val("g <- .Internal(bcClose(NULL, top_return, globalenv()))");
    let run = |s: &mut Session, src: &str, k: bool| {
        s.val(if k { "k <- TRUE" } else { "k <- FALSE" });
        s.run(src).unwrap()
    };
    for _ in 0..2 {
        for src in [".Internal(eval(top_return, globalenv(), NULL))", "g()"] {
            let (v, vis) = run(&mut s, src, true);
            assert!(same(&v, &reals(&[6.0])) && !vis, "{src}: {v:?} {vis}");
            let (v, vis) = run(&mut s, src, false);
            assert!(same(&v, &reals(&[7.0])) && vis, "{src}: {v:?} {vis}");
        }
    }
}

#[test]
fn subset_scalar_traces_inner_bracket2_of_nested_list_element() {
    let mut s = Session::new(Profile::Eval);
    let (console, out, _err) = robigo_rtcore::Console::capture();
    s.cx().replace_console(console);
    s.val("x <- list(c(10, 20, 30))");
    s.val(".Primitive('.primTrace')(.Primitive('[['))");
    assert_eq!(s.val("x[[1L]][[2L]]"), real(20.0));
    s.val(".Primitive('.primUntrace')(.Primitive('[['))");
    let printed = String::from_utf8(out.take()).unwrap();
    let trace_lines: Vec<&str> = printed.lines().filter(|l| l.starts_with("trace:")).collect();
    assert_eq!(trace_lines.len(), 2, "expected both outer and inner `[[` calls to be traced, got output:\n{printed}");
}
