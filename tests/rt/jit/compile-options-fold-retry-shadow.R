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
