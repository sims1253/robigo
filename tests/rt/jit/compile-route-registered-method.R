# The JIT's routing: a method of a watched name (as.list.call) registered
# in base's S3 methods table, with base's environment as its own: found by
# cmp.R's dispatch before any binding, and user code wherever it lives.
# The registration is a definition the routing counts
# (tests/rt/jit-handoffs.txt: dispatch).
options(keep.source = FALSE, review_as_list_hit = FALSE)
method <- function(x, ...) {
  options(review_as_list_hit = TRUE)
  as.list.default(x, ...)
}
environment(method) <- baseenv()
registerS3method("as.list", "call", method, envir = asNamespace("base"))
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
print(getOption("review_as_list_hit"))
