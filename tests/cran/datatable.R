# data.table's own test harness, test.data.table(), on each script its
# tests/*.R run (the R CMD check entry points).
#
#   R --vanilla --quiet -f datatable.R --args PKG
#
# Not run: tests/autoprint.R and tests/knitr.R (compared with .Rout.save by
# R CMD check, not by test.data.table()), other.Rraw (needs other packages,
# TEST_DATA_TABLE_WITH_OTHER_PACKAGES) and the optional frollBatch.Rraw.
# Prints what scripts/cran-gate.py compares with GNU R's recording:
#
#   PKG VERSION: N expectations passed, M failed
#   = getDTthreads(): N                   the threads the tests ran with
#   = SCRIPT: P passed, F failed          one per script
#   = SCRIPT: stopped outside test()      its message follows as "# SCRIPT: ..."
#   - SCRIPT test NUMBER                  one per failed test
#
# test.data.table() stops with "K errors out of N. Search SCRIPT for test
# numbers A, B" when tests fail; that is parsed into the lines above.
args <- commandArgs(TRUE)
pkg <- args[1]
stopifnot(pkg == "data.table")
# Two threads on every machine: some tests run only with more than one
# (froll.Rraw's `getDTthreads() > 1L`), so the thread count is part of the
# outcome and is compared as a line. OpenMP reads OMP_NUM_THREADS and
# OMP_THREAD_LIMIT when R starts, so the manifest sets them for the run
# (packages.tsv, env=); setDTthreads() asks for 2 within them.
# (an empty `@@ start` on both streams: what is printed before the first
# script, a startup warning, is no script's)
cat("@@ start\n"); message("@@ start")
library(data.table)
setDTthreads(2L)
scripts <- c("tests.Rraw", "froll.Rraw", "mergelist.Rraw", "nafill.Rraw",
             "programming.Rraw", "S4.Rraw", "types.Rraw")
pass <- 0L; fail <- character(); per <- character()
for (s in scripts) {
  # (where each script's output starts, on stdout and stderr: a script
  # that stops is shown with its own last lines)
  cat("@@ start ", s, "\n", sep = ""); message("@@ start ", s)
  r <- tryCatch(test.data.table(script = s), error = function(e) e)
  if (!inherits(r, "error")) {
    # "All N tests (last X) in SCRIPT completed ok" was printed; count them
    n <- sum(attr(r, "timings")[["nTest"]])
    pass <- pass + n
    per <- c(per, sprintf("= %s: %d passed, 0 failed", s, n))
    next
  }
  m <- regmatches(conditionMessage(r),
                  regexec("^([0-9]+) errors? out of ([0-9]+)\\. Search \\S+ for test numbers? (.*)\\. Duration:",
                          conditionMessage(r)))[[1]]
  if (length(m)) {
    nfail <- as.integer(m[2]); ntest <- as.integer(m[3])
    nums <- strsplit(m[4], ", ", fixed = TRUE)[[1]]
    pass <- pass + ntest - nfail
    per <- c(per, sprintf("= %s: %d passed, %d failed", s, ntest - nfail, nfail))
    fail <- c(fail, sprintf("%s test %s", s, nums))
  } else {
    # compared: that the script stopped; shown, not compared: why (the
    # message carries timings and the installed path)
    per <- c(per, sprintf("= %s: stopped outside test()", s))
    cat("# ", s, ": ", gsub("[\r\n]+", " ", conditionMessage(r)), "\n", sep = "")
  }
}
cat(pkg, " ", as.character(packageVersion(pkg)), ": ", pass,
    " expectations passed, ", length(fail), " failed\n", sep = "")
writeLines(sprintf("= getDTthreads(): %d", getDTthreads()))
writeLines(per)
if (length(fail)) writeLines(paste(" -", fail))
