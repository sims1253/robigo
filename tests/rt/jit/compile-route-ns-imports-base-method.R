# The JIT's routing: as compile-route-ns-imports-class.R, but the method
# findHomeNS's `imports[[i]]` dispatches to is a closure of base
# (print.default, its `digits` the index): base's code run by a method,
# which prints, so the read hands the compile off (dispatch) to cmp.R.
options(keep.source = FALSE)
imp <- new.env(parent = .BaseNamespaceEnv)
attr(imp, "name") <- "imports:mypkg"
imp$g <- function(x) x
ns <- new.env(parent = imp)
info <- new.env(parent = baseenv())
info$spec <- c(name = "mypkg", version = "1.0")
info$imports <- structure(list(base = TRUE), class = "implist")
info$exports <- new.env(parent = baseenv())
assign(".__NAMESPACE__.", info, ns)
invisible(.Internal(registerNamespace("mypkg", ns)))
`[[.implist` <- base::print.default
f <- function(x) { for (i in 1L) NULL; g(x) + 1L }
environment(f) <- ns
print(f(41L))
print(f(41L))
print(f(41L))
