# The JIT's routing (ROBIGO_RT_COMPILER=auto) forces a lazy-load fetch a
# compile needs itself (findFunDef's get() of a call's function, cmp.R:368)
# only when reading its record runs no R code: a namespace reference whose
# namespace is not registered makes unserialize call ..getNamespace, which
# runs loadNamespace (its hooks, .onLoad) under cmp.R's frames in GNU R, so
# the compile goes to cmp.R (tests/rt/jit-handoffs.txt: force), and the
# calls ..getNamespace reports are cmp.R's. A registered namespace is
# returned without running code a user sees: robigo-rt forces that fetch.
db <- file.path(tempdir(), "fetch")
fake <- new.env()
fake$.__NAMESPACE__. <- new.env()
fake$.__NAMESPACE__.$spec <- c(name = "robigoNoSuchNs", version = "1.0")
f2 <- function(x) x + 100
environment(f2) <- fake
f3 <- function(x) x + 1000
environment(f3) <- asNamespace("compiler")
keys <- list(f2 = .Internal(lazyLoadDBinsertValue(f2, paste0(db, ".rdb"), 0L, 1L, NULL)),
             f3 = .Internal(lazyLoadDBinsertValue(f3, paste0(db, ".rdb"), 0L, 1L, NULL)))
saveRDS(list(variables = keys, references = list(), compressed = TRUE), paste0(db, ".rdx"))
rm(f2, f3, fake)
lazyLoad(db, envir = globalenv())
Sys.setenv(`_R_NO_REPORT_MISSING_NAMESPACES_` = "false", `_R_CALLS_MISSING_NAMESPACES_` = "true")
g <- function(x) { for (j in 1) NULL; f3(x) }
for (i in 1:2) print(g(i))
print(environmentName(environment(f3)))
h <- function(x) { for (j in 1) NULL; f2(x) * 2 }
for (i in 1:2) print(h(i))
print(environmentName(environment(f2)))
cat("done\n")
