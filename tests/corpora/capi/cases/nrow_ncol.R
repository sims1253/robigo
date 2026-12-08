# R_nrow / R_ncol: data frames (compact, negative compact and explicit row
# names, no rows), a matrix, a plain vector.
dyn.load("nrow_ncol.so")
f <- function(x) .Call("capi_nrow_ncol", x)
f(data.frame(a = 1:3, b = letters[1:3]))
f(data.frame(a = 1:3, row.names = c("x", "y", "z")))
d <- data.frame(a = 1:4); attr(d, "row.names") <- c(NA_integer_, -4L); f(d)
f(data.frame(a = integer(), b = character(), c = double()))
f(matrix(0, 2, 5))
f(1:7)
