# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# An option read that rebinds base's `+` in the middle of a compile: the
# later fold of 999L + 999L calls the new `+`, as cmp.R reads getFoldFun's
# binding when it gets to the fold, after the read.
o <- compiler:::compilerOptions
env <- baseenv()
plus <- base::`+`
unlockBinding("+", env)
rm("optimize", envir = o)
n <- 0L
makeActiveBinding("optimize", function() {
    n <<- n + 1L
    if (n == 3L) {
        cat("rebind\n")
        assign("+", function(e1, e2) {
            if (identical(e1, 999L) && identical(e2, 999L)) {
                cat("fold\n")
                FALSE
            } else plus(e1, e2)
        }, envir = env)
    }
    2
}, o)
f <- function() {
    for (i in 1:2) NULL
    if (1L == 1L) g <- function() NULL
    if ((999L + 999L) == 1998L) return(42L)
    3L
}
print(f())
assign("+", plus, envir = env)
