# An environment cloned binding by binding through the C API, the way
# rlang's env_clone() does it (testthat's test_env(), #189): R_NewEnv, then
# each binding copied by its R_GetBindingType. exists(), get() and the
# evaluator must see the same bindings in the clone, of the same types:
# values, promises forced or not, active bindings, missing arguments.
dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/env_clone.so"))
clone <- function(env, parent = NULL) .Call("rt_env_clone", env, parent)
btype <- function(name, env) .Call("rt_binding_type", as.name(name), env)

# base: every function the evaluator finds there, it finds in the clone
e <- clone(baseenv())
exists("summary", envir = e, inherits = FALSE)
identical(get("summary", envir = e, inherits = FALSE), base::summary)
identical(eval(quote(summary), e), base::summary)
eval(quote(sum(1:10)), e)
length(ls(e, all.names = TRUE)) == length(ls(baseenv(), all.names = TRUE))

# a namespace: unexported functions resolve, and the clone stays a namespace
ns <- clone(asNamespace("stats"))
is.function(eval(quote(Pillai), ns))
identical(topenv(new.env(parent = ns)), ns)
isNamespace(ns)
environmentName(ns)
f <- local(function() C_Cdqrls, ns)
identical(f(), get("C_Cdqrls", asNamespace("stats")))

# every binding type survives the copy
src <- new.env()
assign("v", 1:3, envir = src)
delayedAssign("d", {cat("forcing d\n"); "d's value"}, assign.env = src)
delayedAssign("fz", {cat("forcing fz\n"); 42}, assign.env = src)
invisible(src$fz)
makeActiveBinding("a", local({n <- 0; function() n <<- n + 1}), src)
g <- function(m) environment()
src2 <- g()
types <- function(env, nms) vapply(nms, btype, "", env = env)
types(src, c("v", "d", "fz", "a", "nosuch"))
cl <- clone(src, globalenv())
types(cl, c("v", "d", "fz", "a", "nosuch"))
identical(parent.env(cl), globalenv())
sort(ls(cl))
exists("d", envir = cl, inherits = FALSE)
eval(quote(d), cl)
types(cl, "d")
types(src, "d")
src$d
eval(quote(fz), cl)
c(eval(quote(a), cl), eval(quote(a), cl), get("a", src))
bindingIsActive("a", cl)
cl2 <- clone(src2)
types(cl2, "m")
eval(quote(missing(m)), cl2)
tryCatch(eval(quote(m), cl2), error = conditionMessage)

# assignment in the clone does not reach the source
eval(quote(v <- 99L), cl)
c(get("v", cl), get("v", src))
