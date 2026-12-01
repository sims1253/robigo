# compilerOptions' optimize as a list: getInlineInfo's tests compare
# `list(2) > 0` as TRUE (relop.c's coerceVectorList), and the compile runs
# at level 2, forcing the lazy binding of `nchar`.
invisible(compiler::enableJIT(2))
o <- compiler:::compilerOptions
attach(NULL, name = "package:base", warn.conflicts = FALSE)
e <- as.environment(2)  # (the attached frame: attach() copies)
delayedAssign("nchar", { cat("forced\n"); base::nchar }, assign.env = e)
assign("optimize", list(2), envir = o)
f <- function(x) { if (x) nchar(x); 1 }
cat("list(2):", f(FALSE), f(FALSE), "\n")
assign("optimize", 2, envir = o)
