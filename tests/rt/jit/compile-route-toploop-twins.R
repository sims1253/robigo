# The JIT's routing of top-level loops (R_compileAndExecute): the same loop
# twice, first pure (robigo-rt's compiler), then with compilerOptions'
# `optimize` an active binding, which cmp.R reads (tryCompile's
# make.toplevelContext), so that compile goes to cmp.R.
for (i in 1:2) x <- i + 1
print(x)
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
for (i in 1:2) x <- i + 1
print(x)
