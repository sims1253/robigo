# The JIT's routing: a literal in the code that is an object (a classed
# constant substituted in): checkConst's length() dispatches to its method
# (cmp.R:427-432), which is R code, so the compile goes to cmp.R.
length.cls <- function(x) { cat("length.cls\n"); 1L }
f <- eval(substitute(function() { for (i in 1) NULL; V }, list(V = structure(1, class = "cls"))))
print(unclass(f())); print(unclass(f()))
