# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# Each call of a closure takes its own JIT decision after its own matching
# (R_execClosure's R_CheckJIT): a warning of the outer call's matching
# (partial argument names) whose handler calls the closure again takes
# the first look (MAYBEJIT), and the outer call, entering its body after
# it, compiles it.
compiler::enableJIT(0L)
f <- function(argument) argument
options(warnPartialMatchArgs = TRUE)
compiler::enableJIT(3L)
v <- withCallingHandlers(f(arg = 1L), warning = function(w) {
  cat("inner:", f(argument = 2L), "\n")
  invokeRestart("muffleWarning")
})
print(v)
print(typeof(.Internal(bodyCode(f))))
