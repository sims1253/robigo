# Hot recursive closures must still warn once and see a rebound base function.
f <- function(n, x) if (n <= 1) sqrt(x) else f(n - 1, x)
g <- function(n, x) if (n <= 1) log(x) else g(n - 1, x)
for (i in 1:20) {
    s <- f(10, 4)
    l <- g(10, 1)
}
print(c(s, l, f(5, NA_real_), f(5, NaN), f(5, Inf), g(5, 0)))
bad <- -1
print(f(5, bad))
print(g(5, bad))
tryCatch(f(5, "a"), error = function(e) print(conditionMessage(e)))
sqrt <- function(x) -x
h <- function(n, x) if (n <= 1) sqrt(x) else h(n - 1, x)
print(c(f(5, 4), h(5, 9)))
