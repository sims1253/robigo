# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# compilerOptions plain until a binding the compile forces makes one active:
# the function literal after the force is read then.
invisible(compiler:::compilerOptions)
e <- new.env()
delayedAssign("nchar", {
    cat("forced\n")
    o <- compiler:::compilerOptions
    rm("optimize", envir = o)
    makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
    base::nchar
}, assign.env = e)
attach(e, name = "package:base", warn.conflicts = FALSE)
f <- function(x) {
    for (i in 1:2) NULL
    if (1 == 1) { if (x) nchar("abc") }
    g <- function() NULL
    7
}
print(f(FALSE))
