# Process and environment builtins: commandArgs, readRenviron, system.

# commandArgs
ca <- commandArgs()
print(is.character(ca))
print(length(ca) >= 1L)
print(is.character(commandArgs(trailingOnly = TRUE)))

# readRenviron
f <- tempfile("renv_")
on.exit(unlink(f), add = TRUE)
writeLines(c(
  "# comment line",
  "ROBIGO_TEST_A=hello",
  "ROBIGO_TEST_B=\"quoted value\"",
  "ROBIGO_TEST_C=${ROBIGO_TEST_A}-suffix",
  "ROBIGO_TEST_D=${ROBIGO_TEST_UNSET-fallback}",
  "BAD_LINE_WITHOUT_EQUALS"
), f)
w <- character(0)
ok <- withCallingHandlers(
  readRenviron(f),
  warning = function(e) {
    w <<- c(w, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(ok)
print(Sys.getenv(c("ROBIGO_TEST_A", "ROBIGO_TEST_B", "ROBIGO_TEST_C", "ROBIGO_TEST_D")))
print(length(w) == 1L && grepl("contains invalid line", w[1]))
# invalid-line warning has NULL call (R: warningcall(R_NilValue, ...))
wcall <- "unset"
withCallingHandlers(
  readRenviron(f),
  warning = function(e) {
    wcall <<- conditionCall(e)
    invokeRestart("muffleWarning")
  }
)
print(is.null(wcall))
Sys.unsetenv(c("ROBIGO_TEST_A", "ROBIGO_TEST_B", "ROBIGO_TEST_C", "ROBIGO_TEST_D"))

# readRenviron missing file
w2 <- character(0)
ok2 <- withCallingHandlers(
  readRenviron(file.path(tempdir(), "no_such_renviron_xyz")),
  warning = function(e) {
    w2 <<- c(w2, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(ok2)
print(length(w2) == 1L && grepl("cannot be opened for reading", w2[1]))

# system: intern = TRUE
print(system("printf 'a\\nb\\n'", intern = TRUE))
print(system("true", intern = TRUE))
# embedded NUL truncated at first NUL byte
print(system("printf 'a\\000b\\n'", intern = TRUE))

# system: intern = TRUE non-zero status
w3 <- character(0)
res <- withCallingHandlers(
  system("printf 'out\\n'; exit 3", intern = TRUE),
  warning = function(e) {
    w3 <<- c(w3, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(as.character(res))
print(attr(res, "status"))
print(w3)

# system: intern = FALSE (invisible status, including signal termination)
v <- withVisible(system("exit 0"))
print(v)
v2 <- withVisible(system("exit 7"))
print(v2)
print(system("kill -TERM $$"))

# system: timeout + background error
print(tryCatch(system("sleep 1 &", timeout = 1), error = function(e) conditionMessage(e)))

# system: invalid args
print(tryCatch(system("", intern = TRUE), error = function(e) conditionMessage(e)))
print(tryCatch(system("true", intern = NA), error = function(e) conditionMessage(e)))
print(tryCatch(system("true", timeout = -1), error = function(e) conditionMessage(e)))

# system: timeout firing + SIGINT trap cleanup
w4 <- character(0)
st <- withCallingHandlers(
  system("sleep 5", timeout = 1),
  warning = function(e) {
    w4 <<- c(w4, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(st)
print(w4)
w5 <- character(0)
out5 <- withCallingHandlers(
  system("trap 'echo interrupted; exit 0' INT; sleep 5", intern = TRUE, timeout = 1),
  warning = function(e) {
    w5 <<- c(w5, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(as.character(out5))
print(attr(out5, "status"))
# timeout still enforced after stdout closes (EOF)
w6 <- character(0)
out6 <- withCallingHandlers(
  system("exec 1>&-; sleep 2", intern = TRUE, timeout = 1),
  warning = function(e) {
    w6 <<- c(w6, conditionMessage(e))
    invokeRestart("muffleWarning")
  }
)
print(as.character(out6))
print(attr(out6, "status"))
# exit 127 with intern = TRUE raises cmdError with cmd field
ce <- tryCatch(system("exit 127", intern = TRUE), error = function(e) list(class = class(e), cmd = e$cmd))
print(ce)
