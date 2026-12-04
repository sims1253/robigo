# The JIT's routing: an assignment whose place calls a function of 9,999
# bytes. getAssignFun's as.name(paste0(fun, "<-")) makes a 10,001-byte
# name and stops, so the compile stops and f stays uncompiled.
options(keep.source = FALSE)
pl <- as.call(list(as.name(strrep("b", 9999L)), quote(y)))
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(as.call(list(as.name("<-"), pl, 1))) else x + 1L }))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
