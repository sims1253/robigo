# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# compilerOptions' reads in the order of cmp.R's compile: the entry's
# (make.toplevelContext), then the function context's after its funEnv
# (make.functionContext), and only then the code's generation, which here
# forces a delayed binding the call's inlining looks up (an attached
# frame's `nchar`). An active binding on `optimize` shows each read.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
e <- new.env()
delayedAssign("nchar", { cat("forced\n"); base::nchar }, assign.env = e)
attach(e, name = "shadow", warn.conflicts = FALSE)
f <- function(x) { for (i in 1:2) NULL; nchar(x) }
print(f("abc"))
