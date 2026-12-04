# The JIT's routing: a closure that may call browser() is compiled by
# cmp.R (tests/rt/jit-handoffs.txt: browser), whose compile allocates; the
# finalizer of an environment dropped before the call runs where GNU R's
# does.
options(keep.source = FALSE)
f <- function(x) { if (x < 0L) browser(); x + 1L }
print(f(1L))
e <- new.env()
invisible(reg.finalizer(e, function(e) cat("finalizer ran\n")))
rm(e)
print(f(2L))
cat("after call\n")
invisible(gc())
