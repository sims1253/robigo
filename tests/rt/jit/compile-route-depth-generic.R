# The JIT's routing: cmp.R's recursion over 45 nested calls takes about
# 340 levels of evaluation depth (measured on GNU R 4.6.2; purity.rs's
# depth bound counts 15 a level and 30 more), more than
# options(expressions = 250) leaves: the compile goes to cmp.R
# (tests/rt/jit-handoffs.txt: depth), whose "evaluation nested too deeply"
# tryCmpfun takes, and the GC it runs finalizes as in GNU R.
options(keep.source = FALSE)
id <- function(x) x
expr <- quote(x)
for (i in seq_len(45L)) expr <- call("id", expr)
f <- function(x) NULL
body(f) <- as.call(list(quote(`{`), call("if", quote(x < 0L), expr), quote(x + 1L)))
e <- new.env()
invisible(reg.finalizer(e, function(e) cat("finalizer ran\n")))
rm(e)
options(expressions = 250)
print(f(1L))
print(f(2L))
cat("after call\n")
options(expressions = 5000)
invisible(gc())
options(expressions = 250)
invisible(tryCatch(compiler::cmpfun(f), error = function(e) cat(conditionMessage(e), "\n")))
