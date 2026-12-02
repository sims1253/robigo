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
