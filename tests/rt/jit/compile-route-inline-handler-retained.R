# The JIT's routing: an inline handler replaced by a closure whose
# environment's parent is base's, the original kept in the entry as well
# (rt's witness took such a closure for the compiler's by where it was
# bound; it is judged by its code's provenance now, witness.rs). The write
# into inlineHandlers makes every compile cmp.R's
# (tests/rt/jit-handoffs.txt: entry-point).
options(keep.source = FALSE, review_handler_hit = FALSE)
tab <- get("inlineHandlers", asNamespace("compiler"), inherits = FALSE)
entry <- get("+", tab, inherits = FALSE)
replacement <- function(e, cb, cntxt) {
  options(review_handler_hit = TRUE)
  old(e, cb, cntxt)
}
environment(replacement) <- list2env(list(old = entry$handler), parent = baseenv())
entry$review_original <- entry$handler
entry$handler <- replacement
assign("+", entry, tab)
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
print(getOption("review_handler_hit"))
