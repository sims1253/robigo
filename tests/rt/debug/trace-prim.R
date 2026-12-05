# .primTrace(), .primUntrace(), tracingState() on closures and primitives.

add1 <- function(x) x + 1

.primTrace(add1)
add1(10)
.primUntrace(add1)
add1(10)

# by character name
.primTrace("add1")
add1(20)
.primUntrace("add1")
add1(20)

# tracingState(FALSE) suppresses trace output
.primTrace(add1)
prev <- tracingState(FALSE)
prev
add1(30)
tracingState(prev)
add1(40)
.primUntrace(add1)

# primitive builtin
.primTrace(sum)
sum(1, 2, 3)
.primUntrace(sum)
sum(1, 2, 3)

# error cases
tryCatch(.primTrace(1), error = function(e) conditionMessage(e))
tryCatch(.primUntrace(1), error = function(e) conditionMessage(e))
tryCatch(tracingState(NA), error = function(e) conditionMessage(e))
