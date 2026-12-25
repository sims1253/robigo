along <- function(x) {
    s <- 0
    for (i in 1:200) for (j in seq_along(x)) s <- s + j
    s
}
seqint <- function(n) {
    s <- 0
    for (i in 1:200) for (j in seq.int(n)) s <- s + j
    s
}
coerced <- function(k) {
    s <- 0
    for (i in 1:200) for (j in 1:as.integer(k)) s <- s + j
    s
}
print(c(along(rep(1, 10)), seqint(10), coerced(10.9)))
print(c(along(numeric()), seqint(0), seqint(-2), coerced(-2.5)))
