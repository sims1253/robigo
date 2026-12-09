# The long double accumulators the numeric policy routes, under exact (the
# default) as GNU R computes them: complex sum, mean and prod, integer
# prod, and the internal matrix products (options(matprod = "internal")).
h <- function(v) cat(sprintf("%a", v), "\n")
z <- complex(real = c(1e16, 1, -1e16, 0.1), imaginary = c(-1e16, 1/3, 1e16, 2))
h(Re(sum(z))); h(Im(sum(z)))
h(Re(mean(z))); h(Im(mean(z)))
h(Re(sum(z, NA, na.rm = TRUE)))
p <- complex(real = 1 + sin(1:500) / 7, imaginary = cos(1:500) / 9)
h(Re(prod(p))); h(Im(prod(p)))
h(prod(1:30)); h(prod(c(7L, NA, 3L), na.rm = TRUE))
h(mean(c(1L, 2L, 2147483647L, 2147483647L)))
h(mean(c(TRUE, FALSE, TRUE)))
options(matprod = "internal")
a <- matrix(c(1e16, 1, -1e16, 0.1, 1/3, 7), 2)
b <- matrix(c(1, 1, 1, 2, -1, 0.5), 3)
h(a %*% b); h(crossprod(t(a))); h(crossprod(t(a), b)); h(tcrossprod(a)); h(tcrossprod(a, t(b)))
ac <- a + 1i * a[, 3:1]
bc <- b - 2i * b
h(Re(ac %*% bc)); h(Im(ac %*% bc)); h(Re(crossprod(t(ac), bc))); h(Im(tcrossprod(ac, t(bc))))
