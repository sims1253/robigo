# `return` (or `break`) as the index of a subset that is itself an index:
# the inner dispatch's end is dead code after RETURN, and the outer's end
# must be found by its label, not by the stack's top (C1 round 11,
# Fable's w10: "malformed byte code").
options(keep.source = FALSE)
a <- function(x) { for (i in 1:4) x[[x[[return(i)]]]]; -1L }
b <- function(x) x[[x[[return(7L)]]]]
c1 <- function(x) { y <- list(1, 2); y[[x[[return(8L)]]]] <- 1; y }
d <- function(x) x[x[[return(9L)]]]
e <- function(x) { if (x[[1L]] > 5L) return(0L); x[[x[[if (x[[2L]] == 2L) return(10L) else 1L]]]] }
f <- function(x) x[[x[[2L]] + x[[return(11L)]]]]
g <- function(x) x[[sqrt(x[[return(12L)]])]]
h <- function(x) x[[x[return(13L)]]]
k <- function(x) x[[x[[x[[return(14L)]]]]]]
l <- function(x) { for (i in 1:4) x[[x[[break]]]]; 15L }
m <- function(x) x[[c(1L, x[[return(16L)]])]]
n <- function(x) sum(x[[1L]], x[[x[[return(17L)]]]])
o <- function(x) { m <- matrix(1:4, 2L); m[x[[return(18L)]], 1L] }
p <- function(x) { y <- list(1, 2); y[[1L]][[x[[return(19L)]]]] <- 1; y }
for (fn in c("a", "b", "c1", "d", "e", "f", "g", "h", "k", "l", "m", "n", "o", "p"))
    for (j in 1:3) cat(fn, j, ":", tryCatch(format(get(fn)(c(1L, 2L, 3L))), error = function(e) conditionMessage(e)), "\n")
