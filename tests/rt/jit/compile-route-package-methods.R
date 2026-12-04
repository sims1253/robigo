# The JIT's routing watches only the method names cmp.R's dispatches can
# find (tests/rt/cmp-dispatch.txt): a package's usual methods, for its own
# class, of print, format, length, `$`, `[[` and even of as.list and
# unique, whose dispatches cmp.R makes on other classes, leave every
# compile robigo-rt's (no hand-off in tests/rt/jit-handoffs.txt).
options(keep.source = FALSE)
print.myclass <- function(x, ...) { cat("<myclass", unclass(x), ">\n"); invisible(x) }
format.myclass <- function(x, ...) paste0("myclass:", unclass(x))
length.myclass <- function(x) 99L
`$.myclass` <- function(x, name) paste("field", name)
`[[.myclass` <- function(x, i) i
as.list.myclass <- function(x, ...) list(unclass(x))
unique.myclass <- function(x, incomparables = FALSE, ...) x
summary.myclass <- function(object, ...) "summary of myclass"
registerS3method("toString", "myclass", function(x, ...) "a myclass")
x <- structure(7L, class = "myclass")
f <- function(v) {
  print(v)
  cat(format(v), length(v), v$a, v[["b"]], length(as.list(v)), "\n")
  y <- 0L
  for (i in seq_len(3L)) y <- y + i
  y
}
print(f(x))
print(f(x))
print(f(x))
g <- function(n) if (n > 0L) unique(c(n, n)) else NULL
print(g(2L))
print(g(2L))
print(summary(x))
print(toString(x))
