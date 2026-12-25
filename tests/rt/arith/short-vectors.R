# `+ - * /` on short plain double vectors, and what must not take their short path
f <- function(x, y) list(x + y, x - y, x * y, x / y)
bits <- function(l) lapply(l, function(v) if (is.double(v)) format(v, digits = 17) else v)
nan <- NaN; na <- NA_real_
xs <- list(c(1.5, -2, 0, Inf), c(na, nan, -Inf, 3), 2.5, 3L, NA_integer_, na, nan, 0, -0, TRUE, NA,
           c(1, 2), c(1L, 2L, 3L, 4L), 4:1, double(0), c(a = 1, b = 2, c = 3, d = 4), matrix(c(1, 2, 3, 4), 2))
for (x in xs) for (y in xs) {
  r <- tryCatch(f(x, y), warning = conditionMessage, error = conditionMessage)
  print(if (is.list(r)) unlist(bits(r)) else r)
}
# the operands stay as they were, whoever else holds them
a <- c(1, 2, 3); b <- a; a <- a + 1; print(a); print(b)
g <- function(v) { w <- v; v <- v * 2; v <- v - w; list(v, w) }
print(g(c(1, 2, 3)))
h <- function(v) (v + 1) * (v + 1) - (v <- v / 2)
print(h(c(1, 2, 3)))
# lengths about the limit, and a long run that collects
for (n in c(1, 2, 62:66)) { x <- as.double(seq_len(n)); print(c(sum(x * 2 + 1), sum(x / x), sum(3L - x))) }
k <- function() { x <- c(0, 4.8, 8.3); v <- c(1, 2, 3); for (i in 1:50000) x <- x + .001 * v; x }
print(k(), digits = 15)
# visibility
(function() { x <- c(1, 2); x + 1 })()
x <- c(1, 2); x * 2
invisible(x) + 1
# elements of a sequence that is not expanded
s <- function(b, i) c(b[i], b[[i]])
b <- 1:7; print(s(b, 7)); print(s(b, 1L)); print(s(10:4, 2)); print(s(5, 1))
print(b[8]); print(tryCatch(b[[8]], error = conditionMessage)); print(b[0]); print(b[-1])
print(b[NA_integer_]); print(b[2.9])
r <- 0; for (i in 1:7) r <- r + b[i]; print(r)
