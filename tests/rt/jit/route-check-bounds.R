# INTERIM(C1), recorded, not ratcheted: closes when robigo-rt's subassign
# reads options("check.bounds") as subassign.c's EnlargeVector does (it
# warns "assignment outside vector/list limits" at each assignment that
# extends a vector). Under check.bounds, cmp.R's own assignments that
# extend a vector warn (`labels[[name]] <- codeCount`), so the JIT's
# routing hands every compile to cmp.R (tests/rt/jit-handoffs.txt:
# warning), as it does under warnPartialMatchAttr. Until subassign warns,
# robigo-rt prints "done" without GNU R's warnings, at every
# ROBIGO_RT_COMPILER: not a compile-* case, which rt-ci's step with the
# JIT's compiles by cmp.R requires to pass (tests/rt/always-required.txt).
options(keep.source = FALSE, check.bounds = TRUE, warn = 1)
f <- function(x) { for (i in 1L) NULL; x + 1L }
invisible(f(1L)); invisible(f(1L))
cat("done\n")
