# A closure of source made at run time under a namespace is compiled by the
# JIT as any other, its compilerOptions read.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
f <- function() { for (i in 1:2) NULL; 7 }
environment(f) <- new.env(parent = asNamespace("compiler"))
print(f())
print(f())
