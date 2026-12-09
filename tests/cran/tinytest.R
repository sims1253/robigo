# A package's own tinytest suite, run by the real tinytest.
#
#   R --vanilla --quiet -f tinytest.R --args PKG [DIR]
#
# The package and tinytest come from R_LIBS, which the caller sets so the
# R processes the tests start themselves (Rcpp's sourceCpp and
# `R CMD SHLIB`) find them too. Does what tinytest::test_package() does
# (attach PKG, then run_test_dir() on its installed tests with
# at_home = FALSE) on its installed tests directory DIR (default
# "tinytest"), but one file at a time, and prints what
# scripts/cran-gate.py compares with GNU R's recording:
#
#   PKG VERSION: N expectations passed, M failed
#   = FILE: P passed, F failed            one per test file with a result
#   - FILE:FIRST-LAST CALL                one per failed expectation
#
# A file that stops with an error shows as `= FILE: error MESSAGE` and the
# next file still runs (run_test_dir() would stop the whole suite there).
args <- commandArgs(TRUE)
pkg <- args[1]
sub <- if (length(args) >= 2) args[2] else "tinytest"
dir <- system.file(sub, package = pkg)
if (!nzchar(dir)) stop("no ", sub, " directory installed for ", pkg)
# byte order, so the order does not depend on the collation
files <- sort(list.files(dir, pattern = "^test.*\\.[rR]$"), method = "radix")
library(pkg, character.only = TRUE)
# as run_test_dir(): files run from the tests directory
setwd(dir)
pass <- 0L; fail <- character(); per <- character()
for (f in files) {
  r <- tryCatch(tinytest::run_test_file(f, at_home = FALSE, verbose = 0),
                error = function(e) e)
  if (inherits(r, "error")) {
    per <- c(per, sprintf("= %s: error %s", f,
                          gsub("[\r\n]+", " ", conditionMessage(r))))
    next
  }
  if (length(r) == 0L) next
  d <- as.data.frame(r)
  ok <- !is.na(d$result) & d$result
  pass <- pass + sum(ok)
  per <- c(per, sprintf("= %s: %d passed, %d failed", f, sum(ok), sum(!ok)))
  for (i in which(!ok))
    fail <- c(fail, sprintf("%s:%d-%d %s", f, d$first[i], d$last[i],
                            gsub("\\s+", " ", d$call[i])))
}
cat(pkg, " ", as.character(packageVersion(pkg)), ": ", pass,
    " expectations passed, ", length(fail), " failed\n", sep = "")
writeLines(per)
if (length(fail)) writeLines(paste(" -", fail))
