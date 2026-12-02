# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# One classed call object (P) in two conditions: cmp.R folds each where
# its one pass meets it, so the second fold comes after the function
# literal's reads, and the `+.cls` method runs once per fold.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
n <- 0L
`+.cls` <- function(e1, e2) { n <<- n + 1L; cat("fold\n"); n == 1L }
p <- substitute(V + 1, list(V = structure(1, class = "cls")))
f <- eval(substitute(function() {
    for (i in 1:2) NULL
    if (P) NULL
    g <- function() NULL
    if (P) return(42L)
    3
}, list(P = p)))
print(f())
