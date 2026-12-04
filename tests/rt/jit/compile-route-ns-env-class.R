# The JIT's routing: a home namespace that has a class, and a `spec` record
# that has one: nsName's `ns$.__NAMESPACE__.$spec["name"]` (cmp.R:183)
# dispatches `$` and `[`, so the reads hand the compile off (dispatch) to
# cmp.R.
options(keep.source = FALSE)
ns <- new.env(parent = .BaseNamespaceEnv)
info <- new.env(parent = baseenv())
info$spec <- structure(c(name = "mypkg", version = "1.0"), class = "nsspec")
info$imports <- list(base = TRUE)
info$exports <- new.env(parent = baseenv())
assign(".__NAMESPACE__.", info, ns)
.Internal(registerNamespace("mypkg", ns))
ns$g <- function(x) x
hits <- character()
class(ns) <- "nsenv"
`$.nsenv` <- function(x, name) { hits <<- c(hits, "$.nsenv"); get(name, envir = x) }
`[.nsspec` <- function(x, i) { hits <<- c(hits, "[.nsspec"); unclass(x)[i] }
f <- function(x) { for (i in 1L) NULL; g(x) + 1L }
environment(f) <- ns
hits <- character()
print(f(41L))
print(f(41L))
print(f(41L))
cat("methods run:", if (length(hits)) unique(hits) else "none", "\n")
