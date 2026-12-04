# `return` in an index of a complex assignment in byte code `eval` runs
# (compiler::compile's, no function): bcEval's RETURN ends that bcEval,
# `eval`'s value the RETURN's operand, visible as the operand left it,
# whatever runs the `eval` (a top-level loop, a function, a promise of
# `do.call`), and the code around goes on (#1113). The translation runs
# the assignment's plan in a record the index's RETURN ends.
options(keep.source = FALSE)
r <- function(expr) tryCatch(expr, error = function(e) cat("Error:", conditionMessage(e), "\n"))
y <- list(1, 2)
bc <- compiler::compile(quote({ y[[return(5)]] <- 1; 7 }))
bi <- compiler::compile(quote({ y[[return(invisible(6))]] <- 1; 7 }))
bn <- compiler::compile(quote({ y[[if (k == 2L) return(k) else 1L]] <- k; k + 10L }))
print(withVisible(eval(bc)))
print(withVisible(eval(bi)))
for (k in 1:3) { v <- eval(bc); cat("k", k, "v", v, "\n") }
for (k in 1:3) { v <- eval(bn); cat("k", k, "v", v, "\n") }
f <- function() eval(bc, globalenv())
for (k in 1:2) { v <- f(); cat("k", k, "v", v, "\n") }
g <- function() { y <- list(1, 2); w <- eval(bc); w + 100 }
print(g()); print(g())
h <- function() { y <- list(1, 2); v <- do.call(identity, list(bc)); v + 100 }
print(h()); print(h())
print(do.call(identity, list(bc)))
e <- new.env(); assign("y", list(1, 2), e)
for (k in 1:2) { v <- eval(bc, e); cat("k", k, "v", v, "\n") }
while (TRUE) { v <- eval(bc); cat("v", v, "\n"); break }
r(print(eval(bc, list(y = list(3, 4)))))
cat("end\n")
