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
#   = SCRIPT: P passed, F failed          one per script
#   = SCRIPT: error MESSAGE               a script that stopped outside test()
#   - SCRIPT test NUMBER                  one per failed test
#
# test.data.table() stops with "K errors out of N. Search SCRIPT for test
# numbers A, B" when tests fail; that is parsed into the lines above.
args <- commandArgs(TRUE)
pkg <- args[1]
stopifnot(pkg == "data.table")
Sys.setenv(OMP_THREAD_LIMIT = Sys.getenv("OMP_THREAD_LIMIT", "2"))
library(data.table)
scripts <- c("tests.Rraw", "froll.Rraw", "mergelist.Rraw", "nafill.Rraw",
             "programming.Rraw", "S4.Rraw", "types.Rraw")
pass <- 0L; fail <- character(); per <- character()
for (s in scripts) {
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
    per <- c(per, sprintf("= %s: error %s", s, gsub("[\r\n]+", " ", conditionMessage(r))))
  }
}
cat(pkg, " ", as.character(packageVersion(pkg)), ": ", pass,
    " expectations passed, ", length(fail), " failed\n", sep = "")
writeLines(per)
if (length(fail)) writeLines(paste(" -", fail))
