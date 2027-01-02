# A store into a vector `sort` made ends what it recorded of the elements'
# order and NAs, whichever code stores: the AST interpreter, byte code, a
# native loop.
s <- function(x) sort(x, method = "radix")
chk <- function(x) cat(is.unsorted(x), anyNA(x), "|", utils::head(sort(x), 3), "|", range(x), "\n")
d <- as.numeric(c(500, 1:499))
mk <- list(
  function(n) { x <- s(d); for (i in 1:n) x[i] <- -i; x },
  function(n) { x <- s(d); for (i in 1:n) x[i] <- if (i == 300) NA else 1; x },
  function(n) { x <- s(d); y <- 0; for (i in 1:n) if (i == 400) x[i] <- -5 else y <- y + 1; x },
  function(n) { x <- s(d); for (i in 1:(n %/% 2)) { t <- x[i]; x[i] <- x[n - i + 1]; x[n - i + 1] <- t }; x },
  function(n) { x <- s(as.integer(d) + 0L); for (i in 1:n) x[i] <- -i; x },
  function(n) { x <- s(d); dim(x) <- c(50, 10); for (i in 1:50) for (j in 1:10) x[i, j] <- -(i * j); c(x) },
  function(n) { x <- s(d); dim(x) <- c(50, 10); for (i in 1:50) for (j in 1:10) x[i, j] <- -(i * j); dim(x) <- NULL; x },
  function(n) { x <- s(d); i <- 0L; while (i < n) { i <- i + 1L; x[[i]] <- n - i }; x },
  function(n) { x <- s(d); g <- function() for (i in 1:n) x[i] <<- -i; g(); x },
  function(n) { x <- s(d > 250); for (i in 1:n) x[i] <- i %% 2L == 0L; x },
  function(n) { x <- s(d); z <- 0; for (i in 1:n) { x[i] <- -i; z <- z + is.unsorted(x) + anyNA(x) }; print(z); x },
  function(n) { x <- s(5); for (i in 1:2000) x <- x + 1; x <- x + NA; x },
  function(n) { x <- s(5); x[1] <- NA; x })
for (k in seq_along(mk)) { f <- compiler::cmpfun(mk[[k]]); for (r in 1:12) v <- f(500); cat(k, ""); chk(v); cat(k, ""); chk(mk[[k]](500)) }
wrapped <- function() { x <- .Internal(wrap_meta(c("a", "b", "c"), 1L, 1L)); x[2] <- NA_character_; x }
print(anyNA(wrapped())); print(anyNA(compiler::cmpfun(wrapped)()))
x <- s(c("b", "a", "c")); x[1] <- "z"; chk(x); x[[2]] <- "y"; chk(x)
x <- s(c(3, 1, 2)) * -1; chk(x); x <- -s(c(3, 1, 2)); chk(x)
x <- s(c(3, 1, 2)); y <- x; y[1] <- 10; chk(x); chk(y)
# the loop variable, one vector for every step
for (i in c(1, NA)) { if (!is.na(i)) .Internal(wrap_meta(i, 1L, 1L)); print(anyNA(i)) }
