# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# GNU R's cmp.R reads compilerOptions in every compile (make.toplevelContext's
# getCompilerOption("suppressAll"), cmp.R:1003, and the other options), and
# tryCmpfun's handler reads suppressAll again. An active binding shows the
# reads: GNU R's two for a failed compile. Run under LC_ALL=C.
options(warn = 2)
o <- compiler:::compilerOptions
rm("suppressAll", envir = o)
makeActiveBinding("suppressAll", function() { cat("active read\n"); FALSE }, o)
f <- function() { "\u4e2d" <- 1L; for (i in 1) NULL; 0 }
r <- try(f(), silent = TRUE); cat(r)
