# INTERIM(C1), until bar 1 of the council's ruling of 2026-12-01 (point 8):
# recorded, not ratcheted. At the default ROBIGO_RT_COMPILER=v2 a closure
# robigo-rt's Rust compiler (V2) compiles has no BCODESXP, so bodyCode()
# gives "language" where GNU R's gives "bytecode"; with the JIT's
# compiles cmp.R's (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt
# gives GNU R's output.
# B1 probe a: which activation of f(f(1)) runs compiled, under the default JIT.
# f is top-level and small: R_CheckJIT marks it MAYBEJIT at its first check
# and compiles it at its second (eval.c:1594-1614, TOP_SMALL_MAYBE).
bc <- function(fn) typeof(.Internal(bodyCode(fn)))
f <- function(x) {
  cat("enter: body is", bc(sys.function()), "\n")
  r <- x + 1
  cat("leave: body is", bc(sys.function()), "\n")
  r
}
cat("before:", bc(f), "\n")
f(f(1))
cat("after:", bc(f), "\n")
