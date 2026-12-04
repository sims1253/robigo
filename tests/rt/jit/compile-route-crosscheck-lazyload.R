# ROBIGO_BC_CROSSCHECK's preflight: a byte-compiled closure calls a
# lazy-loaded function whose record names a namespace that is not there.
# Reading the record would run R code (loadNamespace), so the crosscheck
# skips the closure, as the routing hands such a compile off, instead of
# forcing the promise: nothing loads or warns that GNU R would not.
options(keep.source = FALSE)
callee <- function(x) x
f <- compiler::cmpfun(function(x) { if (x < 0L) callee(x); x + 1L })
db <- file.path(tempdir(), "review-crosscheck")
hidden <- new.env()
hidden$.__NAMESPACE__. <- new.env()
hidden$.__NAMESPACE__.$spec <- c(name = "reviewAbsentNamespace", version = "1.0")
value <- function(x) x
environment(value) <- hidden
key <- .Internal(lazyLoadDBinsertValue(value, paste0(db, ".rdb"), 0L, 0L, NULL))
saveRDS(list(variables = list(callee = key), references = list(), compressed = FALSE), paste0(db, ".rdx"))
rm(callee)
invisible(lazyLoad(db, envir = globalenv()))
Sys.setenv(`_R_NO_REPORT_MISSING_NAMESPACES_` = "false")
print(f(41L))
