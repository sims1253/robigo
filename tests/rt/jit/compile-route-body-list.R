# The JIT's routing: function() with a list as its body. cmp.R's
# function handler compiles the body (a code object holding the list);
# robigo-rt hands off (unported) rather than compile a list body.
options(keep.source = FALSE)
g <- as.call(list(as.name("function"), NULL, list(as.call(list(as.name("<-"))))))
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(g) else x + 1L }))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
