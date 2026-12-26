h <- function(e) cat(format(e, digits = 15), "\n")
g <- function(a, b = 2, c = 3) a + b * c
h({s <- 0; for (i in 1:5000) s <- s + g(i, c = 1); s})
f <- function() { s <- 0; for (i in 1:5000) s <- s + g(i, c = 1) - g(c = i, 1) + g(b = 3, i, 2); s }; h(f()); h(f())
# partial match, NA default, unused argument, missing one, named duplicates
p <- function(alpha, beta = NA) if (is.na(beta)) alpha else beta
k <- function() { s <- 0; for (i in 1:3000) s <- s + p(al = i) + p(1, beta = i); s }; h(k()); h(k())
q <- function(x, y) x * 2; r <- function() { s <- 0; for (i in 1:3000) s <- s + q(i); s }; h(r())
q2 <- function(x, y) x + y; r <- function() { s <- 0; for (i in 1:3000) s <- s + if (i < 2900) q2(y = 1, i) else q2(i); s }; print(tryCatch(r(), error = conditionMessage))
print(tryCatch((function() { s <- 0; for (i in 1:3000) s <- s + g(i, z = 1) })(), error = conditionMessage))
# defaults changed under the loop's feet
w <- function() { s <- 0; for (j in 1:3) { for (i in 1:3000) s <- s + g(i); if (j == 1) formals(g)$b <<- 5; if (j == 2) g <<- function(a, b = 0, c = 0, d = 1) a + d }; s }; h(w()); h(w())
# recursion with defaults and names
fb <- function(n, a = 0, b = 1) if (n == 0) a else fb(n - 1, b = a + b, a = b); for (i in 1:200) x <- fb(50); h(x); h(fb(60, b = 2))
ack <- function(m, n = 1L) { if (m == 0L) return(n + 1L); if (n == 0L) return(ack(m - 1L)); ack(m - 1L, n = ack(m, n - 1L)) }; h(ack(2L, 6L)); h(ack(2L))
d <- function(n, k = n * 2) n + k; h({s <- 0; for (i in 1:3000) s <- s + d(i) + d(i, 1); s})
