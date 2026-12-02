# The JIT's routing: `+` rebound to a closure in the global environment is
# no base variable for cmp.R, so `1 + 2` is neither folded nor inlined; it
# compiles as a call, findFunDef finding the closure and checkCall's
# match.call matching it (nothing to see). robigo-rt's compiler keeps the
# compile, and the closure runs at each call.
`+` <- function(e1, e2) { cat("plus\n"); base::`+`(e1, e2) }
f <- function() { for (i in 1) NULL; 1 + 2 }
print(f()); print(f())
rm(`+`)
g <- function() { for (i in 1) NULL; 1 + 2 }
print(g())
