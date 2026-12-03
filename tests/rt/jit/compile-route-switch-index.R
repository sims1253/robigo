# A `switch` as an index that another index follows, in a complex
# assignment (`m[switch(k, a = 1L, b = 2L), j] <- v`): every arm, the
# last too, jumps to the label after the switch, so no path falls in, and
# the first index's code is the whole switch, its last GOTO included; the
# next index's begins at the label (C1 round 12, Fable's x05: "translating
# byte code the translation cannot follow" at always before). `[`, `[[`,
# three indices, a character switch, a `next` arm, the last index, and
# an `if` for comparison.
options(keep.source = FALSE)
t <- function(f) for (k in 1:2) cat(deparse(body(f)[[3L]])[1L], "=>", tryCatch(paste(deparse(f()), collapse = ""), error = function(e) paste("ERROR", conditionMessage(e))), "\n")
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(i, 2L, next, 1L), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(i, 2L, 1L, 1L), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(i, 2L, 1L, 1L), ] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[1L, switch(i, 2L, next, 1L)] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[if (i == 2L) next else 1L, 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[[switch(i, 2L, 1L, 1L), 1L]] <- 9; m })
t(function() { m <- array(0, c(2L, 2L, 2L)); for (i in 1:3) m[switch(i, 2L, 1L, 1L), 1L, 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(c("a", "b", "c")[i], a = 2L, b = 1L, 1L), 1L] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[(i %% 2L) + 1L, switch(i, 2L, 1L, 1L)] <- 9; m })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(i, 2L, break, 1L), 1L] <- 9; m })
t(function() { O <- list(a = 1:3, b = 2L); for (i in 1:3) O[[switch(i, 1L, next, 2L)]][[1L]] <- 9L; O })
t(function() { m <- matrix(0, 2L, 2L); for (i in 1:3) m[switch(i, 2L, 1L, 1L), switch(i, 1L, 2L, 2L)] <- 9; m })
