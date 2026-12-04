# The JIT's routing: a for loop whose variable is a call naming a
# function of 9,999 bytes. findLocals1's for arm keeps as.character(e[2]),
# the deparsed call, and its install stops; the compile stops.
options(keep.source = FALSE)
v <- as.call(list(as.name(strrep("b", 9999L)), quote(y)))
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(as.call(list(as.name("for"), v, 1, 2))) else x + 1L }))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
