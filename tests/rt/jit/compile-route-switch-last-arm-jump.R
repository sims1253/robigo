# A switch (or if) whose last arm jumps, as an operand after another: the
# arms that fall through meet at the switch's end, where the jumping arm
# never arrives (C1 round 11, Fable's w09; the crosscheck's join).
options(keep.source = FALSE)
a <- function(x) { r <- NULL; for (i in x) { r <- c(r, 1 + switch(i, 10, 20, break)) }; r }
b <- function(x) { r <- NULL; for (i in x) { r <- c(r, 100 + switch(i, 10, next, 30, break)) }; r }
c1 <- function(x) { n <- 0L; for (i in x) { n <- n + 1L; 1 + switch(2L, 1, break); n <- n + 10L }; n }
d <- function(x) { r <- NULL; for (i in x) r <- c(r, sum(i, switch(i, 10, 20, return(r)), 1000)); r }
e <- function(x) { r <- NULL; for (i in x) r <- c(r, i * 2 + switch(i + 5L, 4, break) ); r }
f <- function(x) { r <- NULL; for (i in x) r <- c(r, length(c(i, switch(i + 5L, 4, break)))); r }
g <- function(x) { r <- NULL; for (i in x) r <- c(r, i + switch(c("a", "b", "c", "d")[i], a = 1, b = , c = 3, break)); r }
h <- function(x) { r <- NULL; for (i in x) r <- c(r, i + (1 + switch(i, 10, 20, break)) * 2); r }
k <- function(x) { r <- NULL; for (i in x) r <- c(r, x[[switch(i, 2L, 1L, break)]] + i); r }
l <- function(x) { r <- NULL; for (i in x) r <- c(r, i + if (i < 3L) 10 else next); r }
for (fn in c("a", "b", "c1", "d", "e", "f", "g", "h", "k", "l"))
    for (j in 1:3) cat(fn, j, ":", tryCatch(format(get(fn)(1:4)), error = function(e) conditionMessage(e)), "\n")
v <- function(type) { y <- 1 + switch(type, a = 1, b = 2, return(NULL)); y * 10 }
for (j in 1:3) print(list(v("a"), v("b"), v("z")))
