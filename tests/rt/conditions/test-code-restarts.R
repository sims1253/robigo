# testthat 3.3's way of running one test (test_code() and exp_signal(),
# R/test-that.R and R/expectation.R), in base R: an expectation is a
# condition signalled inside withRestarts(); a calling handler records it
# and invokes the restart, so the test goes on after a failure; an error
# ends the test through the outer `end_test` restart; a warning is
# muffled; a handler on the tryCatch() catches what escapes. A failure
# must never escalate past the test, and the run must go on (#214).
expectation <- function(type, msg) {
  cls <- c(paste0("expectation_", type), "expectation",
           if (type %in% c("failure", "error")) "error", "condition")
  structure(list(message = msg, call = sys.call(-1)), class = cls)
}
exp_signal <- function(exp) {
  withRestarts(
    if (inherits(exp, "error")) stop(exp) else signalCondition(exp),
    muffle_expectation = function(e) NULL,
    continue_test = function(e) NULL
  )
  invisible(exp)
}
expect_equal <- function(x, y) {
  exp_signal(expectation(if (identical(x, y)) "success" else "failure",
                         paste(deparse(x), "is not", deparse(y))))
}
results <- list()
test_code <- function(test, code, env = parent.frame()) {
  ok <- TRUE
  record <- function(e) {
    ok <<- ok && !inherits(e, c("expectation_failure", "expectation_error", "simpleError"))
    results[[length(results) + 1L]] <<- c(test, class(e)[1L], conditionMessage(e))
  }
  handle_error <- function(e) {
    record(e)
    invokeRestart("end_test")
  }
  handle_expectation <- function(e) {
    record(e)
    invokeRestart("muffle_expectation")
  }
  handle_warning <- function(e) {
    record(e)
    tryInvokeRestart("muffleWarning")
  }
  old <- options(digits = 3)
  on.exit(options(old))
  test_env <- new.env(parent = env)
  withRestarts(
    tryCatch(
      withCallingHandlers(
        eval(code, test_env),
        expectation = handle_expectation,
        warning = handle_warning,
        error = handle_error
      ),
      error = function(e) record(structure(e, class = c("fatal", class(e))))
    ),
    end_test = function() {}
  )
  invisible(ok)
}

test_code("pass then fail", quote({
  expect_equal(1, 1)
  expect_equal(1, 2)
  expect_equal("a", "a")
}))
cat("after the failing test\n")
test_code("error ends the test", quote({
  expect_equal(2, 2)
  stop("boom")
  expect_equal(3, 3)
}))
test_code("warning is recorded", quote({
  warning("careful")
  expect_equal(TRUE, FALSE)
}))
test_code("nested functions", quote({
  f <- function(n) if (n == 0) expect_equal(0, 1) else f(n - 1)
  f(20)
  expect_equal(getOption("digits"), 3L)
}))
test_code("an inner error handler sees the failure first", quote(
  withCallingHandlers(expect_equal(1, 3), error = function(e) cat("inner saw", class(e)[1L], "\n"))
))
getOption("digits")
for (r in results) cat(paste(r, collapse = " | "), "\n", sep = "")

# many failing tests, then a summary of each failure
for (i in 1:200) test_code(paste("fails", i), quote(expect_equal(1, 2)))
length(results)
fails <- Filter(function(r) r[2L] == "expectation_failure", results)
length(fails)
cat(vapply(fails[length(fails) - 2:0], function(r) paste(r[1L], r[3L], sep = ": "), ""), sep = "\n")
