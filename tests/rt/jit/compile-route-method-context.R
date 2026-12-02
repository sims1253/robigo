# The JIT's routing: a user method for cmp.R's own class compiler_context
# (cmp.R's cntxt$... reads dispatch on it) makes the compile cmp.R's
# (tests/rt/jit-handoffs.txt: dispatch), where the method runs as in GNU R.
options(keep.source = FALSE)
methods_seen <- 0L
`$.compiler_context` <- function(x, name) {
  methods_seen <<- methods_seen + 1L
  .subset2(x, name)
}
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
cat("compiler context method ran:", methods_seen > 0L, "\n")
