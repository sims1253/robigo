# X8's oracle case: an outer replacement method (a class's `$<-`) that
# runs after the inner growth.
# GNU R's complex assignment keeps the old vector readable after
# EnlargeVector until ENDASSIGN stores the result, so code that runs in
# between sees it intact. In-place growth must keep this window
# (docs/ledger/g3/2026-12-02-x8-decision.md; first recorded as
# docs/ledger/g3/data/2026-11-18-x8/oracle/outer-setter.R).
m <- function() {
  x <- list(a = as.numeric(1:3)); class(x) <- "cls"
  `$<-.cls` <- function(x, name, value) { cat("outer setter sees x$a =", unclass(x)$a, "\n"); y <- unclass(x); y[[name]] <- value; class(y) <- "cls"; y }
  environment(`$<-.cls`) <- globalenv(); assign("$<-.cls", `$<-.cls`, globalenv())
  x$a[5] <- 9
  cat("after:", unclass(x)$a, "\n")
}
m()
