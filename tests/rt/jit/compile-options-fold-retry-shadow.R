# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A fold whose method defines a global `+` after `1 + 2` was folded: GNU R
# keeps the constant 3 (cmp.R's one pass read isBaseVar("+") before the
# method ran).
`-.cls` <- function(e1, e2) {
    cat("shadow +\n")
    assign("+", function(e1, e2) { cat("global +\n"); 99 }, envir = globalenv())
    0
}
f <- eval(substitute(function() {
    for (i in 1:2) NULL
    a <- 1 + 2
    b <- V - 1
    a
}, list(V = structure(1, class = "cls"))))
print(f())
print(f())
