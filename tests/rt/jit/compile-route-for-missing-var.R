# The JIT's routing: a for loop whose variable is the empty argument.
# findLocals1's for arm (as.character(e[2])) stops on it, so the compile
# stops and GNU R leaves f uncompiled.
options(keep.source = FALSE)
EL <- list(quote(expr = ))
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(as.call(c(list("for"), EL, list(1, 2)))) else x + 1L }))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
cat(typeof(.Internal(bodyCode(f))), "\n")
