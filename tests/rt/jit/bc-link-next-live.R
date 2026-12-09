# Live `next` from a `for` sequence in a complex assignment's value inside a
# loop with no flagged context (#1136): GNU R leaks one `INCLNKSTK` entry per
# iteration on `R_BCNodeStackTop` and returns `3L` when the loop exits before
# `R_BCNODESTACKSIZE`, whereas robigo-rt currently refuses at runtime with
# `LINK_REGION_JUMP` rather than diverging from GNU R's node-stack semantics.
options(keep.source = FALSE)
f1_live <- compiler::cmpfun(function() {
  y <- list(1, 2)
  O <- list()
  k <- 0L
  y[[{ repeat { k <- k + 1L; if (k > 2L) return(k); O[[1L]] <- for (i in next) 1 }; 1 }]] <- 9
})
print(f1_live())
