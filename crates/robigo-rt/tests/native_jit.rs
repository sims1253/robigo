//! Tier 1 Cranelift native JIT integration tests (loops, closures, deopt,
//! invalidation, `ROBIGO_NO_INPLACE`, `ROBIGO_MATERIALIZE`, and zero startup
//! overhead).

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

    // Mutating `environment(h)` must invalidate the compiled native code and
    // resolve `h` in the new environment.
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

    // S1/S8: locked local binding must raise the exact VM error even after the
    // loop compiles on iteration 1's back-edge.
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

    // S2: an empty local slot that resolves to an enclosing vector must NOT be
    // mutated in place; the enclosing vector must remain untouched.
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

    // S3/S9: `-` shadowed BEFORE the first call to `fib` must not be bypassed
    // by recursive argument lowering, and restoring `-` must still allow `fib`
    // to compile and execute natively.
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

    // S4: `%%` losing accuracy must deopt to the VM so `options(warn = 2)`
    // turns the warning into an error.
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
