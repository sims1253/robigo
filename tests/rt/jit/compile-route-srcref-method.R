# The JIT's routing (ROBIGO_RT_COMPILER=auto) hands a closure's compile to
# cmp.R when cmpfun's read of the closure's srcref would run R code. For a
# body that is not a `{` call, cmpfun takes getExprSrcref(f)
# (cmp.R:2982-2983), and extractSrcref calls length() on the srcref, and [[
# on a list (cmp.R:797-803): an S3 method of its class runs, once per
# compile. For GNU R's own class, `length.srcref` and `[[.srcref` are among
# the method names the routing watches (tests/rt/cmp-dispatch.txt): once
# one is defined, every later compile is cmp.R's (jit-handoffs.txt:
# dispatch), and stays so after rm(), as the routing never forgets a
# definition. A srcref of another class hands off when the routing reads
# it (srcref); a method registered in base's S3 methods table is found too.
options(keep.source = TRUE)
g0 <- eval(parse(text = "function(x) x * 2"))
for (i in 1:3) print(g0(i))
length.srcref <- function(x) { cat("length.srcref\n"); 8L }
f <- eval(parse(text = "function(x) {\n  y <- x + 1\n  y\n}"))
for (i in 1:3) print(f(i))
g <- eval(parse(text = "function(x) x * 3"))
for (i in 1:3) print(g(i))
rm(length.srcref)
h <- function(x) x - 1
attr(h, "srcref") <- structure(list(1L), class = "mysrc")
length.mysrc <- function(x) { cat("length.mysrc\n"); 1L }
`[[.mysrc` <- function(x, i) { cat("[[.mysrc\n"); NULL }
for (i in 1:3) print(h(i))
k <- function(x) x + 10
attr(k, "srcref") <- structure(1:8, class = "regsrc")
registerS3method("length", "regsrc", function(x) { cat("length.regsrc\n"); 8L }, envir = baseenv())
for (i in 1:3) print(k(i))
cat("done\n")
