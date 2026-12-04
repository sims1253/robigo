# The JIT's routing: T, F and pi are folded only while they are base's
# (constantFoldSym, cmp.R:438); rebound in the global environment they are
# variables, read at each run. robigo-rt's compiler keeps the compile.
f <- function() { for (i in 1) NULL; c(T, F, pi) }
print(f())
T <- 0; F <- 1; pi <- 3
g <- function() { for (i in 1) NULL; c(T, F, pi) }
print(g()); T <- 5; print(g())
rm(T, F, pi)
print(g()); print(f())
