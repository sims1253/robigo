# The first named addend becomes the left operand on later iterations.
sum1 <- function(v) { s <- 0; for (i in seq_along(v)) s <- s + v[i]; s }
sum2 <- function(v) { s <- 0; for (i in seq_along(v)) s <- s + v[[i]]; s }
reverse <- function(v) { s <- 0; for (i in seq_along(v)) s <- v[i] + s; s }
write <- function(v) { for (i in seq_along(v)) v[i] <- i + 1; v }
v <- rep(1, 200)
dput(sum1(v))
names(v) <- paste0("v", seq_along(v))
dput(sum1(v))
dput(sum2(v))
dput(reverse(v))
dput(sum1(unname(v)))
w <- write(v)
dput(c(identical(names(w), names(v)), v[[1]], w[[1]], w[[200]]))
dput(v[NA_integer_])
dput(v[length(v) + 1L])
oob <- function(x) { s <- 0; for (i in 1:(length(x) + 1L)) s <- s + x[i]; s }
dput(oob(v))
m <- matrix(v, ncol = 1, dimnames = list(names(v), "col"))
sm <- function(m, n) { s <- 0; for (i in 1:n) s <- s + m[i, 1]; s }
dput(sm(m, length(v)))
`[.foo` <- function(x, i) 7
dput(sum1(structure(v, class = "foo")))
pair <- c(a = 1, b = 2)
dput(identical(names(sum1(pair)), "b"))
dput(pair[NA])
