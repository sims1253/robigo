# `||` or `&&` with a jump as an inline index (an argument code of the
# subset's, cmp.R's argument context: no tail, so its visibility is no
# one's) (C1 round 11, Fable's w13).
options(keep.source = FALSE)
f <- function(x) { n <- 0L; y <- list(1, 2); for (i in 1:4) { n <- n + 1L; y[[(i != 2L || next)]] <- 1; n <- n + 10L }; n }
g <- function(x) { y <- list(1, 2); z <- 0; for (i in 1:4) z <- y[[(i != 2L || next)]]; z }
h <- function(x) { y <- list(1, 2); for (i in 1:4) y[[(i == 2L && break) + 1L]] <- i; y }
k <- function(x) { y <- c(5, 6); for (i in 1:3) y[(i > 1L || next)]; withVisible(y[(TRUE || next)]) }
for (fn in c("f", "g", "h", "k")) for (j in 1:3) { cat(fn, j, ":\n"); print(get(fn)(1)) }
