# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A closure of source made at run time under a namespace is compiled by
# the JIT as any other, and cmpCall's findFunDef check of a call it does
# not inline forces a lazy binding of the name. (A loop: R_CheckJIT
# compiles a small closure outside the global environment only with one.)
e <- new.env()
delayedAssign("myfun", { cat("forced\n"); function(x) x }, assign.env = e)
attach(e, name = "lazy", warn.conflicts = FALSE)
f <- function(x) { for (i in 1:2) NULL; if (x) myfun(x); 7 }
environment(f) <- new.env(parent = asNamespace("compiler"))
cat("call 1\n"); print(f(FALSE))
cat("call 2\n"); print(f(FALSE))
