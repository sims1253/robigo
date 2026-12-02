# The JIT's routing: the compiler namespace unloaded and loaded again is
# no longer the one robigo-rt watches, so a binding changed in it (its
# tryCmpfun, here) cannot be seen: every compile goes to cmp.R
# (tests/rt/jit-handoffs.txt: entry-point), which calls the replacement
# as GNU R does.
options(keep.source = FALSE)
invisible(compiler::enableJIT(0L))
unloadNamespace("compiler")
ns <- loadNamespace("compiler")
tryCmpfun <- ns$tryCmpfun
unlockBinding("tryCmpfun", ns)
ns$tryCmpfun <- function(f) {
  cat("replacement tryCmpfun\n")
  tryCmpfun(f)
}
lockBinding("tryCmpfun", ns)
invisible(compiler::enableJIT(3L))
f <- function(x) x + 1L
print(f(1L))
print(f(2L))
print(f(3L))
