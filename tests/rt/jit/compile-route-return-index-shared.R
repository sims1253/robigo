# One index expression in two codes, shared through `call()`: a top-level
# loop's complex assignment, where the index's RETURN ends the loop's code
# (R_compileAndExecute's bcEval), and a function's promise, where it is
# RETURNJMP and returns from the function. Each code runs its own: the
# loop's step holds the index's code, which the promise's compile does not
# replace, in either order.
options(keep.source = FALSE)
y <- list(1, 2)
f <- function(x) x
e <- quote(y[[if (i == 2L) return(5) else 1L]] <- 1)
g <- function(i) NULL
body(g) <- call("{", quote(y <- list(1, 2)), call("f", e), 7)
L <- call("for", quote(i), 1:3, call("{", e, quote(print(withVisible(g(i))$value)), quote(cat("i", i, "\n"))))
eval(L)
cat("first", i, "\n")
eval(L)
cat("again", i, "\n")
# the promise's RETURNJMP runs first in each pass
e2 <- quote(y[[if (i == 2L) return(6) else 1L]] <- 1)
g2 <- function(i) NULL
body(g2) <- call("{", quote(y <- list(1, 2)), call("f", e2), 8)
L2 <- call("for", quote(i), 1:3, call("{", quote(print(g2(i))), e2, quote(cat("i", i, "\n"))))
eval(L2)
cat("first", i, "\n")
eval(L2)
cat("again", i, "\n")
# the function's code first
e3 <- quote(y[[if (i == 2L) return(9) else 1L]] <- 1)
g3 <- function(i) NULL
body(g3) <- call("{", quote(y <- list(1, 2)), call("f", e3), 10)
print(g3(1L)); print(g3(2L)); print(g3(2L))
L3 <- call("for", quote(i), 1:3, call("{", quote(print(g3(i))), e3, quote(cat("i", i, "\n"))))
eval(L3)
cat("first", i, "\n")
print(g3(2L))
eval(L3)
cat("end", i, "\n")
# a shared index without a return(): inline index code and promise code do
# not overwrite each other's visibility behavior
e4 <- quote(z$a <- 1L)
g4 <- function() NULL
body(g4) <- call("{",
                 quote(w <- c(u = 1, v = 2)),
                 quote(z <- list(a = 0L)),
                 call("return",
                      call("<-",
                           call("[", quote(names(w)), e4),
                           call("invisible", call("identity", e4)))))
for (k in 1:2) {
  v <- withVisible(g4())
  cat("g4", k, v$visible, v$value, "\n")
}
# shared between a setter's RHS (`a[1L] <- e`) and a later index (`b[e] <- 9L`)
e5 <- quote(z$a <- 1L)
g5 <- function() NULL
body(g5) <- call("{",
                 quote(z <- list(a = 0L)),
                 quote(a <- 1:2),
                 quote(b <- 1:2),
                 call("<-", quote(a[1L]), e5),
                 call("<-", call("[", quote(b), e5), 9L),
                 quote(b))
for (k in 1:2) {
  cat("g5", k, g5(), "\n")
}
