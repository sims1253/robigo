# Arguments forced before the call (mapply, Reduce, forceAndCall) whose value
# is read straight off a variable or `x[[i]]`: what is not that plain.
show <- function(a, b) paste(deparse(substitute(a)), "|", deparse(substitute(b)), "|", a, b)
print(mapply(show, 1:2, c("x", "y"))); print(mapply(show, list(1, "b"), c(p = TRUE, q = NA)))
print(mapply(function(a, b) a + b, 1:3, 0.5)); print(mapply(rep, 1:3, 3:1)); print(mapply(function(x, y) seq_len(x) + y, c(a = 1, b = 2), c(A = 10, B = 0)))
print(mapply(function(d, k) class(d), as.Date("2020-01-01") + 0:1, 1:2)); print(mapply(function(f, k) format(f), factor(c("u", "v")), 1:2))
print(mapply(function(...) sum(...), 1:3, 4:6, 7:9)); print(mapply(identity, NULL)); print(mapply(function(x, n) x, c("a", NA), 1:4))
print(mapply(function(a, b) typeof(a), list(NULL, quote(x), quote(f(x))), 1:3)); print(Map(function(k, v) v * 2, c("a", "b"), 1:2))
print(Reduce(`+`, 1:5, accumulate = TRUE)); print(Reduce(function(a, b) paste0(a, b), letters[1:4], accumulate = TRUE, right = TRUE))
print(Reduce(function(a, b) { a[1] <- a[1] + b; a }, 1:3, c(0, 9), accumulate = TRUE)); print(Reduce(function(a, b) substitute(b), list(1, 2, 3)))
print(Reduce(function(a, b) c(a, list(b)), list(1, NULL, "z"), list())); print(tryCatch(Reduce(function(a, b) stop("at ", b), 1:3), error = conditionMessage))
f <- function() { `[[` <- function(x, i) { cat("mine\n"); base::`[[`(x, i) }; x <- list(1, 2); i <- 2; forceAndCall(1, function(v) v, x[[i]]) }; print(f())
g <- function(v) forceAndCall(1, function(a) { v <<- 0; a }, v[[1]]); print(g(c(7, 8))); i <- 3
print(tryCatch(forceAndCall(1, identity, letters[[27]]), error = conditionMessage)); x <- 1:3; print(forceAndCall(2, function(a, b) a + b, x[[i]], i)); print(forceAndCall(1, function(a) a, x[[2.7]]))
print(tryCatch(forceAndCall(1, function(a) a, x[[NA]]), error = conditionMessage)); print(tryCatch(forceAndCall(1, function(a) a, nosuch), error = conditionMessage))
h <- function(u) forceAndCall(1, function(a) missing(a), u); print(tryCatch(h(), error = conditionMessage)); makeActiveBinding("ab", function() { cat("read\n"); 5 }, environment()); print(forceAndCall(1, function(a) a + a, ab))
l <- structure(list(1, 2), class = "lk"); `[[.lk` <- function(x, i) "lk elt"; print(forceAndCall(1, function(a) a, l[[1]])); n <- list(list(3, 4), 5:6); print(forceAndCall(2, function(a, b) c(a, b), n[[1]][[2]], n[[2]][[1]]))
print(forceAndCall(1, function(a) { a[1] <- 100L; a }, x)); print(x); r <- function(n) if (n) forceAndCall(1, function(m) r(m - 1), n) else "deep"; print(r(50))
