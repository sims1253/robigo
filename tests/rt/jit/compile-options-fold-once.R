# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A fold the compile evaluates (a classed constant in the code, its + method
# printing), before two function literals whose compilerOptions reads stop
# the compile: the fold is evaluated once, its value kept across the reads
# (cmp.R folds once).
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
`+.cls` <- function(e1, e2) { cat("fold\n"); TRUE }
f <- eval(substitute(function() {
    for (i in 1:2) NULL
    if (V + 1) NULL
    g <- function() NULL
    h <- function() NULL
    3
}, list(V = structure(1, class = "cls"))))
print(f())
