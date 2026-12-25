f <- function(x) abs(x)
g <- function(x) trunc(x)
run <- function(f, x) { s <- 0; for (i in 1:length(x)) s <- s + f(x[i]); s }
x <- rep(-2.5, 1200)
print(c(run(f, x), run(g, x), run(f, x)))
print(sum(vapply(x, f, 0.0)))
print(lapply(x, f)[[1200]])
print(vapply(c(-1L, NA_integer_, -2147483647L - 1L), f, 0L))
special <- rep(c(NA_real_, NaN, Inf, -Inf, 0, -0.0), 24)
for (fun in list(function(z) is.na(z), function(z) is.nan(z), function(z) is.finite(z)))
    print(vapply(special, fun, FALSE)[139:144])
for (fun in list(function(z) min(z, -0.0), function(z) max(z, 0.0)))
    print(1 / vapply(special, fun, 0.0)[139:144])
print(sum(vapply(x, function(z) as.double(length(z)), 0.0)))
coerce <- function(x) {
    for (i in seq_along(x)) x[i] <- as.integer(x[i])
    x
}
print(coerce(c(rep(3.75, 140), 2147483647.9, -2147483647.9, NA, NaN, 1e20))[141:145])
print(vapply(c(rep(1.9, 140), 1e20), function(x) as.integer(x), 0L)[141])
abs <- function(x) -99
print(c(f(5), run(f, x), vapply(x, f, 0.0)[[1200]], lapply(x, f)[[1200]]))
