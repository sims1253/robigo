# The JIT's routing: .Internal(f(...), more) with extra arguments. The
# AST interpreter's .Internal takes one argument and errors; for a builtin
# internal (assign, paste0) cmpDotInternalCall compiles cmpBuiltin(e[[2]])
# and ignores the rest, so the compiled call is f(...)'s own: assign's
# arity error, paste0's value. Decision 65's list.
options(keep.source = FALSE)
show <- function(f) for (k in 1:3) cat(tryCatch(deparse(f(1)), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
f1 <- function(x) .Internal(assign(NA, 1), 2)
f2 <- function(x) { for (i in 1L) NULL; .Internal(assign(NA, 1), 2) }
f3 <- function(x) .Internal(paste0(list("a", x), NULL, FALSE), 2, 3)
show(f1); show(f2); show(f3)
