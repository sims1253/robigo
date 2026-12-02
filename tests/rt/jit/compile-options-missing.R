# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A compilerOptions binding that is gone is get()'s error in the compile's
# reads (getCompilerOption's get(name, compilerOptions)): the compile
# fails, tryCmpfun's handler reports it (suppressAll FALSE), and the
# closure runs uncompiled.
o <- compiler:::compilerOptions
rm("suppressUndefined", envir = o)
assign("suppressAll", FALSE, envir = o)
f <- function() { for (i in 1:2) NULL; 42 }
print(f())
