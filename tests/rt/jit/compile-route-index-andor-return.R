# `&&` and `||` in a complex assignment's index whose right side returns:
# AND1ST and OR1ST jump to their label with the left value on the stack,
# so the index's code begins at the label for the slot above it (C1 round
# 13, Fable's a01 and a02: the index read the wrong register before). In
# closures, then handed off (id(1, 2): cmp.R's check-call note).
options(keep.source = FALSE)
id <- function(v) v
t <- function(f) for (k in 1:3) cat(deparse(body(f)[[3L]])[1L], "=>", tryCatch(paste(deparse(f()), collapse = ""), error = function(e) paste("ERROR", conditionMessage(e))), "\n")
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[(i > 1L) && return(i), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[(i > 5L) || return(i), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[1L, (i > 1L) && return(i)] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[if (i > 2L) return(1L) else ((i > 1L) && return(2L)), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[[(i > 1L) && return(i), 1L]] <- 9; m })
t(function() { O <- list(1, 2); for (i in 1:3) O[[(i > 1L) && return(i)]] <- 9; O })
t(function() { m <- array(0, c(2L, 2L, 2L)); for (i in 1:3) m[1L, (i > 1L) && return(i), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[{ repeat break; 1L }, 2L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[1L, { repeat break; 2L }] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[repeat break, 2L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[{ for (j in 1:2) break; 1L }, 2L] <- 9; m })
f <- function(x, ok) {
  if (length(x) > 99L) id(1, 2)            # cmp.R notes it: the compile is handed off
  m <- matrix(0, 2L, 2L)
  for (i in seq_along(x)) m[ok(x[[i]]) && return(i), 1L] <- 9
  m
}
for (k in 1:3) print(f(c(-1, 5, 7), function(v) v > 0))
g <- function(x) { if (length(x) > 99L) id(1, 2); m <- matrix(0, 2L, 2L); for (i in 1:3) m[sqrt(return(i)), 1L] <- 9; m }
for (k in 1:3) print(tryCatch(g(1), error = function(e) conditionMessage(e)))
h <- function(x) { if (length(x) > 99L) id(1, 2); m <- matrix(0, 2L, 2L); for (i in 1:3) m[is.na(x) || return(i), 1L] <- 9; m }
for (k in 1:3) print(tryCatch(h(1), error = function(e) conditionMessage(e)))
