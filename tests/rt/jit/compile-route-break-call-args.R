# A break or next with arguments, called by its backquoted name, in an
# argument context: a call (do_break's "3 arguments passed to 'break'
# which requires 0"-style arity check), not a jump (C1 round 9, Fable's
# l03).
options(keep.source = FALSE)
show <- function(tag, expr) cat(tag, tryCatch(paste("value", paste(format(expr), collapse = " ")), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
id <- function(v) v
f1 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) c(`break`(1)) }; n }
f2 <- function() { n <- 0L; for (i in 1:5) { if (i == 2L) is.null(`next`(1)); n <- n + 1L }; n }
f3 <- function() { n <- 0L; x <- 1:3; repeat { n <- n + 1L; if (n > 2L) x[`break`(1)] }; n }
f4 <- function() { n <- 0L; while (n < 9L) { n <- n + 1L; if (n > 2L) TRUE && `break`(1) }; n }
f5 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) 1 + `break`(1) }; n }
f6 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) id(`break`(1)) }; n }
f7 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) `break`(1) }; n }
f8 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) -`break`(1) }; n }
f9 <- function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) `break`(1) + 1 }; n }
for (k in 1:3) { show("f1", f1()); show("f2", f2()); show("f3", f3()); show("f4", f4()); show("f5", f5()); show("f6", f6()); show("f7", f7()); show("f8", f8()); show("f9", f9()) }
