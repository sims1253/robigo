# The JIT's loop contexts: checkSkipLoopCntxt (cmp.R:1943) makes a loop
# context only where a break or next is reached by a call the compiler
# cannot see (do.call, get, a closure argument, eval). Each loop's break
# and next must still unwind the right loop in every form.
options(keep.source = FALSE)
show <- function(expr) cat(tryCatch(paste("value", expr), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
f1 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) do.call("break", list()) }; n }
f2 <- function() { n <- 0L; for (i in 1:5) { if (i == 2L) do.call("next", list()); n <- n + 1L }; n }
f3 <- function() { n <- 0L; repeat { n <- n + 1L; if (n > 2L) get("break")() }; n }
f4 <- function() { n <- 0L; while (TRUE) { n <- n + 1L; if (n > 2L) (`break`)() }; n }
f5 <- function(b = `break`) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) b() }; n }
f6 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) eval(quote(break)) }; n }
f7 <- function() { `break` <- 1; n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) break }; n }
f8 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) break }; assign("break", 1); n }
for (k in 1:2) { show(f1()); show(f2()); show(f3()); show(f4()); show(f5()); show(f6()); show(f7()); show(f8()) }
