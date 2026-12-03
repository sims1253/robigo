# A `next` taken in a complex assignment's value, in a `while` or `repeat`
# that is an argument (C1 round 15, Fable's u3, tu and x1): cmp.R's GOTO
# leaves INCLNKSTK's entry on bcEval's stack, which only the loop's own
# end (ENDLOOPCNTXT) reads; left by `return` or by an error, the loop has
# its value in GNU R, and so in the translation, which jumps as bcEval
# does and checks a flag at that end. A `next` or `break` through the
# loop's context (in a promise: findcontext) restores the stack, the
# entry gone, and clears the flag. The first five are handed off by
# `id(1, 2)` (cmp.R's check-call note); the rest V2 keeps, whose jumps
# the witness compares (k1, k2, k6: round 13's mutant T sent them
# elsewhere unseen). Three calls each.
options(keep.source = FALSE)
id <- function(v) v
show <- function(tag, f) for (k in 1:3) cat(tag, k, tryCatch(paste(deparse(f(5L)), collapse = ""),
    error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
show("rep.next.ret", function(n) { if (n > 99L) id(1, 2); O <- list(); i <- 0L; id(repeat { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) return(O) else i }); "end" })
show("whl.next.ret", function(n) { if (n > 99L) id(1, 2); O <- list(); i <- 0L; id(while (TRUE) { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) return(O) else i }); "end" })
show("rep.next.stop", function(n) { if (n > 99L) id(1, 2); O <- list(); i <- 0L; tryCatch(id(repeat { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) stop("out") else i }), error = function(e) NULL); O })
show("whl.next.ret2", function(n) { if (n > 99L) id(1, 2); v <- numeric(0); i <- 0L; suppressWarnings(while (TRUE) { i <- i + 1L; if (i > n) return(v); v[length(v) + 1L] <- if (i == 3L) next else sqrt(i) }) })
show("rep.ctxnext", function(n) { if (n > 99L) id(1, 2); O <- list(); i <- 0L; id(repeat { i <- i + 1L; O[[i]] <- if (i == 2L) next else i; if (i == 3L) id(next); if (i > n) break }); O })
show("whl.ctxbreak", function(n) { O <- list(); i <- 0L; id(while (TRUE) { i <- i + 1L; O[[i]] <- if (i == 2L) next else i; if (i > n) id(break) }); O })
show("c3.val.next.body", function(n) { O <- list(); for (i in 1:n) O[[i]] <- if (i == 2L) next else i; O })
show("c4.arg.next.stmt", function(n) { O <- list(); id(for (i in 1:n) { if (i == 2L) next; O[[i]] <- i }); O })
show("k1.rep.next.ret", function(n) { O <- list(); i <- 0L; id(repeat { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) return(O) else i }); "end" })
show("k2.whl.next.ret", function(n) { O <- list(); i <- 0L; id(while (TRUE) { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) return(O) else i }); "end" })
show("k3.for.next.never", function(n) { O <- list(); id(for (i in 1:n) O[[i]] <- if (i > 99L) next else i); O })
show("k5.sw.break.never", function(n) { O <- list(); id(for (i in 1:n) O[[i]] <- switch(i, 1L, 2L, 3L, 4L, 5L, break)); O })
show("k6.rep.next.stop", function(n) { O <- list(); i <- 0L; tryCatch(id(repeat { i <- i + 1L; O[[i]] <- if (i %% 2L == 0L) next else if (i > n) stop("out") else i }), error = function(e) NULL); O })
