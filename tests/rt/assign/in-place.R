# `x$name <- v`, `x[[i]] <- v` and `x[i] <- v` written in place: what must
# not see the write, and what is not one store.
library(utils)
f <- function() {
  # another holder of the list or vector
  x <- list(a = 1, b = "z"); y <- x; x$a <- 2; x[["b"]] <- "w"; x[[1]] <- 3
  str(list(x, y))
  v <- c(1, 2, 3); w <- v; v[2] <- 9; print(rbind(v, w))
  g <- function(l) { l$a <- 100; l$a }
  print(g(x)); str(x)
  # a value held elsewhere
  p <- list(v = NULL, w = 0); u <- c(1, 2); p$w <- u; u[1] <- 50; str(p)
  p$w[2] <- 7; print(u)
  # NULL deletes, a new name appends, a partial name is a new one
  p <- list(alpha = 1, beta = 2); p$alpha <- NULL; p$be <- 3; p$gamma <- 4; str(p)
  p[["be"]] <- NULL; p[[1]] <- NULL; str(p)
  print(p$gam); print(p$nothing)
  # cycles are copies
  x <- list(a = 1); x$a <- x; x$a <- x; str(x)
  x <- list(1, 2); x[[1]] <- x; x[[2]] <- list(x); str(x)
  # duplicate, empty and NA names
  d <- structure(list(1, 2, 3, 4), names = c("k", "k", "", NA)); d$k <- 10; d$`NA` <- 5; str(d)
  # the value of the assignment
  z <- list(a = 0); r <- (z$a <- 5L); r2 <- z$a <- r + 1L; print(c(r, r2, z$a))
  # storing functions, environments, calls
  z$a <- function(q) q + 1; print(z$a(1)); z$a <- quote(q + 1); print(z$a); z$a <- as.name("s"); print(z$a)
  # classed targets dispatch
  o <- structure(list(a = 1), class = "cls_t"); o$a <- 4; print(unclass(o)$a)
  # atomic vectors are coerced
  invisible()
}
`$<-.cls_t` <- function(x, name, value) { y <- unclass(x); y[[name]] <- value * 10; structure(y, class = "cls_t") }
for (i in 1:3) f()

g <- function() {
  e <- new.env(); e$n <- 0; for (i in 1:5) e$n <- e$n + i; print(e$n)
  # the binding's locks, active bindings, missing names
  lockBinding("n", e); print(tryCatch({ e$n <- 1; "set" }, error = conditionMessage)); unlockBinding("n", e)
  e$n <- NULL; print(is.null(e$n)); print(exists("n", e))
  makeActiveBinding("act", local({ s <- 0; function(v) if (missing(v)) s else { cat("set", v, "\n"); s <<- v * 2 } }), e)
  for (i in 1:2) e$act <- i
  print(e$act)
  lockEnvironment(e); print(tryCatch({ e$new <- 1; "set" }, error = conditionMessage)); e$n <- 3; print(e$n)
  # a function found through the frame before and after
  h <- new.env(); h$fn <- function() "one"; k <- function() eval(quote(fn()), h)
  print(k()); h$fn <- function() "two"; print(k()); h$fn <- 3
  print(tryCatch(k(), error = conditionMessage))
  # an environment and a variable of the same frame
  me <- environment(); val <- 1; for (i in 1:3) me$val <- val + 1; print(val)
  me$val <- "s"; print(val)
  # the environment's variable stays local
  out <- new.env(); out$x <- 1; (function() { out$x <- 2; print(ls()) })(); print(out$x)
  # a formal
  k2 <- function(a, b) { m <- environment(); m$a <- 5; m$b <- 6; c(missing(b), a, b) }; print(k2(1))
}
for (i in 1:3) g()

h <- function() {
  # growth, coercion, attributes
  x <- numeric(); for (i in 1:40) x[i] <- i; y <- x; x[41] <- 0; x[42] <- 1L; print(length(y)); print(sum(x))
  x[43] <- "s"; print(typeof(x)); print(length(x))
  n <- integer(); for (i in 1:20) n[i] <- i; n[21] <- 2.5; print(tail(n, 2)); n[1] <- NA; print(n[1:2])
  s <- character(); for (i in 1:20) s[i] <- "q"; s[22] <- "r"; print(tail(s, 3)); s[1] <- NA; print(s[1])
  l <- logical(); for (i in 1:9) l[i] <- i > 4; l[10] <- 1L; print(l)
  nm <- c(a = 1); for (i in 2:9) nm[i] <- i; print(nm); nm[3] <- 0; print(nm[1:4])
  q <- list(); for (i in 1:20) q[[i]] <- i; q2 <- q; q[[21]] <- "e"; print(c(length(q), length(q2)))
  q[[5]] <- NULL; print(length(q)); q[[22]] <- 1; str(q[20:22])
  m <- matrix(0, 2, 2); m[3] <- 5; m[[4]] <- 6; print(m); m[5] <- 1; print(m)
  x <- 1:3; x[0] <- 5L; x[-1] <- 0L; x[TRUE] <- 4L; print(x); x[2.9] <- 1L; print(x)
  fa <- factor(c("a", "b")); fa[1] <- "b"; print(fa)
  x <- c(1, 2); x[2] <- NA; print(x); x[[1]] <- NA_integer_; print(x)
  # the index is the vector, or changes it
  i <- 2; i[i] <- 9; print(i); i <- c(1, 5); i[[1]] <- i[[2]]; print(i)
}
for (i in 1:3) h()
x <- list(a = 1); x$a <- 2; e <- globalenv(); e$zz <- 4; for (i in 1:3) e$zz <- zz + i; print(zz); print(x)
# the append idiom, and an index that only looks like it
k <- function() {
  v <- list(); for (i in 1:60) v[[length(v) + 1]] <- i; w <- v; v[[length(v) + 1L]] <- NULL; v[[length(v) + 1]] <- "e"
  print(c(length(v), length(w))); x <- integer(); for (i in 1:60) x[length(x) + 1L] <- i; print(sum(x)); x[length(x) + 5] <- 1L; print(tail(x, 6))
  y <- c(a = 1); y[length(y) + 1] <- 2; print(y); s <- "a"; s[[length(s) + 1]] <- "b"; print(s); s[length(x) + 1] <- "z"; print(length(s))
  length <- function(x) 0L; x[length(x) + 1L] <- 77L; print(x[1:2])
}
for (i in 1:3) k()
# the value's visibility: an index is evaluated after an invisible value,
# a name is not
inv <- function(v) invisible(v)
vis <- function(f) cat(withVisible(f())$visible, "")
fs <- list(
  function() { x <- c(1, 2); i <- 2L; return(x[i] <- inv(3)) },
  function() { x <- c(1, 2); return(x[[1]] <- inv(3)) },
  function() { x <- list(1, 2); return(x[[1]] <- inv(3)) },
  function() { x <- matrix(0, 2, 2); return(x[1, 2] <- inv(3)) },
  function() { x <- c(1, 2); return(x[length(x) + 1] <- inv(3)) },
  function() { x <- list(a = 1); return(x$a <- inv(3)) },
  function() { x <- list(a = 1); return(x$b <- inv(3)) },
  function() { e <- new.env(); e$a <- 1; return(e$a <- inv(3)) },
  function() { x <- list(a = 1); inv(1); return(x$a <- 3) },
  function() { x <- list(a = 1); x$a <- 3 }
)
for (f in fs) { f <- compiler::cmpfun(f); for (k in 1:3) vis(f); cat("\n") }
