# X8's oracle case: the replacement-length recycling warning that `[<-`
# gives after growing the vector ("number of items to replace is not a
# multiple of replacement length", not check.bounds' warning), turned into
# an error by options(warn = 2).
# GNU R's complex assignment keeps the old vector readable after
# EnlargeVector until ENDASSIGN stores the result, so code that runs in
# between sees it intact. In-place growth must keep this window
# (docs/ledger/g3/2026-12-02-x8-decision.md; first recorded as
# docs/ledger/g3/data/2026-11-18-x8/oracle/warn2.R).
g <- function() {
  x <- as.numeric(1:3)
  op <- options(warn = 2); on.exit(options(op))
  r <- tryCatch({ x[4:5] <- c(7, 8, 9); "ok" }, error = function(e) conditionMessage(e))
  cat("warn2:", r, "| x =", x, "\n")
}
g()
