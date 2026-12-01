# B1 probe i: the nested call compiles the closure while the outer call's
# arguments are matched. GNU R's outer call reads BODY(op) after matching
# (eval.c:2343), so it runs the byte code. Byte code reads an active binding
# twice per variable read (eval.c's inlined DO_GETVAR), the AST once.
options(warnPartialMatchArgs = TRUE)
cnt <- 0
makeActiveBinding("ab", function() { cnt <<- cnt + 1; 1 }, globalenv())
g <- function(xyz) { ab; invisible(xyz) }
g(0); cat("reads, first call (AST):", cnt, "\n")
withCallingHandlers(g(xy = 1), warning = function(w) { g(2); cnt <<- 0; invokeRestart("muffleWarning") })
cat("reads in the outer activation:", cnt, "\n")
cnt <- 0; g(3); cat("reads, a later call (byte code):", cnt, "\n")
