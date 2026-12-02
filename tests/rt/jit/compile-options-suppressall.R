# With suppressAll not identical(TRUE) cmp.R's notes may print; for this
# clean code GNU R prints no note and runs no handler at all.
# - FALSE (setCompilerOptions): the closure is compiled, silently.
# - NA and 1, assigned (setCompilerOptions takes only TRUE and FALSE):
#   as FALSE for the compile (cmp.R's identical(cntxt$suppressAll, TRUE)).
# (No top-level loop: one would be compiled whole, its closures with it,
# before the option.)
compiler::setCompilerOptions(suppressAll = FALSE)
f1 <- function(x) { for (i in 1:2) NULL; x * 2 }
print(f1(21))
assign("suppressAll", NA, envir = compiler:::compilerOptions)
f2 <- function(x) { for (i in 1:2) NULL; x * 2 }
print(tryCatch(f2(21), error = function(e) conditionMessage(e)))
assign("suppressAll", 1, envir = compiler:::compilerOptions)
f3 <- function(x) { for (i in 1:2) NULL; x * 2 }
print(f3(21))
