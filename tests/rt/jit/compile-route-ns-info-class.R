# The JIT's routing: a namespace whose `.__NAMESPACE__.` environment has a
# class: findHomeNS's `get(".__NAMESPACE__.", ns)$imports` (cmp.R:145)
# dispatches `$` to the class's method, so the read hands the compile off
# (dispatch) to cmp.R. The namespace is made by hand, as loadNamespace
# makes one: an imports frame, the info environment.
options(keep.source = FALSE)
imp <- new.env(parent = .BaseNamespaceEnv)
attr(imp, "name") <- "imports:mypkg"
imp$g <- function(x) x
ns <- new.env(parent = imp)
info <- new.env(parent = baseenv())
info$spec <- c(name = "mypkg", version = "1.0")
info$imports <- list(base = TRUE)
info$exports <- new.env(parent = baseenv())
assign(".__NAMESPACE__.", info, ns)
.Internal(registerNamespace("mypkg", ns))
compile_calls <- 0L
class(info) <- "nsinfo"
`$.nsinfo` <- function(x, name) {
  compile_calls <<- compile_calls + 1L
  get(name, envir = x)
}
f <- function(x) { for (i in 1L) NULL; g(x) + 1L }
environment(f) <- ns
compile_calls <- 0L
print(f(41L))
print(f(41L))
print(f(41L))
cat("$.nsinfo ran:", compile_calls > 0L, "\n")
