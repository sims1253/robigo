# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# compilerOptions are read in every compile, as cmp.R reads them: at the
# compile's entry (make.toplevelContext) and again for each function
# context (make.functionContext: the closure's body, and each `function`
# literal its code holds). An active binding on `optimize` counts them.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
n <- 0L
makeActiveBinding("optimize", function() { n <<- n + 1L; 2 }, o)
f <- function() { for (i in 1:2) NULL; g <- function(x) x + 1; g(1) }
print(f())
cat("reads for a closure with one function literal:", n, "\n")
n <- 0L
h <- function() { for (i in 1:2) NULL; 0 }
print(h())
cat("reads for a closure with none:", n, "\n")
