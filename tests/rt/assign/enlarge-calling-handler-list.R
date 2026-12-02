# X8's oracle case: a calling handler for the warning that `[<-` gives
# after growing a list (EnlargeVector's list path).
# GNU R's complex assignment keeps the old vector readable after
# EnlargeVector until ENDASSIGN stores the result, so code that runs in
# between sees it intact. In-place growth must keep this window
# (docs/ledger/g3/2026-12-02-x8-decision.md; first recorded as
# docs/ledger/g3/data/2026-11-18-x8/oracle/calling-handler-list.R).
k <- function() {
  l <- list(1, 2)
  withCallingHandlers({ l[3:4] <- list(7, 8, 9) },
    warning = function(w) { cat("list handler sees length(l) =", length(l), "\n"); invokeRestart("muffleWarning") })
  cat("after:", length(l), "\n")
}
k()
