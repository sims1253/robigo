# R_CheckJIT and the compile come in R_execClosure, after applyClosure
# has matched the arguments and made the frame: a call whose matching
# fails (an unused argument) leaves the closure uncompiled, and an active
# compilerOptions binding is read only by a call that gets that far.
f <- function(x) { for (i in 1:2) NULL; x }
print(tryCatch(f(z = 1), error = function(e) conditionMessage(e)))
print(typeof(.Internal(bodyCode(f))))
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("option read\n"); 2 }, o)
g <- function(x) { for (i in 1:2) NULL; x }
print(tryCatch(g(z = 1), error = function(e) conditionMessage(e)))
print(g(1))
print(typeof(.Internal(bodyCode(g))))
