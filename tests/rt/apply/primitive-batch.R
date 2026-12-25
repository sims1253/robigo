# Cross warm-up and poll boundaries, with dispatch and errors mid-batch.
length.foo <- function(x) 91L
sum.foo <- function(..., na.rm = FALSE) 92L
names.foo <- function(x) "method"
xs <- rep(list(1:3), 400)
xs[[29]] <- structure(1L, class = "foo")
xs[[33]] <- NA_integer_
xs[[40]] <- integer()
k <- c(1, 28:30, 33, 40, 399)
print(vapply(xs, length, 0L)[k])
print(vapply(xs, sum, 0L)[k])
print(vapply(xs, sum, 0, na.rm = TRUE)[k])
print(lapply(xs, names)[28:30])
print(lapply(xs, length)[28:30])
xs[29:32] <- list(NULL, data.frame(x = 1:3), list(), list(1, 2))
print(vapply(xs, is.null, FALSE)[28:33])
print(vapply(xs, length, 0)[28:33])
print(lapply(xs, dim)[28:33])
print(vapply(rep("ab", 30), length, 0L)[29:30])
print(vapply(rep("ab", 30), length, 0L, USE.NAMES = FALSE)[29:30])
ys <- rep(list(3:1), 35)
for (fun in list(min, max, any, all)) print(lapply(ys, fun)[34:35])
ys[[23]] <- c(.Machine$integer.max, 1L)
print(tryCatch(vapply(ys, sum, 0L), error = conditionMessage))
print(tryCatch(vapply(ys, length, integer(2)), error = conditionMessage))
ys[[23]] <- c(1, 2)
print(vapply(ys, sum, 0)[22:24])
print(vapply(1:40, sum, 0L, 3L)[39:40])
