# Recorded, not ratcheted: a case of the JIT's compiles by cmp.R
# (ROBIGO_RT_COMPILER=always, rt-ci's step, which requires it; the
# council's ruling of 2026-12-01, point 9). At the default
# ROBIGO_RT_COMPILER=v2 robigo-rt's Rust compiler compiles the closure and
# the replaced tryCmpfun is not called.
# The JIT never compiles a closure whose BODY is byte code
# (R_CheckJIT's TYPEOF(body) != BCODESXP, eval.c:1589), even byte code of
# a version bcEval does not run, which it evaluates as its source: a
# replaced tryCmpfun that installs version-99 byte code (its source 42L)
# is called once, and every later call runs the fallback.
# (The default strategy. Its twin under R_JIT_STRATEGY=4, which compiles
# at every eligible call, is robigo-rtapi's tests/jit_strategy.rs, with
# tests/fixtures/jit-strategy4: the variable must be set before R starts.)
invisible(compiler::enableJIT(0L))
ns <- asNamespace("compiler")
orig <- get("tryCmpfun", ns)
unlockBinding("tryCmpfun", ns)
bad <- .Internal(mkCode(c(99L, 1L), list(quote(42L))))
alt <- compiler::cmpfun(function(target_arg) 99L)
hits <- 0L
assign("tryCmpfun", function(g) {
    if (!identical(names(formals(g)), "target_arg")) return(orig(g))
    hits <<- hits + 1L
    if (hits == 1L)
        .Internal(bcClose(formals(g), bad, environment(g)))
    else
        alt
}, ns)
f <- function(target_arg) 0L
invisible(compiler::enableJIT(3L))
print(f(1L))
print(f(1L))
print(f(1L))
print(f(1L))
print(hits)
