# scripts/rt-cmp-dispatch.py's run: every closure of base's and the
# compiler's namespaces compiled by cmp.R (compiler::cmpfun), with the
# dispatch log on (ROBIGO_DISPATCH_LOG), so that each S3 dispatch cmp.R makes
# on the code it compiles is logged and checked against
# tests/rt/cmp-dispatch.txt.
for (ns in c("base", "compiler")) {
    e <- asNamespace(ns)
    n <- 0L
    for (nm in sort(ls(e, all.names = TRUE))) {
        f <- get(nm, envir = e)
        if (typeof(f) == "closure") {
            n <- n + 1L
            tryCatch(suppressWarnings(compiler::cmpfun(f)),
                     error = function(c) cat("ERR", ns, nm, conditionMessage(c), "\n"))
        }
    }
    cat(ns, n, "closures\n")
}
