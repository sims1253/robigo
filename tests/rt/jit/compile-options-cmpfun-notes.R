# An explicit compiler::cmpfun runs cmp.R's own R code, notes included:
# with suppressAll FALSE it prints them as GNU R does.
compiler::setCompilerOptions(suppressAll = FALSE)
f <- function() { undefinedVariableX + 1; undefinedFunctionY(2) }
g <- compiler::cmpfun(f)
cat(typeof(.Internal(bodyCode(g))), "\n")
