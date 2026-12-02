# The JIT never compiles a closure whose BODY is byte code (R_CheckJIT's
# TYPEOF(body) != BCODESXP, eval.c:1589), even byte code of a version
# bcEval does not run, which it evaluates as its source: a replaced
# tryCmpfun that installs version-99 byte code (its source 42L) is called
# once. Under R_JIT_STRATEGY=4 (no deferral of small functions: the first
# call compiles, and would at every later call too) every call runs the
# fallback. tests/rt/jit/compile-version-recheck.R is the same at the
# default strategy, a conformance case; this one needs the variable set
# before R starts, so robigo-rtapi's tests/jit_strategy.rs runs it.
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
print(hits)
