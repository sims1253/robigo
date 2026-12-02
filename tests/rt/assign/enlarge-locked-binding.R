# X8's oracle case: an error at the assignment's end: the binding is
# locked, after `[<-` has grown the vector.
# GNU R's complex assignment keeps the old vector readable after
# EnlargeVector until ENDASSIGN stores the result, so code that runs in
# between sees it intact. In-place growth must keep this window
# (docs/ledger/g3/2026-12-02-x8-decision.md; first recorded as
# docs/ledger/g3/data/2026-11-18-x8/oracle/locked-binding.R).
# The body differs from that fixture: `f` is compiled before the call.
# Interpreted, the first call stops in EnsureLocal, whose rebinding of a
# duplicate meets the lock before `[<-` runs, so nothing grows. Compiled,
# `[<-` grows `x` from 3 to 5 (options(check.bounds = TRUE) warns so on
# GNU R 4.6.2) and only the final store fails: the binding must still
# hold the old length-3 vector.
f <- function() {
  x <- as.numeric(1:3); lockBinding("x", environment())
  r <- tryCatch({ x[5] <- 9; "ok" }, error = function(e) conditionMessage(e))
  cat("locked:", r, "| x =", x, "| length", length(x), "\n")
}
f <- compiler::cmpfun(f)
f()
