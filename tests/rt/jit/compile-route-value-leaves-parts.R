# A complex assignment whose value's arms both leave (`break` outside a
# loop, `return`): the code after the value is dead, and both compilers
# drop the assignment. The witness found the translation's inline code of
# its index (`&&`, `||`) in no assignment it paired, and reported a
# difference where there is none (C1 round 14, Fable's w5). V2 keeps each.
options(keep.source = FALSE)
run <- function(tag, f) for (k in 1:3) cat(tag, k, tryCatch(paste(deparse(f(k)), collapse = ""), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
run("a", function(i) { O <- list(1, 2, 3); O[[(i > 1L) && return(-i)]] <- if (i > 1L) break else return(-i); O })
run("b", function(i) { m <- matrix(0, 2L, 2L); m[(i > 5L) || return(-8L), 1L] <- if (i > 1L) break else return(-i); m })
run("c", function(i) { O <- list(1, 2, 3); O[[(i > 1L) && return(-i)]] <- return(i * 10L); O })
run("d", function(i) { O <- list(1, 2, 3); O[[i]] <- if (i > 1L) break else return(-i); O })
