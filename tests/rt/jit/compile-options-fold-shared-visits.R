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
