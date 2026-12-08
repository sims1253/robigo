# setClass() and new() from code that a test runner evaluates: a quoted
# block eval()'d in a fresh environment under calling handlers and
# restarts, with on.exit() in the block, and new() reached as an
# unevaluated argument (a promise) of a function that signals a classed
# error. testthat's describe()/it() ran dagriculture's test this way; the
# class name reached makeClassRepresentation() as a promise (#190).
library(methods)
check_metadata <- function(name, metadata) {
  is_s4 <- function(x) isS4(x) || (is.list(x) && any(vapply(x, is_s4, NA)))
  if (is_s4(metadata))
    stop(structure(class = c("invalid_argument", "error", "condition"),
                   list(message = paste0("`", name, "` holds an S4 object"), call = sys.call())))
  name
}
expect_error_class <- function(object, class) {
  got <- tryCatch({ object; "no error" }, error = function(e) class(e)[1L])
  cat("expect_error:", got, if (identical(got, class)) "ok" else "MISMATCH", "\n")
}
run_block <- function(code, env = parent.frame()) {
  test_env <- new.env(parent = env)
  withRestarts(
    tryCatch(
      withCallingHandlers(eval(code, test_env),
                          error = function(e) {
                            cat("error:", conditionMessage(e), "\n")
                            invokeRestart("end_test")
                          }),
      error = function(e) cat("fatal:", conditionMessage(e), "\n")),
    end_test = function() cat("ended early\n"))
  invisible()
}
run_block(quote({
  methods::setClass("RtRefBearer", slots = c(env = "environment"))
  on.exit(methods::removeClass("RtRefBearer"), add = TRUE)
  expect_error_class(
    check_metadata("bad", metadata = list(obj = methods::new("RtRefBearer", env = new.env()))),
    class = "invalid_argument")
  expect_error_class(
    check_metadata("nested", metadata = list(a = list(obj = methods::new("RtRefBearer")))),
    class = "invalid_argument")
  cat("isVirtualClass:", methods::isVirtualClass("RtRefBearer"), "\n")
}))
methods::isClass("RtRefBearer")
cls <- "RtWrapped"
make <- function(Class, ...) methods::setClass(Class, ...)
wrap <- function(x) make(x, representation(n = "numeric"))
run_block(quote({
  gen <- wrap(cls)
  obj <- gen(n = 3)
  cat(class(obj), obj@n, "\n")
  print(methods::is(obj, "RtWrapped"))
}))
methods::removeClass("RtWrapped")
