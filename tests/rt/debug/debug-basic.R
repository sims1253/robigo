# debug(), undebug(), isdebugged(), debugonce(), debuggingState(), S3 method propagation.

f <- function(x) {
  y <- x + 1
  y * 2
}

isdebugged(f)
debug(f)
isdebugged(f)
f(3)
n
n
n
undebug(f)
isdebugged(f)
f(3)

# undebug warning when not debugged
undebug(f)

# debug by character name & on primitive
debug("sum")
isdebugged(sum)
isdebugged("sum")
undebug("sum")
isdebugged(sum)

# debugonce clears RSTEP on entry
debugonce(f)
isdebugged(f)
f(5)
c
f(5)

# debuggingState(FALSE) suppresses debug(), but debugonce still triggers
debug(f)
old <- debuggingState(FALSE)
old
f(7)
debuggingState(old)
undebug(f)

# S3 generic debugging propagates to method
mygen <- function(x) UseMethod("mygen")
mygen.foo <- function(x) x + 10
debugonce(mygen)
mygen(structure(1, class = "foo"))
n
n
n

# error cases
tryCatch(debug(1), error = function(e) conditionMessage(e))
tryCatch(undebug(1), error = function(e) conditionMessage(e))
tryCatch(isdebugged(1), error = function(e) conditionMessage(e))
tryCatch(debugonce(1), error = function(e) conditionMessage(e))
tryCatch(debuggingState(NA), error = function(e) conditionMessage(e))
