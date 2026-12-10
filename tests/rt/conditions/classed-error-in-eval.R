# The evaluation context of methods/setclass-in-eval.R, without methods:
# that case is `volume`, because under ROBIGO_RETRY_TORTURE=1 a
# runtime-loaded methods namespace makes its first setClass() block cost
# most of the case limit. Here, as testthat's describe()/it() ran
# dagriculture's test (#190): a quoted block eval()'d in a fresh environment
# under calling handlers and restarts, with on.exit() in the block; a
# classed error signalled by a function whose argument is a promise the
# check forces; and a class name that reaches a constructor as a promise
# through two wrappers. #190's failure itself, inside
# makeClassRepresentation(), needs methods and stays in that case.
check_metadata <- function(name, metadata) {
  has_env <- function(x) is.environment(x) || (is.list(x) && any(vapply(x, has_env, NA)))
  if (has_env(metadata))
    stop(structure(class = c("invalid_argument", "error", "condition"),
                   list(message = paste0("`", name, "` holds an environment"), call = sys.call())))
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
      withCallingHandlers({ eval(code, test_env); cat("eval returned\n") },
                          error = function(e) {
                            cat("error:", conditionMessage(e), "\n")
                            invokeRestart("end_test")
                          }),
      error = function(e) cat("fatal:", conditionMessage(e), "\n")),
    end_test = function() cat("ended early\n"))
  cat("run_block returns\n")
  invisible()
}
run_block(quote({
  on.exit(cat("on.exit ran\n"), add = TRUE)
  expect_error_class(
    check_metadata("bad", metadata = list(obj = new.env())),
    class = "invalid_argument")
  expect_error_class(
    check_metadata("nested", metadata = list(a = list(obj = new.env()))),
    class = "invalid_argument")
  cat("no environment:", check_metadata("fine", metadata = list(a = 1)), "\n")
  e <- tryCatch(check_metadata("bad", list(new.env())), error = identity)
  print(class(e))
  print(conditionMessage(e))
  print(conditionCall(e))
  cat("block done\n")
}))
cat("after the first block\n")
run_block(quote({
  on.exit(cat("on.exit ran after the error\n"), add = TRUE)
  check_metadata("uncaught", metadata = list(obj = new.env()))
  cat("not reached\n")
}))
cat("after the second block\n")
# the class name as a promise through wrap() and make(Class, ...), as the
# methods case's second block hands it to setClass()
cls <- "RtWrapped"
make <- function(Class, ..., where = topenv(parent.frame()))
  structure(list(...), class = as.character(Class), where = environmentName(where))
wrap <- function(x) make(x, n = 3)
run_block(quote({
  obj <- wrap(cls)
  cat(class(obj), obj$n, attr(obj, "where"), "\n")
  print(inherits(obj, "RtWrapped"))
}))
