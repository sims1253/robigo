# An assignment cmp.R's checkAssign refuses (its target no symbol, `"y"[1]`,
# or its function no symbol, `(g)(x)`) is cmpSpecial's CALLSPECIAL `<-`:
# do_set evaluates the value, so a `return`, `break` or `next` there is the
# interpreter's (do_return's and do_break's findcontext), never RETURN or
# GOTO, in a closure and in a loop compiled at top level (C1 round 11,
# Fable's w02, w08, w14).
options(keep.source = FALSE)
show <- function(tag, f) for (k in 1:3) cat(tag, k, ":", tryCatch(format(f()), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
G <- function(e) eval(e, globalenv())
show("v1", function() G(quote({ for (i in 1:3) { "y"[1] <- return(5) }; 2 })))
show("v2", function() G(quote({ n <- 0L; repeat { n <- n + 1L; (g)(x) <- return(n) }; "after" })))
show("v3", function() G(quote({ for (i in 1:3) .Internal(cbind(return(7L), )); "after" })))
a <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 3L) (a)(x) <- break }; n }
b <- function() { n <- 0L; for (i in 1:5) { if (i == 3L) (b)(x) <- next; n <- n + 1L }; n }
c1 <- function() { n <- 0L; repeat { n <- n + 1L; if (n > 2L) "y"[1] <- break }; n }
d <- function() G(quote({ n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 3L) (d)(x) <- break }; n }))
e <- function() G(quote({ n <- 0L; for (i in 1:5) { if (i == 3L) (e)(x) <- next; n <- n + 1L }; n }))
f <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; (f)(x) <- if (i == 3L) return(n * 100L) else break }; n }
g <- function() { n <- 0L; for (i in 1:3) { n <- n + 1L; (g)(x) <- return(n) }; "after" }
h <- function() { n <- 0L; for (i in 1:3) { n <- n + 1L; (h)(x) <- (function() return(n))() }; "after" }
k <- function() G(quote({ n <- 0L; for (i in 1:3) { n <- n + 1L; if (i == 2L) (k)(x) <- return(n) else next }; "after" }))
for (fn in c("a", "b", "c1", "d", "e", "f", "g", "h", "k")) show(fn, get(fn))
# at the script's top level
n <- 0L
for (i in 1:5) { n <- n + 1L; if (i == 3L) (a)(x) <- break }
print(n)
y <- 1
for (i in 1:3) { cat("i", i, "\n"); "y"[1] <- return(5) }
cat("after the loop\n")
