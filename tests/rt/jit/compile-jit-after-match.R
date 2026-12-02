# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# R_CheckJIT and the compile come in R_execClosure, after applyClosure
# has matched the arguments and made the frame: a call whose matching
# fails (an unused argument) leaves the closure uncompiled, and an active
# compilerOptions binding is read only by a call that gets that far.
f <- function(x) { for (i in 1:2) NULL; x }
print(tryCatch(f(z = 1), error = function(e) conditionMessage(e)))
print(typeof(.Internal(bodyCode(f))))
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("option read\n"); 2 }, o)
g <- function(x) { for (i in 1:2) NULL; x }
print(tryCatch(g(z = 1), error = function(e) conditionMessage(e)))
print(g(1))
print(typeof(.Internal(bodyCode(g))))
