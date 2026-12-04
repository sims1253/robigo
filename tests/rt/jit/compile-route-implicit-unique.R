# The JIT's routing: cmp.R's findLocalsList dispatches unique on the
# character vector of names it builds (cmp.R:287), and addCenvVars' union
# on another (its unique), so a user's unique.character runs in every
# compile GNU R makes. A watched name (tests/rt/cmp-dispatch.txt): once it
# is defined every compile is cmp.R's (tests/rt/jit-handoffs.txt:
# dispatch).
options(keep.source = FALSE)
compile_calls <- 0L
unique.character <- function(x, incomparables = FALSE, ...) {
  compile_calls <<- compile_calls + 1L
  unique.default(x, incomparables = incomparables, ...)
}
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
cat("unique.character ran:", compile_calls > 0L, "\n")
