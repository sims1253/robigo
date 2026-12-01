# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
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
