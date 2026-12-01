# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A top-level loop cmp.R leaves uncompiled because it may call browser()
# (compile's mayCallBrowser): its function literal is never compiled, so its
# compilerOptions are not read (only the compile's entry reads them).
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
for (i in 1:2) { if (i < 0) browser(); g <- function() NULL }
print(i)
