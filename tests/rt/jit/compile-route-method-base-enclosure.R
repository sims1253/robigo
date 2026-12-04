# The JIT's routing: cmp.R's own `$` on its compiler_context objects
# dispatches (cmp.R reads cntxt$env, cntxt$toplevel, ...), so a user
# method for that class runs at each compile cmp.R makes; GNU R's
# R_LookupMethod finds this one in the global environment, the compiler
# namespace's enclosure. robigo-rt's compiler would not call it, so the
# compile goes to cmp.R (tests/rt/jit-handoffs.txt: dispatch), and the
# method runs as in GNU R. The method's enclosure is base: where it is
# defined, not what it encloses, decides that it is found (Sol's witness
# probe on #1029 round 2).
options(keep.source = FALSE, review_context_seen = FALSE)
`$.compiler_context` <- function(x, name) {
  options(review_context_seen = TRUE)
  .subset2(x, name)
}
environment(`$.compiler_context`) <- baseenv()
f <- function(x) x + 1L
print(f(41L))
print(f(41L))
print(f(41L))
cat("compiler context method ran:", getOption("review_context_seen"), "\n")
