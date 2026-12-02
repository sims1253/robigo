# The JIT's routing: cmp.R dispatches as.list on an unclassed call's
# arguments (mayCallBrowserList's as.list(e[-1]), cmp.R:1284-1293), whose
# implicit class is `call`, so a user's as.list.call runs in every compile
# GNU R makes. The name is one the routing watches
# (tests/rt/cmp-dispatch.txt, purity::WATCHED_METHODS): once it is defined,
# every compile is cmp.R's (tests/rt/jit-handoffs.txt: dispatch), and stays
# so after the method is removed (the count never goes down).
options(keep.source = FALSE)
compile_calls <- 0L
g <- function(x) x * 2L
print(g(21L))
print(g(21L))
print(g(21L))
cat("before the method:", compile_calls, "\n")
as.list.call <- function(x, ...) {
  compile_calls <<- compile_calls + 1L
  as.list.default(x, ...)
}
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
cat("as.list.call ran:", compile_calls > 0L, "\n")
rm(as.list.call)
h <- function(x) x - 1L
print(h(43L))
print(h(43L))
print(h(43L))
