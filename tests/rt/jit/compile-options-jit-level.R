# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# compilerOptions' reads run as the compile's own R code: a read that turns
# the JIT level up is seen by the reads after it (R_execClosure holds the
# level at 0 for the compile; no read resets it).
o <- compiler:::compilerOptions
rm("suppressAll", envir = o)
n <- 0L
makeActiveBinding("suppressAll", function() { n <<- n + 1L; if (n == 2L) compiler::enableJIT(1L); cat(compiler::enableJIT(-1L), "\n"); TRUE }, o)
f <- function() { for (i in 1:2) NULL; g <- function() 1; g() }
print(f())
