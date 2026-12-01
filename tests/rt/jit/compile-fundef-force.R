# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# cmpCall's findFunDef for a call the compiler does not inline: a lazy
# binding of the function's name is forced by the compile (its notes'
# check, made with the notes suppressed too), at the second call.
invisible(compiler::enableJIT(2))
e <- new.env()
delayedAssign("myfun", { cat("forced\n"); function(x) x }, assign.env = e)
attach(e, name = "lazy", warn.conflicts = FALSE)
f <- function(x) { if (x) myfun(x); 7 }
cat("call 1\n"); print(f(FALSE))
cat("call 2\n"); print(f(FALSE))
