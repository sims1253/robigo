# INTERIM(C1), until bar 1 of the council's ruling of 2026-12-01 (point 8):
# recorded, not ratcheted. At the default ROBIGO_RT_COMPILER=v2 a closure
# robigo-rt's Rust compiler (V2) compiles has no BCODESXP, so bodyCode()
# gives "language" where GNU R's gives "bytecode"; with the JIT's
# compiles cmp.R's (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt
# gives GNU R's output.
# B1 probe g: R code that runs while the outer call's arguments are matched
# (a partial-match warning's calling handler) and calls the same closure.
# GNU R matches in applyClosure, before R_execClosure's R_CheckJIT, so the
# handler's call is checked first and the outer call second.
bc <- function(fn) typeof(.Internal(bodyCode(fn)))
options(warnPartialMatchArgs = TRUE)
f <- function(xyz) { a <- bc(f); cat("f(", xyz, "):", a, "->", bc(f), "\n"); invisible(xyz) }
withCallingHandlers(f(xy = 1), warning = function(w) { f(2); invokeRestart("muffleWarning") })
cat("after:", bc(f), "\n")
f(3)
# the same when the handler's call is the one that compiles
g <- function(xyz) { a <- bc(g); cat("g(", xyz, "):", a, "->", bc(g), "\n"); invisible(xyz) }
g(0)
withCallingHandlers(g(xy = 1), warning = function(w) { g(2); invokeRestart("muffleWarning") })
cat("after:", bc(g), "\n")
