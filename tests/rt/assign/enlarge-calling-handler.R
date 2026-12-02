# X8's oracle case: a calling handler for the warning that `[<-` gives
# after growing a double vector.
# GNU R's complex assignment keeps the old vector readable after
# EnlargeVector until ENDASSIGN stores the result, so code that runs in
# between sees it intact. In-place growth must keep this window
# (docs/ledger/g3/2026-12-02-x8-decision.md; first recorded as
# docs/ledger/g3/data/2026-11-18-x8/oracle/calling-handler.R).
h <- function() {
  x <- as.numeric(1:3)
  withCallingHandlers({ x[4:5] <- c(7, 8, 9) },
    warning = function(w) { cat("handler sees length(x) =", length(x), "x =", x, "\n"); invokeRestart("muffleWarning") })
  cat("after:", x, "\n")
}
h()
