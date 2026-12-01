# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# Byte code of a version bcEval does not run (mkCode's 99) that the JIT's
# compile returns, for a closure (tryCmpfun) and for a top-level loop
# (tryCompile): bcEval falls back to evaluating the code's source
# expression, at the call that compiled it and at later calls.
ns <- asNamespace("compiler")
unlockBinding("tryCmpfun", ns)
unlockBinding("tryCompile", ns)
bad <- .Internal(mkCode(c(99L, 1L), list(quote(cat("fallback\n")))))
assign("tryCmpfun", function(f) .Internal(bcClose(formals(f), bad, environment(f))), envir = ns)
assign("tryCompile", function(e, env, options, srcref) bad, envir = ns)
f <- function() { for (i in 1:2) NULL; cat("source\n") }
f()
f()
for (i in 1:2) cat("loop\n")
