// (robigo-rt built without its `jit` feature has no native tier to test)
#![cfg(feature = "jit")]
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rt::Profile;
use robigo_rt::native_jit::{self, Config};

fn jit_session(cfg: Config) -> Session {
    let mut s = Session::new(Profile::Bc);
    native_jit::set_config(s.cx(), cfg);
    s
}

fn eager_verify_cfg() -> Config {
    Config { eager: true, verify: true, ..Config::default() }
}

/// True when `ROBIGO_MATERIALIZE=1` is set in the process environment (under
/// which native closure compilation is intentionally bypassed).
fn materialize_env() -> bool {
    std::env::var("ROBIGO_MATERIALIZE").is_ok_and(|v| v == "1")
}

#[test]
fn zero_startup_engine_overhead() {
    let mut s = Session::new(Profile::Bc);
    assert_eq!(s.val("1 + 1"), real(2.0));
    // Evaluating cold expressions must never lazily allocate the Cranelift JITModule.
    assert!(s.cx().ext::<native_jit::Engine>().is_none());
}

#[test]
fn compiled_code_keys_on_the_numeric_policy() {
    use robigo_rtcore::NumericPolicy::{Exact, Fast};
    let mut s = jit_session(eager_verify_cfg());
    s.val("f <- function(n) { k <- 0L; t <- 0; while (k < n) { k <- k + 1L; t <- t + k * 0.5 }; t }");
    let compiled = |s: &mut Session| {
        let st = native_jit::stats(s.cx());
        st.loops_compiled + st.closures_compiled
    };
    let entries = |s: &mut Session| {
        let st = native_jit::stats(s.cx());
        st.loop_entries + st.closure_entries
    };
    assert_eq!(s.val("f(100L)"), real(2525.0));
    let exact = compiled(&mut s);
    assert!(exact >= 1);
    assert_eq!(s.val("f(100L)"), real(2525.0));
    assert_eq!(compiled(&mut s), exact, "reused under the same policy");
    s.cx().switch_numeric_policy_for_tests(Fast);
    assert_eq!(s.val("f(100L)"), real(2525.0));
    let fast = compiled(&mut s);
    assert!(fast > exact, "exact's code ran under fast");
    let e = entries(&mut s);
    assert_eq!(s.val("f(100L)"), real(2525.0));
    assert_eq!(compiled(&mut s), fast, "reused under the same policy");
    assert!(entries(&mut s) > e, "fast's code ran");
    s.cx().switch_numeric_policy_for_tests(Exact);
    assert_eq!(s.val("f(100L)"), real(2525.0));
    assert_eq!(compiled(&mut s), fast, "exact's code again, not fast's and not a new compile");
}

#[test]
fn hot_while_and_repeat_loops() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        f <- function(n) {
            k <- 0L
            s <- 0L
            while (k < n) {
                k <- k + 1L
                s <- s + k
            }
            s
        }
        f(100L)
    "#;
    assert_eq!(jit.val(code), int(5050));
    assert_eq!(jit.val(code), vm.val(code));
    // Pure scalar closures containing `while` loops now compile as whole native
    // closures (`closures_compiled`), bypassing the VM loop tier; check that
    // native code ran, and separately exercise the loop tier via a top-level loop.
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 1 || st.closures_compiled >= 1);
    assert!(st.loop_entries >= 1 || st.closure_entries >= 1);

    let top_while = r#"
        k <- 0L
        s <- 0L
        while (k < 100L) {
            k <- k + 1L
            s <- s + k
        }
        s
    "#;
    assert_eq!(jit.val(top_while), int(5050));
    assert_eq!(jit.val(top_while), vm.val(top_while));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 1);
    assert!(native_jit::stats(jit.cx()).loop_entries >= 1);

    let rep = r#"
        g <- function(n) {
            k <- 0L
            s <- 0
            repeat {
                k <- k + 1L
                s <- s + k * 0.5
                if (k >= n) break
            }
            s
        }
        g(100L)
    "#;
    assert_eq!(jit.val(rep), real(2525.0));
    assert_eq!(jit.val(rep), vm.val(rep));
}

#[test]
fn hot_for_loop_and_nested_loops() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        h <- function(n) {
            s <- 0L
            for (i in 1:n) {
                k <- 0L
                while (k < 10L) {
                    k <- k + 1L
                }
                s <- s + k
            }
            s
        }
        h(50L)
    "#;
    assert_eq!(jit.val(code), int(500));
    assert_eq!(jit.val(code), vm.val(code));
}

#[test]
fn vector_subset_and_subassign_and_length() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        run_vec <- function(n) {
            x <- .Internal(vector("double", n))
            for (i in 1:n) {
                x[i] <- i * 0.5
            }
            s <- 0
            m <- length(x)
            for (i in 1:m) {
                s <- s + x[i]
            }
            s
        }
        run_vec(200L)
    "#;
    assert_eq!(jit.val(code), real(10050.0));
    assert_eq!(jit.val(code), vm.val(code));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 2);
}

#[test]
fn subassign_floor_arithmetic() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    // GNU R 4.6.2: negatives require floor division, zero and NA indices
    // leave y unchanged. NA_INTEGER (i32::MIN) with -1 must never reach sdiv.
    let setup = r#"
        a <- c(5L, 5L, -5L, 5L, -5L, 5L, NA_integer_, 5L)
        b <- c(3L, 3L, 3L, -3L, -3L, 0L, -1L, NA_integer_)
    "#;
    jit.val(setup);
    vm.val(setup);
    for (op, expected) in [("%%", vec![0, 5, 4, 0, 3, 2]), ("%/%", vec![0, 4, 0, 0, 5, 0])] {
        let code = format!(
            r#"
            y <- .Internal(vector("integer", 6L))
            for (i in 1:8) y[(a[i] {op} b[i]) + 4L] <- i
            y
        "#
        );
        let before = native_jit::stats(jit.cx());
        assert_eq!(jit.val(&code), Val::Int(expected));
        assert_eq!(jit.val("y"), vm.val(&code));
        let after = native_jit::stats(jit.cx());
        assert!(after.loop_entries > before.loop_entries, "{op}: {after:?}");
        assert!(after.loop_deopts > before.loop_deopts, "{op}: {after:?}");
    }
}

#[test]
fn subassign_floor_arithmetic_guards() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    for op in ["%%", "%/%"] {
        let code = format!(
            r#"
            f <- function() {{
                y <- .Internal(vector("integer", 8L))
                for (i in 1:16) y[((i - 1L) {op} 4L) + 1L] <- i
                y
            }}
            f()
        "#
        );
        let before = native_jit::stats(jit.cx());
        assert_eq!(jit.val(&code), vm.val(&code));
        let after = native_jit::stats(jit.cx());
        assert!(after.loop_entries > before.loop_entries, "{op}: {after:?}");
        if std::env::var("ROBIGO_NO_INPLACE").as_deref() != Ok("1") {
            assert_eq!(after.loop_deopts, before.loop_deopts);
        }
        let doubles = code.replace("4L", "4.0");
        assert_eq!(jit.val(&doubles), vm.val(&doubles));
        // GNU R freezes these operators in existing bytecode. A fresh body
        // compiled under the shadow must use the replacement instead.
        let shadow = format!("`{op}` <- function(a, b) 6L; f()");
        assert_eq!(jit.val(&shadow), vm.val(&shadow));
        let fresh = code.replace("1:16", "1:15");
        let expected = Val::Int(vec![0, 0, 0, 0, 0, 0, 15, 0]);
        assert_eq!(jit.val(&fresh), expected);
        assert_eq!(vm.val(&fresh), expected);
    }
}

#[test]
fn guarded_math_closures() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    let code = r#"
        f <- function(n, x) if (n <= 1) sqrt(x) else f(n - 1, x)
        g <- function(n, x) if (n <= 1) log(x) else g(n - 1, x)
        f(5, 4) + g(5, 1)
    "#;
    assert_eq!(jit.val(code), real(2.0));
    assert_eq!(jit.val("f(5, 4) + g(5, 1)"), vm.val(code));
    if !materialize_env() {
        let st = native_jit::stats(jit.cx());
        assert!(st.closures_compiled >= 2 && st.closure_entries >= 2, "{st:?}");
    }
    for call in ["f(5, NA_real_)", "f(5, NaN)", "f(5, Inf)", "g(5, 0)"] {
        let bits = |v| match v {
            Val::Real(xs) => xs[0].to_bits(),
            _ => panic!("expected real result from {call}"),
        };
        assert_eq!(bits(jit.val(call)), bits(vm.val(call)), "{call}");
    }
    let warn = ".Internal(options(list(warn = 2L)))";
    jit.val(warn);
    vm.val(warn);
    for call in ["bad <- -1; f(5, bad)", "g(5, bad)", r#"f(5, "a")"#] {
        assert_eq!(jit.err(call), vm.err(call));
    }
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).closure_bails >= 2);
    }
    let shadow = r#"
        sqrt <- function(x) -x
        h <- function(n, x) if (n <= 1) sqrt(x) else h(n - 1, x)
        c(f(5, 4), h(5, 9))
    "#;
    assert_eq!(jit.val(shadow), Val::Real(vec![-4.0, -9.0]));
    assert_eq!(jit.val("c(f(5, 4), h(5, 9))"), vm.val(shadow));
}

#[test]
fn subassign_shared_vector_deopts_and_copies() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        f <- function() {
            a <- c(1, 2, 3, 4, 5)
            b <- a
            for (i in 1:5) {
                b[i] <- b[i] * 10
            }
            a[1] + a[5] + b[1] + b[5]
        }
        f()
    "#;
    // `a` must remain untouched (1 + 5 = 6), `b` becomes (10..50 -> 10 + 50 = 60).
    assert_eq!(jit.val(code), real(66.0));
    assert_eq!(jit.val(code), vm.val(code));
}

#[test]
fn subassign_respects_no_inplace() {
    let mut jit = jit_session(eager_verify_cfg());
    jit.cx().set_no_inplace(true);

    let code = r#"
        f <- function(n) {
            x <- .Internal(vector("double", n))
            for (i in 1:n) {
                x[i] <- i * 2.0
            }
            x[n]
        }
        f(50L)
    "#;
    assert_eq!(jit.val(code), real(100.0));
    // Under ROBIGO_NO_INPLACE=1, native subassign must deopt rather than mutate in place.
    assert!(native_jit::stats(jit.cx()).loop_deopts >= 1);
}

#[test]
fn deopt_on_integer_overflow_and_na_condition() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let ovf = r#"
        f <- function() {
            x <- 2147483640L
            for (i in 1:10) {
                x <- x + 1L
            }
            x
        }
        f()
    "#;
    assert_eq!(jit.val(ovf), int(NA));
    assert_eq!(jit.val(ovf), vm.val(ovf));
    assert!(native_jit::stats(jit.cx()).loop_deopts >= 1);

    let na_cond = r#"
        g <- function() {
            x <- 0
            for (i in 1:10) {
                x <- x + 1
                if (if (i == 5L) NA else FALSE) break
            }
            x
        }
        g()
    "#;
    assert_eq!(jit.err(na_cond), vm.err(na_cond));
}

#[test]
fn hot_self_recursive_fib_and_rebind_invalidation() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let fib_def = "fib <- function(n) if (n < 2) n else fib(n - 1) + fib(n - 2)";
    jit.val(fib_def);
    vm.val(fib_def);

    // Warm up and verify exact result for double and integer arguments.
    let call_dbl = "g <- function() { s <- 0; for (i in 1:5) s <- s + fib(18); s }; g()";
    assert_eq!(jit.val(call_dbl), real(2584.0 * 5.0));
    assert_eq!(jit.val(call_dbl), vm.val(call_dbl));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).closures_compiled >= 1);
        assert!(native_jit::stats(jit.cx()).closure_entries >= 1);
    }

    // NaN argument must bail cleanly and produce GNU R's exact error.
    assert_eq!(jit.err("fib(NA_real_)"), vm.err("fib(NA_real_)"));

    // Rebinding `fib` must immediately invalidate native self-recursion!
    jit.val("fib <- function(n) n + 100");
    vm.val("fib <- function(n) n + 100");
    assert_eq!(jit.val("fib(5)"), real(105.0));
    assert_eq!(jit.val("fib(5)"), vm.val("fib(5)"));
}

#[test]
fn materialize_bypasses_native_closures() {
    let mut jit = jit_session(eager_verify_cfg());
    robigo_rt::set_materialize(jit.cx(), true);

    jit.val("f <- function(x) if (x < 2) x else f(x - 1) + f(x - 2)");
    assert_eq!(jit.val("g <- function() { s <- 0; for (i in 1:5) s <- s + f(8); s }; g()"), real(21.0 * 5.0));
    assert_eq!(native_jit::stats(jit.cx()).closure_entries, 0);
}

#[test]
fn environment_mutation_invalidates_native_closure() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let setup = "h <- function(n) if (n < 2) n else h(n - 1) + h(n - 2)";
    jit.val(setup);
    vm.val(setup);

    // Compile `h` natively.
    let warm = "g <- function() { s <- 0; for (i in 1:5) s <- s + h(10); s }; g()";
    assert_eq!(jit.val(warm), real(55.0 * 5.0));
    assert_eq!(jit.val(warm), vm.val(warm));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).closures_compiled >= 1);
    }

    let mut_env = r#"
        e <- .Internal(new.env(TRUE, baseenv(), 29L))
        e$h <- function(n) n * 10
        environment(h) <- e
        h(5)
    "#;
    assert_eq!(jit.val(mut_env), real(70.0));
    assert_eq!(jit.val(mut_env), vm.val(mut_env));
}

#[test]
fn shadowed_builtin_invalidates_native_closure() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let def = r#"
        f <- function(n) if (n < 2) n else f(n - 1) + f(n - 2)
        run_it <- function() { s <- 0; for (i in 1:5) s <- s + f(8); s }
        run_it()
    "#;
    assert_eq!(jit.val(def), real(21.0 * 5.0));
    assert_eq!(jit.val(def), vm.val(def));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).closures_compiled >= 1);
    }

    // Shadowing `+` in `.GlobalEnv` after `f` is already byte-compiled: GNU R's
    // byte-code compiler lowers `+` to `ADD_OP` (without `BASEGUARD`), so both
    // the VM and Tier 1 native JIT continue to evaluate `f(3)` as `2.0`.
    let shadow = r#"
        `+` <- function(a, b) a * 10 - b
        f(3)
    "#;
    assert_eq!(jit.val(shadow), real(2.0));
    assert_eq!(jit.val(shadow), vm.val(shadow));
}

#[test]
fn locked_binding_write_is_not_swallowed() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        env_here <- function() .Internal(environment(NULL))
        f <- function() {
            x <- 0
            .Internal(lockBinding(quote(x), env_here()))
            for (i in 1:5) if (i > 1L) x <- x + 1
            x
        }
        f()
    "#;
    let err = jit.err(code);
    assert_eq!(err, vm.err(code));
    assert!(err.contains("locked binding"));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 1);
}

#[test]
fn inherited_vector_subassign_does_not_mutate_enclosing() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        x <- c(1, 2, 3, 4, 5)
        f <- function() {
            for (i in 1:5) {
                if (i == 3L) x[i] <- 88
            }
            x
        }
        local_x <- f()
        c(local_x[3], x[3])
    "#;
    assert_eq!(jit.val(code), vm.val(code));
    assert_eq!(jit.val("x[3]"), real(3.0));
}

#[test]
fn shadowed_operator_before_first_call_prevents_native_self_call() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        `-` <- function(a, b) 0
        fib <- function(n) if (n < 2) n else fib(n - 1) + fib(n - 2)
        g <- function() { s <- 0; for (i in 1:5) s <- s + fib(6); s }
        g()
    "#;
    assert_eq!(jit.val(code), real(0.0));
    assert_eq!(jit.val(code), vm.val(code));

    let restore = r#"
        `-` <- .Primitive("-")
        g()
    "#;
    assert_eq!(jit.val(restore), real(8.0 * 5.0));
    assert_eq!(jit.val(restore), vm.val(restore));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).closure_entries >= 1);
    }
}

#[test]
fn real_modulus_precision_loss_warning_deopts() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        .Internal(options(list(warn = 2L)))
        f <- function() {
            s <- 0
            for (i in 1:5) {
                x <- if (i == 4L) 1e20 else 7
                s <- x %% 3
            }
            s
        }
        f()
    "#;
    assert_eq!(jit.err(code), vm.err(code));
}

#[test]
fn toplevel_global_env_loops_and_locked_binding() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // Top-level scalar and vector-subassign loops in `R_GlobalEnv` (non-slot env).
    let code = r#"
        s <- 0
        for (i in 1:100) s <- s + i * 2
        x <- .Internal(vector("double", 50L))
        for (i in 1:50) x[i] <- i * 0.5
        s + x[1L] + x[50L]
    "#;
    let res = jit.val(code);
    assert_eq!(res, real(10100.0 + 0.5 + 25.0));
    assert_eq!(res, vm.val(code));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 2);
    if std::env::var("ROBIGO_NO_INPLACE").as_deref() != Ok("1") {
        assert_eq!(native_jit::stats(jit.cx()).loop_deopts, 0);
    }

    // Locked binding in `R_GlobalEnv` must raise R's error rather than silently mutating.
    let locked = r#"
        z <- 0L
        .Internal(lockBinding(quote(z), globalenv()))
        for (i in 1:5) if (i > 1L) z <- z + 1L
    "#;
    let err = jit.err(locked);
    assert!(err.contains("locked binding"), "unexpected error: {err}");
    assert_eq!(err, vm.err(locked));
}

#[test]
fn math1_and_abs_trunc_and_nan_warning_deopt() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        f <- function(n) {
            s <- 0
            for (i in 1:n) {
                x <- i * 1.25
                s <- s + sqrt(x) + floor(x) + ceiling(x) + abs(-x) + trunc(x) + exp(0.01 * i) + log(x) + log(x, 2) + sin(x) + cos(x)
            }
            s
        }
        f(20L)
    "#;
    assert_eq!(jit.val(code), vm.val(code));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 1);
    assert_eq!(native_jit::stats(jit.cx()).loop_deopts, 0);

    // `sqrt(-1)` inside a native loop must deopt so `options(warn = 2)` turns "NaNs produced" into an error.
    let warn_code = r#"
        .Internal(options(list(warn = 2L)))
        g <- function() {
            s <- 0
            for (i in 1:5) {
                v <- if (i == 4L) -1 else 4
                s <- s + sqrt(v)
            }
            s
        }
        g()
    "#;
    assert_eq!(jit.err(warn_code), vm.err(warn_code));
}

#[test]
fn nested_for_loops_and_mid_inner_deopt() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        f <- function(n) {
            x <- .Internal(vector("double", n + 1L))
            l <- .Internal(vector("logical", n))
            s <- 0
            for (step in 1:5) {
                for (i in 1:4) {
                    for (j in (i + 1L):n) {
                        l[j] <- (j %% 2L == 0L)
                        if (l[j]) s <- s + sqrt(i * j)
                    }
                    x[i + 1L] <- s
                }
            }
            x[5L] + i + j
        }
        f(8L)
    "#;
    assert_eq!(jit.val(code), vm.val(code));
    assert!(native_jit::stats(jit.cx()).loops_compiled >= 1);

    let deopt_inner = r#"
        g <- function() {
            acc <- 2147483645L
            cnt <- 0L
            for (i in 1:3) {
                for (j in 1:4) {
                    acc <- acc + 1L
                    cnt <- cnt + 1L
                }
            }
            c(cnt, i, j)
        }
        g()
    "#;
    assert_eq!(jit.val(deopt_inner), vm.val(deopt_inner));
    assert!(native_jit::stats(jit.cx()).loop_deopts >= 1);
}

#[test]
fn pure_closure_call_inside_loop_and_rebind_invalidation() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let code = r#"
        a <- function(i, j) 1 / ((i + j) * (i + j + 1) / 2 + i + 1)
        run <- function(n) {
            out <- .Internal(vector("double", n))
            for (i in 0:(n - 1L)) {
                s <- 0
                for (j in 0:(n - 1L)) s <- s + a(i, j)
                out[i + 1L] <- s
            }
            out[1L] + out[n]
        }
        # Warm `a` so it is bytecode-compiled before `run`'s loops compile.
        a(0L, 0L); a(1L, 1L)
        run(20L)
    "#;
    assert_eq!(jit.val(code), vm.val(code));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).loops_compiled >= 1);
        assert!(native_jit::stats(jit.cx()).closures_compiled >= 1);
    }

    // Rebinding `a` must immediately invalidate the compiled loop's direct call.
    let rebind = r#"
        a <- function(i, j) i + j
        run(10L)
    "#;
    assert_eq!(jit.val(rebind), vm.val(rebind));
}

#[test]
fn sol_review_soundness_regressions() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // S1: deferred VM stack reference (`x + { for (...) x[i] <- ...; x }`) must not mutate left operand in place.
    let s1 = r#"
        f1 <- function() {
            x <- .Internal(vector("double", 70L))
            for (k in 1:70) x[k] <- 0
            sum(x + { for (i in 1:70) if (i > 50L) x[i] <- 10; x })
        }
        f1()
    "#;
    let r1 = jit.val(s1);
    assert_eq!(r1, real(200.0));
    assert_eq!(r1, vm.val(s1));

    // S2: deopt in the body of the FINAL inner iteration (`idx == len`) and singleton `i:i` inner loop.
    let s2 = r#"
        f2 <- function() {
            acc <- 2147483646L
            cnt <- 0L
            for (i in 1:2) {
                for (j in 1:2) {
                    acc <- acc + 1L
                    cnt <- cnt + 1L
                }
            }
            c(cnt, i, j)
        }
        f2()
    "#;
    assert_eq!(jit.val(s2), vm.val(s2));

    let s2b = r#"
        f2b <- function() {
            acc <- 2147483646L
            cnt <- 0L
            for (i in 1:3) {
                for (j in i:i) {
                    acc <- acc + 1L
                    cnt <- cnt + 1L
                }
            }
            c(cnt, i, j)
        }
        f2b()
    "#;
    assert_eq!(jit.val(s2b), vm.val(s2b));

    // S3: nested loops sharing an induction variable must not corrupt the outer value.
    let s3 = r#"
        f3 <- function() {
            s <- 0L
            for (i in 1:3) {
                if (i < 3L) for (i in 1:2) s <- s + i
            }
            c(s, i)
        }
        f3()
    "#;
    assert_eq!(jit.val(s3), vm.val(s3));

    // S4: vector operand in compound BcAssign index expression must reject cleanly (no panic).
    let s4 = r#"
        f4 <- function() {
            x <- .Internal(vector("double", 10L))
            v <- c(1L, 2L)
            for (i in 1:5) x[i + v] <- 1
            x[3L]
        }
        f4()
    "#;
    assert_eq!(jit.val(s4), vm.val(s4));

    // S5: `1:i` evaluated in a hot loop without an inner `ForPrep` must not panic.
    let s5 = r#"
        f5 <- function() {
            s <- 0L
            for (i in 1:20) { 1:i; s <- s + i }
            s
        }
        f5()
    "#;
    let r5 = jit.val(s5);
    assert_eq!(r5, int(210));
    assert_eq!(r5, vm.val(s5));

    // S6: direct loop call to a closure with `...` formals must not bypass positional matching.
    let s6 = r#"
        dots_fn <- function(..., x) x + 1L
        dots_fn(x = 1L); dots_fn(x = 2L)
        f6 <- function() {
            s <- 0L
            for (i in 1:5) s <- s + dots_fn(i, 2L)
            s
        }
        f6()
    "#;
    assert_eq!(jit.err(s6), vm.err(s6));

    // S7: direct loop call whose call-site symbol or recursive `self_sym` is overwritten by an inner `for`.
    let s7 = r#"
        f7 <- function() {
            a <- function(x) x + 1L
            a(1L); a(2L)
            s <- 0L
            for (i in 1:3) {
                s <- s + a(i)
                for (a in 1:2) s <- s + a
            }
            s
        }
        f7()
    "#;
    assert_eq!(jit.err(s7), vm.err(s7));

    let s7b = r#"
        f7b <- function() {
            rec <- function(x) if (x <= 0L) 0L else x + rec(x - 1L)
            alias <- rec
            rec(2L); rec(2L)
            s <- 0L
            for (i in 1:3) {
                s <- s + alias(2L)
                for (rec in 1:2) s <- s + rec
            }
            s
        }
        f7b()
    "#;
    assert_eq!(jit.err(s7b), vm.err(s7b));

    let s8 = r#"
        f8 <- function(x) {
            for (i in 1L) NULL
            if (x > 100L) {
                n <- 0L
                for (j in 1:2) {
                    for (i in 1:4) {
                        n <- n + 1L
                        if (i == 2L) return(n)
                        n <- n + 10L
                    }
                    n <- n + 100L
                }
                n + 1000L
            } else {
                x + 1L
            }
        }
        f8(1L); f8(1L)
        f8(1000L)
    "#;
    assert_eq!(jit.val(s8), int(12));
    assert_eq!(jit.val(s8), vm.val(s8));

    let s8b = r#"
        f8b <- function() {
            for (j in 1:3) {
                for (i in 1:4) {
                    if (i == 2L) return(NULL)
                }
            }
            99L
        }
        f8b(); f8b()
    "#;
    assert_eq!(jit.val(s8b), vm.val(s8b));
}

#[test]
fn expanded_altrep_slice_deopt_and_mixed_for_var() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let s1 = r#"
        f_slice <- function() {
            x <- as.double(1001:1010)
            y <- .Internal(vector("double", 5L))
            for (k in 1:3) {
                y[1:4] <- x[1:2]
            }
            y
        }
        f_slice()
    "#;
    assert_eq!(jit.val(s1), vm.val(s1));

    let s2 = r#"
        f_mixed <- function() {
            xs <- .Internal(vector("double", 40L))
            for (k in 1:40) xs[k] <- k + 0.5
            s <- 0
            for (i in xs) {
                s <- s + i
                for (i in 1:3) s <- s + i
            }
            c(s, i)
        }
        f_mixed()
    "#;
    assert_eq!(jit.val(s2), vm.val(s2));
}

#[test]
fn nested_loop_context_break_next_not_elided() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // Inner `for` emits `Op::Loop` / `Op::LoopEnd` (`STARTLOOPCNTXT` / `ENDLOOPCNTXT`)
    // because `next()` / `break()` appear inside a call argument (`x[next()]`).
    // Native JIT must reject enclosing loops containing `Op::Loop` / `Op::LoopEnd`
    // so cold exits / deopts never resume without the inner `CTXT_LOOP` context.
    let next_in_idx = r#"
        f <- function(x) {
            for (i in 1L) NULL
            if (x > 100L) {
                n <- 0L
                for (j in 1:2) {
                    for (i in 1:4) {
                        n <- n + 1L
                        if (i == 2L) return(x[next()])
                        n <- n + 10L
                    }
                    n <- n + 100L
                }
                n
            } else {
                x + 1L
            }
        }
        f(1L); f(1L)
        f(1000L)
    "#;
    let st0 = native_jit::stats(jit.cx());
    let r_next = jit.val(next_in_idx);
    assert_eq!(r_next, int(268));
    assert_eq!(r_next, vm.val(next_in_idx));
    // Pin the loop-tier rejection itself: under `eager_verify_cfg()` the outer
    // `for (j in 1:2)` contains `Op::Loop`/`Op::LoopEnd` and must be rejected
    // rather than compiled with elided loop contexts.
    let st_next = native_jit::stats(jit.cx());
    assert!(st_next.loops_rejected > st0.loops_rejected, "st0={st0:?} st_next={st_next:?}");
    assert_eq!(st_next.closures_compiled, st0.closures_compiled, "st0={st0:?} st_next={st_next:?}");

    let break_in_idx = r#"
        g <- function(x) {
            for (i in 1L) NULL
            if (x > 100L) {
                n <- 0L
                for (j in 1:2) {
                    for (i in 1:4) {
                        n <- n + 1L
                        if (i == 2L) return(x[break()])
                        n <- n + 10L
                    }
                    n <- n + 100L
                }
                n
            } else {
                x + 1L
            }
        }
        g(1L); g(1L)
        g(1000L)
    "#;
    let r_break = jit.val(break_in_idx);
    assert_eq!(r_break, int(224));
    assert_eq!(r_break, vm.val(break_in_idx));
    let st_break = native_jit::stats(jit.cx());
    assert!(st_break.loops_rejected > st_next.loops_rejected, "st_next={st_next:?} st_break={st_break:?}");
    assert_eq!(st_break.closures_compiled, st_next.closures_compiled, "st_next={st_next:?} st_break={st_break:?}");

    // Also pin the closure-tier rejection: `while` emits no `Op::ForPrep`/
    // `Op::ForStep` and (under `Profile::Bc`) no `Op::TopLoop`, so every opcode
    // in `h` except `Op::Loop` / `Op::LoopEnd` is supported by `closures.rs`;
    // under `eager_verify_cfg()` `h` would compile as a native closure unless
    // the closure pre-filter rejects `Op::Loop` / `Op::LoopEnd`.
    let closure_loop_ctx = r#"
        h <- function(x) {
            n <- 0L
            i <- 0L
            while (i < 4L) {
                i <- i + 1L
                n <- n + 1L
                if (i == 2L) return(x + next())
                n <- n + 10L
            }
            n
        }
        caller <- function() {
            s <- 0L
            for (k in 1:5) s <- s + h(10L)
            s
        }
        caller()
    "#;
    let r_closure = jit.val(closure_loop_ctx);
    assert_eq!(r_closure, int(170));
    assert_eq!(r_closure, vm.val(closure_loop_ctx));
    let st_closure = native_jit::stats(jit.cx());
    assert_eq!(st_closure.closures_compiled, st_break.closures_compiled, "st_closure={st_closure:?}");
    assert_eq!(st_closure.closure_entries, st_break.closure_entries, "st_closure={st_closure:?}");

    let cold_exit_loop_ctx = r#"
        m <- function(flag) {
            s <- 0L
            for (i in 1:4) {
                if (flag) {
                    for (j in 1:2) s <- s + c(1L, 2L)[next()]
                    return(s)
                }
                s <- s + i
            }
            s
        }
        m(FALSE)
    "#;
    let r_cold = jit.val(cold_exit_loop_ctx);
    assert_eq!(r_cold, int(10));
    assert_eq!(r_cold, vm.val(cold_exit_loop_ctx));
    let st_cold = native_jit::stats(jit.cx());
    assert!(st_cold.loops_rejected > st_closure.loops_rejected, "st_cold={st_cold:?}");
}

#[test]
fn super_assign_list_subassign_respects_enclosing_env() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let with_enclosing = r#"
        outer_fn <- function() {
            l <- list(10L, 20L, 30L)
            inner <- function(l) {
                for (i in 1:3) {
                    l[[i]] <<- i
                }
                l
            }
            local_l <- inner(list(100L, 200L, 300L))
            c(l[[1]], l[[2]], l[[3]], local_l[[1]], local_l[[2]], local_l[[3]])
        }
        outer_fn()
    "#;
    assert_eq!(jit.val(with_enclosing), vm.val(with_enclosing));
    assert_eq!(jit.val(with_enclosing), Val::Int(vec![1, 2, 3, 100, 200, 300]));

    let before = native_jit::stats(jit.cx()).loops_compiled;
    let positive = r#"
        mk <- function() {
            acc <- list(0L, 0L, 0L)
            bump <- function(off) {
                for (i in 1:3) {
                    acc[[i]] <<- i + off
                }
                acc[[1]] + acc[[2]] + acc[[3]]
            }
            r1 <- bump(0L)
            r2 <- bump(10L)
            c(r1, r2, acc[[1]], acc[[2]], acc[[3]])
        }
        mk()
    "#;
    assert_eq!(jit.val(positive), vm.val(positive));
    assert_eq!(jit.val(positive), Val::Int(vec![6, 36, 11, 12, 13]));
    assert!(
        native_jit::stats(jit.cx()).loops_compiled > before,
        "expected enclosing `acc[[i]] <<- i` loop to JIT-compile"
    );

    let no_enclosing = r#"
        inner <- function(l) {
            for (i in 1:3) {
                l[[i]] <<- i
            }
        }
        environment(inner) <- baseenv()
        inner(list(100L, 200L, 300L))
    "#;
    assert_eq!(jit.err(no_enclosing), vm.err(no_enclosing));
}

#[test]
fn deferred_string_own_altrep_routes_through_rooted_tier_in_jit_loops() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    for sess in [&mut jit, &mut vm] {
        let cx = sess.cx();
        cx.scope(|cx, s| {
            let seq = s.capture(cx, |cx, o| cx.compact_intrange(10, 14, o)).unwrap();
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(seq, o)).unwrap();
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"ds_own")?.into()))).unwrap();
            let ge = s.root(cx, cx.global_env());
            cx.define_var(sym, ds, ge).unwrap();
        });
    }

    let compiled_then_deopt = r#"
        f_count <- function(x) {
            n <- 0L
            for (v in x) {
                n <- n + 1L
            }
            n
        }
        c(f_count(10:14), f_count(10:14), f_count(ds_own))
    "#;
    let st0 = native_jit::stats(jit.cx());
    assert_eq!(jit.val(compiled_then_deopt), Val::Int(vec![5, 5, 5]));
    assert_eq!(vm.val(compiled_then_deopt), Val::Int(vec![5, 5, 5]));
    let st1 = native_jit::stats(jit.cx());
    assert!(
        st1.loops_compiled > st0.loops_compiled,
        "expected `f_count(10:14)` to compile for CompactSeq: st0={st0:?} st1={st1:?}"
    );

    let reject_only = r#"
        f_count_ds <- function(x) {
            n <- 0L
            for (v in x) {
                n <- n + 1L
            }
            n
        }
        c(f_count_ds(ds_own), f_count_ds(ds_own))
    "#;
    assert_eq!(jit.val(reject_only), Val::Int(vec![5, 5]));
    assert_eq!(vm.val(reject_only), Val::Int(vec![5, 5]));
    let st2 = native_jit::stats(jit.cx());
    assert!(
        st2.loops_rejected > st1.loops_rejected,
        "expected `f_count_ds(ds_own)` to reject DeferredString: st1={st1:?} st2={st2:?}"
    );
    assert_eq!(st2.loops_compiled, st1.loops_compiled, "DeferredString loop must not compile: st1={st1:?} st2={st2:?}");

    // 3) Indexing and string iteration over `ds_own` match the VM.
    let code = r#"
        f_idx <- function(x) {
            out <- .Internal(vector("character", length(x)))
            for (i in 1:length(x)) {
                out[i] <- x[i]
            }
            out
        }
        f_iter <- function(x) {
            out <- ""
            for (s in x) {
                out <- .Internal(paste0(list(out, s, ","), NULL, FALSE))
            }
            out
        }
        r1 <- f_idx(ds_own)
        r2 <- f_idx(ds_own)
        r3 <- f_iter(ds_own)
        r4 <- f_iter(ds_own)
        c(r2[1], r2[2], r2[3], r2[4], r2[5], r4, as.character(length(ds_own)))
    "#;
    let jv = jit.val(code);
    let vv = vm.val(code);
    assert_eq!(jv, vv);
    assert_eq!(
        jv,
        Val::Str(vec![
            "10".into(),
            "11".into(),
            "12".into(),
            "13".into(),
            "14".into(),
            "10,11,12,13,14,".into(),
            "5".into(),
        ])
    );
}

/// Issue #1274 (item 2): `Code` instruction blobs must stay strictly immutable
/// after `code::build`, even as loops are promoted to hot or permanently
/// rejected in the per-isolate `FeedbackVector`.
#[test]
fn code_instruction_blobs_are_immutable_after_build() {
    let mut s = jit_session(Config::disabled());

    // Define three functions with `...` formals (so the closure JIT declines
    // and the loop tier handles them) and run them once with the native JIT
    // disabled so each closure caches its `Profile::Bc` `Code` object.
    s.val(
        r#"
        f_hot <- function(n, ...) {
            k <- 0L
            acc <- 0L
            while (k < n) {
                k <- k + 1L
                acc <- acc + k
            }
            acc
        }
        f_rej <- function(n, ...) {
            k <- 0L
            out <- NULL
            while (k < n) {
                k <- k + 1L
                out <- list(k, out)
            }
            k
        }
        f_hot(2L)
        f_rej(2L)
        "#,
    );

    let checksum = |s: &mut Session, name: &str| -> robigo_rt::code::InsChecksum {
        s.cx().scope(|cx, sc| {
            let sym = cx.install_rooted(sc, name.as_bytes()).unwrap();
            let g = sc.root(cx, cx.global_env());
            let out = sc.out(cx);
            let f = out.root();
            cx.find_var(sym, g, out).unwrap();
            robigo_rt::code::closure_ins_checksum(cx, f)
                .unwrap_or_else(|| panic!("expected cached Code on closure `{name}`"))
        })
    };

    let before_hot = checksum(&mut s, "f_hot");
    let before_rej = checksum(&mut s, "f_rej");

    native_jit::set_config(
        s.cx(),
        Config { loops: true, closures: false, eager: true, verify: true, ..Config::default() },
    );
    assert_eq!(s.val("f_hot(100L)"), int(5050));
    assert_eq!(s.val("f_hot(100L)"), int(5050));
    assert_eq!(s.val("f_rej(10L)"), int(10));
    assert_eq!(s.val("f_rej(10L)"), int(10));

    let st = native_jit::stats(s.cx());
    assert!(st.loops_compiled >= 1, "expected f_hot loop to compile: {st:?}");
    assert!(st.loop_entries >= 2, "expected f_hot loop to re-enter natively: {st:?}");
    assert!(st.loops_rejected >= 1, "expected f_rej loop to be rejected: {st:?}");
    assert_ne!(s.cx().native_hot_bloom(), 0, "expected hot loop bloom filter to be populated");
    assert!(
        robigo_rt::prims::state(s.cx()).feedback.has_hot_loop(before_hot.stamp),
        "expected f_hot stamp to be marked hot in FeedbackVector"
    );
    assert!(
        robigo_rt::prims::state(s.cx()).feedback.is_code_loops_rejected(before_rej.stamp),
        "expected f_rej stamp to be marked rejected in FeedbackVector"
    );

    // Instruction bytes of both Code objects must be bit-for-bit unchanged.
    assert_eq!(checksum(&mut s, "f_hot"), before_hot, "f_hot Code instruction blob was mutated!");
    assert_eq!(checksum(&mut s, "f_rej"), before_rej, "f_rej Code instruction blob was mutated!");
}

#[test]
fn op_not_s3_dispatch_side_effects_preserved_under_bytecode_and_jit() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let script = r#"
        hits <- 0L
        order_hash <- 0L
        `!.probe` <- function(x) {
            hits <<- hits + 1L
            order_hash <<- order_hash + hits * as.integer(unclass(x))
            !as.logical(unclass(x))
        }
        make_probe <- function(v) {
            x <- as.integer(v)
            class(x) <- "probe"
            x
        }
        run <- function(n) {
            acc <- 0L
            for (i in 1:n) {
                # Mix plain scalars and classed S3 operands through `!`.
                if (!FALSE) acc <- acc + 1L
                p <- make_probe(i)
                # Result deliberately discarded on odd iterations: side effect
                # of `!.probe` must still execute in exact order!
                if (i %% 2L == 1L) {
                    !p
                } else {
                    if (!p) acc <- acc + 10L
                }
            }
            acc
        }
        a1 <- run(20L)
        a2 <- run(5L)
        c(a1, a2, hits, order_hash)
    "#;
    let jv = jit.val(script);
    let vv = vm.val(script);
    assert_eq!(jv, vv);
    // sum_{i=1..20} i*i = 2870; then hits 21..25 with i=1..5: 21*1+22*2+23*3+24*4+25*5 = 355; total 3225
    assert_eq!(jv, Val::Int(vec![20, 5, 25, 3225]));
}

/// Issue #1238: arming `FRONT_END_EVENTS` on an isolate (as `boot::begin` does
/// for embedded `libR.so` sessions) must not read as a pending interrupt or
/// prevent native loops from compiling and running without deopts when no host
/// `R_ProcessEvents` callback is active.
#[test]
fn armed_front_end_events_does_not_bail_native_loops() {
    let mut s = jit_session(eager_verify_cfg());
    s.cx().arm_front_end_events();
    assert!(!s.cx().has_pending_interrupt());
    assert!(!s.cx().has_front_end_events());

    let val = s.val(
        r#"
        f <- function(n) {
            s <- 0
            for (i in 1:n) s <- s + i * 2
            s
        }
        f(10000L)
        "#,
    );
    assert_eq!(val, Val::Real(vec![100010000.0]));
    let st = robigo_rt::native_jit::stats(s.cx());
    assert!(st.loops_compiled >= 1, "loop must compile with FRONT_END_EVENTS armed: {st:?}");
    assert!(st.loop_entries >= 1, "loop must enter native code: {st:?}");
    assert_eq!(st.loop_deopts, 0, "loop must not deopt on poll checks without an active callback: {st:?}");
}

#[test]
fn compile_counters_and_categorized_rejections() {
    use robigo_rt::native_jit::RejectReason;

    let mut rej = jit_session(eager_verify_cfg());
    let _ = rej.val(
        r#"
        f_const <- function(n, ...) {
            s <- ""
            for (i in 1:n) s <- "abc"
            s
        }
        f_const(10L)
        "#,
    );
    assert!(rej.cx().ext::<native_jit::Engine>().is_none(), "rejection-only session must not allocate Engine");
    let sr = native_jit::stats(rej.cx());
    assert_eq!(sr.loops_compiled, 0);
    assert_eq!(sr.total_code_bytes, 0);
    assert!(sr.loops_rejected >= 1, "expected loop rejection: {sr:?}");
    assert!(
        sr.loop_rejections[RejectReason::UnsupportedConst as usize] >= 1,
        "expected UnsupportedConst rejection: {sr:?}"
    );
    let sum_loop_rej: u64 = sr.loop_rejections.iter().sum();
    assert_eq!(sum_loop_rej, sr.loops_rejected, "loop rejection buckets must sum to loops_rejected: {sr:?}");

    let mut s = jit_session(eager_verify_cfg());
    let out = s.val(
        r#"
        fib <- function(n) {
            if (n < 2L) n else fib(n - 1L) + fib(n - 2L)
        }
        sum_loop <- function(n, ...) {
            acc <- 0
            for (i in 1:n) acc <- acc + i
            acc
        }
        tiny_pure <- function(x) x + 1
        c(fib(10L), sum_loop(100L), tiny_pure(5), tiny_pure(6))
        "#,
    );
    assert_eq!(out, Val::Real(vec![55.0, 5050.0, 6.0, 7.0]));
    let st = native_jit::stats(s.cx());
    assert!(st.loops_compiled >= 1, "expected loop compile: {st:?}");
    if !materialize_env() {
        assert!(st.closures_compiled >= 1, "expected closure compile: {st:?}");
    }
    assert!(st.total_code_bytes > 0, "expected non-zero total_code_bytes: {st:?}");
    assert!(st.analyze_ns > 0, "expected non-zero analyze_ns: {st:?}");
    assert!(st.clif_build_ns > 0, "expected non-zero clif_build_ns: {st:?}");
    assert!(st.codegen_ns > 0, "expected non-zero codegen_ns: {st:?}");
    assert!(st.finalize_ns > 0, "expected non-zero finalize_ns: {st:?}");
    assert_eq!(st.total_compile_ns(), st.analyze_ns + st.clif_build_ns + st.codegen_ns + st.finalize_ns);
    let sum_l: u64 = st.loop_rejections.iter().sum();
    let sum_c: u64 = st.closure_rejections.iter().sum();
    assert_eq!(sum_l, st.loops_rejected, "loop buckets mismatch: {st:?}");
    assert_eq!(sum_c, st.closures_rejected, "closure buckets mismatch: {st:?}");
}

#[test]
fn safepoint_epoch_code_retirement_and_budget_protection() {
    use robigo_heap::Safepoint;
    use robigo_rt::framestate::{self, ActiveNativeFrame, ActiveNativeGuard, NativeCodeKind};

    let mut cfg = eager_verify_cfg();
    cfg.budget_bytes = 2048;
    let mut s = jit_session(cfg);

    let mut total_expected = 0.0f64;
    for k in 1..=12 {
        let code =
            format!("f{k} <- function(n, ...) {{ acc <- 0; for (i in 1:n) acc <- acc + i * {k}; acc }}; f{k}(40L)");
        let expected = (40.0 * 41.0 / 2.0) * (k as f64);
        assert_eq!(s.val(&code), real(expected));
        total_expected += expected;
    }
    assert!(total_expected > 0.0);

    // Force a safepoint to drain any remaining retired generations.
    native_jit::request_reclaim(s.cx());
    s.cx().safepoint(Safepoint::Entry).unwrap();

    let st = native_jit::stats(s.cx());
    assert!(st.loops_compiled >= 12, "expected >= 12 compiled loops: {st:?}");
    assert!(st.reclaimed_generations >= 1, "expected retired generations to be reclaimed: {st:?}");
    assert!(st.reclaimed_code_bytes > 0, "expected reclaimed_code_bytes > 0: {st:?}");
    assert_eq!(st.retired_code_bytes, 0, "all retired generations should drain at quiescent safepoint: {st:?}");
    assert!(
        st.live_code_bytes < st.total_code_bytes,
        "live_code_bytes ({}) must be strictly below total_code_bytes ({}) after retirement",
        st.live_code_bytes,
        st.total_code_bytes
    );

    // Previously evicted function `f1` still executes with bit-identical results.
    assert_eq!(s.val("f1(40L)"), real(40.0 * 41.0 / 2.0));
    // Start Image snapshot-blocking policy remains intact for `Engine`.
    const {
        assert!(<native_jit::Engine as robigo_rtcore::PersistExt>::BLOCKS_SNAPSHOT);
    }
    let snap = s.cx().snapshot_image(
        &robigo_heap::image::Spec::new([0u8; 32], [0u8; 16], robigo_rtcore::NumericPolicy::Exact),
        &robigo_heap::image::RebuiltAdmit::default(),
        &[],
        &[],
        |_, _| {},
    );
    assert!(
        matches!(snap, Err(robigo_rtcore::SnapshotError::BlockingExtension(_))),
        "expected BlockingExtension from Engine, got {snap:?}"
    );

    let mut cfg2 = eager_verify_cfg();
    cfg2.budget_bytes = 1024;
    let mut s2 = jit_session(cfg2);
    assert_eq!(s2.val("g1 <- function(n, ...) { a <- 0; for (i in 1:n) a <- a + i; a }; g1(30L)"), real(465.0));
    let reg = framestate::registry(s2.cx()).expect("FrameStateRegistry populated");
    let first_meta_idx = (0..reg.native_count() as u32)
        .find(|&i| reg.meta_by_index(i).is_some())
        .expect("g1's loop meta must be registered");
    let first_meta_ptr = reg.meta_by_index(first_meta_idx).expect("first meta live");
    #[allow(unsafe_code)]
    // SAFETY: `first_meta_ptr` is live right after compiling `g1`.
    let first_start_pc = unsafe { (*first_meta_ptr).start_pc };
    assert!(reg.lookup_native_pc(first_start_pc).is_some(), "first PC range must resolve before retirement");

    {
        let reg = framestate::registry(s2.cx()).expect("FrameStateRegistry");
        let pin = reg.pin_pc_maps();
        assert_eq!(s2.val("g2 <- function(n, ...) { b <- 0; for (i in 1:n) b <- b + i * 2; b }; g2(30L)"), real(930.0));
        assert_eq!(
            s2.val("g3 <- function(n, ...) { c <- 0; for (i in 1:n) c <- c + i * 3; c }; g3(30L)"),
            real(1395.0)
        );
        native_jit::request_reclaim(s2.cx());
        s2.cx().safepoint(Safepoint::Entry).unwrap();

        let reg_pinned = framestate::registry(s2.cx()).expect("FrameStateRegistry");
        assert!(reg_pinned.meta_by_index(first_meta_idx).is_some(), "pinned meta must not be freed");
        assert!(reg_pinned.lookup_native_pc(first_start_pc).is_some(), "pinned PC map must still resolve");
        drop(pin);
    }
    native_jit::request_reclaim(s2.cx());
    s2.cx().safepoint(Safepoint::Entry).unwrap();
    let st2 = native_jit::stats(s2.cx());
    assert!(st2.reclaimed_generations >= 1, "retired generation must reclaim once unpinned: {st2:?}");
    let reg_after = framestate::registry(s2.cx()).expect("FrameStateRegistry");
    assert!(reg_after.meta_by_index(first_meta_idx).is_none(), "reclaimed generation's NativeCodeMeta must be freed");
    assert!(
        reg_after.lookup_native_pc(first_start_pc).is_none_or(|r| r.meta_idx != first_meta_idx),
        "reclaimed generation's PC range must be removed from lookup slab"
    );

    let mut cfg3 = eager_verify_cfg();
    cfg3.budget_bytes = 1024;
    let mut s3 = jit_session(cfg3);
    assert_eq!(s3.val("h1 <- function(n, ...) { a <- 0; for (i in 1:n) a <- a + i; a }; h1(30L)"), real(465.0));
    let reg3 = framestate::registry(s3.cx()).expect("FrameStateRegistry populated");
    let h1_meta_idx = (0..reg3.native_count() as u32)
        .find(|&i| reg3.meta_by_index(i).is_some())
        .expect("h1's loop meta must be registered");
    let h1_meta_ptr = reg3.meta_by_index(h1_meta_idx).expect("h1 meta live");
    #[allow(unsafe_code)]
    // SAFETY: `h1_meta_ptr` is live right after compiling `h1`.
    let h1_start_pc = unsafe { (*h1_meta_ptr).start_pc };
    let deopt_pc = 0u32;
    let active = ActiveNativeFrame {
        prev: std::ptr::null(),
        meta_idx: h1_meta_idx,
        kind: NativeCodeKind::Loop,
        code_stamp: 0,
        entry_pc: h1_start_pc,
        initial_depth: 100,
        depth_budget_ptr: std::ptr::null(),
        deopt_pc_ptr: std::ptr::addr_of!(deopt_pc),
    };
    {
        // SAFETY: `active` stays pinned on stack until `frame_guard` drops.
        #[allow(unsafe_code)]
        let frame_guard = unsafe { ActiveNativeGuard::push_on(s3.cx(), &active) };
        assert_eq!(s3.val("h2 <- function(n, ...) { b <- 0; for (i in 1:n) b <- b + i * 2; b }; h2(30L)"), real(930.0));
        native_jit::request_reclaim(s3.cx());
        s3.cx().safepoint(Safepoint::Entry).unwrap();
        let reg_active = framestate::registry(s3.cx()).expect("FrameStateRegistry");
        assert!(reg_active.meta_by_index(h1_meta_idx).is_some(), "active stack frame must protect its generation");
        assert!(reg_active.lookup_native_pc(h1_start_pc).is_some(), "active stack PC map must still resolve");
        drop(frame_guard);
    }
    // Once unwound, compiling fresh functions evicts and reclaims h1's generation.
    assert_eq!(s3.val("h3 <- function(n, ...) { c <- 0; for (i in 1:n) c <- c + i * 3; c }; h3(30L)"), real(1395.0));
    assert_eq!(s3.val("h4 <- function(n, ...) { d <- 0; for (i in 1:n) d <- d + i * 4; d }; h4(30L)"), real(1860.0));
    native_jit::request_reclaim(s3.cx());
    s3.cx().safepoint(Safepoint::Entry).unwrap();
    let reg3_after = framestate::registry(s3.cx()).expect("FrameStateRegistry");
    assert!(reg3_after.meta_by_index(h1_meta_idx).is_none(), "unwound generation's NativeCodeMeta must be freed");
    assert!(
        reg3_after.lookup_native_pc(h1_start_pc).is_none_or(|r| r.meta_idx != h1_meta_idx),
        "unwound generation's PC range must be removed from lookup slab"
    );
}

#[test]
fn complex_scalars_in_native_loops_and_mandelbrot() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let script = r#"
        lim <- 2
        iter <- 50
        mb_inner <- function(n) {
            total <- 0L
            for (y in 0:(n - 1L)) {
                for (x in 0:(n - 1L)) {
                    c <- 2 * x / n - 1.5 + 1i * (2 * y / n - 1)
                    z <- 0 + 0i
                    i <- 0L
                    while (i < iter && abs(z) <= lim) {
                        z <- z * z + c
                        i <- i + 1L
                    }
                    total <- total + as.integer(abs(z) <= lim)
                }
            }
            total
        }
        esc <- function(c, n) {
            z <- 0i
            for (i in 1:n) z <- z * z + c
            c(Re(z), Im(z))
        }
        mix <- function(n, a, b) {
            z <- 1i
            s <- 0
            for (i in 1:n) {
                z <- z * a + b - i
                z <- -z + 2L * z
                s <- s + abs(z)
            }
            c(Re(z), Im(z), s)
        }
        t1 <- function(n) {
            for (i in 1:n) {
                q <- i * (1 + 2i)
                q <- q - 1
            }
            c(Re(q), Im(q))
        }
        ovf <- function(n) {
            z <- 0i
            for (i in 1:n) z <- z + 1e308 * (1 + 1i)
            c(Re(z), Im(z))
        }
        r_mb <- mb_inner(12L)
        r_esc1 <- esc(0.1 + 0.1i, 30L)
        r_esc2 <- esc(1 + 1i, 5L)
        r_esc_inf <- esc(1 + 1i, 12L)
        r_esc_nan <- esc(1 + 1i, 40L)
        r_esc_na <- esc(0i + NA_real_, 3L)
        r_mix1 <- mix(10L, 0.5, 1)
        r_mix2 <- mix(10L, 2i, 1L)
        r_mix_na1 <- mix(10L, 0.5, NA_integer_)
        r_mix_na2 <- mix(3L, NA_real_, 1)
        r_t1 <- t1(7L)
        r_ovf1 <- ovf(1L)
        r_ovf2 <- ovf(2L)
        r_ovf3 <- ovf(3L)
        c(
            as.double(r_mb),
            r_esc1[1L], r_esc1[2L],
            r_esc2[1L], r_esc2[2L],
            r_esc_inf[1L], r_esc_inf[2L],
            r_esc_nan[1L], r_esc_nan[2L],
            r_esc_na[1L], r_esc_na[2L],
            r_mix1[1L], r_mix1[2L], r_mix1[3L],
            r_mix2[1L], r_mix2[2L], r_mix2[3L],
            r_mix_na1[1L], r_mix_na1[2L], r_mix_na1[3L],
            r_mix_na2[1L], r_mix_na2[2L], r_mix_na2[3L],
            r_t1[1L], r_t1[2L],
            r_ovf1[1L], r_ovf1[2L],
            r_ovf2[1L], r_ovf2[2L],
            r_ovf3[1L], r_ovf3[2L]
        )
    "#;

    let jit_val = jit.val(script);
    let vm_val = vm.val(script);
    match (&jit_val, &vm_val) {
        (Val::Real(jv), Val::Real(vv)) => {
            assert_eq!(jv.len(), vv.len(), "result length mismatch");
            for (idx, (a, b)) in jv.iter().zip(vv.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "bit mismatch at index {idx}: jit={a} ({:#x}) vs vm={b} ({:#x})",
                    a.to_bits(),
                    b.to_bits()
                );
            }
        }
        _ => panic!("expected Real vectors, got jit={jit_val:?}, vm={vm_val:?}"),
    }

    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 5, "expected complex loops to compile natively: {st:?}");
    assert!(st.loop_entries >= 5, "expected complex loops to execute natively: {st:?}");
}

#[test]
fn bitwise_ops_and_for_seq_length_in_native_loops() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let setup = r#"
        .Internal(assign("bitwAnd", function(a, b) .Internal(bitwiseAnd(a, b)), baseenv(), FALSE))
        .Internal(assign("bitwNot", function(a) .Internal(bitwiseNot(a)), baseenv(), FALSE))
        .Internal(assign("bitwOr", function(a, b) .Internal(bitwiseOr(a, b)), baseenv(), FALSE))
        .Internal(assign("bitwXor", function(a, b) .Internal(bitwiseXor(a, b)), baseenv(), FALSE))
        .Internal(assign("bitwShiftL", function(a, n) .Internal(bitwiseShiftL(a, n)), baseenv(), FALSE))
        .Internal(assign("bitwShiftR", function(a, n) .Internal(bitwiseShiftR(a, n)), baseenv(), FALSE))
        .Internal(assign("seq.default", function(from = 1, to = 1, by = ((to - from)/(length.out - 1)),
            length.out = NULL, along.with = NULL, ...) {
            if (!is.null(along.with)) return(seq_along(along.with))
            if (!is.null(length.out)) return(seq_len(as.integer(ceiling(length.out))))
            seq_len(as.integer(from))
        }, baseenv(), FALSE))
        .Internal(assign("seq", function(...) UseMethod("seq"), baseenv(), FALSE))
        .Internal(lockEnvironment(baseenv(), FALSE))
        0L
    "#;
    assert_eq!(jit.val(setup), int(0));
    assert_eq!(vm.val(setup), int(0));

    let bitw_defs = r#"
        f <- function(n) {
            s <- 0L; a <- 0L
            for (i in 1:n) {
                a <- bitwShiftL(a, 1) + (i %% 3L == 0L)
                s <- bitwXor(s, a)
                t <- bitwAnd(s, 1023L)
                u <- bitwShiftR(s, 2)
                s <- bitwOr(t, u)
                if (a > 1000L) a <- 0L
            }
            c(as.double(s), as.double(a))
        }
        f_poly <- function(n) {
            s <- 0L; a <- 0L
            for (i in 1:n) {
                a <- bitwShiftL(a, 1) + (i %% 3L == 0L)
                s <- bitwXor(s, a)
                if (a > 1000L) a <- 0
            }
            c(as.double(s), as.double(a))
        }
        g <- function(x, y) {
            out <- .Internal(vector("integer", length(x)))
            for (i in 1:length(x)) out[i] <- bitwAnd(x[i], y[i])
            out
        }
        h <- function(n, s) {
            r <- .Internal(vector("integer", n))
            for (i in 1:n) r[i] <- bitwShiftL(1L, s + i)
            r
        }
        nots <- function(x) {
            out <- .Internal(vector("integer", length(x)))
            for (i in seq_along(x)) out[i] <- bitwShiftR(bitwNot(x[i]), 4L)
            out
        }
        0L
    "#;
    assert_eq!(jit.val(bitw_defs), int(0));
    assert_eq!(vm.val(bitw_defs), int(0));
    for expr in [
        "f(200L)",
        "f(5L)",
        "f_poly(200L)",
        "g(1:20, 20:1)",
        "g(c(5, NA, 7.9, -1, 2^31 - 1), c(3, 1, 3, 2, 1))",
        "h(10L, 0L)",
        "h(10L, 20L)",
        "h(40L, -3L)",
        "nots(c(0L, 1L, -1L, NA_integer_, 1024L))",
    ] {
        assert_eq!(jit.val(expr), vm.val(expr), "mismatch on {expr}");
    }
    let st_bitw = native_jit::stats(jit.cx());
    let min_bitw_loops = if std::env::var("ROBIGO_NO_INPLACE").as_deref() == Ok("1") { 1 } else { 4 };
    assert!(st_bitw.loops_compiled >= min_bitw_loops, "expected bitwise loops to compile natively: {st_bitw:?}");
    assert!(st_bitw.loop_entries >= min_bitw_loops, "expected bitwise loops to execute natively: {st_bitw:?}");

    // Edge cases: overflow warning and logical error must match VM identically.
    let warn_script = r#"
        w <- function(n) {
            r <- 0
            big <- 2^31 - 20
            for (i in 1:n) r <- r + bitwAnd(big + i, 1L)
            r
        }
        w(30L)
    "#;
    let (Val::Real(jw), Val::Real(vw)) = (jit.val(warn_script), vm.val(warn_script)) else {
        panic!("expected Real from warn_script");
    };
    assert_eq!(jw.len(), 1);
    assert_eq!(vw.len(), 1);
    assert_eq!(jw[0].to_bits(), vw[0].to_bits());

    // 2. ForSeqLength loops: `seq_along`, `seq.int`, `seq(length=)`, `seq(length.out=)`, `seq(along.with=)`.
    let prev_compiled = native_jit::stats(jit.cx()).loops_compiled;
    let prev_entries = native_jit::stats(jit.cx()).loop_entries;
    let seq_script = r#"
        s_along <- function(x) {
            acc <- 0
            for (k in 1:3) {
                for (i in seq_along(x)) acc <- acc + x[i]
            }
            acc
        }
        s_len <- function(n) {
            acc <- 0L
            for (k in 1:3) {
                for (i in seq(length = n)) acc <- acc + i
            }
            acc
        }
        s_len_out <- function(n) {
            acc <- 0L
            for (k in 1:3) {
                for (i in seq(length.out = n)) acc <- acc + i
            }
            acc
        }
        s_along_with <- function(x) {
            acc <- 0
            for (k in 1:3) {
                for (i in seq(along.with = x)) acc <- acc + x[i]
            }
            acc
        }
        s_seq_int <- function(n) {
            acc <- 0L
            for (k in 1:3) {
                for (i in seq.int(n)) acc <- acc + i
            }
            acc
        }
        v <- as.double(1:30)
        c(
            s_along(v),
            s_along(.Internal(vector("double", 0L))),
            as.double(s_len(30L)),
            as.double(s_len(0L)),
            as.double(s_len_out(30L)),
            as.double(s_len_out(2.9)),
            s_along_with(v),
            as.double(s_seq_int(30L))
        )
    "#;
    assert_eq!(jit.val(seq_script), vm.val(seq_script));
    let st_seq = native_jit::stats(jit.cx());
    assert!(
        st_seq.loops_compiled >= prev_compiled + 5,
        "expected all 5 ForSeqLength loops to compile natively (before={prev_compiled}, after={:?})",
        st_seq
    );
    assert!(
        st_seq.loop_entries >= prev_entries + 5,
        "expected ForSeqLength loops to execute natively (before={prev_entries}, after={:?})",
        st_seq
    );

    // Local S3 `seq.default` override must invalidate the native `seq` fast path.
    let s3_override = r#"
        f_override <- function(n) {
            seq.default <- function(...) 101L:103L
            acc <- 0L
            for (k in 1:2) {
                for (i in seq(length = n)) acc <- acc + i
            }
            acc
        }
        f_override(5L)
    "#;
    assert_eq!(jit.val(s3_override), vm.val(s3_override));
    assert_eq!(jit.val(s3_override), int(612));
}

/// Issue #380: single-expression guarded vector fusion (`exp(x) * 2 + y`,
/// `(x * 2 + y) / (1 + abs(x - y))`, `sqrt(x) * exp(-y / 1e6) + log1p(x)`,
/// `abs(x) * 2 - y`) must compile and run natively with zero intermediate
/// temporaries while preserving exact bit-for-bit NaN payloads, base-builtin
/// guards, attribute/recycling fallback, and left-to-right warning-handler
/// ordering.
#[test]
fn single_expression_guarded_vector_fusion_matches_vm_and_preserves_warnings() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let script = r#"
        f_chain <- function(x, y) {
            a <- exp(x) * 2 + y
            b <- (x * 2 + y) / (1 + abs(x - y))
            c1 <- sqrt(x) * exp(-y / 1e6) + log1p(x)
            d <- abs(x) * 2 - y
            a + b + c1 + d
        }
        n <- 256L
        x <- as.double(1:n) / 13
        y <- as.double(n:1) / 17
        # Exercise NaN/NA_real_ payload preservation without triggering domain warnings.
        x[5L] <- NA_real_
        y[5L] <- 0 / 0
        x[6L] <- 0 / 0
        y[6L] <- NA_real_
        x[7L] <- 0.0
        y[7L] <- -0.0
        f_chain(x, y)
    "#;
    let jv = jit.val(script);
    let vv = vm.val(script);
    match (&jv, &vv) {
        (Val::Real(ja), Val::Real(va)) => {
            assert_eq!(ja.len(), va.len());
            for (idx, (a, b)) in ja.iter().zip(va.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "fused bit mismatch at index {idx}: jit={a} ({:#x}) vs vm={b} ({:#x})",
                    a.to_bits(),
                    b.to_bits()
                );
            }
        }
        _ => panic!("expected Real vectors, got jit={jv:?}, vm={vv:?}"),
    }
    let st = native_jit::stats(jit.cx());
    assert!(st.fused_compiled >= 4, "expected >= 4 fused kernels compiled: {st:?}");
    assert!(st.fused_entries >= 4, "expected >= 4 fused kernel entries: {st:?}");

    // Domain-error NaNs must bail cleanly to the unfused path so every warning
    // fires in exact left-to-right op order.
    let warn_order = r#"
        f_warn <- function(u, v) sqrt(u) * 2 + sqrt(v)
        u <- as.double(1:128)
        v <- as.double(1:128)
        u[10L] <- -1
        v[20L] <- -2
        f_warn(u, v)
    "#;
    let jw = jit.val(warn_order);
    let vw = vm.val(warn_order);
    match (&jw, &vw) {
        (Val::Real(ja), Val::Real(va)) => {
            assert_eq!(ja.len(), va.len());
            for (idx, (a, b)) in ja.iter().zip(va.iter()).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "warn-bail bit mismatch at {idx}");
            }
        }
        _ => panic!("expected Real vectors, got jit={jw:?}, vm={vw:?}"),
    }

    // Shadowing a base arithmetic operator must bypass the fused kernel.
    let shadow_script = r#"
        f_shadow <- function(x, y) {
            `*` <- function(a, b) a + b
            exp(x) * 2 + y
        }
        x <- as.double(1:128) / 100
        y <- as.double(1:128) / 50
        f_shadow(x, y)
    "#;
    assert_eq!(jit.val(shadow_script), vm.val(shadow_script));

    // Mismatched lengths (recycling) must bail cleanly to the VM.
    let recycle_script = r#"
        f_rec <- function(x, y) exp(x) * 2 + y
        x <- as.double(1:128) / 100
        y <- c(1.0, 2.0, 3.0, 4.0)
        f_rec(x, y)
    "#;
    assert_eq!(jit.val(recycle_script), vm.val(recycle_script));
}

#[test]
fn single_expression_fusion_handles_compact_seq_unmaterialized_and_materialized() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let assert_bits_eq = |jv: &Val, vv: &Val, label: &str| match (jv, vv) {
        (Val::Real(ja), Val::Real(va)) => {
            assert_eq!(ja.len(), va.len(), "{label}: length mismatch");
            for (idx, (a, b)) in ja.iter().zip(va.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "{label}: bit mismatch at {idx}: jit={a} ({:#x}) vs vm={b} ({:#x})",
                    a.to_bits(),
                    b.to_bits()
                );
            }
        }
        _ => panic!("{label}: expected Real vectors, got jit={jv:?}, vm={vv:?}"),
    };

    // Note: the test harness overrides `:` with a plain-vector stub, so bind
    // real CompactIntseq & CompactRealseq objects via `cx.compact_intrange`
    // alongside `seq_len` / `seq_along` (which produce real CompactSeqs in R).
    let install_seqs = |sess: &mut Session| {
        let cx = sess.cx();
        cx.scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            let defs: &[(&[u8], i64, i64)] = &[
                (b"cs_asc", 1, 100),
                (b"cs_desc", 100, 1),
                (b"cs_real_asc", 2_147_483_640, 2_147_483_740),
                (b"cs_real_desc", 2_147_483_740, 2_147_483_640),
                (b"cs_mat_int", 1, 100),
                (b"cs_mat_real", 2_147_483_640, 2_147_483_740),
            ];
            for &(name, a, b) in defs {
                let sym = s.root(cx, cx.install(name).unwrap().as_ref());
                let val = s.capture(cx, |cx, o| cx.compact_intrange(a, b, o)).unwrap();
                assert!(val.bind(cx).is_compact_seq(), "expected CompactSeq for {}", String::from_utf8_lossy(name));
                cx.define_var(sym, val, g).unwrap();
            }
            let sym_one = s.root(cx, cx.install(b"cs_one").unwrap().as_ref());
            let val_one = s.capture(cx, |cx, o| cx.compact_intrange(1, 1, o)).unwrap();
            cx.define_var(sym_one, val_one, g).unwrap();
        });
    };
    install_seqs(&mut jit);
    install_seqs(&mut vm);

    // Unmaterialized CompactIntseq & CompactRealseq cases: ascending, descending,
    // seq_len, seq_along, runtime scalar (churn.R pattern), two compact seqs,
    // sqrt, CompactRealseq past INT_MAX, and length-1 compact seq scalar.
    let cases = [
        (
            "intseq_const_scalar",
            r#"
                f1 <- function(x) x * 0.5 + 3
                f1(cs_asc)
            "#,
        ),
        (
            "intseq_neg_step_and_runtime_scalar",
            r#"
                f2 <- function(x, k) x * 0.5 + k
                f2(cs_desc, 7L)
            "#,
        ),
        (
            "intseq_seq_len_and_seq_along",
            r#"
                f3 <- function(x) {
                    s1 <- seq_len(128L)
                    s2 <- seq_along(x)
                    (s1 * 0.25 + s2) / 2 + 1
                }
                f3(seq_len(128L))
            "#,
        ),
        (
            "intseq_two_seqs_mixed_with_real",
            r#"
                f4 <- function(a, b, r) { a; b; r * 0.5 + a - b }
                f4(cs_asc, cs_desc, as.double(seq_len(100L)))
            "#,
        ),
        (
            "intseq_sqrt_and_div",
            r#"
                f5 <- function(a, b) { a; b / 4L + sqrt(a) }
                f5(cs_asc, cs_desc)
            "#,
        ),
        (
            "realseq_asc_and_desc",
            r#"
                f6 <- function(a, b) {
                    u <- a * 0.5 + 1
                    v <- b - 2147483640 + 0.25
                    u + v
                }
                f6(cs_real_asc, cs_real_desc)
            "#,
        ),
        (
            "length_one_compact_seq_scalar",
            r#"
                f7 <- function(a, s) { s; a * 0.5 + s }
                f7(cs_asc, cs_one)
            "#,
        ),
    ];

    for (label, script) in cases {
        let before = native_jit::stats(jit.cx()).fused_entries;
        let jv = jit.val(script);
        let vv = vm.val(script);
        assert_bits_eq(&jv, &vv, label);
        let after = native_jit::stats(jit.cx()).fused_entries;
        assert!(after > before, "{label}: expected fused kernel to run (before={before}, after={after})");
        jit.cx().scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            for name in [b"cs_asc".as_slice(), b"cs_desc", b"cs_real_asc", b"cs_real_desc"] {
                let sym = s.root(cx, cx.install(name).unwrap().as_ref());
                let o = s.out(cx);
                let r = o.root();
                cx.find_var(sym, g, o).unwrap();
                assert!(
                    !r.bind(cx).own_is_expanded(),
                    "{label}: {} must stay unmaterialized after fused execution",
                    String::from_utf8_lossy(name)
                );
            }
        });
    }

    // Edge cases that must match VM cleanly without miscompiling:
    // empty compact seq, length-1 only, integer-only ops (must stay INTSXP!),
    // and attributed compact seq.
    let edge_cases = [
        ("empty_seq", "seq_len(0L) * 0.5 + 1"),
        ("len1_only", "cs_one * 0.5 + 3"),
        ("int_plus_int", "f_ii <- function(x) x + 1L + 2L; list(.Internal(typeof(f_ii(cs_asc))), f_ii(cs_asc))"),
        ("int_unary_neg", "f_neg <- function(x) -(x + 1L); list(.Internal(typeof(f_neg(cs_asc))), f_neg(cs_asc))"),
        ("int_abs", "f_abs <- function(x) abs(x); list(.Internal(typeof(f_abs(cs_asc))), f_abs(cs_asc))"),
        ("attributed_seq", "f_attr <- function(x) { attr(x, 'foo') <- 99; x * 0.5 + 1 }; attr(f_attr(cs_asc), 'foo')"),
    ];
    for (label, script) in edge_cases {
        assert_eq!(jit.val(script), vm.val(script), "edge case {label} mismatch");
    }

    // Materialized CompactIntseq and CompactRealseq (simulating C DATAPTR writes
    // per tests/rt/capi/compact-seq.R:41-48, including NA_INTEGER -> NA_REAL).
    let setup_mat = |sess: &mut Session| {
        sess.run(
            r#"
            f_mat_int <- function(x) x * 0.5 + 3
            f_mat_real <- function(x) x * 0.5 - 1073741820
        "#,
        )
        .unwrap();
        let cx = sess.cx();
        cx.scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            let sym_i = s.root(cx, cx.install(b"cs_mat_int").unwrap().as_ref());
            let out_i = s.out(cx);
            let ri = out_i.root();
            cx.find_var(sym_i, g, out_i).unwrap();
            cx.materialize(ri).unwrap();
            // SAFETY: `cs_mat_int` is a materialized length-100 `CompactIntseq`.
            unsafe {
                let d2 = robigo_rtcore::altrep::own::expanded(ri.bind(cx).sexp()).unwrap();
                let pi = d2.std_data() as *mut i32;
                *pi.add(0) = 999;
                *pi.add(5) = robigo_heap::NA_INTEGER;
                *pi.add(99) = -42;
            }
            let sym_r = s.root(cx, cx.install(b"cs_mat_real").unwrap().as_ref());
            let out_r = s.out(cx);
            let rr = out_r.root();
            cx.find_var(sym_r, g, out_r).unwrap();
            cx.materialize(rr).unwrap();
            // SAFETY: `cs_mat_real` is a materialized length-101 `CompactRealseq`.
            unsafe {
                let d2 = robigo_rtcore::altrep::own::expanded(rr.bind(cx).sexp()).unwrap();
                let pr = d2.std_data() as *mut f64;
                *pr.add(0) = 1234.5;
                *pr.add(5) = robigo_heap::NA_REAL;
                *pr.add(6) = f64::NAN;
            }
        });
    };
    setup_mat(&mut jit);
    setup_mat(&mut vm);

    let before_int = native_jit::stats(jit.cx()).fused_entries;
    let ji = jit.val("f_mat_int(cs_mat_int)");
    let vi = vm.val("f_mat_int(cs_mat_int)");
    assert_bits_eq(&ji, &vi, "materialized_compact_intseq");
    assert!(
        native_jit::stats(jit.cx()).fused_entries > before_int,
        "materialized CompactIntseq should run fused DenseInt32 kernel"
    );

    let before_real = native_jit::stats(jit.cx()).fused_entries;
    let jr = jit.val("f_mat_real(cs_mat_real)");
    let vr = vm.val("f_mat_real(cs_mat_real)");
    assert_bits_eq(&jr, &vr, "materialized_compact_realseq");
    assert!(
        native_jit::stats(jit.cx()).fused_entries > before_real,
        "materialized CompactRealseq should run fused RealOrScalar kernel"
    );
}

#[test]
fn single_expression_fusion_preserves_signaling_na_real_in_divop_and_sqrt() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let assert_bits_eq = |jv: &Val, vv: &Val, label: &str| match (jv, vv) {
        (Val::Real(ja), Val::Real(va)) => {
            assert_eq!(ja.len(), va.len(), "{label}: length mismatch");
            for (idx, (a, b)) in ja.iter().zip(va.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "{label}: bit mismatch at {idx}: jit={a} ({:#x}) vs vm={b} ({:#x})",
                    a.to_bits(),
                    b.to_bits()
                );
            }
        }
        _ => panic!("{label}: expected Real vectors, got jit={jv:?}, vm={vv:?}"),
    };

    let setup = |sess: &mut Session| {
        let cx = sess.cx();
        cx.scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            // Unmaterialized CompactIntseqs (len 101 -> hits 4x/2x SIMD + scalar tail).
            for name in [b"cs_asc".as_slice(), b"cs_asc2".as_slice()] {
                let sym = s.root(cx, cx.install(name).unwrap().as_ref());
                let val = s.capture(cx, |cx, o| cx.compact_intrange(1, 101, o)).unwrap();
                cx.define_var(sym, val, g).unwrap();
            }

            // Materialized CompactIntseq with NA_INTEGER and non-negative elements
            // (so sqrt does not bail on `< 0.0`).
            let sym_mat = s.root(cx, cx.install(b"cs_mat_int").unwrap().as_ref());
            let val_mat = s.capture(cx, |cx, o| cx.compact_intrange(1, 101, o)).unwrap();
            cx.materialize(val_mat).unwrap();
            // SAFETY: `val_mat` is a materialized length-101 `CompactIntseq`.
            unsafe {
                let d2 = robigo_rtcore::altrep::own::expanded(val_mat.bind(cx).sexp()).unwrap();
                let pi = d2.std_data() as *mut i32;
                *pi.add(0) = 16;
                *pi.add(5) = robigo_heap::NA_INTEGER;
                *pi.add(99) = robigo_heap::NA_INTEGER;
                *pi.add(100) = 25;
            }
            cx.define_var(sym_mat, val_mat, g).unwrap();

            // Plain REALSXP of odd length 101 with signaling NA_REAL, NaN, and normal values
            // across SIMD lanes (0, 5, 6, 7) AND scalar tail (97, 98, 99, 100).
            let sym_rv = s.root(cx, cx.install(b"v_real_na").unwrap().as_ref());
            let val_rv = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<f64>(101)?;
                        for (i, slot) in v.as_mut_slice().iter_mut().enumerate() {
                            *slot = match i {
                                0 | 7 | 98 => robigo_heap::NA_REAL,
                                1 | 99 => 4.0,
                                2 | 6 | 100 => f64::NAN,
                                _ => (i as f64) + 1.0,
                            };
                        }
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            cx.define_var(sym_rv, val_rv, g).unwrap();
        });
        sess.run(
            r#"
            f_div_na <- function(x) abs(x / NA_integer_)
            f_div_dyn <- function(x, d) abs(x / d)
            f_div_2l <- function(x) abs(x / 2L)
            f_div_compact_2l <- function(x) abs(x / 2L)
            f_abs_sqrt <- function(x) abs(sqrt(x))
            f_abs_sqrt_int_fused <- function(x) abs(sqrt(+x))
            f_abs_sqrt_real_fused <- function(x) abs(sqrt(+x))
            f_sqrt_add <- function(x, s) sqrt(+x) + s
            "#,
        )
        .unwrap();
    };
    setup(&mut jit);
    setup(&mut vm);

    // 1. NA-free unmaterialized `CompactIntseq / non-NA` stays fused (and unmaterialized)!
    let before_div = native_jit::stats(jit.cx()).fused_entries;
    let jv = jit.val("f_div_compact_2l(cs_asc)");
    let vv = vm.val("f_div_compact_2l(cs_asc)");
    assert_bits_eq(&jv, &vv, "div_compact_2l_fused");
    let st = native_jit::stats(jit.cx());
    assert!(
        st.fused_entries > before_div,
        "NA-free CompactIntseq / 2L should stay fused (before={before_div}, st={st:?})"
    );

    // Dynamic divisor: `2L` runs fused on unmaterialized `cs_asc`, `NA_integer_` bails
    // cleanly to VM (preserving signaling NA_REAL bits), and `3L` on fresh unmaterialized
    // `cs_asc2` runs fused again!
    let before_dyn2 = native_jit::stats(jit.cx()).fused_entries;
    let jv2 = jit.val("f_div_dyn(cs_asc, 2L)");
    let vv2 = vm.val("f_div_dyn(cs_asc, 2L)");
    assert_bits_eq(&jv2, &vv2, "div_dyn_2l");
    assert!(native_jit::stats(jit.cx()).fused_entries > before_dyn2, "div_dyn_2l should fuse");

    let jv_na = jit.val("f_div_dyn(cs_asc, NA_integer_)");
    let vv_na = vm.val("f_div_dyn(cs_asc, NA_integer_)");
    assert_bits_eq(&jv_na, &vv_na, "div_dyn_na_int");
    assert_eq!(
        jit.val("is.na(f_div_dyn(cs_asc, NA_integer_))"),
        vm.val("is.na(f_div_dyn(cs_asc, NA_integer_))"),
        "div_dyn_na_int: is.na"
    );
    assert_eq!(
        jit.val("is.nan(f_div_dyn(cs_asc, NA_integer_))"),
        vm.val("is.nan(f_div_dyn(cs_asc, NA_integer_))"),
        "div_dyn_na_int: is.nan"
    );

    let before_dyn3 = native_jit::stats(jit.cx()).fused_entries;
    let jv3 = jit.val("f_div_dyn(cs_asc2, 3L)");
    let vv3 = vm.val("f_div_dyn(cs_asc2, 3L)");
    assert_bits_eq(&jv3, &vv3, "div_dyn_3l_refused");
    assert!(
        native_jit::stats(jit.cx()).fused_entries > before_dyn3,
        "dynamic CompactIntseq / non-NA should run fused again after NA_integer_ bail"
    );

    // 2. DIVOP with integer operands that can carry NA:
    //    `abs(cs_asc2 / NA_integer_)`, `abs(v_real_na / NA_integer_)`, and `abs(cs_mat_int / 2L)`.
    for (label, expr) in [
        ("div_compact_na_int", "f_div_na(cs_asc2)"),
        ("div_real_na_int", "f_div_na(v_real_na)"),
        ("div_mat_int_2l", "f_div_2l(cs_mat_int)"),
    ] {
        let jv = jit.val(expr);
        let vv = vm.val(expr);
        assert_bits_eq(&jv, &vv, label);
        assert_eq!(jit.val(&format!("is.na({expr})")), vm.val(&format!("is.na({expr})")), "{label}: is.na");
        assert_eq!(jit.val(&format!("is.nan({expr})")), vm.val(&format!("is.nan({expr})")), "{label}: is.nan");
    }

    // 3. Sqrt preserving signaling NA_REAL and NaN bit-for-bit across all 3 emitters:
    //    - scalar DenseInt32: `abs(sqrt(+cs_mat_int))` (and unfused `abs(sqrt(cs_mat_int))`)
    //    - 4x SIMD + scalar tail: `abs(sqrt(+v_real_na))` (and unfused `abs(sqrt(v_real_na))`)
    //    - 2x SIMD + scalar tail: `sqrt(+v_real_na) + s`
    for (label, expr) in
        [("abs_sqrt_mat_int_plain", "f_abs_sqrt(cs_mat_int)"), ("abs_sqrt_real_na_nan_plain", "f_abs_sqrt(v_real_na)")]
    {
        let jv = jit.val(expr);
        let vv = vm.val(expr);
        assert_bits_eq(&jv, &vv, label);
        assert_eq!(jit.val(&format!("is.na({expr})")), vm.val(&format!("is.na({expr})")), "{label}: is.na");
        assert_eq!(jit.val(&format!("is.nan({expr})")), vm.val(&format!("is.nan({expr})")), "{label}: is.nan");
    }
    for (label, expr, check_signaling_na_indices) in [
        ("abs_sqrt_mat_int_fused", "f_abs_sqrt_int_fused(cs_mat_int)", [5usize, 99].as_slice()),
        ("abs_sqrt_real_na_nan_fused", "f_abs_sqrt_real_fused(v_real_na)", [0usize, 7, 98].as_slice()),
        ("sqrt_add_real_na_nan_fused", "f_sqrt_add(v_real_na, 0.0)", [].as_slice()),
    ] {
        let before = native_jit::stats(jit.cx()).fused_entries;
        let jv = jit.val(expr);
        let vv = vm.val(expr);
        assert_bits_eq(&jv, &vv, label);
        assert!(native_jit::stats(jit.cx()).fused_entries > before, "{label}: expected fused kernel to run");
        if let Val::Real(ref ja) = jv {
            for &idx in check_signaling_na_indices {
                assert_eq!(
                    ja[idx].to_bits(),
                    robigo_heap::NA_REAL.to_bits(),
                    "{label}: index {idx} lost signaling NA_REAL bits"
                );
            }
        }
        assert_eq!(jit.val(&format!("is.na({expr})")), vm.val(&format!("is.na({expr})")), "{label}: is.na");
        assert_eq!(jit.val(&format!("is.nan({expr})")), vm.val(&format!("is.nan({expr})")), "{label}: is.nan");
    }
}

#[test]
fn compact_intseq_overflow_is_rejected_from_fusion() {
    use robigo_rtcore::altrep::own::OwnClass;

    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let assert_bits_eq = |jv: &Val, vv: &Val, label: &str| match (jv, vv) {
        (Val::Real(ja), Val::Real(va)) => {
            assert_eq!(ja.len(), va.len(), "{label}: length mismatch");
            for (i, (&j, &v)) in ja.iter().zip(va.iter()).enumerate() {
                assert_eq!(
                    j.to_bits(),
                    v.to_bits(),
                    "{label}: bit mismatch at {i}: jit={j:?} (0x{:016x}) vs vm={v:?} (0x{:016x})",
                    j.to_bits(),
                    v.to_bits()
                );
            }
        }
        _ => panic!("{label}: expected Real vectors, got jit={jv:?}, vm={vv:?}"),
    };

    let setup = |sess: &mut Session| {
        let cx = sess.cx();
        cx.scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            // Use fresh unmaterialized CompactIntseqs per case so a VM fallback
            // materializing one case does not turn the next case into DenseInt32.
            // Ascending wrap: index 0 = 2147483647, index 1 = NA_INTEGER (-2147483648).
            // Descending wrap: index 0 = -2147483647, index 1 = NA_INTEGER (-2147483648).
            for (name, first, inc) in [
                (b"cs_wrap_hi_div".as_slice(), 2147483647.0, 1.0),
                (b"cs_wrap_hi_add".as_slice(), 2147483647.0, 1.0),
                (b"cs_wrap_lo_div".as_slice(), -2147483647.0, -1.0),
                (b"cs_wrap_lo_add".as_slice(), -2147483647.0, -1.0),
            ] {
                let sym = s.root(cx, cx.install(name).unwrap().as_ref());
                let val =
                    s.capture(cx, |cx, o| cx.compact_unserialize(OwnClass::CompactIntseq, 64, first, inc, o)).unwrap();
                assert!(!val.bind(cx).own_is_expanded());
                cx.define_var(sym, val, g).unwrap();
            }

            // Valid NA-free unmaterialized CompactIntseq stays fused.
            let sym_ok = s.root(cx, cx.install(b"cs_ok").unwrap().as_ref());
            let val_ok = s.capture(cx, |cx, o| cx.compact_intrange(1, 100, o)).unwrap();
            cx.define_var(sym_ok, val_ok, g).unwrap();
        });
        sess.run(
            r#"
            f_div_2l <- function(x) abs(x / 2L)
            f_add_1 <- function(x) abs(x + 1.0)
            f_div_ok <- function(x) abs(x / 2L)
            "#,
        )
        .unwrap();
    };
    setup(&mut jit);
    setup(&mut vm);

    for (label, expr, expect_signaling_na) in [
        ("wrap_hi_div_2l", "f_div_2l(cs_wrap_hi_div)", true),
        ("wrap_hi_add_1", "f_add_1(cs_wrap_hi_add)", false),
        ("wrap_lo_div_2l", "f_div_2l(cs_wrap_lo_div)", true),
        ("wrap_lo_add_1", "f_add_1(cs_wrap_lo_add)", false),
    ] {
        let before = native_jit::stats(jit.cx()).fused_entries;
        let jv = jit.val(expr);
        let vv = vm.val(expr);
        assert_bits_eq(&jv, &vv, label);
        assert_eq!(
            native_jit::stats(jit.cx()).fused_entries,
            before,
            "{label}: wrapping CompactIntseq must be rejected from fusion"
        );
        if let Val::Real(ref ja) = jv {
            if expect_signaling_na {
                assert_eq!(
                    ja[1].to_bits(),
                    robigo_heap::NA_REAL.to_bits(),
                    "{label}: index 1 must preserve signaling NA_REAL bits"
                );
            } else {
                // `x + 1.0` uses floating-point add (quiets NA_REAL while preserving
                // its 0x7a2 payload), matching VM bit-for-bit via `assert_bits_eq`.
                assert!(
                    ja[1].is_nan() && (ja[1].to_bits() & 0xffff_ffff) == (robigo_heap::NA_REAL.to_bits() & 0xffff_ffff),
                    "{label}: index 1 must be NA_REAL (got 0x{:016x})",
                    ja[1].to_bits()
                );
            }
        }
        assert_eq!(jit.val(&format!("is.na({expr})")), vm.val(&format!("is.na({expr})")), "{label}: is.na");
        assert_eq!(jit.val(&format!("is.nan({expr})")), vm.val(&format!("is.nan({expr})")), "{label}: is.nan");
    }

    let before_ok = native_jit::stats(jit.cx()).fused_entries;
    assert_bits_eq(&jit.val("f_div_ok(cs_ok)"), &vm.val("f_div_ok(cs_ok)"), "ok_div_2l");
    assert!(native_jit::stats(jit.cx()).fused_entries > before_ok, "valid NA-free CompactIntseq must stay fused");
}

#[test]
fn scalar_builtins_in_local_callees_use_the_current_function() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    let setup = r#"
        run <- function(f, x) {
            s <- 0
            for (i in 1:length(x)) s <- s + f(x[i])
            s
        }
        f <- function(x) abs(x)
        g <- function(x) trunc(x)
        x <- c(-2.5, 1.5, -4.5, 0)
        f(1); g(1)
        run(f, x)
    "#;
    assert_eq!(jit.val(setup), real(8.5));
    assert_eq!(vm.val(setup), real(8.5));
    if !materialize_env() {
        assert!(native_jit::stats(jit.cx()).loop_entries > 0);
    }
    for src in [
        "run(g, x)",
        "run(f, x)",
        "h <- function(x) max(min(abs(x), 2), 1); h(1); run(h, x)",
        "abs <- function(x) -99; run(f, x)",
    ] {
        assert_eq!(jit.val(src), vm.val(src), "{src}");
    }
}

#[test]
fn named_double_brackets_and_scalar_builtins_enter_native_loops() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    for src in [
        "f <- function(x) { s <- 0; for (i in 1:4) s <- s + x[[i]]; s }; f(c(a=1,b=2,c=3,d=4))",
        "f <- function(x) { s <- 0; for (i in 1:20) s <- s + as.integer(x+i); s }; f(-3.9)",
        "f <- function(x) { s <- 0; for (i in 1:20) s <- s + as.double(is.finite(x+i)); s }; f(1)",
    ] {
        let before = native_jit::stats(jit.cx()).loop_entries;
        assert_eq!(jit.val(src), vm.val(src), "{src}");
        assert!(native_jit::stats(jit.cx()).loop_entries > before, "{src}");
    }
}

#[test]
fn named_sum_preserves_the_left_name_on_native_writeback() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    // The test harness's ':' materializes its result. seq_len supplies
    // the compact induction sequence needed for the loop's bounds proof.
    let setup = r#"
        x <- c(a=1, b=2, c=3, d=4)
        accumulate <- function(x, s, n) {
            for (i in seq_len(n)) s <- s + x[i]
            list(s, names(s))
        }
        reverse <- function(x) {
            s <- 0
            for (i in seq_along(x)) s <- x[i] + s
            list(s, names(s))
        }
    "#;
    jit.val(setup);
    vm.val(setup);

    // Reuse the same loop with a different name at each entry. The VM's
    // first addition gives an initially unnamed accumulator its name.
    for (src, name) in [
        ("accumulate(x, c(total=0), 4L)", "total"),
        ("accumulate(x, 0, 4L)", "a"),
        ("accumulate(x, c(other=0), 4L)", "other"),
    ] {
        let before = native_jit::stats(jit.cx());
        let expected = vm.val(src);
        assert_eq!(expected, Val::List(vec![real(10.0), str1(name)]));
        assert_eq!(jit.val(src), expected, "{src}");
        let after = native_jit::stats(jit.cx());
        assert!(after.loop_entries > before.loop_entries, "{src}: {after:?}");
        assert_eq!(after.loop_deopts, before.loop_deopts, "{src}");
    }

    // R: arithmetic.c:R_binary. Reversing the operands changes the
    // winning name on every iteration, so the fixed-name path must decline.
    let before = native_jit::stats(jit.cx());
    let expected = vm.val("reverse(x)");
    assert_eq!(expected, Val::List(vec![real(10.0), str1("d")]));
    assert_eq!(jit.val("reverse(x)"), expected);
    assert_eq!(native_jit::stats(jit.cx()).loop_entries, before.loop_entries);

    // The cached specialization must refuse a longer iteration range.
    // The VM handles the missing element and keeps the accumulator name.
    let src = "z <- accumulate(x, 0, 5L); list(is.na(z[[1]]), z[[2]])";
    let before = native_jit::stats(jit.cx());
    let expected = vm.val(src);
    assert_eq!(expected, Val::List(vec![lgl(true), str1("a")]));
    assert_eq!(jit.val(src), expected);
    let after = native_jit::stats(jit.cx());
    assert_eq!(after.loop_entries, before.loop_entries);
    let bucket = native_jit::RejectReason::UnsupportedType as usize;
    assert_eq!(after.loop_rejections[bucket], before.loop_rejections[bucket] + 1);
}

#[test]
fn native_matrix_scalar_reads_drop_dimnames() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    let src = r#"
        m <- c(1, 2, 3, 4)
        dim(m) <- c(2L, 2L)
        dimnames(m) <- list(c("a", "b"), c("x", "y"))
        f <- function(m) {
            s <- 0
            for (i in seq_len(2L)) s <- s + m[i, 1L] + m[i, 2L]
            list(s, attributes(s))
        }
        f(m)
    "#;
    let expected = vm.val(src);
    assert_eq!(expected, Val::List(vec![real(10.0), Val::Null]));
    assert_eq!(jit.val(src), expected);
    let stats = native_jit::stats(jit.cx());
    assert!(stats.loop_entries > 0, "{stats:?}");
    assert_eq!(stats.loop_deopts, 0);
}

/// Bit-exact comparison of `Val` trees, distinguishing `NA_real_` from `NaN`
/// (and comparing `NaN` values without failing on IEEE `NaN != NaN`).
fn assert_val_bits_eq(left: &Val, right: &Val) {
    match (left, right) {
        (Val::Real(a), Val::Real(b)) => {
            assert_eq!(a.len(), b.len(), "Real length mismatch: {a:?} vs {b:?}");
            for (idx, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
                if x.is_nan() && y.is_nan() {
                    let x_na = x.to_bits() == 0x7ff0_0000_0000_07a2;
                    let y_na = y.to_bits() == 0x7ff0_0000_0000_07a2;
                    assert_eq!(
                        x_na,
                        y_na,
                        "NA_real_ vs NaN mismatch at [{idx}]: {:#018x} vs {:#018x}",
                        x.to_bits(),
                        y.to_bits()
                    );
                } else {
                    assert_eq!(
                        x.to_bits(),
                        y.to_bits(),
                        "Real bit mismatch at [{idx}]: {x} ({:#018x}) vs {y} ({:#018x})",
                        x.to_bits(),
                        y.to_bits()
                    );
                }
            }
        }
        (Val::List(a), Val::List(b)) => {
            assert_eq!(a.len(), b.len(), "List length mismatch: {a:?} vs {b:?}");
            for (x, y) in a.iter().zip(b.iter()) {
                assert_val_bits_eq(x, y);
            }
        }
        _ => assert_eq!(left, right),
    }
}

#[test]
fn lgl_subassign_to_real_and_int_vectors_and_matrices() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());
    let src = r#"
        f <- function(x) {
            n <- length(x)
            yr <- .Internal(vector("double", n))
            yi <- .Internal(vector("integer", n))
            for (i in seq_len(n)) {
                yr[i] <- x[i] > 0
                yi[i] <- x[i] > 0
            }
            list(yr, is.na(yr), is.nan(yr), yi)
        }
        f_mat <- function(x) {
            mr <- .Internal(vector("double", 8L)); dim(mr) <- c(2L, 4L)
            mi <- .Internal(vector("integer", 8L)); dim(mi) <- c(2L, 4L)
            for (j in seq_len(4L)) {
                for (i in seq_len(2L)) {
                    k <- (j - 1L) * 2L + i
                    mr[i, j] <- x[k] > 0
                    mi[i, j] <- x[k] > 0
                }
            }
            list(mr, mi)
        }
        f_cow <- function(x) {
            n <- length(x)
            orig <- c(9, 9, 9, 9, 9, 9, 9, 9)
            y <- orig
            for (i in seq_len(n)) y[i] <- x[i] > 0
            list(orig, y)
        }
        x <- c(-2.5, 0.0, 3.5, NA_real_, 0 / 0, 1 / 0, -1 / 0, 1.0)
        list(f(x), f_mat(x), f_cow(x))
    "#;
    let jv = jit.val(src);
    let vv = vm.val(src);
    assert_val_bits_eq(&jv, &vv);
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 2, "expected lgl subassign loops to compile natively: {st:?}");
    assert!(st.loop_entries >= 2, "expected lgl subassign loops to enter natively: {st:?}");
}

#[test]
fn if_else_scalar_type_join_and_typeof_preservation() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // Fast native cases: widened Int/Lgl -> Real and Lgl -> Int in type-oblivious consumers
    let fast_src = r#"
        f_sum <- function(n) {
            s <- 0
            for (i in seq_len(n)) s <- s + (if (i %% 2L == 0L) i else 0)
            s
        }
        f_vec <- function(n) {
            y <- .Internal(vector("double", n))
            for (i in seq_len(n)) y[i] <- if (i %% 2L == 0L) i else 0
            y
        }
        f_na <- function(n) {
            y <- .Internal(vector("double", n))
            for (i in seq_len(n)) y[i] <- if (i %% 2L == 0L) NA_integer_ else 1.5
            list(y, is.na(y), is.nan(y))
        }
        f_lgl_int <- function(n) {
            y <- .Internal(vector("integer", n))
            for (i in seq_len(n)) y[i] <- if (i == 3L) NA else if (i %% 2L == 0L) TRUE else i
            y
        }
        f_dead <- function(n) {
            k <- 0L
            s <- 0
            for (i in seq_len(n)) {
                if (i %% 2L == 0L) k <- k + 1L else s <- s + 0.5
            }
            list(k, s)
        }
        list(f_sum(50L), f_vec(10L), f_na(6L), f_lgl_int(6L), f_dead(50L))
    "#;
    assert_val_bits_eq(&jit.val(fast_src), &vm.val(fast_src));
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 5, "expected all 5 if/else join loops to compile natively: {st:?}");
    assert!(st.loop_entries >= 5, "expected all 5 if/else join loops to run natively: {st:?}");
    if std::env::var("ROBIGO_NO_INPLACE").as_deref() != Ok("1") {
        assert_eq!(st.loop_deopts, 0, "unexpected deopt on if/else join loops: {st:?}");
    }

    // Adversarial cases: SetVar typeof() and integer overflow MUST match VM identically.
    let adv_src = r#"
        f_typeof <- function(n) {
            v <- 0
            for (i in seq_len(n)) v <- if (i %% 2L == 0L) i else 0
            list(v, .Internal(typeof(v)))
        }
        f_ovf <- function(n) {
            s <- 0
            for (i in seq_len(n)) {
                x <- (if (i == n) 2147483647L else 0.0) + 1L
                s <- s + (if (is.na(x)) 100 else x)
            }
            s
        }
        list(f_typeof(10L), f_typeof(9L), f_ovf(5L))
    "#;
    assert_eq!(jit.val(adv_src), vm.val(adv_src));
}

#[test]
fn scalar_predicates_coercions_and_log10_log2() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let src = r#"
        f_real <- function(x) {
            n <- length(x)
            o_na <- .Internal(vector("logical", n))
            o_nan <- .Internal(vector("logical", n))
            o_fin <- .Internal(vector("logical", n))
            o_inf <- .Internal(vector("logical", n))
            o_lgl <- .Internal(vector("logical", n))
            o_num <- .Internal(vector("double", n))
            for (i in seq_len(n)) {
                v <- x[i]
                o_na[i] <- is.na(v)
                o_nan[i] <- is.nan(v)
                o_fin[i] <- is.finite(v)
                o_inf[i] <- is.infinite(v)
                o_lgl[i] <- as.logical(v)
                o_num[i] <- as.numeric(i)
            }
            list(o_na, o_nan, o_fin, o_inf, o_lgl, o_num)
        }
        f_int <- function(x) {
            n <- length(x)
            o_na <- .Internal(vector("logical", n))
            o_nan <- .Internal(vector("logical", n))
            o_fin <- .Internal(vector("logical", n))
            o_inf <- .Internal(vector("logical", n))
            o_lgl <- .Internal(vector("logical", n))
            for (i in seq_len(n)) {
                v <- x[i]
                o_na[i] <- is.na(v)
                o_nan[i] <- is.nan(v)
                o_fin[i] <- is.finite(v)
                o_inf[i] <- is.infinite(v)
                o_lgl[i] <- as.logical(v)
            }
            list(o_na, o_nan, o_fin, o_inf, o_lgl)
        }
        f_logs <- function(x) {
            n <- length(x)
            o10 <- .Internal(vector("double", n))
            o2 <- .Internal(vector("double", n))
            for (i in seq_len(n)) {
                o10[i] <- log10(x[i])
                o2[i] <- log2(x[i])
            }
            list(o10, is.na(o10), is.nan(o10), o2, is.na(o2), is.nan(o2))
        }
        xr <- c(NA_real_, 0 / 0, 1 / 0, -1 / 0, 0.0, -0.0, 1.0, -2.5)
        xi <- c(NA_integer_, 0L, 1L, -5L)
        xl <- c(1.0, 10.0, 100.0, 8.0, 0.0, 1 / 0, NA_real_, 0 / 0)
        list(f_real(xr), f_int(xi), f_logs(xl))
    "#;
    assert_val_bits_eq(&jit.val(src), &vm.val(src));
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 3, "expected predicate/log loops to compile natively: {st:?}");
    assert!(st.loop_entries >= 3, "expected predicate/log loops to run natively: {st:?}");
    if std::env::var("ROBIGO_NO_INPLACE").as_deref() != Ok("1") {
        assert_eq!(st.loop_deopts, 0, "unexpected deopt on non-warning predicate/log loops: {st:?}");
    }

    // Negative argument to log10/log2 must deopt and emit "NaNs produced" warning.
    let warn = ".Internal(options(list(warn = 2L)))";
    jit.val(warn);
    vm.val(warn);
    for expr in ["f_logs(c(1.0, 2.0, -1.0))", "f_logs(c(1.0, -1 / 0))"] {
        assert_eq!(jit.err(expr), vm.err(expr), "{expr}");
    }
}

#[test]
fn negative_dividend_integer_mod_and_intdiv_no_deopt() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // Fast path: negative dividend with positive divisor must NOT deopt!
    let fast = r#"
        f_neg <- function(n) {
            s <- 0L
            for (i in seq_len(n)) {
                a <- i - 50L
                s <- s + (a %% 7L) + (a %/% 7L)
            }
            s
        }
        f_neg(200L)
    "#;
    assert_eq!(jit.val(fast), vm.val(fast));
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 1 && st.loop_entries >= 1, "{st:?}");
    assert_eq!(st.loop_deopts, 0, "negative dividend with positive divisor must not deopt: {st:?}");

    // Adversarial values: i32::MIN + 1, NA_integer_, b == 0, b < 0, b == NA_integer_.
    let adv = r#"
        f_pair <- function(as_, b) {
            n <- length(as_)
            om <- .Internal(vector("integer", n))
            od <- .Internal(vector("integer", n))
            for (i in seq_len(n)) {
                om[i] <- as_[i] %% b
                od[i] <- as_[i] %/% b
            }
            list(om, od)
        }
        as_ <- c(-2147483647L, -15L, -14L, -8L, -7L, -1L, 0L, 1L, 7L, 8L, 2147483647L, NA_integer_)
        list(
            f_pair(as_, 1L),
            f_pair(as_, 2L),
            f_pair(as_, 7L),
            f_pair(as_, 2147483647L),
            f_pair(as_, 0L),
            f_pair(as_, -3L),
            f_pair(as_, NA_integer_)
        )
    "#;
    assert_eq!(jit.val(adv), vm.val(adv));
}

#[test]
fn matrix_with_dimnames_both_orders_and_s3_dispatch() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    // Both attr orders (dim then dimnames; dimnames then dim) + in-place writes preserving dimnames
    let src = r#"
        upd <- function(m) {
            s <- 0
            for (j in seq_len(3L)) {
                for (i in seq_len(2L)) {
                    v <- m[i, j] + 10
                    m[i, j] <- v
                    s <- s + v
                }
            }
            list(m, s, attributes(s), dimnames(m))
        }
        m1 <- c(1, 2, 3, 4, 5, 6)
        dim(m1) <- c(2L, 3L)
        dimnames(m1) <- list(c("r1", "r2"), c("c1", "c2", "c3"))
        m2 <- c(1, 2, 3, 4, 5, 6)
        attributes(m2) <- list(dimnames = list(c("r1", "r2"), c("c1", "c2", "c3")), dim = c(2L, 3L))
        list(upd(m1), upd(m2))
    "#;
    assert_eq!(jit.val(src), vm.val(src));
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 1 && st.loop_entries >= 2, "{st:?}");
    if std::env::var("ROBIGO_NO_INPLACE").as_deref() != Ok("1") {
        assert_eq!(st.loop_deopts, 0, "{st:?}");
    }

    // Single non-NULL dimnames axis preserves name in GNU R -> must decline native drop-name path.
    let partial = r#"
        m3 <- c(1L, 2L, 3L, 4L)
        dim(m3) <- c(2L, 2L)
        dimnames(m3) <- list(NULL, c("c1", "c2"))
        f3 <- function(m) {
            s <- 0L
            for (j in seq_len(2L)) for (i in seq_len(2L)) s <- s + m[i, j]
            list(s, names(s))
        }
        f3(m3)
    "#;
    assert_eq!(jit.val(partial), vm.val(partial));

    // S3 class on matrix with dimnames MUST dispatch `[`!
    let s3 = r#"
        m4 <- c(1, 2, 3, 4)
        dim(m4) <- c(2L, 2L)
        dimnames(m4) <- list(c("a", "b"), c("x", "y"))
        class(m4) <- "my_mat"
        `[.my_mat` <- function(x, i, j) 999
        f4 <- function(m) {
            s <- 0
            for (i in seq_len(2L)) s <- s + m[i, 1L]
            s
        }
        f4(m4)
    "#;
    assert_eq!(jit.val(s3), real(1998.0));
    assert_eq!(jit.val(s3), vm.val(s3));
}

#[test]
fn inner_for_over_vecvar_and_cow_aliasing() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let fast = r#"
        f_vi <- function(m, cols) {
            s <- 0
            for (i in seq_len(4L)) {
                for (j in cols) s <- s + m[i, j]
            }
            s
        }
        f_vr <- function(cols) {
            s <- 0
            for (i in seq_len(5L)) {
                for (j in cols) s <- s + j * i
            }
            s
        }
        m <- as.double(1:20); dim(m) <- c(4L, 5L)
        cols_i <- c(5L, 2L, 4L, 1L, 3L)
        cols_c <- 1:5
        cols_r <- c(1.5, 2.5, 3.5)
        list(f_vi(m, cols_i), f_vi(m, cols_c), f_vr(cols_r))
    "#;
    assert_eq!(jit.val(fast), vm.val(fast));
    let st = native_jit::stats(jit.cx());
    assert!(st.loops_compiled >= 2 && st.loop_entries >= 3, "{st:?}");
    assert_eq!(st.loop_deopts, 0, "{st:?}");

    // Empty cols, direct mutation of cols, aliased mutation of cols, and mid-loop deopt!
    let adv = r#"
        f_empty <- function(cols) {
            j <- 42L
            for (i in seq_len(3L)) for (j in cols) {}
            j
        }
        f_mut <- function() {
            cols <- c(1L, 2L, 3L)
            s <- 0L
            for (i in seq_len(2L)) {
                for (j in cols) {
                    cols[2L] <- 10L
                    s <- s + j
                }
            }
            list(s, cols)
        }
        f_alias <- function() {
            cols <- c(1L, 2L, 3L)
            alias <- cols
            s <- 0L
            for (i in seq_len(2L)) {
                for (j in cols) {
                    alias[2L] <- 10L
                    s <- s + j
                }
            }
            list(s, cols, alias)
        }
        f_mid_deopt <- function(v, cols) {
            s <- 0
            for (i in seq_len(2L)) {
                for (j in cols) {
                    x <- v[j]
                    if (!is.na(x)) s <- s + x
                }
            }
            s
        }
        v2 <- as.double(1:6)
        list(
            f_empty(.Internal(vector("integer", 0L))),
            f_mut(),
            f_alias(),
            f_mid_deopt(v2, c(1L, 2L, 99L, 3L))
        )
    "#;
    assert_eq!(jit.val(adv), vm.val(adv));
}

#[test]
fn native_closures_formal_setvar_and_self_rec_int_to_real() {
    let mut jit = jit_session(eager_verify_cfg());
    let mut vm = jit_session(Config::disabled());

    let src = r#"
        collatz <- function(n) {
            steps <- 0L
            while (n > 1L) {
                if (n %% 2L == 0L) n <- n %/% 2L else n <- 3L * n + 1L
                steps <- steps + 1L
            }
            steps
        }
        gcd_iter <- function(a, b) {
            while (b != 0L) {
                t <- a %% b
                a <- b
                b <- t
            }
            a
        }
        gcd_rec <- function(a, b) if (b == 0L) a else gcd_rec(b, a %% b)
        power_mod <- function(base, exp, mod) {
            res <- 1L
            base <- base %% mod
            while (exp > 0L) {
                if (exp %% 2L == 1L) res <- (res * base) %% mod
                exp <- exp %/% 2L
                base <- (base * base) %% mod
            }
            res
        }
        fib <- function(n) if (n <= 1) n else fib(n - 1) + fib(n - 2)
        fib_ret <- function(n) { if (n <= 1) return(n); fib_ret(n - 1) + fib_ret(n - 2) }
        fact <- function(n) if (n <= 1) 1 else n * fact(n - 1)
        list(
            collatz(27L),
            collatz(1L),
            gcd_iter(1071L, 462L),
            gcd_rec(1071L, 462L),
            power_mod(7L, 100L, 1009L),
            fib(0L), .Internal(typeof(fib(0L))),
            fib(1L), .Internal(typeof(fib(1L))),
            fib(2L), .Internal(typeof(fib(2L))),
            fib(15L), .Internal(typeof(fib(15L))),
            fib(15.0), .Internal(typeof(fib(15.0))),
            fib_ret(1L), .Internal(typeof(fib_ret(1L))),
            fib_ret(15L), .Internal(typeof(fib_ret(15L))),
            fact(1L), .Internal(typeof(fact(1L))),
            fact(10L), .Internal(typeof(fact(10L)))
        )
    "#;
    assert_eq!(jit.val(src), vm.val(src));
    if !materialize_env() {
        let st = native_jit::stats(jit.cx());
        assert!(st.closures_compiled >= 7, "expected all 7 closures (incl promoted Real) to compile: {st:?}");
        assert!(st.closure_entries >= 10, "expected closures to run natively: {st:?}");
    }

    // Integer overflow inside collatz (3L * n + 1L) must bail cleanly to VM with exact warning/error.
    let warn = ".Internal(options(list(warn = 2L)))";
    jit.val(warn);
    vm.val(warn);
    assert_eq!(jit.err("collatz(1000000001L)"), vm.err("collatz(1000000001L)"));
}
