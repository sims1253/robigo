# Force a slow index after native stores, then check the whole vector.
f <- function(a, b) {
    y <- z <- integer(8)
    for (i in 1:128) y[(a[i] %% b[i]) + 4L] <- i
    for (i in 1:128) z[(a[i] %/% b[i]) + 4L] <- i
    list(y, z)
}
a <- c(rep(5L, 122), -5L, 5L, -5L, 5L, NA_integer_, 5L)
b <- c(rep(3L, 122), 3L, -3L, -3L, 0L, -1L, NA_integer_)
print(f(a, b))
b[126] <- 2L
print(f(as.double(a), b))
