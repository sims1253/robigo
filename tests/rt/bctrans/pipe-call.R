# A piped call in byte code that cmp.R made (compiler::cmpfun): its call
# constant holds the first argument in a LANGSXP cell (gram.y's xxpipe:
# lcons(fun, lcons(lhs, args))), which bcEval walks as any argument cell.
# robigo-rt's check of the byte code (#976) takes it as one, and the
# translation runs it.
f <- function(a, b = 2) a + b
g <- compiler::cmpfun(function(v) v |> f(1))
g(3)
h <- compiler::cmpfun(function(v) v |> f(b = 10) |> f())
h(1)
k <- compiler::cmpfun(function(x) { x |> `names<-`(value = "a") })
k(1)
# a piped call as a complex assignment's target: its setter call's value
# is the last argument
r <- compiler::cmpfun(function(x) { x |> names() <- "b"; x })
r(2)
