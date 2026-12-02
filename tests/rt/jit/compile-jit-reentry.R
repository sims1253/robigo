# INTERIM(bar 1), the council's ruling of 2026-12-01 (point 8; bar 1 stays
# open past the routing):
# recorded, not ratcheted. A closure the JIT's routing keeps for
# robigo-rt's Rust compiler (V2; the default, ROBIGO_RT_COMPILER=auto) has
# no BCODESXP, so bodyCode() gives a symbol or "language" where GNU R's gives
# "bytecode"; with the JIT's compiles cmp.R's (ROBIGO_RT_COMPILER=always,
# rt-ci's step) robigo-rt gives GNU R's output.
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
