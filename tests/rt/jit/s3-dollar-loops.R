# S3 calls, `$` and element writes in loops, where they take their short paths
rep5 <- function(f, ...) { r <- NULL; for (k in 1:6) r <- f(...); r }
area <- function(s, ...) UseMethod("area")
area.sq <- function(s, ...) s$side^2
area.rect <- function(s, k = 2, ...) s$w * k
area.default <- function(s, ...) "none"
sq <- structure(list(side = 3), class = "sq")
rc <- structure(list(w = 5), class = c("rect", "sq"))
for (i in 1:6) z <- c(area(sq), area(rc), area(rc, k = i), area(rc, 4), area("a"), area(NULL))
print(z)
# a method redefined, added in the caller's frame, removed
area.sq <- function(s, ...) -s$side
for (i in 1:6) z <- area(sq)
print(z)
f <- function() { area.sq <- function(s, ...) "local"; for (i in 1:6) z <- area(sq); z }
print(f())
rm(area.sq)
for (i in 1:6) z <- area(sq)
print(z)
# what a method can see of its call
gen <- function(x, y) UseMethod("gen")
gen.a <- function(x, y) c(.Generic, deparse(sys.call()), deparse(substitute(x)))
gen.b <- function(x, y) x$v
xa <- structure(1, class = "a"); xb <- structure(list(v = 9), class = "b")
for (i in 1:6) z <- gen(xa, stop("not forced"))
print(z)
for (i in 1:6) z <- gen(xb, stop("not forced"))
print(z)
for (i in 1:6) z <- tryCatch(gen(1), error = conditionMessage)
print(z)
# `$`: partial names, NULL, methods, environments, active and lazy bindings
l <- list(alpha = 1, beta = NULL, gamma = 3)
for (i in 1:6) z <- list(l$alpha, l$al, l$beta, l$none)
print(z)
`$.dol` <- function(x, name) paste0("<", name, ">")
d <- structure(list(v = 1), class = "dol")
for (i in 1:6) z <- d$v
print(z)
e <- new.env()
e$n <- 0L
makeActiveBinding("act", function() { e$n <- e$n + 1L; e$n }, e)
delayedAssign("lazy", { cat("forced\n"); 7 }, assign.env = e)
for (i in 1:6) z <- c(e$act, e$lazy)
print(z)
print(is.null(e$gone))
get1 <- function(x) x$n
for (i in 1:6) { e$n <- e$n + 1L; z <- get1(e) }
print(z)
ce <- structure(new.env(), class = "obj"); ce$v <- "in"
for (i in 1:6) z <- ce$v
print(z)
for (i in 1:6) z <- tryCatch(sq$side$x, error = conditionMessage)
print(z)
# reads by an index variable, missing arguments, writes at a computed index
g <- function(x, i) x[i]
for (k in 1:6) z <- identical(g(1:3), 1:3)
print(z)
h <- function(x, i, j) x[i, j]
m <- matrix(1:6, 2)
for (k in 1:6) z <- list(h(m, 1), h(m, , 2), h(m, 2, 3))
print(z)
w <- function(n) { x <- numeric(n); y <- x; for (i in 1:(n - 1)) { x[i + 1] <- x[i] + i; y[n - i] <- i }; list(x, y) }
print(w(6))
v <- c(a = 1, b = 2); i <- 1.5
v[i + 1.5] <- 9; v[i - 0.5] <- 8
print(v)
