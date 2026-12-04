# The JIT's routing: the compiler's inlineHandlers is an unlocked
# environment cmp.R reads for each call it may inline (tryInline,
# cmp.R:1306-1329), so replacing an entry needs no unlockBinding. The
# routing counts every write into the handler tables
# (purity::WATCHED_TABLES): after one every compile is cmp.R's
# (tests/rt/jit-handoffs.txt: entry-point), and the replacement handler
# runs as in GNU R.
options(keep.source = FALSE)
tab <- get("inlineHandlers", asNamespace("compiler"), inherits = FALSE)
entry <- get("+", tab, inherits = FALSE)
handler_calls <- 0L
old <- entry$handler
entry$handler <- function(e, cb, cntxt) {
  handler_calls <<- handler_calls + 1L
  old(e, cb, cntxt)
}
assign("+", entry, tab)
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
cat("replacement handler ran:", handler_calls > 0L, "\n")
