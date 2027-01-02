# A loop of the AST interpreter continued as byte code: a condition an
# index of an assignment's target raises without a call of its own reports
# the assignment, as applydefine's record has it; elsewhere the function's
# call.
mk <- function(f) { environment(f) <- new.env(parent = globalenv()); f }
show <- function(e) {
  r <- tryCatch(e, error = identity, warning = identity)
  cat(conditionMessage(r), "|", deparse(conditionCall(r)), "\n")
}
show(mk(function(n) { x <- 1:3; s <- "a"; for (i in 1:n) x[if (i == n) seq_len(s) else 1L] <- 1L; x })(2000))
show(mk(function(n) { x <- 1:3; z <- 1i; for (i in 1:n) x[{ if (i == n) z %% z; 1L }] <- 1L; x })(2000))
show(mk(function(n) { x <- 1:3; r <- as.raw(1); for (i in 1:n) x[{ if (i == n) r:r; 1L }] <- 1L; x })(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) x[[as.integer(if (i == n) "z" else "1")]] <- 1L; x })(2000))
show(mk(function(n) { x <- 1:3; y <- 1:3; for (i in 1:n) x[{ y[as.integer(if (i == n) "z" else "1")] <- 2L; 1L }] <- 1L; x })(2000))
show(mk(function(n) { x <- matrix(1, 2, 2); for (i in 1:n) x[1L, if (i == n) seq_len("a") else 1L] <- 2; x })(2000))
show(local({ x <- 1:3; s <- "a"; for (i in 1:2000) x[if (i == 2000) seq_len(s) else 1L] <- 1L; x }))
show(mk(function(n) { x <- 0; for (i in 1:n) x <- x + as.integer(if (i == n) "z" else "1"); x })(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) x[1L] <- as.integer(if (i == n) "z" else "1"); x })(2000))
# after the index, the loop's own conditions again
f <- mk(function(n) { x <- numeric(3); for (i in 1:n) x[as.integer(i %% 3) + 1L] <- i; if (n) as.integer("q"); x })
show(f(2000))
options(warn = 1)
print(mk(function(n) { x <- 1:3; for (i in 1:n) x[as.integer(if (i == n) "z" else "1")] <- i; x })(2000))
