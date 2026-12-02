# cmpMath1 and cmpPrim1 on a bare break: the operand's GOTO leaves the
# loop with nothing pushed, so the BASEGUARD's label is reached only by
# its fallback, which pushes the call's value (bcEval accepts it; C1
# round 9, Fable's l05).
options(keep.source = FALSE)
f <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) sqrt(break) }; n }
g <- function(x) { n <- 0L; repeat { n <- n + 1L; if (n > 2L) exp(break) }; n }
for (k in 1:3) { print(tryCatch(f(), error = function(e) conditionMessage(e))); print(tryCatch(g(), error = function(e) conditionMessage(e))) }
