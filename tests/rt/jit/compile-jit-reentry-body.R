# As compile-jit-reentry.R, with a replaced tryCmpfun that gives other byte
# code: the outer call, which compiles after the inner call ran, runs the
# compiled body it reads then (R_execClosure's BODY(op) after R_CheckJIT),
# not the source it matched its arguments for.
compiler::enableJIT(0L)
ns <- asNamespace("compiler")
unlockBinding("tryCmpfun", ns)
f <- function(argument) { cat("source\n"); argument }
alt <- compiler::cmpfun(function(argument) { cat("compiled\n"); argument })
assign("tryCmpfun", function(g) if (identical(g, f)) alt else g, ns)
options(warnPartialMatchArgs = TRUE)
compiler::enableJIT(3L)
v <- withCallingHandlers(f(arg = 1L), warning = function(w) {
  cat("inner:", f(argument = 2L), "\n")
  invokeRestart("muffleWarning")
})
print(v)
