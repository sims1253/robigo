# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# R code run inside a compile sees cmp.R's frames: tryCmpfun's tryCatch
# frames and cmp.R's own. A calling handler's sys.function(-1) and
# parent.frame() (its caller is the warning's restart code); the traceback
# of its stop(), which leaves the call, has cmp.R's calls. Run under
# LC_ALL=C.
f <- function() { "\u4e2d" <- 1; for (i in 1) NULL; 0 }
h <- function(w) {
  print(names(formals(sys.function(-1L))))
  print(identical(parent.frame(), globalenv()))
  stop("from the handler")
}
withCallingHandlers(f(), warning = h)
