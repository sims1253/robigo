# The JIT's routing, for a top-level loop: cmp.R reads the loop's srcref
# twice (attr(e, "srcref")), each read partly matching "srcref_suffix"
# and, with options(warnPartialMatchAttr = TRUE), warning: the loop's
# compile goes to cmp.R (tests/rt/jit-handoffs.txt: warning), and both
# warnings come as in GNU R.
options(keep.source = FALSE, warnPartialMatchAttr = TRUE)
loop <- quote(for (i in 1:3) print(i))
attr(loop, "srcref_suffix") <- 1:8
withCallingHandlers(eval(loop, globalenv()), warning = function(e) {
  cat("compile-warning:", conditionMessage(e), "\n")
  invokeRestart("muffleWarning")
})
