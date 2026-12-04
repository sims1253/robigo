# An unconditional `break` as a complex assignment's value, last in the
# body of an argument's loop, never reached (C1 round 15, Fable's v1):
# the loop's back edge after it is dead, so the jump lands on the next
# instruction in both compilers' code, and the witness reported the
# translation's refusal there as a difference. The translation jumps
# now, as V2 does. V2 keeps each compile; three calls each.
options(keep.source = FALSE)
id <- function(v) v
show <- function(tag, f) for (k in 1:3) cat(tag, k, tryCatch(paste(deparse(f(k)), collapse = ""),
    error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
show("for.next", function(n) { O <- list(1, 2, 3); id(for (i in 1:3) { if (i < 9L) next; O[[i]] <- break }); O })
show("for.empty", function(n) { O <- list(1, 2, 3); id(for (i in integer(0)) O[[i]] <- break); O })
show("rep.ret", function(n) { O <- list(1, 2, 3); id(repeat { if (n > 0L) return(O); O[[1L]] <- break }); O })
show("whl.false", function(n) { O <- list(1, 2, 3); id(while (n < 0L) { O[[1L]] <- break }); O })
show("for.cond", function(n) { O <- list(1, 2, 3); id(for (i in 1:3) { if (i > 9L) O[[i]] <- break }); O })
