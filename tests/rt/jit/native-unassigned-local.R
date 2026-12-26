# A closure's variable that only some paths assign: on the others it is the
# enclosing frame's, or an error, once the closure is native code too.
y <- 42
f <- compiler::cmpfun(function(x) { if (x >= 0) { } else { y <- 1 }; y })
a <- lapply(1:2000, f); print(a[[2000]]); print(range(unlist(a)))
invisible(tracemem(y)); print(identical(tracemem(y), tracemem(a[[2000]])))
for (k in 1:3000) r <- f(k); print(r); print(f(-1)); print(f(1))
print(sum(sapply(1:3000, f))); print(sum(vapply(1:3000, f, 0)))
s <- 0; for (k in 1:3000) s <- s + f(k); print(s)
g <- compiler::cmpfun(function(n) { while (n > 5) { y <- n; n <- n - 1 }; y })
for (k in 1:3000) r <- g(3); print(r); print(g(9)); print(g(5))
w <- compiler::cmpfun(function(n) { k <- 0; while (k < 3) { if (k == 1) y <- 5; k <- k + 1; if (n > 0) next; y }; y + n })
for (k in 1:3000) r <- w(k %% 2); print(r)
h <- compiler::cmpfun(function(n) { if (n > 0) zz <- 1; zz })
for (k in 1:3000) r <- h(k); print(r); print(tryCatch(h(-1), error = conditionMessage))
# recursive, and called by another native closure
fib <- compiler::cmpfun(function(n) { if (n < 2) y <- n; if (n < 2) y else fib(n - 1) + fib(n - 2) + y - 42 })
print(fib(15))
o <- compiler::cmpfun(function(n) { t <- 0; for (i in 1:n) t <- t + f(i); t }); for (k in 1:50) r <- o(100); print(r)
# in a loop at top level of a function
l <- compiler::cmpfun(function(n) { t <- 0; for (i in 1:n) { if (i > n - 2) y <- 1; t <- t + y }; t })
for (k in 1:5) print(l(1000))
# assigned on both paths
b <- compiler::cmpfun(function(x) { if (x > 10) y <- x else y <- -x; while (x > 1e6) x <- 0; y })
for (k in 1:3000) r <- b(k); print(r); print(b(3)); print(sum(sapply(1:100, b)))
