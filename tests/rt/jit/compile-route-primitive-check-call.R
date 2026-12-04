# The JIT's routing: cmp.R's checkCall matches a call of a primitive
# against its .ArgsEnv formals with match.call(), which signals here
# (length takes one argument), and its handler runs conditionMessage(),
# which dispatches to the user's method. Such a compile goes to cmp.R
# (tests/rt/jit-handoffs.txt: check-call), and the method runs as in GNU R.
options(keep.source = FALSE)
conditionMessage.simpleError <- function(c) {
  cat("conditionMessage.simpleError called\n")
  c$message
}
alias <- base::length
f <- function(x) {
  if (x < 0L) alias(x, x)
  x + 1L
}
print(f(1L))
print(f(2L))
print(f(3L))
