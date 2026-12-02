# The JIT's routing (the council's ruling of 2026-12-01 on #1029, step 3):
# folds of canonical base primitives on plain constants are pure, so
# robigo-rt's compiler keeps f's compile: folds whose argument is another
# fold's value (nested). g's folds include atan2() and choose(), which are
# closures in base (`.Internal`s behind R code): folding them runs that
# code, which the routing does not prove pure, so g's compile goes to cmp.R
# (tests/rt/jit-handoffs.txt: fold, once). A fold that warns is left to run
# (the warning is the call's, each time it runs); its warning is signalled
# at the compile, which constantFoldCall's tryCatch takes, so h's compile
# goes to cmp.R too (fold-condition, once). A global closure with a loop is
# compiled at its first call, one in a namespace at its second.
f <- function() { for (i in 1) NULL; c(1 + 2 * 3, -(2^10), (4 - 1) * (2 + 2), 7 %/% 2, 7 %% 3) }
print(f()); print(f())
g <- function() { for (i in 1) NULL; c(sqrt(16) + exp(0), atan2(1, 2), choose(5, 2), log(8, 2)) }
environment(g) <- asNamespace("compiler")
print(g()); print(g()); print(g())
h <- function() { for (i in 1) NULL; sqrt(-1) }
environment(h) <- asNamespace("compiler")
print(h()); print(h()); print(h())
