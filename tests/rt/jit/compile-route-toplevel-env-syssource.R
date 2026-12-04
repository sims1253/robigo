# The JIT's routing: base's sys.source sets options(topLevelEnvironment) to
# the environment it evaluates the file in, and cmp.R's frameTypes takes
# topenv(env) with that option as its target (namespace.R:topenv): the fresh
# environment is then a global frame, so the call of g, bound there by
# delayedAssign, goes through findFunDef, whose get() forces the promise at
# the compile. V2 takes the same top (Cenv::of_env), and its read of g's
# definition hands off (the promise is the user's code).
options(keep.source = FALSE)
src <- tempfile(fileext = ".R")
writeLines(c(
  "delayedAssign('g', { cat('g forced\\n'); function(x) x })",
  "f <- function(x) { for (i in 1L) NULL; if (x > 100L) g(x) else x + 1L }",
  "print(f(41L))",
  "print(f(41L))",
  "print(f(41L))",
  "cat('done\\n')"), src)
sys.source(src, envir = new.env())
