# The JIT's routing: a namespace whose `imports` record has a class:
# findHomeNS takes its length, names and elements (cmp.R:146-152), each a
# dispatch to the class's method, so the read hands the compile off
# (dispatch) to cmp.R.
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
.Internal(registerNamespace("mypkg", ns))
hits <- character()
length.implist <- function(x) { hits <<- c(hits, "length"); length(unclass(x)) }
names.implist <- function(x) { hits <<- c(hits, "names"); names(unclass(x)) }
`[[.implist` <- function(x, i) { hits <<- c(hits, "[["); unclass(x)[[i]] }
f <- function(x) { for (i in 1L) NULL; g(x) + 1L }
environment(f) <- ns
hits <- character()
print(f(41L))
print(f(41L))
print(f(41L))
cat("methods run:", if (length(hits)) unique(hits) else "none", "\n")
