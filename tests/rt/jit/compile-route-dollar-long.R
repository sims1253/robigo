# The JIT's routing: x$"name" with a name of 10,001 bytes. The $
# handler's as.name(e[[3]]) stops on it (variable names are limited to
# 10000 bytes), so the compile stops and f stays uncompiled.
options(keep.source = FALSE)
src <- paste0("function(x) { for (i in 1L) NULL; if (x > 100L) x$\"", strrep("a", 10001L), "\" else x + 1L }")
f <- eval(parse(text = src))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
