# `x[i] <- v`, `x[[i]] <- v` and `x[i, j] <- v` of one element, and `x[i]`,
# `x[[i]]` read by the AST: the direct paths and what must not take them,
# interpreted (a closure from another environment, called once) and compiled
str <- function(x) cat(deparse(x), sep = "\n")
mk <- function(f) { environment(f) <- new.env(parent = globalenv()); f }
run <- function(f, ...) {
  ast <- tryCatch(mk(f)(...), error = conditionMessage)
  bc <- tryCatch(compiler::cmpfun(f)(...), error = conditionMessage)
  if (!identical(ast, bc)) { cat("AST and byte code differ\n"); str(ast); str(bc) }
  str(ast)
}
run(function() { x <- 1:3; x[2] <- 9L; x })
run(function() { x <- 1:3; x[2] <- 9; x })
run(function() { x <- c(1, 2); x[2] <- NA_integer_; x[1] <- 7L; x })
run(function() { x <- c(1, 2); i <- 2.9; x[i] <- 5; x[[1]] <- 6; x })
run(function() { x <- c(a = 1, b = 2); x[2] <- 5; x[3] <- 6; x })
run(function() { x <- c(a = 1, b = 2); x[[4]] <- 5; x })
run(function() { x <- integer(); for (i in 1:50) x[i] <- i; x })
run(function() { x <- integer(); for (i in 1:50) x[[i]] <- if (i > 40) i + 0.5 else i; x })
run(function() { x <- character(); for (i in 1:30) x[i] <- letters[i]; x })
run(function() { x <- list(); for (i in 1:30) x[[i]] <- i; length(x) })
run(function() { x <- list(1, 2, 3); x[[2]] <- NULL; x })
run(function() { x <- list(1, 2, 3); x[2] <- 5; x[[3]] <- list(1); x[3] <- list(NULL); x })
run(function() { x <- list(1); y <- x; x[[1]] <- 2; list(x, y) })
run(function() { x <- list(1, 2); x[[1]] <- x; x[[2]] <- x; x })
run(function() { v <- c(1, 2); x <- list(0, 0); x[[1]] <- v; v[1] <- 9; x[[2]] <- v; v[2] <- 8; list(x, v) })
run(function() { x <- list(0); x[[1]] <- sum; is.function(x[[1]]) })
run(function() { x <- list(0); x[[1]] <- quote(a + b); x[[2]] <- as.name("z"); x })
run(function() { x <- NULL; x[[1]] <- 3; x[2] <- 4; x })
run(function() { x <- matrix(0, 2, 2); for (i in 1:2) for (j in 1:2) x[i, j] <- i * 10 + j; x })
run(function() { x <- matrix(list(), 0, 0); x[1, 1] <- 1; x })
run(function() { x <- matrix(1:4, 2); x[5] <- 1L; x })
run(function() { x <- factor(c("a", "b")); x[1] <- "b"; x[[2]] <- "a"; x })
run(function() { x <- 1:3; i <- factor("c", levels = c("a", "b", "c")); x[i] <- 0L; x[i] })
run(function() { x <- 1:3; f <- function(...) { x[..1] <- 7L; x[..2] }; c(f(2, 2), x) })
run(function() { x <- 1:3; x[0] <- 5L; x[-1] <- 6L; i <- NA; x[i] <- 1L; x })
run(function() { x <- 1:3; y <- (x[2] <- 5); c(x, y) })
run(function() { x <- 1:3; g <- function() { x[1] <- 9L; x }; c(g(), x) })
run(function() { x <- 1:3; g <- function() x[1] <<- 9L; g(); x })
run(function() { x <- c(TRUE, FALSE); x[1] <- NA; x[2] <- 3L; x })
run(function() { x <- as.raw(1:3); x[2] <- as.raw(9); x[[1]] <- as.raw(8); x[2] })
run(function() { x <- c(1i, 2i); x[2] <- 3; x[[2]] })
# reads
run(function(x, i = 2) list(x[i], x[[i]]), c(a = 1, b = 2))
run(function(x, i) list(x[i], x[[i]]), list(a = 1, b = "u"), 2)
run(function(x, i) list(x[i], x[[i]]), 5:9, 3L)
run(function(x, i) x[[i]], 5:9, 6L)
run(function(x, i) x[[i]], list(1), 2)
run(function(x, i) x[i], 1:3, 5)
run(function(x, i) x[i], letters, 5)
run(function(x, i) x[[i]], quote(f(a, b)), 2)
run(function(x, i) x[i], NULL, 1)
run(function(x, i) missing(i) && length(x[i]) == 3, 1:3)
run(function(x) x[[1]][2], list(c(3, 4)))
run(function() { x <- structure(1:3, class = "zz"); assign("[.zz", function(x, i) "meth", globalenv()); x[1] })
run(function(...) ..1[2], 4:6)
# what the AST does on the way
f <- mk(function() { `[<-` <- function(x, i, value) { "mine" }; x <- 1:3; x[1] <- 2L; x })
f()
e <- new.env(); e$x <- 1:3; lockBinding("x", e)
tryCatch(evalq(x[1] <- 5L, e), error = conditionMessage)
e <- new.env(); e$x <- 1:3; lockEnvironment(e)
tryCatch(evalq(x[1] <- 5L, e), error = conditionMessage)
e <- new.env(); makeActiveBinding("x", local({ v <- 1:3; function(n) { if (!missing(n)) { cat("set\n"); v <<- n }; v } }), e)
evalq({ x[1] <- 5L; x }, e)
e <- new.env(); assign("*tmp*", 3, e); e$x <- 1:3; evalq({ x[1] <- 5L; x }, e); get("*tmp*", e)
e <- new.env(parent = globalenv()); xx <- 1:3; evalq({ xx[1] <- 5L; xx }, e); xx
x <- 1:3; local({ x[2] <- 0L; x }); x
str(Reduce(`+`, 1:5, accumulate = TRUE))
str(Reduce(function(a, b) paste0(a, b), letters[1:4], accumulate = TRUE, right = TRUE))
# a scalar boxed for a store that then takes the long way
x <- list(NULL); x[[3]] <- 1 + 1; str(x)
f <- function() { x <- list(NULL); x[[3]] <- 1 + 1; x }
for (i in 1:3) r <- f()
str(r)
# integers and logicals stored in a double vector, also past its end
f <- function(n) { x <- c(0.5, 1); for (i in 1:n) x[i] <- i; x[n + 1] <- NA; x[2] <- TRUE; x[[3]] <- NA_integer_; x }
for (k in 1:3) r <- f(30)
r; typeof(r)
g <- function(v) { x <- numeric(0); for (i in 1:40) x[i] <- v; x }
for (k in 1:3) r <- list(g(2L), g(NA), g(c(a = 3L)))
str(r); g(factor("b"))[1:3]
# `..1` as the target: interpreted code reads the dots, byte code the variable.
# One store to a call: a second would read the dots again, and show whether the
# first was in place
for (b in expression({ `..1` <- c(1, 2, 3); ..1[[2]] <- 9; get("..1") },
                     { `..1` <- c(1, 2, 3); ..1[3] <- 8; get("..1") })) {
  print((function(...) eval(b))(c(5, 6, 7)))
  print(tryCatch((function(...) eval(b))(), error = conditionMessage))
  f <- function(...) NULL; body(f) <- b; print(compiler::cmpfun(f)(c(5, 6, 7)))
}
# an index that is a sum or a length, compiled and interpreted; `..1` in one
# is read from the dots, not from a variable of that name
b <- quote({
  `..1` <- 1; x <- c(10, 20, 30, 40); i <- 2L
  x[i + 1L] <- 1L; x[[i - 1]] <- NA; x[length(x) + 1] <- 5; x[..1 + 1] <- 7; x[[..1]] <- 6
  l <- list(1); l[[length(l) + 1]] <- "a"; l[[i + 1]] <- i; l[[..1 - 1]] <- sum
  n <- 1:3; n[[i + 0]] <- NA; n[i] <- TRUE
  list(x, l[-2], n)
})
for (k in 1:2) str((function(...) eval(b))(3))
f <- function(...) NULL; body(f) <- b; f <- compiler::cmpfun(f)
for (k in 1:2) str(f(3))
g <- function(...) { `..1` <- 100; sapply(1:2, function(i, a) a + i, ..1) }
for (k in 1:3) print(g(5))
g <- function(...) { `..1` <- 100; Reduce(function(a, b) a + b, 1:3, ..1) }
for (k in 1:3) print(g(5))
