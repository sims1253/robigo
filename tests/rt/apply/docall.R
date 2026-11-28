# do.call evaluates the call it builds without the call compiler (eval.c's
# LANGSXP case, apply::eval_call): what the called function sees is GNU R's.
f <- function(a, b = 2, ...) list(sys.call(), substitute(a), match.call(), nargs(), missing(b), parent.frame())
x <- 10
e <- new.env(); assign("x", 99, envir = e)
r <- do.call(f, list(1:3, b = 4)); print(r[1:5]); print(identical(r[[6]], globalenv()))
r <- do.call("f", list(quote(x))); print(r[1:5])
r <- do.call("f", list(quote(x + 1)), envir = e); print(r[1:3]); print(identical(r[[6]], e))
g <- function() { y <- 1; do.call(f, list(1))[[6]] }
print(ls(g()))
print(do.call(paste, list("a", "b", sep = "-")))
print(do.call("quote", list(quote(y))))
r <- do.call(f, list(quote(x)), quote = TRUE); print(r[1:3])
h <- function(a) a
print(tryCatch(do.call(h, list()), error = function(c) conditionCall(c)))
k <- function(n) sys.function()
print(is.function(do.call(k, list(1))))
# visibility is the called function's
do.call(invisible, list(1))
do.call("invisible", list(2))
print(withVisible(do.call(invisible, list(3)))$visible)
do.call(function() 4, list())
# assignment in envir, a special by name
do.call("<-", list(quote(z), 5), envir = e); print(get("z", envir = e))
# the frames: one for the function, none for do.call's call
d <- function() sys.nframe()
print(do.call(d, list()))
print(do.call("d", list()) == d())
w <- function() { on.exit(cat("exit\n")); "body" }
print(do.call(w, list()))
fib <- function(n) if (n < 2) n else Recall(n - 1) + Recall(n - 2)
print(do.call(fib, list(10)))
print(do.call(do.call, list(paste, list("x", "y"))))
print(tryCatch(do.call("nosuchfunction", list()), error = function(c) conditionMessage(c)))
print(do.call(f, list(1, 2, 3, c = 4))[1:4])
print(tryCatch(do.call(h, list(1, z = 2)), error = function(c) list(conditionMessage(c), conditionCall(c))))
