# lapply over an atomic vector with a small compiled closure: the element
# is a new object each time, but a free variable or a constant the closure
# returns is the object itself.
g <- 42
invisible(tracemem(g))
same <- function(f, x = 1:2000) {
  f <- compiler::cmpfun(f)
  a <- lapply(x, f)
  c(identical(tracemem(g), tracemem(a[[2000]])), identical(tracemem(a[[1999]]), tracemem(a[[2000]])), sum(unlist(a)))
}
print(same(function(x) g))
print(same(function(x) { y <- g; if (x > 10) y else x }))
print(same(function(x) { x <- g; x }))
print(same(function(x) if (x > 10) (g) else x))
print(same(function(x) as.double(g)))
print(same(function(x) if (x > 10) 7 else x)[3])
print(same(function(x) { k <- 0; for (i in 1:2) k <- k + x; if (k > 5) g else k }))
print(same(function(x) x))
print(same(function(x) if (x > 10) x else x + 1L))
print(same(function(x) { y <- x; y }))
print(same(function(x) as.integer(x)))
print(same(function(x) x, x = seq(0.5, 1000, by = 0.5)))
# a logical constant is the shared R_TrueValue, R_FalseValue or
# R_LogicalNAValue
print(same(function(x) TRUE)[2])
print(same(function(x) if (x > 10) NA else FALSE)[2])
print(same(function(x) { y <- FALSE; y })[2])
