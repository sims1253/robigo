# The JIT's routing: cmp.R's recursion over a body takes evaluation depth,
# so a compile with little of options(expressions) left goes to cmp.R
# (which may then stop: "evaluation nested too deeply", taken by
# tryCmpfun, the closure left uncompiled). Either way the closure's value
# is the same; deep recursion near the limit errs as GNU R's does.
h <- function() { for (i in 1) NULL; list(1 + 2, c(1, 2, 3)[[2]], if (TRUE) "a" else "b") }
g <- function(n) if (n > 0) g(n - 1) else h()
options(expressions = 120)
str <- function(x) cat(unlist(x), "\n")
str(g(40))
str(g(40))
r <- tryCatch(g(200), error = function(e) conditionMessage(e))
print(r)
options(expressions = 5000)
str(h())
