# `return` in an index of a complex assignment in a loop compiled at top
# level: bcEval's RETURN ends the loop's code (R_compileAndExecute), the
# loop's value NULL, invisible, and the code after the loop goes on
# (#1113). The translation keeps the index's code apart; its RETURN ends
# the loop's code through the record the loop runs in. `for`, `while`,
# `repeat`, nested loops, the loop's value and visibility, a getter's or
# setter's end dead code, a promise's loop (tryCatch), and a loop at top
# level evaluated from a function (eval in globalenv: the function goes on).
options(keep.source = FALSE)
r <- function(expr) tryCatch(expr, error = function(e) cat("Error:", conditionMessage(e), "\n"))
h <- function() eval(quote({ for (i in 1:3) { y <- list(1, 2); y[[if (i == 2L) return(i) else 1L]] <- 9 }; "after" }), globalenv())
r(print(h())); r(print(h()))
y <- list(1, 2)
x <- for (i in 1:3) { y[[if (i == 2L) return(i) else 1L]] <- 9; cat("i", i, "\n") }
print(x); print(i)
(for (i in 1:3) y[[if (i == 2L) return(i) else 1L]] <- 9)
i <- 0L
while (i < 5L) { i <- i + 1L; y[[if (i == 3L) return("w") else 1L]] <- i; cat("w", i, "\n") }
print(i)
i <- 0L
repeat { i <- i + 1L; y[[c(cat("r", i, "\n"), if (i == 2L) return(NULL) else 1L)[1L]]] <- i }
print(i)
for (j in 1:2) { for (i in 1:3) { y[[if (i == 2L) return(i) else 1L]] <- 9 }; cat("never", j, "\n") }
print(c(i, j))
v <- tryCatch(for (i in 1:3) { y[[if (i == 2L) return(i) else 1L]] <- 9; cat("t", i, "\n") }, error = function(e) conditionMessage(e))
print(v)
mm <- matrix(0, 2L, 2L)
for (i in 1:3) { mm[1L, sqrt(if (i == 2L) return(i) else 1)] <- i; cat("m", i, "\n") }
print(mm)
z <- list(a = list(1, 2))
for (i in 1:3) { z$a[[if (i == 3L) return(i) else i]] <- i * 100; cat("z", i, "\n") }
print(unlist(z))
for (i in 1:3) { y[[return(i)]] <- 1; cat("dead\n") }
print(i)
for (i in 1:2) { mm[return(i), ][1L] <- 9L; cat("dead\n") }
print(i)
LM <- list(matrix(1:4, 2L), 2L)
for (i in 1:3) { LM[[1L]][1L, if (i == 2L) return(i) else 1L] <- 0L; cat("lm", i, "\n") }
print(LM[[1L]])
k <- 0L
for (i in 1:4) { k <- k + 1L; y[[if (i == 3L) next else 1L]] <- k }
print(k)
on <- 0
g <- function() {
  on.exit(on <<- on + 1)
  for (i in 1:3) eval(quote(for (q in 1:3) y[[if (q == 2L) return(q) else 1L]] <- q), globalenv())
  "g-end"
}
print(g()); print(on); print(q)
for (i in 1:3) { y <- list(1, 2); y[[if (i == 2L) return(i) else 1L]] <- 9; cat("i", i, "\n") }
cat("after\n")
