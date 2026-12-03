# A loop whose body never falls through to its end (it leaves by return,
# break or next): no path reaches the loop's next round from the body's
# end (C1 round 11, Fable's w04; the crosscheck's ForDone registers).
options(keep.source = FALSE)
a <- function(x) { for (i in x) { if (i > 2L) break; return(i) }; -1L }
b <- function(x) { for (i in x) { if (i < 2L) next; return(i) }; -1L }
c1 <- function(x) { for (i in x) return(i); -1L }
d <- function(x) { for (i in x) if (i > 2L) break else return(i); -1L }
e <- function(x) { n <- 0L; while (n < 4L) { n <- n + 1L; if (n < 2L) next; return(n) }; -1L }
f <- function(x) { n <- 0L; repeat { n <- n + 1L; if (n > 2L) break; return(n) }; -1L }
g <- function(x) { for (i in x) { if (i < 2L) next; if (i > 3L) break; return(i) }; -1L }
h <- function(x) { for (i in x) { if (i < 2L) next else return(i) }; -1L }
k <- function(x) { for (i in x) { if (i > 2L) break; stop("s") }; -1L }
for (fn in c("a", "b", "c1", "d", "e", "f", "g", "h")) for (j in 1:3) cat(fn, j, ":", get(fn)(1:4), get(fn)(integer()), "\n")
for (j in 1:3) cat("k", j, ":", tryCatch(k(1:4), error = function(e) conditionMessage(e)), "\n")
