# The JIT's routing: a closure whose body is a classed call. cmp.R's walk
# over the code indexes it (`e[[1]]`, ...), which dispatches on the class,
# so the method runs at each step of the compile: the compile goes to
# cmp.R (tests/rt/jit-handoffs.txt: dispatch), and the method's output
# comes as GNU R's does.
options(keep.source = FALSE)
b <- quote(x + 1L)
class(b) <- "review_call"
f <- function(x) NULL
body(f) <- b
`[[.review_call` <- function(x, ...) {
  cat("[[.review_call\n")
  NextMethod()
}
for (i in 1:3) print(f(i))
