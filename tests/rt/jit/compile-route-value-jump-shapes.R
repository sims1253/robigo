# A `break` or `next` in a complex assignment's value, in a loop that is
# an argument (a promise's code, a builtin's: `id(for …)`, `tryCatch(for
# …)`): cmp.R puts INCLNKSTK before the value, and the jump is a GOTO that
# leaves the region with its entry on bcEval's stack, which only the
# loop's own step or end reads (GNU R fails there; a `next` in a `while`
# or `repeat` left by `return` or an error has its value:
# compile-route-value-jump-taken). Here no jump is taken. The translation
# jumps as bcEval does and raises "not implemented yet" at that step or
# end only; it refused the whole code as malformed before, after a
# hand-off (C1 rounds 14 and 15, Fable's d03). `[[<-`, `$<-`, `names<-` and a plain assignment; `for`,
# `while` and `repeat`; a `switch` as the value; the same shapes kept by
# V2 (pk, vk, Ak: the switch's arm, which V2 sends to the loop's end, the
# witness's to compare); and the loop in other places (B to E). The rest
# are handed off by `id(1, 2)` (cmp.R's check-call note); three calls each.
options(keep.source = FALSE)
id <- function(v) v
run <- function(tag, f) for (k in 1:3) cat(tag, k, tryCatch(paste(deparse(f()), collapse = ""), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
run("p", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); id(for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L); O })
run("q", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); id(for (i in 1:3) O[[i]] <- if (i > 5L) next else 1L); O })
run("r", function(z = 0) { if (z > 99) id(1, 2); r <- 0; id(for (i in 1:3) r <- if (i > 5L) break else 1L); r })
run("s", function(z = 0) { if (z > 99) id(1, 2); O <- list(a = 1); id(for (i in 1:3) O$a <- if (i > 5L) break else 2L); O })
run("t", function(z = 0) { if (z > 99) id(1, 2); O <- c(1, 2, 3); id(for (i in 1:3) names(O) <- if (i > 5L) break else c("a", "b", "c")); O })
run("u", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); id(for (i in 1:3) { if (i > 5L) break; O[[i]] <- 1L }); O })
run("v", function(z = 0) { if (z > 99) id(1, 2); out <- list(); tryCatch(for (i in 1:3) out[[i]] <- if (i > 5L) next else i * 2, error = function(e) NULL); out })
run("w", function(z = 0) { if (z > 99) id(1, 2); out <- numeric(3); suppressWarnings(for (i in 1:3) out[i] <- if (is.na(i)) next else sqrt(i)); out })
run("x", function(z = 0) { if (z > 99) id(1, 2); out <- numeric(3); invisible(for (i in 1:3) { v <- i * 2; out[i] <- if (v > 100) break else v }); out })
run("y", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); i <- 0L; id(while (i < 3L) { i <- i + 1L; O[[i]] <- if (i > 5L) break else 9L }); O })
run("z", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); i <- 0L; id(repeat { i <- i + 1L; if (i > 3L) break; O[[i]] <- if (i > 5L) next else 9L }); O })
run("A", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); id(for (i in 1:3) O[[i]] <- switch(i, 5L, 6L, 7L, break)); O })
run("pk", function(z = 0) { O <- list(1, 2, 3); id(for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L); O })
run("vk", function(z = 0) { out <- list(); tryCatch(for (i in 1:3) out[[i]] <- if (i > 5L) next else i * 2, error = function(e) NULL); out })
run("Ak", function(z = 0) { O <- list(1, 2, 3); id(for (i in 1:3) O[[i]] <- switch(i, 5L, 6L, 7L, break)); O })
run("B", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L; O })
run("C", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); r <- for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L; O })
run("D", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); c(for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L, O) })
run("E", function(z = 0) { if (z > 99) id(1, 2); O <- list(1, 2, 3); if (z < 1) for (i in 1:3) O[[i]] <- if (i > 5L) break else 1L; O })
