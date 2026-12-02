# Recorded, not ratcheted: a case of the JIT's compiles by cmp.R
# (ROBIGO_RT_COMPILER=always, rt-ci's step, which requires it; the
# council's ruling of 2026-12-01, point 9). At the default
# ROBIGO_RT_COMPILER=v2 robigo-rt's Rust compiler compiles the closure and
# the replaced tryCmpfun is not called.
# A compile during a compile of the same closure (the compiler hook turns
# the JIT on and calls it): the inner compile installs byte code and runs
# it (77), then the outer one installs version-99 byte code (its source
# 42L), whose BODY replaces the inner's, and bcEval falls back to its
# source at every call after. (The loop makes the closure compile at its
# first call under the default strategy; Sol's round-7 probe.)
invisible(compiler::enableJIT(0L))
ns <- asNamespace("compiler")
orig <- get("tryCmpfun", ns)
unlockBinding("tryCmpfun", ns)
inner <- compiler::cmpfun(function(target_arg) 77L)
outer <- .Internal(mkCode(c(99L, 1L), list(quote(42L))))
hits <- 0L
assign("tryCmpfun", function(g) {
    if (!identical(names(formals(g)), "target_arg")) return(orig(g))
    hits <<- hits + 1L
    if (hits == 1L) {
        invisible(compiler::enableJIT(3L))
        print(f(2L))
        invisible(compiler::enableJIT(0L))
        .Internal(bcClose(formals(g), outer, environment(g)))
    } else inner
}, ns)
f <- function(target_arg) { for (i in 1:2) NULL; 0L }
invisible(compiler::enableJIT(3L))
print(f(1L))
print(f(1L))
print(hits)
