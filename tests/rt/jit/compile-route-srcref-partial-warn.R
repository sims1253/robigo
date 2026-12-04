# The JIT's routing: with options(warnPartialMatchAttr = TRUE), cmp.R's
# attr(f, "srcref") partly matches a "srcref_suffix" attribute and warns
# at the compile, so a compile with that option set goes to cmp.R
# (tests/rt/jit-handoffs.txt: warning), and the warning reaches the
# caller's handler as in GNU R.
options(keep.source = FALSE, warnPartialMatchAttr = TRUE)
f <- function(x) x + 1L
attr(f, "srcref_suffix") <- 1:8
withCallingHandlers({
  print(f(1L))
  print(f(2L))
  print(f(3L))
}, warning = function(e) {
  cat("compile-warning:", conditionMessage(e), "\n")
  invokeRestart("muffleWarning")
})
