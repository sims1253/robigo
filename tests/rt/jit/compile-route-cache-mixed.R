# The JIT's routing and the JIT cache (R_cmpfun looks it up first): a
# closure compiled pure enters the cache; once compilerOptions' `optimize`
# is an active binding, a closure with the same body and environment hits
# that entry without compiling (no read), one with another body is
# compiled by cmp.R (the read), and its twin hits cmp.R's entry.
f1 <- function(x) { for (i in 1) NULL; x + 1 }
print(f1(1))
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
f2 <- function(x) { for (i in 1) NULL; x + 1 }
print(f2(2))
g1 <- function(x) { for (i in 1) NULL; x * 2 }
print(g1(3))
g2 <- function(x) { for (i in 1) NULL; x * 2 }
print(g2(4))
