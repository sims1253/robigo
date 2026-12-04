# An index of a complex assignment that is itself a subset whose end is
# dead code (a `return`, `break` or `next` as its index): the inner
# dispatch's jump reaches the label after it, and the outer index's code
# is the whole inner subset, not the inner subset's object alone (C1 round
# 12, Fable's x04: "subscript out of bounds" at always before). In a
# closure, handed off (id(1, 2): cmp.R's check-call note), and in a loop
# at top level. Where `return` is the index of a getter or setter of the
# assignment itself, its end is dead code too: compile-route-return-index.R.
options(keep.source = FALSE)
id <- function(v) v
a <- function(x) { m <- matrix(1:6, 2L); for (i in 1:3) m[m[return(i), 1L], 2L] <- 9L; m }
b <- function(x) { O <- list(1L, 2L); for (i in 1:3) O[[O[[return(i)]]]] <- 9L; O }
c2 <- function(x) { O <- list(a = 1:3, b = 2L); for (i in 1:3) names(O)[O[[return(i)]]] <- "z"; O }
d <- function(x) { if (x > 99L) id(1, 2); m <- matrix(1:6, 2L); for (i in 1:3) m[m[return(i), 1L], 2L] <- 9L; m }
e <- function(x) { m <- matrix(1:6, 2L); for (i in 1:3) m[1L, m[i, return(i)]] <- 9L; m }
g <- function(x) { m <- matrix(1:6, 2L); for (i in 1:3) { if (i == 2L) m[m[return(i), 1L], 2L] <- 9L; m[1L, 1L] <- i }; m }
h <- function(x) { m <- matrix(1:6, 2L); for (i in 1:3) m[m[[next]], 2L] <- 9L; m }
k2 <- function(x) { O <- list(1L, 2L); for (i in 1:3) O[[1L]][O[[return(i)]]] <- 9L; O }
for (k in 1:3) for (f in c("a", "b", "c2", "d", "e", "g", "h", "k2"))
  cat(f, k, ":", tryCatch(paste(deparse(get(f)(1L)), collapse = ""), error = function(e) paste("ERROR", conditionMessage(e))), "\n")
m <- matrix(1:6, 2L); n <- 0L
for (i in 1:3) { n <- n + 1L; m[m[if (i == 2L) break else 1L, 1L], 2L] <- 9L }
print(n); print(m)
O <- list(1L, 2L); n <- 0L
for (i in 1:3) { n <- n + 1L; O[[O[[next]]]] <- 9L }
print(n); print(O)
