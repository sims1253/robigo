# The JIT's routing: a fold of a classed constant dispatches to its S3
# method, R code, so the compile goes to cmp.R and the method runs inside
# cmp.R's constantFoldCall, as in GNU R: its frames are the compiler's
# (sys.calls()) and its caller is a compiler frame (parent.frame()).
`+.cls` <- function(e1, e2) {
    calls <- sys.calls()
    cat("frames:", length(calls), "\n")
    cat("callers:", vapply(calls, function(c) paste(deparse(c[[1]]), collapse = ""), ""), sep = "\n  ")
    cat("parent is the compiler's:", identical(topenv(parent.frame()), asNamespace("compiler")), "\n")
    1
}
f <- eval(substitute(function() { for (i in 1) NULL; V + 1 }, list(V = structure(1, class = "cls"))))
print(f())
