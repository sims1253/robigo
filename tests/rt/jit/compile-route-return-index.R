# `return` in an index of a complex assignment's getter or setter, which
# makes the getter's or setter's end instruction dead code (cmp.R's
# cmpIndices go on after the RETURN): the translation's plan has the step,
# its index's code up to the dead end, whose RETURN ends the function
# (#1113). `[[<-` and `[<-` setters, `_N` and by the default method
# (`mm[return(2), ]`), an index after others (`y[[1, return(12)]]`), a
# getter (`y[[return(8)]][[1L]]`), `$<-` on a nested place, `names<-`'s
# getter, both arms returning, and a `next` taken first. Each closure runs
# twice (the JIT compiles it), and once more handed off (id(1, 2): cmp.R's
# check-call note).
options(keep.source = FALSE)
id <- function(v) v
r <- function(expr) tryCatch(expr, error = function(e) cat("Error:", conditionMessage(e), "\n"))
f <- function() { y <- list(1, 2); y[[return(5)]] <- 1; 7 }
g1 <- function() { mm <- matrix(0, 2L, 2L); mm[1L, sqrt(return(6))] <- 9; 7 }
g2 <- function() { y <- list(1, list(2)); y[[return(8)]][[1L]] <- 9L; 7 }
g3 <- function() { mm <- matrix(0, 2L, 2L); mm[return(2), ][1L] <- 9L; 7 }
g4 <- function() { y <- list(a = list(1)); y$a[[return(11)]] <- 9L; 7 }
g5 <- function() { y <- list(1, 2); y[[1, return(12)]] <- 9L; 7 }
g6 <- function(c) { y <- list(1, 2); y[[if (c) return(13) else return(14)]] <- 9L; 7 }
g7 <- function() {
  y <- list(1, 2); cat("a\n")
  for (i in 1:3) y[[if (i == 2L) next else 1L]] <- i
  y[[c(cat("b\n"), return(15))]] <- 1; 7
}
g8 <- function() { y <- list(a = 1, b = 2); names(y[[return(16)]])[1L] <- "z"; 7 }
g9 <- function() { mm <- matrix(0, 2L, 2L); mm[return(17), ] <- 9; 7 }
g10 <- function() { y <- list(1, 2); y[[1L]][[return(18)]] <- 9L; 7 }
g11 <- function() { a3 <- array(0, c(2L, 2L, 2L)); a3[1L, 1L, -return(19)] <- 9; 7 }
g12 <- function() { y <- list(1, 2); for (i in 1:3) y[[if (i == 2L) return(i * 10L) else 1L]] <- i; 7 }
h1 <- function(x) { if (x > 99L) id(1, 2); y <- list(1, 2); y[[return(21)]] <- 1; 7 }
h2 <- function(x) { if (x > 99L) id(1, 2); y <- list(1, list(2)); y[[return(22)]][[1L]] <- 9L; 7 }
h3 <- function(x) { if (x > 99L) id(1, 2); mm <- matrix(0, 2L, 2L); mm[1L, return(23)] <- 9; 7 }
for (k in 1:2) {
  r(print(f())); r(print(g1())); r(print(g2())); r(print(g3())); r(print(g4())); r(print(g5()))
  r(print(g6(TRUE))); r(print(g6(FALSE))); r(print(g7())); r(print(g8())); r(print(g9()))
  r(print(g10())); r(print(g11())); r(print(g12()))
  r(print(h1(1L))); r(print(h2(1L))); r(print(h3(1L)))
}
